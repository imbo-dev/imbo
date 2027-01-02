//! API-026 upload, API-027 download, API-094 and API-095 a video's cover
//! (ENT-File, ADR-011, ADR-077). Content lives in `AppState::files_dir`;
//! `file.cleanup` in `delivery` removes it.

use std::io::{Cursor, SeekFrom};
use std::path::Path as FsPath;
use std::time::Duration;

use axum::Extension;
use axum::Json;
use axum::body::{Body as RawBody, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, FixedOffset, TimeDelta, Utc};
use futures::StreamExt;
use imbo_proto::api::{Cover, FileView, Quota, UploadResponse};
use imbo_proto::text::{clean_file_name, percent_decode};
use imbo_proto::{
    DAILY_UPLOAD_BYTES, ErrorCode, HEADER_FILE_NAME, HEADER_FILE_SHA256, MAX_MESSAGE_FILE_BYTES,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tracing::{info, warn};
use uuid::Uuid;

use super::health::disk_free_bytes;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult, err};
use crate::media;
use crate::state::St;

/// A transfer with no bytes for this long is dropped (DESIGN §8 传文件).
const STALL: Duration = Duration::from_secs(30);
/// Uploads are refused below this much free space on the data disk.
const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// A video's cover can be this large (DESIGN §15).
const MAX_COVER_BYTES: usize = 512 * 1024;

/// Start of the current upload day and of the next one: midnight, Beijing time.
pub fn upload_day(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let bj = FixedOffset::east_opt(8 * 3600).expect("valid offset");
    let midnight = now
        .with_timezone(&bj)
        .date_naive()
        .and_time(Default::default());
    let start = midnight
        .and_local_timezone(bj)
        .single()
        .expect("fixed offset")
        .with_timezone(&Utc);
    (start, start + TimeDelta::days(1))
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

pub async fn upload(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    headers: HeaderMap,
    body: RawBody,
) -> ApiResult<(StatusCode, Json<UploadResponse>)> {
    let declared = declared(&headers);
    if let Err(e) = crate::billing::require_active(&st, c.account_id, "API-026").await {
        return Err(refuse(body, declared, e).await);
    }
    let size =
        declared.ok_or_else(|| err(ErrorCode::InvalidRequest, "Content-Length is required."))?;
    if size > MAX_MESSAGE_FILE_BYTES {
        return Err(refuse(
            body,
            declared,
            err(ErrorCode::FileTooLarge, "A file can be at most 100 MB."),
        )
        .await);
    }
    let name = headers
        .get(HEADER_FILE_NAME)
        .and_then(|v| v.to_str().ok())
        .and_then(percent_decode)
        .filter(|n| !n.is_empty())
        .map(|n| clean_file_name(&n))
        .ok_or_else(|| {
            err(
                ErrorCode::InvalidRequest,
                "Imbo-File-Name must be the percent-encoded file name.",
            )
        })?;
    let sha: [u8; 32] = headers
        .get(HEADER_FILE_SHA256)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .and_then(|v| hex::decode(v).ok())
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| {
            err(
                ErrorCode::InvalidRequest,
                "Imbo-File-Sha256 must be 64 lowercase hex digits.",
            )
        })?;
    let id = Uuid::new_v4();
    let kept = keep(&st, c.account_id, id, name, size, Some(sha), body).await?;
    Ok((StatusCode::CREATED, Json(kept)))
}

