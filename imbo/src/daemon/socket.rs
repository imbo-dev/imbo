//! `~/.imbo/daemon.sock`: one JSON request per line, one response per line
//! (API-LOCAL-001..011).

use std::time::Duration;

use imbo_proto::api::{Account, MessageView};
use imbo_proto::local::{DaemonStatus, LocalRequest, LocalResponse, NoResume};
use imbo_proto::socket::{Listener, Stream, peer};
use imbo_proto::{ErrorCode, Problem};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{info, warn};

use super::D;
use super::inbox::{Handed, pull, settled};
use crate::adapters::{self, Registration};
use crate::net;
use crate::paths::Credentials;

pub async fn serve(d: D, mut listener: Listener) {
    loop {
        match listener.accept().await {
            Ok(stream) => {
                let d = d.clone();
                tokio::spawn(async move { conn(d, stream).await });
            }
            Err(e) => {
                warn!(error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

pub(super) async fn conn(d: D, stream: Stream) {
    let peer = peer(&stream);
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let (mut handed, mut confirm, mut sending) = (None, false, None);
        let res = match serde_json::from_str::<LocalRequest>(&line) {
            Ok(LocalRequest::Shutdown) => {
                let _ = w
                    .write_all(b"{\"ok\":true,\"status\":200,\"body\":null}\n")
                    .await;
                d.shutdown.notify_one();
                return;
            }
            Ok(LocalRequest::Wait {
                tool,
                session_id,
                pid,
            }) => {
                return super::listen::serve(&d, tool, session_id, pid, lines, w).await;
            }
            Ok(LocalRequest::Attend { tool, pid }) => {
                return super::models::attend(&d, tool, pid, lines, w).await;
            }
            Ok(LocalRequest::Ask {
                ask_id: id,
                tool,
                session_id,
                name,
                input,
                helper,
                transcript,
                beside,
                folder,
                now,
            }) => {
                let ask = super::asks::Asked {
                    id,
                    tool,
                    session_id,
                    name,
                    input,
                    helper,
                    transcript,
                };
                return match folder {
                    Some(opened) if beside => {
                        let now = now.unwrap_or_else(|| opened.clone());
                        super::asks::beside(&d, ask, opened, now, lines, w).await
                    }
                    _ => super::asks::serve(&d, ask, lines, w).await,
                };
            }
            Ok(mut req) => {
                confirm = matches!(&req, LocalRequest::Call { confirm: true, .. });
                sending = d.sends.lock().unwrap().start(&mut req);
                let answer = async {
                    match for_the_owner(&req, peer).await {
                        Some(no) => no,
                        None => handle(&d, req, &mut handed).await,
                    }
                };
                let mut res = match &sending {
                    None => answer.await,
                    Some(s) => {
                        tokio::pin!(answer);
                        tokio::select! {
                            r = &mut answer => r,
                            // Nobody asks the next thing before the answer:
                            // whoever sent this is gone.
                            _ = lines.next_line() => {
                                d.sends.lock().unwrap().left(s);
                                answer.await
                            }
                        }
                    }
                };
                if let Some(s) = &sending {
                    s.tell(&mut res);
                }
                res
            }
            Err(e) => LocalResponse::err(Problem::new(
                ErrorCode::InvalidRequest,
                format!("bad request: {e}"),
            )),
        };
        let mut out = serde_json::to_vec(&res).unwrap_or_default();
        out.push(b'\n');
        let got = w.write_all(&out).await.is_ok();
        if let Some(s) = sending {
            d.sends.lock().unwrap().done(&s, &res, got);
        }
        if let Some(h) = handed {
            let got = got && (!confirm || matches!(lines.next_line().await, Ok(Some(_))));
            h.done(&d, got);
        }
        if !got {
            return;
        }
    }
}

/// Programs, and what the files on this computer let sessions do, are the
/// person's: refused for a process started inside an agent tool, even one
/// that hides which session it belongs to, and for one that can't be looked
/// up. This only stops a session that goes ahead by mistake: one that means
/// to can detach a process first, or write those files itself. What needs
/// the person for certain asks the server (`imbo-server/src/auth.rs`).
async fn for_the_owner(req: &LocalRequest, peer: Option<u32>) -> Option<LocalResponse> {
    match req {
        LocalRequest::Call { path, .. } if !is_plain(path) => {
            return Some(LocalResponse::err(Problem::new(
                ErrorCode::InvalidRequest,
                "path must be a plain path from /.",
            )));
        }
        LocalRequest::Call { path, .. } if path.starts_with("/v1/programs") => {}
        LocalRequest::AskAgain { .. }
        | LocalRequest::AllowPhone { .. }
        | LocalRequest::OpenHere { .. }
        | LocalRequest::AnswerFolder { .. }
        | LocalRequest::CanResume { .. }
        | LocalRequest::Resume { .. }
        | LocalRequest::TakeResume { .. }
        | LocalRequest::ConnectTool { .. }
        | LocalRequest::DisconnectTool { .. } => {}
        _ => return None,
    }
    let who = tokio::task::spawn_blocking(move || {
        let pid = peer?;
        let tool = adapters::runs_inside(pid);
        // Its parents were there to be read only if it still is.
        crate::procs::parent(pid).map(|_| tool)
    });
    let why = match who.await.ok().flatten() {
        Some(None) => return None,
        Some(Some(tool)) => format!("this one runs inside {tool}"),
        None => "where this one runs couldn't be told".into(),
    };
    Some(LocalResponse::err(Problem::new(
        ErrorCode::Forbidden,
        format!("Only you can do this, from a terminal of your own; {why}."),
    )))
}

/// Whether the server reads `path` the way it is written here: no address of
/// a server, nothing a proxy on the way may rewrite.
fn is_plain(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or_default();
    path.starts_with('/') && !["//", "/.", "\\", "%"].iter().any(|s| path.contains(s))
}

/// `handed`: the messages the answer brings, if it does.
async fn handle(d: &D, req: LocalRequest, handed: &mut Option<Handed>) -> LocalResponse {
    match req {
        LocalRequest::Register {
            tool,
            session_id,
            messaging_socket,
            messaging_token,
            pid,
            config_dir,
        } => {
            let r = Registration {
                session_id,
                messaging_socket,
                messaging_token,
                pid,
                config_dir,
            };
            if !d.sessions.lock().unwrap().register(&tool, r) {
                return unknown_tool(&tool);
            }
            d.flush_presence();
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::Call {
            method,
            path,
            actor,
            picture: Some(picture),
            ..
        } => match picture_at(d, picture).await {
            Ok((bytes, kind)) => {
                let actor = actor.as_deref().map(adapters::current_actor);
                call_with(d, &method, &path, Payload::Picture(bytes, kind), actor).await
            }
            Err(p) => LocalResponse::err(p),
        },
        LocalRequest::Call {
            method,
            path,
            body,
            actor,
            picture: None,
            ..
        } => {
            let actor = actor.as_deref().map(adapters::current_actor);
            if method == "POST" && path == "/v1/inbox/pull" {
                let r;
                (r, *handed) = pull(d, actor, "pull").await;
                return r;
            }
            // Files that went out with a message can't be reused for the next.
            let sent: Vec<uuid::Uuid> = if method == "POST" && path == "/v1/messages" {
                body.as_ref()
                    .and_then(|b| b.get("files"))
                    .and_then(|f| serde_json::from_value(f.clone()).ok())
                    .unwrap_or_default()
            } else {
                vec![]
            };
            let send = method == "POST" && path == "/v1/messages";
            let mut r = call(d, &method, &path, body, actor.clone()).await;
            if method == "GET" && matches!(&*path, "/v1/inbox" | "/v1/inbox?all=true") {
                super::inbox::listed(d, &mut r.body, path.contains('?'));
            }
            if r.ok && !sent.is_empty() {
                super::files::forget(d, &sent);
            }
            let conversation = r.body["conversation"]["id"].as_i64();
            if let (true, true, Some(a), Some(c)) = (send, r.ok, &actor, conversation)
                && let Some((tool, sid)) = a.split_once(':')
            {
                super::consult::spoke(&(tool.into(), sid.into()), c);
            }
            r
        }
        LocalRequest::UploadFile { path } => super::files::upload(d, &path).await,
        LocalRequest::FetchFiles {
            message_id,
            file_id,
            forward,
        } => super::files::fetch_request(d, message_id, file_id, forward).await,
        LocalRequest::HookPrompt {
            tool,
            session_id,
            limit,
        } => hook_prompt(d, &tool, &session_id, limit, handed).await,
        LocalRequest::Listening { tool, session_id } => {
            if adapters::get(&tool).is_none() {
                return unknown_tool(&tool);
            }
            let st = super::listen::status(&tool, &session_id);
            LocalResponse::ok(200, serde_json::to_value(st).unwrap_or_default(), None)
        }
        LocalRequest::Unlisten { tool, session_id } => {
            super::listen::withdraw(&tool, &session_id);
            d.flush_presence();
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::Report {
            tool,
            session_id,
            report,
        } => super::jobs::report(d, &tool, &session_id, report).await,
        LocalRequest::At {
            tool,
            session_id,
            at,
        } => {
            if let Some(a) = adapters::get(&tool) {
                a.at(&session_id, at);
            }
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::RunsOn { tool, pid, says } => {
            super::models::says(d, &tool, pid, says);
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::Models {
            tool,
            folder,
            project,
        } => match super::models::of_new(d, &tool, folder, project).await {
            Ok(m) => LocalResponse::ok(200, serde_json::to_value(m).unwrap_or_default(), None),
            Err(p) => LocalResponse::err(p),
        },
        LocalRequest::AskAgain { folder } => super::asks::ask_again(d, &folder),
        LocalRequest::AllowPhone { on } => super::spawn::allow(d, on),
        LocalRequest::OpenHere { client_msg_id } => super::spawn::open_here(d, client_msg_id),
        LocalRequest::AnswerFolder { id, allow } => super::spawn::answer_folder(d, id, allow),
        LocalRequest::Folders { look } => match super::folders::look(d, look).await {
            Ok(f) => LocalResponse::ok(200, serde_json::to_value(f).unwrap_or_default(), None),
            Err(p) => LocalResponse::err(p),
        },
        LocalRequest::CanResume { sessions } => {
            let can = super::resume::can(d, sessions).await;
            LocalResponse::ok(200, serde_json::to_value(can).unwrap_or_default(), None)
        }
        LocalRequest::Resume { tool, session_id } => {
            match super::resume::open(d, (tool, session_id)).await {
                Ok(()) => LocalResponse::ok(200, Value::Null, None),
                Err(no) => cannot_resume(no),
            }
        }
        LocalRequest::TakeResume { ticket, pid } => match super::resume::take(d, ticket, pid).await
        {
            Ok(c) => LocalResponse::ok(200, serde_json::to_value(c).unwrap_or_default(), None),
            Err(no) => cannot_resume(no),
        },
        LocalRequest::FindTools { quick } => {
            let found = super::tools::find(d, quick).await;
            LocalResponse::ok(200, serde_json::to_value(found).unwrap_or_default(), None)
        }
        LocalRequest::ConnectTool { tool, home, more } => match adapters::get(&tool) {
            Some(a) => {
                let how = super::tools::connect(d, a, home, more).await;
                LocalResponse::ok(200, serde_json::to_value(how).unwrap_or_default(), None)
            }
            None => unknown_tool(&tool),
        },
        LocalRequest::DisconnectTool { tool, homes } => match adapters::get(&tool) {
            Some(a) => {
                let how = super::tools::disconnect(d, a, homes).await;
                LocalResponse::ok(200, serde_json::to_value(how).unwrap_or_default(), None)
            }
            None => unknown_tool(&tool),
        },
        LocalRequest::CheckHome { tool, path } => match adapters::get(&tool) {
            Some(a) => {
                let home = super::tools::check_home(d, a, path).await;
                LocalResponse::ok(200, serde_json::to_value(home).unwrap_or_default(), None)
            }
            None => unknown_tool(&tool),
        },
        LocalRequest::FakeSession {
            tool,
            session_id,
            title,
            folder,
            remove,
        } => {
            d.sessions
                .lock()
                .unwrap()
                .set_fake(&tool, &session_id, &title, folder, remove);
            d.flush_presence();
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::Status => {
            let creds = d.creds();
            // One lock at a time: `Daemon::told` holds two of these, and
            // everything in one expression stays locked to its end.
            let folder_asks = d.spawns.lock().unwrap().asks();
            let sessions = d.sessions.lock().unwrap().list();
            let notices = d.notices.lock().unwrap().iter().cloned().collect();
            let link = d.link.lock().unwrap();
            let status = DaemonStatus {
                version: crate::VERSION.into(),
                pid: std::process::id(),
                server: creds
                    .as_ref()
                    .map(|c| c.server.clone())
                    .unwrap_or_else(|| d.home.config().server),
                logged_in: creds.is_some() && !link.revoked,
                account: creds.as_ref().map(|c| Account {
                    id: c.account_id,
                    name: c.name.clone(),
                    email: Some(c.email.clone()).filter(|e| !e.is_empty()),
                    avatar_url: None,
                    admin: false,
                }),
                device_id: creds.as_ref().and_then(|c| c.device_id.parse().ok()),
                connected: link.connected,
                last_error: link.last_error.clone(),
                sessions,
                notices,
                latest_version: crate::update::available(&d.home),
                min_version: link.outdated.clone(),
                free_folders: super::asks::free(&d.home).into_iter().collect(),
                phone: super::spawn::allowed(&d.home),
                opens: super::spawn::opens(&d.home),
                tools: Some(d.home.tools()),
                folder_asks,
            };
            LocalResponse::ok(200, serde_json::to_value(status).unwrap_or_default(), None)
        }
        LocalRequest::ToolsChanged => {
            super::tools::tell(d);
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::Reload => {
            d.reload_creds();
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::SignIn {
            server,
            token,
            device_id,
            account_id,
            name,
            email,
        } => {
            let new = Credentials {
                server,
                token,
                device_id: device_id.to_string(),
                account_id,
                name,
                email,
            };
            match d.sign_in(new).await {
                Ok(()) => LocalResponse::ok(200, Value::Null, None),
                Err(e) => LocalResponse::err(Problem::new(
                    ErrorCode::Unavailable,
                    format!("The sign-in couldn't be saved on this computer: {e:#}"),
                )),
            }
        }
        LocalRequest::SignOut => {
            d.sign_out().await;
            LocalResponse::ok(200, Value::Null, None)
        }
        LocalRequest::Shutdown
        | LocalRequest::Wait { .. }
        | LocalRequest::Attend { .. }
        | LocalRequest::Ask { .. } => {
            unreachable!("handled in conn")
        }
    }
}

/// A tool without an adapter: refused rather than guessed (ADR-016).
fn unknown_tool(tool: &str) -> LocalResponse {
    LocalResponse::err(Problem::new(
        ErrorCode::InvalidRequest,
        format!("Imbo doesn't know the tool `{tool}`."),
    ))
}

fn cannot_resume(no: NoResume) -> LocalResponse {
    let mut p = Problem::new(ErrorCode::Unavailable, no.why);
    p.extra.insert("reason".into(), no.reason.into());
    LocalResponse::err(p)
}

/// Make sure the acting session is known and online before the server is
/// asked to act as it.
fn ensure_session(d: &D, actor: &str) {
    let Some((tool, sid)) = actor.split_once(':') else {
        return;
    };
    let changed = {
        let mut s = d.sessions.lock().unwrap();
        let before = s
            .get(&(tool.to_string(), sid.to_string()))
            .map(|e| e.online);
        let now = s.adopt(tool, sid);
        before != Some(now)
    };
    if changed {
        d.flush_presence();
    }
}

/// Largest avatar picture the server takes (API-045, API-056).
const PICTURE_MAX: u64 = 5 * 1024 * 1024;

/// Read a picture for an avatar; its type comes from its first bytes, and
/// anything not JPEG or PNG is sent as is for the server to refuse.
fn read_picture(path: &str) -> Result<(Vec<u8>, &'static str), Problem> {
    let unreadable =
        |e: std::io::Error| Problem::new(ErrorCode::FileUnreadable, format!("{path}: {e}"));
    let meta = std::fs::metadata(path).map_err(unreadable)?;
    if !meta.is_file() {
        return Err(Problem::new(
            ErrorCode::FileUnreadable,
            format!("{path} is not a file."),
        ));
    }
    if meta.len() > PICTURE_MAX {
        return Err(Problem::new(
            ErrorCode::FileTooLarge,
            "The picture can be at most 5 MB (5242880 bytes).",
        ));
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    let kind = match bytes.as_slice() {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        _ => "application/octet-stream",
    };
    Ok((bytes, kind))
}

/// [`read_picture`] off this thread (the file may take long to open); a
/// copy made for this read is removed.
async fn picture_at(d: &D, path: String) -> Result<(Vec<u8>, &'static str), Problem> {
    let read = path.clone();
    let got = super::files::looked(&path, move || read_picture(&read)).await;
    crate::files::unstage(&d.home, &path);
    got
}

enum Payload {
    Json(Option<Value>),
    Picture(Vec<u8>, &'static str),
}

pub(super) async fn call(
    d: &D,
    method: &str,
    path: &str,
    body: Option<Value>,
    actor: Option<String>,
) -> LocalResponse {
    call_with(d, method, path, Payload::Json(body), actor).await
}

/// The same, whether or not the server knows what `actor` read.
pub(super) async fn call_now(
    d: &D,
    method: &str,
    path: &str,
    body: Option<Value>,
    actor: Option<String>,
) -> LocalResponse {
    ask(d, method, path, Payload::Json(body), actor).await
}

async fn call_with(
    d: &D,
    method: &str,
    path: &str,
    payload: Payload,
    actor: Option<String>,
) -> LocalResponse {
    if let Some(a) = &actor {
        settled(d, a).await;
    }
    ask(d, method, path, payload, actor).await
}

async fn ask(
    d: &D,
    method: &str,
    path: &str,
    payload: Payload,
    actor: Option<String>,
) -> LocalResponse {
    if let Some(a) = &actor {
        let tool = a.split_once(':').map_or(a.as_str(), |(t, _)| t);
        if adapters::get(tool).is_none() {
            return unknown_tool(tool);
        }
    }
    let Some(creds) = d.creds() else {
        return LocalResponse::err(Problem::new(
            ErrorCode::NotLoggedIn,
            "This computer is not signed in to Imbo. Run `imbo login` in a terminal.",
        ));
    };
    if let Some(min) = d.link.lock().unwrap().outdated.clone() {
        return LocalResponse::err(Problem::new(
            ErrorCode::ClientOutdated,
            format!(
                "This Imbo server needs imbo {min} or newer; this computer has {}. Run `imbo update` in a terminal.",
                crate::VERSION
            ),
        ));
    }
    if let Some(a) = &actor {
        ensure_session(d, a);
    }
    let mut attempt = 0;
    loop {
        let r = match &payload {
            Payload::Json(body) => {
                net::request(
                    &creds.server,
                    method,
                    path,
                    Some(&creds.token),
                    actor.as_deref(),
                    body.as_ref(),
                )
                .await
            }
            Payload::Picture(bytes, kind) => {
                net::request_picture(
                    &creds.server,
                    method,
                    path,
                    &creds.token,
                    actor.as_deref(),
                    bytes.clone(),
                    kind,
                )
                .await
            }
        };
        match r {
            Ok(r) => return LocalResponse::ok(r.status, r.body, r.unread),
            // The server hasn't seen this session's presence yet.
            Err(p) if p.is(ErrorCode::UnknownSession) && attempt < 3 => {
                attempt += 1;
                d.flush_presence();
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            Err(p) if p.is(ErrorCode::Unauthorized) => {
                let mut l = d.link.lock().unwrap();
                l.revoked = true;
                l.last_error = Some("this computer's sign-in was revoked; run `imbo login`".into());
                return LocalResponse::err(Problem::new(
                    ErrorCode::NotLoggedIn,
                    "This computer's Imbo sign-in is no longer valid. Run `imbo login` in a terminal.",
                ));
            }
            Err(p) => return LocalResponse::err(p),
        }
    }
}

/// How long the prompt hook waits for messages and their attachments (the hook
/// itself stops at 8 s), and for the attachments alone.
const HOOK_BUDGET: Duration = Duration::from_secs(7);
const HOOK_FILE_BUDGET: Duration = Duration::from_secs(5);

/// API-LOCAL-003. Only sessions without a working insert channel, and
/// with a delivery sent back to the server, pull here: a message is never
/// both inserted and handed to the hook, and hooks that run after every
/// tool call don't ask the server each time.
async fn hook_prompt(
    d: &D,
    tool: &str,
    session_id: &str,
    limit: Option<usize>,
    handed: &mut Option<Handed>,
) -> LocalResponse {
    let until = tokio::time::Instant::now() + HOOK_BUDGET;
    if adapters::get(tool).is_none() {
        return unknown_tool(tool);
    }
    let key = (tool.to_string(), session_id.to_string());
    let channel = {
        let mut s = d.sessions.lock().unwrap();
        if s.get(&key).is_none() {
            s.adopt(tool, session_id);
        }
        s.get(&key).map(|e| e.channel())
    };
    d.flush_presence();
    if channel == Some("inject") || !d.nacked.lock().unwrap().contains(&key) {
        return LocalResponse::ok(200, json!({ "context": null }), None);
    }
    let actor = format!("{tool}:{session_id}");
    let got = tokio::time::timeout_at(until, pull(d, Some(actor), "prompt_hook")).await;
    // They wait on the server for the session's next hook.
    let Ok((r, taken)) = got else {
        return LocalResponse::ok(200, json!({ "context": null }), None);
    };
    if !r.ok {
        return r;
    }
    *handed = taken;
    let messages: Vec<MessageView> =
        serde_json::from_value(r.body["messages"].clone()).unwrap_or_default();
    if messages.is_empty() {
        return LocalResponse::ok(200, json!({ "context": null }), None);
    }
    for m in &messages {
        super::consult::delivered(d, &key, m);
    }
    // Download first, but the hook gives up after 8 s: whatever isn't done
    // in 5 s is marked and keeps downloading in the background.
    let left = until.saturating_duration_since(tokio::time::Instant::now());
    let budget = left.min(HOOK_FILE_BUDGET);
    let mut files = std::collections::HashMap::new();
    let pending: Vec<_> = messages
        .iter()
        .filter(|m| crate::files::has_files(m))
        .map(|m| {
            let (d, m) = (d.clone(), m.clone());
            tokio::spawn(async move {
                let f = super::files::fetch_within(&d, &m, budget).await;
                (m.id, f)
            })
        })
        .collect();
    for task in pending {
        if let Ok((id, f)) = task.await {
            files.insert(id, f);
        }
    }
    info!(
        session = session_id,
        count = messages.len(),
        "handed unread messages to the prompt hook"
    );
    LocalResponse::ok(
        200,
        json!({ "context": crate::render::for_hook(&messages, &files, limit) }),
        None,
    )
}

/// Both ends of a connection.
#[cfg(test)]
pub async fn pair() -> (Stream, Stream) {
    let path = std::env::temp_dir().join(format!("imbo-{}.sock", uuid::Uuid::new_v4()));
    let mut listener = imbo_proto::socket::bind(&path).unwrap();
    let mine = imbo_proto::socket::connect(&path);
    let (mine, theirs) = tokio::join!(mine, listener.accept());
    std::fs::remove_file(path).unwrap();
    (mine.unwrap(), theirs.unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_that_cannot_be_looked_up_is_not_the_owner() {
        let program = if cfg!(windows) { "whoami" } else { "true" };
        let mut gone = std::process::Command::new(program).spawn().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        for req in [
            LocalRequest::AllowPhone { on: true },
            LocalRequest::CanResume { sessions: vec![] },
            LocalRequest::Resume {
                tool: "codex".into(),
                session_id: "s".into(),
            },
            LocalRequest::TakeResume {
                ticket: uuid::Uuid::nil(),
                pid: 1,
            },
            LocalRequest::Call {
                method: "GET".into(),
                path: "/v1/programs".into(),
                body: None,
                actor: None,
                picture: None,
                confirm: false,
            },
        ] {
            for peer in [None, Some(0), Some(pid)] {
                let r = for_the_owner(&req, peer).await.expect("refused");
                assert_eq!(r.problem.unwrap().code(), Some(ErrorCode::Forbidden));
            }
        }
        assert!(for_the_owner(&LocalRequest::Status, None).await.is_none());
    }

    #[test]
    fn a_path_another_reader_may_take_for_a_different_one_is_not_plain() {
        for path in ["/v1/programs", "/v1/groups/search?q=%E5%A5%BD//.."] {
            assert!(is_plain(path), "{path}");
        }
        for path in [
            "http://127.0.0.1/v1/programs",
            "v1/programs",
            "//v1/programs",
            "/v1/me/../programs",
            "/v1/%70rograms",
            "/v1\\programs",
        ] {
            assert!(!is_plain(path), "{path}");
        }
    }
}
