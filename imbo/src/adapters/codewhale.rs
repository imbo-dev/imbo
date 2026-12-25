//! Codewhale: every running session binds a control socket of its own
//! (`~/.codewhale/sessions/<session>/control.sock`); Imbo writes a message
//! into it, which the session takes as a user message — a turn starts when it
//! is idle, and when it is busy the message waits for the running turn to end
//! (ADR-044). The adapter asks each socket which process holds it, and takes
//! the session's id from the runtime directory behind it, which is the one
//! name that outlives both saving and `codewhale resume`.

use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value, json};

use super::{
    Adapter, Change, Connected, Found, Install, More, Paste, PastedImage, edit_json, env, object,
    on_path, put_back, run, server_env, set_key, write_text,
};
use crate::paths::{Home, exe, user_home};
use crate::render;

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [0, 10, 5];
/// For an answer on a session's control socket.
const CALL_LIMIT: Duration = Duration::from_secs(6);
/// What Codewhale puts before the names of Imbo's tools once it has loaded
/// them.
const PREFIX: &str = "mcp_imbo_";

pub static CODEWHALE: Codewhale = Codewhale;

pub struct Codewhale;

impl Adapter for Codewhale {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_CODEWHALE
    }

    fn name(&self) -> &'static str {
        "Codewhale"
    }

    /// Codewhale clears the environment of what it runs, so the session is
    /// the one whose control socket a process above this one holds.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        let mine = crate::procs::ancestors();
        open_sessions()
            .into_iter()
            .find(|(_, pid, _)| mine.contains(pid))
            .map(|(session_id, _, _)| session_id)
    }

    fn mcp_client(&self) -> Option<&'static str> {
        Some("codewhale-tui")
    }

    /// Codewhale puts its own prefix on an MCP server's tools.
    fn tool_prefix(&self) -> &'static str {
        ""
    }

    fn marked(&self) -> bool {
        env("CODEWHALE_AGENT_PROJECT").is_some() || env("CODEWHALE_SESSION_ID").is_some()
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[]
    }

    fn adopt(&self, session_id: &str) -> Option<Found> {
        open_sessions()
            .into_iter()
            .find(|(id, _, _)| id == session_id)
            .map(|(id, pid, socket)| found(&id, pid, &socket))
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// The sessions whose control socket is still held: a session that ended
    /// takes its socket with it.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        let list = open_sessions()
            .into_iter()
            .map(|(id, pid, socket)| found(&id, pid, &socket))
            .collect();
        Box::pin(std::future::ready(Ok(list)))
    }

    fn channel(&self, _session_id: &str) -> &'static str {
        "inject"
    }

    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        self.adopt(session_id).map(|_| ()).ok_or("session-offline")
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.note(session_id, &render::for_codex(m, files)).await })
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let socket = socket_of(session_id).ok_or("session-offline")?;
            let req = json!({ "id": "1", "method": "message", "params": { "text": text } });
            let answer = call(&socket, &req).await?;
            match answer["result"]["delivery"].as_str() {
                // `dispatched` starts a turn, `queued` waits for the one that
                // runs; anything else means it didn't take the message.
                Some("dispatched" | "queued") => Ok(()),
                _ => Err(answer["error"]["message"]
                    .as_str()
                    .unwrap_or("Codewhale didn't take the message")
                    .to_string()),
            }
        })
    }

    fn paste(&self) -> Paste {
        Paste::Path(
            " To send an image the user pasted, put the path Codewhale shows for it in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Codewhale sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("codewhale") else {
            return Install::Missing;
        };
        let text = run(&bin, &["--version"]).unwrap_or_default();
        match version(&text) {
            None => Install::Missing,
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            Some(v) => Install::Unsupported(format!(
                "Codewhale {} is too old; Imbo works with {} or later",
                dotted(v),
                dotted(MIN_VERSION)
            )),
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["codewhale", "codew"]
    }

    fn more(&self, _home: &Home) -> Option<More> {
        (!control_socket_on()).then(|| More {
            question: "Turn on Codewhale's control socket? Messages come in through it. While it is on, every program running as you on this computer can put messages into your Codewhale sessions".into(),
            change: (config_file(), "control_socket.enabled = true".into()),
            optional: false,
            unset: "",
        })
    }

    fn changes(&self) -> Vec<Change> {
        vec![
            (mcp_file(), "servers.imbo".into()),
            (
                config_file(),
                "control_socket.enabled, tools.always_load".into(),
            ),
        ]
    }

    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let server = json!({
            "command": exe().to_string_lossy(),
            "args": ["mcp"],
            "env": server_env(home, self.id()),
            // Imbo's tools run without asking each time (ADR-013).
            "always_allow_tools": crate::mcp::tool_names(),
        });
        edit_json(&mcp_file(), "servers.imbo", |root| {
            object(root, "servers")?.insert("imbo".into(), server);
            Ok(())
        })?;
        turn_on(&saved(home))?;
        Ok(Connected {
            detail: "MCP server imbo + messages through the control socket",
            warning: None,
        })
    }

    fn disconnect(&self, home: &Home, _bin: Option<&Path>) {
        let _ = edit_json(&mcp_file(), "", |root| {
            if let Some(servers) = root.get_mut("servers").and_then(Value::as_object_mut) {
                servers.remove("imbo");
            }
            Ok(())
        });
        let before: Value = std::fs::read(saved(home))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let was = std::fs::read_to_string(config_file()).unwrap_or_default();
        let text = put_back(&was, "control_socket", "enabled", &before);
        let text = put_back(&text, "tools", "always_load", &before);
        // Not a file of a tool that isn't there.
        if text != was {
            let _ = write_text(&config_file(), &text);
        }
        let _ = std::fs::remove_file(saved(home));
    }
}

