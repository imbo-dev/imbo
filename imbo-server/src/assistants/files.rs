//! Files to an assistant and from it (RULE-ASSISTANT-010). It has no computer
//! of ours to put them on and signs in to nothing but MCP, so it opens each
//! by an address of its own that is good for a while, and puts one up at
//! another.

use std::collections::HashMap;
use std::time::Duration;

use axum::Json;
use axum::body::Body as RawBody;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use imbo_proto::api::MessageView;
use imbo_proto::text::{clean_file_name, truncate_chars};
use imbo_proto::{ErrorCode, MAX_FILES};
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing::info;
use uuid::Uuid;

use super::{Kind, below};
use crate::auth::{Caller, token_hash};
use crate::error::{ApiError, ApiResult, err};
use crate::jobs::calls;
use crate::media;
use crate::routes::files;
use crate::state::St;

/// How long an address is good for.
const OPEN: TimeDelta = TimeDelta::hours(1);
/// The longest getting a file from where an assistant keeps it takes, and
/// how long nothing of it may come.
const WHOLE: Duration = Duration::from_secs(60);
const STALL: Duration = Duration::from_secs(15);
const HOPS: usize = 3;

fn new_key() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// `name`'s ending, as it stands at the end of an address: what opens one
/// often goes by it.
fn ending(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, e))
            if (1..=8).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            format!(".{}", e.to_ascii_lowercase())
        }
        _ => String::new(),
    }
}

fn address(st: &St, key: &str, name: &str) -> String {
    format!("{}/f/{key}{}", st.cfg.public_url, ending(name))
}

/// What the files of `messages` are to the assistant `me`: each with an
/// address that opens it, as long as it is still here.
pub(super) async fn open(
    st: &St,
    me: Uuid,
    messages: &[MessageView],
) -> Result<HashMap<Uuid, Value>, sqlx::Error> {
    let now = Utc::now();
    let until = now + OPEN;
    let (mut hashes, mut ids) = (vec![], vec![]);
    let mut all = HashMap::new();
    for f in messages.iter().flat_map(|m| &m.files) {
        if all.contains_key(&f.id) {
            continue;
        }
        let mut v = json!({ "name": f.name, "type": media::kind(&f.name), "size": f.size });
        if f.expires_at > now {
            let key = new_key();
            hashes.push(token_hash(&key));
            ids.push(f.id);
            v["url"] = json!(address(st, &key, &f.name));
            v["url_until"] = json!(until.min(f.expires_at).to_rfc3339());
        } else {
            v["expired"] = json!(true);
        }
        all.insert(f.id, v);
    }
    if !ids.is_empty() {
        sqlx::query(
            "INSERT INTO file_links (hash, assistant_id, file_id, until)
             SELECT hash, $3, file_id, $4 FROM unnest($1::bytea[], $2::uuid[]) AS t (hash, file_id)",
        )
        .bind(&hashes)
        .bind(&ids)
        .bind(me)
        .bind(until)
        .execute(&st.db)
        .await?;
    }
    Ok(all)
}

/// An address to put the file `name` up at, and what it is to be called in
/// `send_message`.
pub(super) async fn upload_url(st: &St, me: Uuid, args: &Value) -> ApiResult<Value> {
    let name = args["name"].as_str().map(str::trim).unwrap_or_default();
    if name.is_empty() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Give the file's name, such as chart.png.",
        ));
    }
    let (name, key, file) = (clean_file_name(name), new_key(), Uuid::new_v4());
    let until = Utc::now() + OPEN;
    sqlx::query(
        "INSERT INTO file_links (hash, assistant_id, file_id, name, until) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(token_hash(&key))
    .bind(me)
    .bind(file)
    .bind(&name)
    .bind(until)
    .execute(&st.db)
    .await?;
    let url = address(st, &key, &name);
    Ok(json!({
        "upload": file.to_string(),
        "url": url,
        "url_until": until.to_rfc3339(),
        "how": format!("PUT the file's bytes to url, such as `curl -T <path> '{url}'`. Then give upload to send_message in uploads."),
    }))
}