/// Keeps what `body` brings as a file of `account`'s, one nobody has sent
/// yet. `sha` is what its content must come to, where that was said.
pub(crate) async fn keep(
    st: &St,
    account: i32,
    id: Uuid,
    name: String,
    size: u64,
    sha: Option<[u8; 32]>,
    body: RawBody,
) -> ApiResult<UploadResponse> {
    let declared = Some(size);
    let dir = st.files_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(anyhow::Error::from)?;
    if disk_free_bytes(&dir).is_some_and(|free| free < MIN_FREE_BYTES) {
        return Err(refuse(
            body,
            declared,
            err(
                ErrorCode::StorageFull,
                "The server is low on storage. Try again later.",
            ),
        )
        .await);
    }

    // Reserve the declared size under the account's lock so parallel
    // uploads can't overrun the day's limit together.
    let (day_start, resets_at) = upload_day(Utc::now());
    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1, $1)")
        .bind(account)
        .execute(&mut *tx)
        .await?;
    let used: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(size), 0)::bigint FROM files WHERE account_id = $1 AND created_at >= $2",
    )
    .bind(account)
    .bind(day_start)
    .fetch_one(&mut *tx)
    .await?;
    let used = used.max(0) as u64;
    if used + size > DAILY_UPLOAD_BYTES {
        // Not held while the body is read: the account's other uploads wait on it.
        tx.rollback().await?;
        let left = (resets_at - Utc::now()).num_minutes().max(1);
        let e = err(
            ErrorCode::UploadQuotaExceeded,
            format!(
                "You uploaded {} today and this file is {}; the limit is {} GB a day. It resets at midnight Beijing time, in {} h {} min.",
                mb(used),
                mb(size),
                DAILY_UPLOAD_BYTES >> 30,
                left / 60,
                left % 60
            ),
        );
        return Err(refuse(body, declared, e).await);
    }
    let new = sqlx::query(
        "INSERT INTO files (id, account_id, name, size, sha256, expires_at)
         VALUES ($1, $2, $3, $4, $5, now() + interval '7 days') ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(account)
    .bind(&name)
    .bind(size as i64)
    .bind(&sha.unwrap_or_default()[..])
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if new.rows_affected() == 0 {
        let e = err(
            ErrorCode::InvalidRequest,
            "A file was put up here already. Get a new address for another.",
        );
        return Err(refuse(body, declared, e).await);
    }

    let part = dir.join(format!("{id}.part"));
    let done = dir.join(id.to_string());
    let received = match receive(body, &part, size, sha.as_ref()).await {
        Ok(sha) => tokio::fs::rename(&part, &done)
            .await
            .map(|()| sha)
            .map_err(|e| anyhow::Error::from(e).into()),
        Err(e) => Err(e),
    };
    let sha = match received {
        Ok(sha) => sha,
        Err(e) => {
            // Interrupted or wrong content: drop it and give the quota back.
            let _ = tokio::fs::remove_file(&part).await;
            sqlx::query("DELETE FROM files WHERE id = $1 AND state = 'uploading'")
                .bind(id)
                .execute(&st.db)
                .await?;
            return Err(e);
        }
    };
    let picture = picture_size(&done).await;
    let expires_at: Option<DateTime<Utc>> = sqlx::query_scalar(
        "UPDATE files SET state = 'ready', expires_at = now() + interval '7 days',
                          width = $2, height = $3, sha256 = $4
         WHERE id = $1 AND state = 'uploading' RETURNING expires_at",
    )
    .bind(id)
    .bind(picture.map(|(w, _)| w as i32))
    .bind(picture.map(|(_, h)| h as i32))
    .bind(&sha[..])
    .fetch_optional(&st.db)
    .await?;
    let Some(expires_at) = expires_at else {
        let _ = tokio::fs::remove_file(&done).await;
        return Err(err(
            ErrorCode::Unavailable,
            "The upload took too long and was cleared. Try again.",
        ));
    };
    info!(account_id = account, size, file = %id, "file_uploaded");
    Ok(UploadResponse {
        file: FileView {
            id,
            name,
            size,
            sha256: hex::encode(sha),
            expires_at,
            width: picture.map(|(w, _)| w),
            height: picture.map(|(_, h)| h),
            cover: None,
        },
        quota: Quota {
            used: used + size,
            limit: DAILY_UPLOAD_BYTES,
            resets_at,
        },
    })
}

pub(crate) fn declared(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
}

/// Refuses an upload. A body declared at no more than 100 MB is read first:
/// clients that send the whole body before reading (iOS, browsers) lose an
/// answer that comes while they are still sending, as the connection closes
/// under them. A larger one is refused unread.
pub(crate) async fn refuse(body: RawBody, declared: Option<u64>, e: ApiError) -> ApiError {
    if declared.is_some_and(|n| n <= MAX_MESSAGE_FILE_BYTES) {
        let mut stream = body.into_data_stream();
        while let Ok(Some(Ok(_))) = tokio::time::timeout(STALL, stream.next()).await {}
    }
    e
}