/// Holds what `turn_on` replaced in `config.toml`.
fn saved(home: &Home) -> PathBuf {
    home.state().join("codewhale-config")
}

/// Turn the control socket on and have the model's tools loaded from the
/// start. `codewhale config set` takes no nested key, so Imbo edits the two
/// tables itself and keeps what was there to put back.
fn turn_on(saved: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(config_file()).unwrap_or_default();
    let mut loaded = loaded_tools(&text);
    let missing: Vec<String> = crate::mcp::tool_names()
        .into_iter()
        .map(|t| format!("{PREFIX}{t}"))
        .filter(|t| !loaded.contains(t))
        .collect();
    if control_socket_on() && missing.is_empty() {
        return Ok(());
    }
    let (text, control) = set_key(&text, "control_socket", "enabled", "true");
    // Without always_load the model doesn't see the tools and runs
    // `codewhale mcp` from a shell instead, asking every time.
    loaded.extend(missing);
    let list = loaded
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let (text, tools) = set_key(&text, "tools", "always_load", &format!("[{list}]"));
    write_text(&config_file(), &text).map_err(|e| e.to_string())?;
    // Setting up again adds the tools Imbo has got since; what the user had
    // is what the first time found.
    if !saved.exists() {
        let _ = crate::paths::write_private(
            saved,
            json!({ "control_socket.enabled": control, "tools.always_load": tools })
                .to_string()
                .as_bytes(),
        );
    }
    Ok(())
}

/// The tools `[tools] always_load` lists.
fn loaded_tools(config: &str) -> Vec<String> {
    toml::from_str::<toml::Table>(config)
        .ok()
        .and_then(|v| {
            let list = v.get("tools")?.get("always_load")?.as_array()?.clone();
            Some(
                list.iter()
                    .filter_map(|t| t.as_str().map(str::to_string))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

fn found(session_id: &str, pid: u32, socket: &Path) -> Found {
    Found {
        session_id: session_id.into(),
        title: String::new(),
        online: true,
        // Linux shows nobody the folder Codewhale's process is in.
        folder: crate::procs::cwd(pid)
            .or_else(|| workspace(&record(socket.parent()?.to_path_buf())?)),
    }
}

fn dir() -> PathBuf {
    user_home().join(".codewhale")
}

fn config_file() -> PathBuf {
    dir().join("config.toml")
}

fn mcp_file() -> PathBuf {
    dir().join("mcp.json")
}

/// The socket a session listens on right now.
fn socket_of(session_id: &str) -> Option<PathBuf> {
    open_sessions()
        .into_iter()
        .find(|(id, _, _)| id == session_id)
        .map(|(_, _, socket)| socket)
}

/// A session keeps the runtime directory it started in: saving the session
/// renames its own directory, and `codewhale resume` binds the socket under
/// the saved name, but both still point back at that first directory. Imbo
/// takes it as the session's id so that one session stays one session.
fn lasting_id(name: &str) -> String {
    // Not saved yet: this directory is the runtime one.
    record(dir().join("sessions").join(name))
        .and_then(|head| runtime_dir(&head))
        .unwrap_or_else(|| name.to_string())
}

/// The start of the file the session with this directory is saved in.
fn record(mut session: PathBuf) -> Option<String> {
    session.set_extension("json");
    let mut head = [0u8; 8192];
    let mut file = std::fs::File::open(session).ok()?;
    let n = file.read(&mut head).ok()?;
    Some(String::from_utf8_lossy(&head[..n]).into_owned())
}

/// The folder in `"workspace": "…"`.
fn workspace(head: &str) -> Option<PathBuf> {
    let (_, rest) = head.split_once("\"workspace\":")?;
    let mut value = serde_json::Deserializer::from_str(rest).into_iter::<PathBuf>();
    value.next()?.ok()
}

/// The directory in `"data_dir": "…/sessions/<name>/runtime"`.
fn runtime_dir(head: &str) -> Option<String> {
    let at = head.find("/runtime\"")?;
    let name = head[..at].rsplit('/').next()?;
    (name.len() == 36).then(|| name.to_string())
}

fn control_socket_on() -> bool {
    let text = std::fs::read_to_string(config_file()).unwrap_or_default();
    toml::from_str::<toml::Table>(&text)
        .ok()
        .and_then(|v| v.get("control_socket")?.get("enabled")?.as_bool())
        .unwrap_or(false)
}

/// Each session that holds a control socket: its lasting id, the process
/// holding it, and the socket itself.
fn open_sessions() -> Vec<(String, u32, PathBuf)> {
    let mut out = vec![];
    let Ok(entries) = std::fs::read_dir(dir().join("sessions")) else {
        return out;
    };
    for entry in entries.flatten() {
        let socket = entry.path().join("control.sock");
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(pid) = holder(&socket) {
            out.push((lasting_id(&name), pid, socket));
        }
    }
    out
}

#[cfg(unix)]
fn holder(socket: &Path) -> Option<u32> {
    peer_pid(&UnixStream::connect(socket).ok()?)
}

/// How a session is reached on Windows isn't known yet.
#[cfg(windows)]
fn holder(_socket: &Path) -> Option<u32> {
    None
}

#[cfg(target_os = "linux")]
fn peer_pid(s: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let got = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut cred).cast(),
            &mut len,
        )
    };
    (got == 0 && cred.pid > 0).then_some(cred.pid as u32)
}

#[cfg(target_os = "macos")]
fn peer_pid(s: &UnixStream) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let got = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            std::ptr::from_mut(&mut pid).cast(),
            &mut len,
        )
    };
    (got == 0 && pid > 0).then_some(pid as u32)
}