/// The files `uploads` names, every one of them put up by the assistant `me`.
pub(super) async fn uploaded(db: &PgPool, me: Uuid, uploads: &Value) -> ApiResult<Vec<Uuid>> {
    let said: Vec<&str> = match uploads {
        Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
        Value::String(one) => vec![one],
        _ => vec![],
    };
    if said.is_empty() {
        return Ok(vec![]);
    }
    let mut ids: Vec<Uuid> = said.iter().filter_map(|s| s.trim().parse().ok()).collect();
    ids.sort_unstable();
    ids.dedup();
    let there: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM files f WHERE f.id = ANY($1) AND f.state <> 'uploading'
           AND EXISTS (SELECT 1 FROM file_links l WHERE l.assistant_id = $2 AND l.file_id = f.id AND l.name IS NOT NULL)",
    )
    .bind(&ids)
    .bind(me)
    .fetch_one(db)
    .await?;
    if ids.len() < said.len() || there < ids.len() as i64 {
        return Err(err(
            ErrorCode::NotFound,
            "uploads names a file that isn't there. Each is an upload from get_upload_url whose bytes you have PUT to its url.",
        ));
    }
    Ok(ids)
}

/// The files an assistant hands over by saying where it keeps them
/// (`openai/fileParams`).
pub(super) fn handed<'a>(kind: &Kind, files: &'a Value) -> ApiResult<Vec<&'a Value>> {
    let all: Vec<&Value> = match files {
        _ if kind.keeps.is_empty() => vec![],
        Value::Array(all) => all.iter().collect(),
        Value::Object(_) => vec![files],
        _ => vec![],
    };
    if all.len() > MAX_FILES {
        return Err(err(
            ErrorCode::InvalidRequest,
            "A message can carry at most 20 files.",
        ));
    }
    Ok(all)
}

/// Gets one of them and keeps it as a file of its owner's.
pub(super) async fn take(st: &St, c: &Caller, kind: &Kind, file: &Value) -> ApiResult<Uuid> {
    let url = file["download_url"].as_str().unwrap_or_default();
    let named = file["file_name"].as_str().filter(|n| !n.trim().is_empty());
    let name = match named {
        Some(n) => clean_file_name(n),
        None => {
            let ending = media::ending(file["mime_type"].as_str().unwrap_or_default());
            format!("file{ending}")
        }
    };
    let got = fetch(st, kind, url).await.map_err(|why| {
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string));
        info!(
            event = "assistant_file_failed",
            account_id = c.account_id,
            tool = kind.tool,
            ?host,
            why,
            "assistant"
        );
        let (name, _) = truncate_chars(&name, 80);
        err(
            ErrorCode::InvalidRequest,
            format!("Imbo couldn't get {name} from where it is kept, so nothing was sent. Put it up yourself instead: call get_upload_url, PUT the bytes to its url, and give send_message the upload in uploads."),
        )
    })?;
    let Some(size) = got.content_length() else {
        return Err(err(
            ErrorCode::InvalidRequest,
            "That file doesn't say how large it is. Put it up yourself instead: call get_upload_url.",
        ));
    };
    if size > imbo_proto::MAX_MESSAGE_FILE_BYTES {
        return Err(too_large());
    }
    let bytes = futures::stream::try_unfold(got, |mut r| async move {
        Ok::<_, reqwest::Error>(r.chunk().await?.map(|b| (b, r)))
    });
    let kept = files::keep(
        st,
        c.account_id,
        Uuid::new_v4(),
        name,
        size,
        None,
        RawBody::from_stream(bytes),
    )
    .await?;
    Ok(kept.file.id)
}

async fn fetch(st: &St, kind: &Kind, url: &str) -> Result<reqwest::Response, String> {
    let (hosts, any) = (kind.keeps, st.cfg.callback_private);
    let at = reqwest::Url::parse(url).map_err(|_| "not a URL".to_string())?;
    if !below(&at, hosts, any) {
        return Err("host not allowed".into());
    }
    let (host, addrs) = calls::address(st, url).await?;
    let on = reqwest::redirect::Policy::custom(move |hop| {
        match hop.previous().len() <= HOPS && below(hop.url(), hosts, any) {
            true => hop.follow(),
            false => hop.stop(),
        }
    });
    let r = reqwest::Client::builder()
        .timeout(WHOLE)
        .read_timeout(STALL)
        .redirect(on)
        .no_proxy()
        .resolve_to_addrs(&host, &addrs)
        .build()
        .map_err(|e| e.to_string())?
        .get(at)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "timed out"
            } else {
                "couldn't connect"
            }
        })?;
    match r.status().as_u16() {
        200 => Ok(r),
        s => Err(format!("answered {s}")),
    }
}