/// Stream the request body into `part`, checking length and, where one was
/// said, the hash; what that is.
async fn receive(
    body: RawBody,
    part: &FsPath,
    size: u64,
    sha: Option<&[u8; 32]>,
) -> ApiResult<[u8; 32]> {
    let mut f = tokio::fs::File::create(part)
        .await
        .map_err(anyhow::Error::from)?;
    let mut stream = body.into_data_stream();
    let mut hasher = Sha256::new();
    let mut got: u64 = 0;
    loop {
        let next = tokio::time::timeout(STALL, stream.next())
            .await
            .map_err(|_| {
                err(
                    ErrorCode::InvalidRequest,
                    "No data for 30 seconds; the upload was dropped.",
                )
            })?;
        let Some(chunk) = next else { break };
        let chunk =
            chunk.map_err(|_| err(ErrorCode::InvalidRequest, "The upload was interrupted."))?;
        got += chunk.len() as u64;
        if got > size {
            return Err(err(
                ErrorCode::InvalidRequest,
                "The body is longer than Content-Length.",
            ));
        }
        hasher.update(&chunk);
        f.write_all(&chunk).await.map_err(anyhow::Error::from)?;
    }
    f.flush().await.map_err(anyhow::Error::from)?;
    if got != size {
        return Err(err(ErrorCode::InvalidRequest, "The upload ended early."));
    }
    let got: [u8; 32] = hasher.finalize().into();
    if sha.is_some_and(|sha| *sha != got) {
        return Err(err(
            ErrorCode::FileHashMismatch,
            "The content doesn't match Imbo-File-Sha256; the file may have changed while uploading.",
        ));
    }
    Ok(got)
}

/// Width and height of the picture at `path`, where its header gives them
/// (ADR-077).
async fn picture_size(path: &FsPath) -> Option<(u32, u32)> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || media::dimensions(&mut std::fs::File::open(path).ok()?))
        .await
        .ok()
        .flatten()
}

pub(crate) fn no_such_file() -> ApiError {
    err(ErrorCode::NotFound, "No such file.")
}

pub(crate) fn expired() -> ApiError {
    err(
        ErrorCode::FileExpired,
        "This file has expired and is no longer on the server.",
    )
}

/// A file the caller may fetch, its content still on the server.
pub(crate) struct Readable {
    pub id: Uuid,
    pub name: String,
    pub size: i64,
    pub sha256: Vec<u8>,
    pub has_cover: bool,
}

/// The file `raw` names, for its uploader or anyone who can see the message
/// or one that forwards it, however deep (same rule as API-024); its cover
/// goes to the same people (INV-011).
async fn readable(st: &St, raw: &str, account: i32) -> ApiResult<Readable> {
    let id = Uuid::parse_str(raw).map_err(|_| no_such_file())?;
    let row: Option<(String, i64, Vec<u8>, String, bool)> = sqlx::query_as(
        "WITH RECURSIVE cards (id) AS (
           SELECT forward_id FROM forward_files WHERE file_id = $1
           UNION SELECT i.forward_id FROM forward_items i JOIN cards ON i.inner_id = cards.id)
         SELECT f.name, f.size, f.sha256, f.state, f.cover_width IS NOT NULL FROM files f
         WHERE f.id = $1 AND (f.account_id = $2 OR EXISTS (
           SELECT 1 FROM messages m JOIN conversations cv ON cv.id = m.conversation_id
           WHERE (m.id = f.message_id OR m.forward_id IN (SELECT id FROM cards))
             AND (NOT cv.limited OR imbo_reads(cv, $2)) AND (
             m.from_account = $2 OR imbo_reads(cv, $2)
             OR EXISTS (SELECT 1 FROM deliveries d WHERE d.message_id = m.id AND d.account_id = $2))))",
    )
    .bind(id)
    .bind(account)
    .fetch_optional(&st.db)
    .await?;
    let Some((name, size, sha256, state, has_cover)) = row else {
        return Err(no_such_file());
    };
    match state.as_str() {
        "ready" | "sent" => Ok(Readable {
            id,
            name,
            size,
            sha256,
            has_cover,
        }),
        "discarded" | "expired" => Err(expired()),
        _ => Err(no_such_file()),
    }
}

/// The bytes a `Range` header asks for, first and last. `None` asks for the
/// whole file. An error is a range written wrong or past the end, or more
/// than one at once.
fn range(asked: Option<&HeaderValue>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(asked) = asked else { return Ok(None) };
    let asked = asked.to_str().map_err(|_| ())?;
    // A unit nobody defined is as if the header weren't there (RFC 9110 §14.2).
    let Some(asked) = asked.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    let (first, last) = asked.trim().split_once('-').ok_or(())?;
    let number = |s: &str| match s.bytes().all(|b| b.is_ascii_digit()) {
        true => s.parse::<u64>().map_err(|_| ()),
        false => Err(()),
    };
    let end = size.checked_sub(1).ok_or(())?;
    let (first, last) = match (first, last) {
        // The last so many bytes.
        ("", n) => match number(n)? {
            0 => return Err(()),
            n => (size.saturating_sub(n), end),
        },
        (first, "") => (number(first)?, end),
        (first, last) => {
            let (first, last) = (number(first)?, number(last)?);
            if last < first {
                return Err(());
            }
            (first, last.min(end))
        }
    };
    match first <= end {
        true => Ok(Some((first, last))),
        false => Err(()),
    }
}