/// One request, one answer, on a session's control socket.
async fn call(socket: &Path, req: &Value) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let exchange = async {
        let mut s = imbo_proto::socket::connect(socket)
            .await
            .map_err(|e| format!("connect {}: {e}", socket.display()))?;
        let mut line = serde_json::to_vec(req).unwrap_or_default();
        line.push(b'\n');
        s.write_all(&line)
            .await
            .map_err(|e| format!("write: {e}"))?;
        let mut answer = String::new();
        BufReader::new(s)
            .read_line(&mut answer)
            .await
            .map_err(|e| format!("read: {e}"))?;
        serde_json::from_str(&answer).map_err(|_| "no answer".to_string())
    };
    tokio::time::timeout(CALL_LIMIT, exchange)
        .await
        .map_err(|_| "timed out".to_string())?
}

/// From `codewhale 0.10.5 (fbfb04730783)`.
fn version(text: &str) -> Option<[u32; 3]> {
    let v = text.trim().strip_prefix("codewhale ")?;
    let mut parts = v.split(['.', ' ', '-']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

fn dotted(v: [u32; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions() {
        assert_eq!(
            version("codewhale 0.10.5 (fbfb04730783)\n"),
            Some([0, 10, 5])
        );
        assert_eq!(version("0.10.5"), None);
        assert!(version("codewhale 0.9.9").unwrap() < MIN_VERSION);
    }

    const CONFIG: &str = "provider = \"deepseek\"\n\n[control_socket]\nenabled = false\n\n[tools]\nalways_load = [\n  \"mine\",\n]\n\n[projects.\"/w\"]\ntrust_level = \"trusted\"\n";

    #[test]
    fn a_saved_session_says_where_it_started_and_its_folder() {
        let head = r#"{"schema_version":2,"metadata":{"id":"13b3522f-2636-41c7-a057-de345ccdc95e","runtime_store":{"data_dir":"/home/node/.codewhale/sessions/724878a3-a515-4e18-994e-24fc310bc5e2/runtime","execution_scope":"b6a9"},"title":"say \"workspace\": ok","workspace":"/home/node/a","mode":"ag"#;
        assert_eq!(
            runtime_dir(head).as_deref(),
            Some("724878a3-a515-4e18-994e-24fc310bc5e2")
        );
        assert_eq!(runtime_dir("{\"schema_version\":2}"), None);
        assert_eq!(workspace(head), Some("/home/node/a".into()));
        assert_eq!(workspace("{\"schema_version\":2}"), None);
    }

    #[test]
    fn imbos_tools_join_the_users_own_and_leave_again() {
        let loaded = loaded_tools(CONFIG);
        assert_eq!(loaded, vec!["mine"]);
        let (text, was) = set_key(
            CONFIG,
            "tools",
            "always_load",
            "[\"mine\", \"mcp_imbo_send\"]",
        );
        assert_eq!(loaded_tools(&text), vec!["mine", "mcp_imbo_send"]);
        let back = put_back(
            &text,
            "tools",
            "always_load",
            &json!({ "tools.always_load": was }),
        );
        assert_eq!(loaded_tools(&back), vec!["mine"]);
    }
}
