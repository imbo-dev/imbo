//! Attachments through the daemon: upload (API-LOCAL-008) and download
//! into `~/.imbo/files/<message_id>/` (API-LOCAL-009, FLOW-DELIVER S3).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use imbo_proto::api::{FileView, ForwardResponse, MessageResponse, MessageView, UploadResponse};
use imbo_proto::local::{FetchResponse, ForwardPart, LocalFile, LocalResponse};
use imbo_proto::text::clean_file_name;
use imbo_proto::{ErrorCode, MAX_MESSAGE_FILE_BYTES, Problem};
use serde_json::json;
use tokio::time::Instant;
use tracing::{info, warn};
use uuid::Uuid;

use super::D;
use crate::files::{
    check_file, disk_free_bytes, forward_path, of_items, sha256_file, with_message,
};
use crate::net;
use crate::paths::Credentials;

/// An upload not yet sent with a message is reused for this long; the
/// server clears it after an hour (ENT-File ready → discarded).
const REUSE: Duration = Duration::from_secs(50 * 60);
/// Downloads leave at least this much free disk.
const DISK_MARGIN: u64 = 1024 * 1024 * 1024;
/// A transfer the line broke off starts over after each of these: long enough
/// for one that is gone for 10 s, as when a phone changes networks.
const PAUSES: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(9)];
/// A first look at a file from the user's folders may take this long. On
/// macOS, opening one in Documents, Desktop, Downloads or on another volume
/// waits for as long as nobody answers the system's question whether Imbo
/// may read that folder, and the question comes back after every update.
const LOOK: Duration = Duration::from_secs(10);

/// Recent uploads by (SHA-256, name).
pub type Recent = HashMap<(String, String), (FileView, Instant)>;

fn signed_in(d: &D) -> Result<Credentials, Problem> {
    d.creds().ok_or_else(|| {
        Problem::new(
            ErrorCode::NotLoggedIn,
            "This computer is not signed in to Imbo. Run `imbo login` in a terminal.",
        )
    })
}

fn revoked(d: &D) -> Problem {
    let mut l = d.link.lock().unwrap();
    l.revoked = true;
    l.last_error = Some("this computer's sign-in was revoked; run `imbo login`".into());
    Problem::new(
        ErrorCode::NotLoggedIn,
        "This computer's Imbo sign-in is no longer valid. Run `imbo login` in a terminal.",
    )
}

/// `look` at the file `path` on a thread of its own, so a look that waits
/// holds up nothing else here; the thread ends when the look does.
pub(super) async fn looked<T: Send + 'static>(
    path: &str,
    look: impl FnOnce() -> Result<T, Problem> + Send + 'static,
) -> Result<T, Problem> {
    let (done, result) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        // Tests of the wait: the file never opens.
        if crate::adapters::fault("file-wait") {
            std::thread::sleep(Duration::from_secs(3600));
        }
        let _ = done.send(look());
    });
    match tokio::time::timeout(LOOK, result).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err(Problem::new(
            ErrorCode::FileUnreadable,
            format!("{path}: reading it failed."),
        )),
        Err(_) => {
            warn!(path, "the file didn't open in 10 s");
            Err(Problem::new(ErrorCode::FileUnreadable, waiting(path)))
        }
    }
}

fn waiting(path: &str) -> String {
    if cfg!(target_os = "macos") {
        format!(
            "{path}: Imbo on this computer can't read it yet. macOS is probably asking on this computer's screen whether \"imbo\" may access that folder, and waits until someone there answers. To send the file now, copy it to a folder outside Documents, Desktop and Downloads, such as /tmp, and send the copy."
        )
    } else {
        format!("{path}: it didn't open in 10 seconds.")
    }
}

/// `work`, and again when the line broke. Whoever `waits` hears at once when
/// there is no line to begin with.
async fn again<T, F>(waits: bool, work: impl Fn() -> F) -> Result<T, Problem>
where
    F: Future<Output = Result<T, Problem>>,
{
    let mut pauses = PAUSES.iter();
    let mut first = true;
    loop {
        let r = work().await;
        let Some(p) = r.as_ref().err().filter(|p| net::broke(p)) else {
            return r;
        };
        if waits && std::mem::take(&mut first) && net::is_offline(p) {
            return r;
        }
        let Some(pause) = pauses.next() else { return r };
        warn!(why = %p.detail, retry_in = pause.as_secs(), "the line broke");
        tokio::time::sleep(*pause).await;
    }
}

async fn hash(path: &Path) -> Result<(u64, String), Problem> {
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || sha256_file(&p))
        .await
        .map_err(|e| Problem::new(ErrorCode::Unavailable, e.to_string()))?
        .map_err(|e| {
            Problem::new(
                ErrorCode::FileUnreadable,
                format!("{}: {e}", path.display()),
            )
        })
}

/// API-LOCAL-008.
pub async fn upload(d: &D, path: &str) -> LocalResponse {
    let uploaded = try_upload(d, path).await;
    crate::files::unstage(&d.home, path);
    match uploaded {
        Ok(f) => LocalResponse::ok(201, json!(f), None),
        Err(p) => LocalResponse::err(p),
    }
}