fn too_large() -> ApiError {
    err(ErrorCode::FileTooLarge, "A file can be at most 100 MB.")
}

fn over() -> ApiError {
    err(
        ErrorCode::FileExpired,
        "This address is no longer good. Call inbox in Imbo for a new one to read a file, or get_upload_url to put one up.",
    )
}

#[derive(sqlx::FromRow)]
struct Link {
    account_id: i32,
    until: DateTime<Utc>,
    file_id: Uuid,
    /// Set when a file is to be put up.
    name: Option<String>,
}

/// What `raw` leads to. An assistant its owner disconnected can open nothing
/// any more.
async fn link(st: &St, raw: &str) -> ApiResult<Link> {
    let key = raw.split('.').next().unwrap_or_default();
    let link: Option<Link> = sqlx::query_as(
        "SELECT x.account_id, l.until, l.file_id, l.name FROM file_links l
         JOIN assistants x ON x.id = l.assistant_id AND x.gone IS NULL WHERE l.hash = $1",
    )
    .bind(token_hash(key))
    .fetch_optional(&st.db)
    .await?;
    match link {
        Some(l) if l.until > Utc::now() => Ok(l),
        Some(_) => Err(over()),
        None => Err(files::no_such_file()),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    name: String,
    size: i64,
    sha256: Vec<u8>,
    state: String,
}

/// `GET /f/{key}`: a file, shown where a browser can show it.
pub async fn read(
    State(st): State<St>,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let l = link(&st, &raw).await?;
    if l.name.is_some() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "A file is to be PUT to this address.",
        ));
    }
    let row: Option<Row> =
        sqlx::query_as("SELECT name, size, sha256, state FROM files WHERE id = $1")
            .bind(l.file_id)
            .fetch_optional(&st.db)
            .await?;
    let Some(f) = row.filter(|f| f.state == "sent") else {
        return Err(files::expired());
    };
    let kind = media::kind(&f.name);
    let file = files::Readable {
        id: l.file_id,
        name: f.name,
        size: f.size,
        sha256: f.sha256,
        has_cover: false,
    };
    let mut res = files::content(&st, file, &headers).await?;
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    if media::shows(kind)
        && let Some(v) = h.get(header::CONTENT_DISPOSITION)
        && let Ok(v) = v
            .to_str()
            .unwrap_or_default()
            .replacen("attachment", "inline", 1)
            .parse()
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    // Someone else's file at our address: nothing in it runs, and no one
    // lists it.
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    if kind == "image/svg+xml" {
        let alone = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; sandbox";
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(alone),
        );
    }
    Ok(res)
}

/// `PUT /f/{key}`: the bytes of a file to send.
pub async fn put_up(
    State(st): State<St>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    body: RawBody,
) -> ApiResult<Response> {
    let declared = files::declared(&headers);
    let refused = |body, e| files::refuse(body, declared, e);
    let l = match link(&st, &raw).await {
        Ok(l) => l,
        Err(e) => return Err(refused(body, e).await),
    };
    let Some(name) = l.name else {
        let e = err(
            ErrorCode::InvalidRequest,
            "This address is for reading a file.",
        );
        return Err(refused(body, e).await);
    };
    if let Err(e) = crate::billing::require_active(&st, l.account_id, "MCP").await {
        return Err(refused(body, e).await);
    }
    let size = declared.ok_or_else(|| {
        err(
            ErrorCode::InvalidRequest,
            "Content-Length is required: PUT the whole file at once.",
        )
    })?;
    if size > imbo_proto::MAX_MESSAGE_FILE_BYTES {
        return Err(refused(body, too_large()).await);
    }
    let kept = files::keep(&st, l.account_id, l.file_id, name, size, None, body).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "upload": kept.file.id, "name": kept.file.name, "size": kept.file.size })),
    )
        .into_response())
}

/// Those that are over, a day later: until then they say so themselves.
pub async fn cleanup(db: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM file_links WHERE until < now() - interval '1 day'")
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_ends_as_the_file_does() {
        for (name, end) in [
            ("a.PNG", ".png"),
            ("报告.最终.docx", ".docx"),
            ("没有后缀", ""),
            ("x.很长", ""),
            ("x.", ""),
            ("x.tar.gz", ".gz"),
            ("x.a/b", ""),
        ] {
            assert_eq!(ending(name), end, "{name}");
        }
    }
}