/// 416, with the size to ask within.
fn no_such_range(size: u64) -> Response {
    let mut e = err(
        ErrorCode::InvalidRequest,
        format!("Range must be one range of bytes within the file's {size}, such as bytes=1000-."),
    );
    e.0.status = StatusCode::RANGE_NOT_SATISFIABLE.as_u16();
    let mut res = e.into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
        res.headers_mut().insert(header::CONTENT_RANGE, v);
    }
    res
}

/// With a `Range` it goes on from where an earlier download broke off; the
/// hash in the header is always that of the whole file.
pub async fn download(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let file = readable(&st, &id, c.account_id).await?;
    content(&st, file, &headers).await
}

/// What is in it, to be saved.
pub(crate) async fn content(st: &St, file: Readable, headers: &HeaderMap) -> ApiResult<Response> {
    let Readable {
        id,
        name,
        size,
        sha256: sha,
        ..
    } = file;
    let size = size as u64;
    let Ok(part) = range(headers.get(header::RANGE), size) else {
        return Ok(no_such_range(size));
    };
    let mut file = match tokio::fs::File::open(st.files_dir().join(id.to_string())).await {
        Ok(f) => f,
        Err(e) => {
            warn!(file = %id, error = %e, "file content missing");
            return Err(no_such_file());
        }
    };
    let (first, len) = part.map_or((0, size), |(first, last)| (first, last - first + 1));
    if first > 0 {
        file.seek(SeekFrom::Start(first))
            .await
            .map_err(anyhow::Error::from)?;
    }
    let stream = futures::stream::unfold(Some(file.take(len)), |f| async move {
        let mut f = f?;
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), Some(f)))
            }
            Err(e) => Some((Err(e), None)),
        }
    });
    let mut res = RawBody::from_stream(stream).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some((first, last)) = part
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {first}-{last}/{size}"))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&hex::encode(sha)) {
        h.insert(HEADER_FILE_SHA256, v);
    }
    if let Ok(v) = HeaderValue::from_str(&attachment(&name)) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    if part.is_some() {
        *res.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    Ok(res)
}

/// API-094: the uploader gives a file not sent yet its cover, a JPEG the web
/// app or the App took from the video; a later one replaces it. Sign-ins on
/// a computer are turned away before here (DESIGN §10).
pub async fn set_cover(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: RawBody,
) -> ApiResult<Json<Cover>> {
    let id = Uuid::parse_str(&id).map_err(|_| no_such_file())?;
    let too_large = || {
        err(
            ErrorCode::FileTooLarge,
            "A cover can be at most 512 KB (524288 bytes).",
        )
    };
    let declared = declared(&headers);
    if declared.is_some_and(|n| n > MAX_COVER_BYTES as u64) {
        return Err(refuse(body, declared, too_large()).await);
    }
    let jpeg = axum::body::to_bytes(body, MAX_COVER_BYTES)
        .await
        .map_err(|_| too_large())?;
    let (width, height) = Some(&jpeg[..])
        .filter(|b| b.starts_with(&[0xFF, 0xD8, 0xFF]))
        .and_then(|b| media::dimensions(&mut Cursor::new(b)))
        .ok_or_else(|| err(ErrorCode::ImageInvalid, "A cover must be a JPEG picture."))?;

    let mut tx = st.db.begin().await?;
    // The row stays locked until the cover is in place: sending the file and
    // `file.cleanup` wait for it, so neither leaves the cover behind.
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM files WHERE id = $1 AND account_id = $2 FOR UPDATE")
            .bind(id)
            .bind(c.account_id)
            .fetch_optional(&mut *tx)
            .await?;
    match state.as_deref() {
        Some("ready") => {}
        Some("sent") => {
            return Err(err(
                ErrorCode::FileAlreadySent,
                "This file already went out with a message; its cover can't change now.",
            ));
        }
        Some("discarded" | "expired") => return Err(expired()),
        _ => return Err(no_such_file()),
    }
    let dir = st.files_dir();
    let part = dir.join(format!("{id}.cover.part"));
    let placed = match tokio::fs::write(&part, &jpeg).await {
        Ok(()) => tokio::fs::rename(&part, dir.join(format!("{id}.cover"))).await,
        Err(e) => Err(e),
    };
    if let Err(e) = placed {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(anyhow::Error::from(e).into());
    }
    sqlx::query("UPDATE files SET cover_width = $2, cover_height = $3 WHERE id = $1")
        .bind(id)
        .bind(width as i32)
        .bind(height as i32)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    info!(account_id = c.account_id, size = jpeg.len(), file = %id, "file_cover_uploaded");
    Ok(Json(Cover { width, height }))
}