async fn try_upload(d: &D, path: &str) -> Result<FileView, Problem> {
    let creds = signed_in(d)?;
    let checked = path.to_string();
    looked(path, move || check_file(&checked)).await?;
    let file = Path::new(path);
    let name = clean_file_name(
        &file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let (mut size, mut sha) = hash(file).await?;
    let key = (sha.clone(), name.clone());
    let lock = {
        let mut locks = d.upload_locks.lock().unwrap();
        locks.retain(|_, l| Arc::strong_count(l) > 1);
        locks.entry(key.clone()).or_default().clone()
    };
    let _guard = lock.lock().await;
    if let Some((f, at)) = d.uploads.lock().unwrap().get(&key)
        && at.elapsed() < REUSE
    {
        info!(file = %f.id, "reusing an upload not sent yet");
        return Ok(f.clone());
    }
    // Tests of the early return in tools with a short call limit.
    if crate::adapters::fault("slow-upload") {
        tokio::time::sleep(Duration::from_secs(55)).await;
    }
    for attempt in 0..2 {
        if size > MAX_MESSAGE_FILE_BYTES {
            return Err(Problem::new(
                ErrorCode::FileTooLarge,
                format!("{path} grew past 100 MB."),
            ));
        }
        let (server, token) = (&creds.server, &creds.token);
        let up = again(true, || {
            net::upload_file(server, token, file, &name, size, &sha)
        });
        match up.await {
            Ok(r) => {
                let up: UploadResponse = serde_json::from_value(r.body).map_err(|_| {
                    Problem::new(
                        ErrorCode::Unavailable,
                        "The server's reply to the upload was not understood; run `imbo setup` to update.",
                    )
                })?;
                info!(file = %up.file.id, size, used = up.quota.used, "uploaded");
                d.uploads
                    .lock()
                    .unwrap()
                    .insert((sha, name), (up.file.clone(), Instant::now()));
                return Ok(up.file);
            }
            // Changed while uploading: hash it again and resend once.
            Err(p) if p.is(ErrorCode::FileHashMismatch) && attempt == 0 => {
                warn!(path, "file changed during upload; retrying");
                (size, sha) = hash(file).await?;
            }
            Err(p) if p.is(ErrorCode::Unauthorized) => return Err(revoked(d)),
            // Only servers from before attachments answer 404 here.
            Err(p) if p.is(ErrorCode::NotFound) => {
                return Err(Problem::new(
                    ErrorCode::NotFound,
                    "This Imbo server doesn't support files yet. Ask its admin to upgrade it.",
                ));
            }
            Err(p) => return Err(p),
        }
    }
    Err(Problem::new(
        ErrorCode::FileHashMismatch,
        format!("{path} kept changing while it was uploaded."),
    ))
}

/// Uploads that went out with a message can't be reused.
pub fn forget(d: &D, sent: &[Uuid]) {
    d.uploads
        .lock()
        .unwrap()
        .retain(|_, (f, at)| !sent.contains(&f.id) && at.elapsed() < REUSE);
}

fn local(f: &FileView, path: Option<&Path>, error: Option<String>) -> LocalFile {
    LocalFile {
        id: f.id,
        name: f.name.clone(),
        size: f.size,
        path: path.map(|p| p.to_string_lossy().into_owned()),
        error,
    }
}

/// Download a message's attachments (or just `only`). One message at a
/// time per computer, so two sessions getting it share one download.
pub async fn fetch(d: &D, m: &MessageView, only: Option<Uuid>) -> Vec<LocalFile> {
    fetch_to(d, m.id, with_message(&d.home, m), only).await
}

async fn fetch_to(
    d: &D,
    message: i64,
    files: Vec<(FileView, PathBuf)>,
    only: Option<Uuid>,
) -> Vec<LocalFile> {
    let lock = {
        let mut locks = d.fetch_locks.lock().unwrap();
        locks.retain(|_, l| Arc::strong_count(l) > 1);
        locks.entry(message).or_default().clone()
    };
    let _guard = lock.lock().await;
    let mut out = vec![];
    for (f, path) in &files {
        if only.is_some_and(|id| id != f.id) {
            continue;
        }
        let error = fetch_one(d, f, path).await.err();
        if let Some(e) = &error {
            warn!(msg = message, file = %f.id, error = %e, "attachment not downloaded");
        }
        out.push(local(f, error.is_none().then_some(path.as_path()), error));
    }
    out
}

/// Like `fetch`, but returns after `budget`; the download goes on in the
/// background and files not done yet are marked `slow`.
pub async fn fetch_within(d: &D, m: &MessageView, budget: Duration) -> Vec<LocalFile> {
    let (d2, m2) = (d.clone(), m.clone());
    let mut task = tokio::spawn(async move { fetch(&d2, &m2, None).await });
    if let Ok(Ok(files)) = tokio::time::timeout(budget, &mut task).await {
        return files;
    }
    with_message(&d.home, m)
        .iter()
        .map(|(f, p)| {
            let done = std::fs::metadata(p).is_ok_and(|x| x.len() == f.size);
            if done {
                local(f, Some(p), None)
            } else {
                local(f, None, Some("slow".into()))
            }
        })
        .collect()
}

/// `Err` is the `LocalFile.error` text.
async fn fetch_one(d: &D, f: &FileView, path: &Path) -> Result<(), String> {
    if std::fs::metadata(path).is_ok_and(|x| x.len() == f.size)
        && hash(path).await.is_ok_and(|(_, sha)| sha == f.sha256)
    {
        return Ok(());
    }
    let dir = path.parent().ok_or("failed: bad path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("failed: {e}"))?;
    if disk_free_bytes(dir).is_some_and(|free| free < f.size + DISK_MARGIN) {
        return Err("disk-full".into());
    }
    let creds = d.creds().ok_or("failed: not signed in")?;
    let part = path.with_file_name(format!(".{}.part", f.id));
    let (creds, to) = (&creds, &part);
    let got = again(false, || async move {
        if crate::adapters::fault("download") {
            return Err(Problem::new(ErrorCode::ServerUnreachable, "fault injected"));
        }
        let (size, sha) = net::download_file(&creds.server, &creds.token, f.id, to).await?;
        if size != f.size || sha != f.sha256 {
            return Err(Problem::new(ErrorCode::Unavailable, "content didn't match"));
        }
        Ok(())
    });
    let Err(p) = got.await else {
        std::fs::rename(&part, path).map_err(|e| format!("failed: {e}"))?;
        info!(file = %f.id, size = f.size, path = %path.display(), "attachment downloaded");
        return Ok(());
    };
    let _ = std::fs::remove_file(&part);
    Err(if p.is(ErrorCode::FileExpired) {
        "expired".into()
    } else if p.is(ErrorCode::NotFound) {
        "not-found".into()
    } else if p.is(ErrorCode::Unauthorized) {
        revoked(d);
        "failed: this computer is not signed in".into()
    } else {
        format!("failed: {}", p.detail)
    })
}

/// API-LOCAL-009 from the socket: look the message up, then download.
pub async fn fetch_request(
    d: &D,
    message_id: i64,
    only: Option<Uuid>,
    forward: Option<ForwardPart>,
) -> LocalResponse {
    match look_up(d, message_id, forward).await {
        Ok(files) => {
            let files = fetch_to(d, message_id, files, only).await;
            LocalResponse::ok(200, json!(FetchResponse { files }), None)
        }
        Err(p) => LocalResponse::err(p),
    }
}

async fn look_up(
    d: &D,
    message_id: i64,
    forward: Option<ForwardPart>,
) -> Result<Vec<(FileView, PathBuf)>, Problem> {
    let Some(part) = forward else {
        let r: MessageResponse = get(d, &format!("/v1/messages/{message_id}")).await?;
        return Ok(with_message(&d.home, &r.message));
    };
    let path = forward_path(message_id, &part.within);
    let r: ForwardResponse = get(d, &path).await?;
    let items = r.forward.items;
    let to = part.to.min(items.len());
    let from = part.from.clamp(1, to + 1);
    let its = &items[from - 1..to];
    Ok(of_items(&d.home, message_id, &part.within, from, its))
}

async fn get<T: serde::de::DeserializeOwned>(d: &D, path: &str) -> Result<T, Problem> {
    let creds = signed_in(d)?;
    let (server, token) = (&creds.server, Some(creds.token.as_str()));
    let asked = again(true, || {
        net::request(server, "GET", path, token, None, None)
    });
    match asked.await {
        Ok(r) => serde_json::from_value(r.body).map_err(|_| {
            Problem::new(
                ErrorCode::Unavailable,
                "The server's reply was not understood; run `imbo setup` to update.",
            )
        }),
        Err(p) if p.is(ErrorCode::Unauthorized) => Err(revoked(d)),
        Err(p) => Err(p),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_what_the_line_broke_off_starts_over() {
        let tries = async |waits: bool, no: &[&Problem]| {
            let (since, n) = (Instant::now(), Cell::new(0));
            let r = again(waits, || {
                let r = no.get(n.get()).map_or(Ok(()), |p| Err((*p).clone()));
                n.set(n.get() + 1);
                std::future::ready(r)
            });
            let ok = r.await.is_ok();
            (ok, n.get(), since.elapsed().as_secs())
        };
        let broke = &net::unreachable("s", "reset");
        let offline = &net::offline("s", "connection refused");
        // Gone for 10 s, it is there again for the last.
        assert_eq!(tries(true, &[broke, offline]).await, (true, 3, 12));
        assert_eq!(tries(true, &[broke; 9]).await, (false, 3, 12));
        assert_eq!(tries(true, &[offline; 9]).await, (false, 1, 0));
        assert_eq!(tries(false, &[offline, offline]).await, (true, 3, 12));
        let slow = &net::slow("s", Duration::from_secs(30));
        let full = &Problem::new(ErrorCode::FileTooLarge, "");
        for no in [slow, full] {
            assert_eq!(tries(true, &[no; 9]).await, (false, 1, 0));
        }
    }
}