/// API-095: a video's cover, for whoever may download the video.
pub async fn cover(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let f = readable(&st, &id, c.account_id).await?;
    let no_cover = || err(ErrorCode::NotFound, "This file has no cover.");
    if !f.has_cover {
        return Err(no_cover());
    }
    let jpeg = tokio::fs::read(st.files_dir().join(format!("{}.cover", f.id)))
        .await
        .map_err(|e| {
            warn!(file = %f.id, error = %e, "file cover missing");
            no_cover()
        })?;
    let mut res = jpeg.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(res)
}

/// `Content-Disposition` that makes a browser save the file under its
/// original name (RFC 6266, with the RFC 8187 `filename*` form for non-ASCII).
fn attachment(name: &str) -> String {
    let mut encoded = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_day_is_beijing_midnight() {
        // 2026-10-25 15:59 UTC is 23:59 in Beijing: still the 25th there.
        let t = DateTime::parse_from_rfc3339("2026-10-25T15:59:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let (start, end) = upload_day(t);
        assert_eq!(start.to_rfc3339(), "2026-10-24T16:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2026-10-25T16:00:00+00:00");
        // One minute later it's the 26th in Beijing.
        let (start, _) = upload_day(t + TimeDelta::minutes(1));
        assert_eq!(start.to_rfc3339(), "2026-10-25T16:00:00+00:00");
    }

    #[test]
    fn ranges() {
        let ask = |r: &str, size| range(Some(&HeaderValue::from_str(r).unwrap()), size);
        assert_eq!(range(None, 100), Ok(None));
        assert_eq!(ask("bytes=0-", 100), Ok(Some((0, 99))));
        assert_eq!(ask("bytes=40-", 100), Ok(Some((40, 99))));
        assert_eq!(ask("bytes=40-49", 100), Ok(Some((40, 49))));
        assert_eq!(ask("bytes=40-500", 100), Ok(Some((40, 99))));
        assert_eq!(ask("bytes=-10", 100), Ok(Some((90, 99))));
        assert_eq!(ask("bytes=-500", 100), Ok(Some((0, 99))));
        assert_eq!(ask("lines=1-2", 100), Ok(None));
        for bad in [
            "bytes=100-",
            "bytes=50-40",
            "bytes=-0",
            "bytes=-",
            "bytes=",
            "bytes=x-9",
            "bytes=+1-9",
            "bytes=0-1,5-6",
            "bytes=99999999999999999999-",
        ] {
            assert_eq!(ask(bad, 100), Err(()), "{bad}");
        }
        assert_eq!(ask("bytes=0-", 0), Err(()));
    }

    #[test]
    fn file_view_leaves_out_what_a_file_lacks() {
        // What builds from before ADR-077 send, and what they must be able to read.
        let old = r#"{"id":"00000000-0000-0000-0000-000000000000","name":"a.mp4","size":1,
                      "sha256":"","expires_at":"2026-12-02T00:00:00Z"}"#;
        let mut f: FileView = serde_json::from_str(old).unwrap();
        assert_eq!((f.width, f.height, f.cover), (None, None, None));
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(v, serde_json::from_str::<serde_json::Value>(old).unwrap());
        f.cover = Some(Cover {
            width: 720,
            height: 405,
        });
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(v["cover"], serde_json::json!({"width": 720, "height": 405}));
        assert!(v.get("width").is_none() && v.get("height").is_none());
    }

    #[test]
    fn attachment_keeps_the_name() {
        assert_eq!(
            attachment("a b.txt"),
            "attachment; filename*=UTF-8''a%20b.txt"
        );
        assert_eq!(
            attachment("报告.pdf"),
            "attachment; filename*=UTF-8''%E6%8A%A5%E5%91%8A.pdf"
        );
    }
}
