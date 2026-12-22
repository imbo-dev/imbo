//! Codewhale: every running session binds a control socket of its own
//! (`~/.codewhale/sessions/<session>/control.sock`); Imbo writes a message
//! into it, which the session takes as a user message — a turn starts when it
//! is idle, and when it is busy the message waits for the running turn to end
//! (ADR-044). The adapter asks each socket which process holds it, and takes
//! the session's id from the runtime directory behind it, which is the one
//! name that outlives both saving and `codewhale resume`.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value, json};

use super::{
    Adapter, Connected, Found, Install, Paste, PastedImage, edit_json, env, object, on_path, run,
    server_env, write_text,
};
use crate::paths::{Home, exe, tilde, user_home};
use crate::render;

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [0, 10, 5];
/// Codewhale waits this long for an answer, and so does Imbo.
const CALL_LIMIT: Duration = Duration::from_secs(6);
/// Imbo's tools, as Codewhale names them once it has loaded them.
const TOOLS: [&str; 5] = [
    "mcp_imbo_send",
    "mcp_imbo_inbox",
    "mcp_imbo_contacts",
    "mcp_imbo_groups",
    "mcp_imbo_accept",
];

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

    fn call_limit(&self) -> Option<Duration> {
        Some(CALL_LIMIT)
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
            .any(|(id, _, _)| id == session_id)
            .then(|| found(session_id))
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// The sessions whose control socket is still held: a session that ended
    /// takes its socket with it.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        let list = open_sessions()
            .into_iter()
            .map(|(id, _, _)| found(&id))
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

    fn consent(&self) -> Option<String> {
        (!control_socket_on()).then(|| {
            "Turn on Codewhale's control socket? Messages come in through it. While it is on, every program running as you on this computer can put messages into your Codewhale sessions".into()
        })
    }

    fn changes(&self) -> String {
        format!(
            "Codewhale  {}  servers.imbo; {}  control_socket.enabled, tools.always_load",
            tilde(&mcp_file()),
            tilde(&config_file())
        )
    }

    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let server = json!({
            "command": exe().to_string_lossy(),
            "args": ["mcp"],
            "env": server_env(home, self.id()),
            // Imbo's tools run without asking each time (ADR-013).
            "always_allow_tools": ["send", "inbox", "contacts", "groups", "accept"],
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
        let text = std::fs::read_to_string(config_file()).unwrap_or_default();
        let text = put_back(&text, "control_socket", "enabled", &before);
        let text = put_back(&text, "tools", "always_load", &before);
        let _ = write_text(&config_file(), &text);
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
    let loaded = loaded_tools(&text);
    if control_socket_on() && TOOLS.iter().all(|t| loaded.iter().any(|l| l == t)) {
        return Ok(());
    }
    let (text, control) = set_key(&text, "control_socket", "enabled", "true");
    // Without always_load the model doesn't see the tools and runs
    // `codewhale mcp` from a shell instead, asking every time.
    let mut all = loaded.clone();
    all.extend(
        TOOLS
            .iter()
            .filter(|t| !loaded.iter().any(|l| l == *t))
            .map(|t| (*t).to_string()),
    );
    let list = all
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let (text, tools) = set_key(&text, "tools", "always_load", &format!("[{list}]"));
    write_text(&config_file(), &text).map_err(|e| e.to_string())?;
    let _ = crate::paths::write_private(
        saved,
        json!({ "control_socket.enabled": control, "tools.always_load": tools })
            .to_string()
            .as_bytes(),
    );
    Ok(())
}

/// Put back what Imbo replaced, unless the user changed it since.
fn put_back(text: &str, section: &str, key: &str, before: &Value) -> String {
    match before[format!("{section}.{key}")].as_str() {
        Some(was) => set_key(text, section, key, was).0,
        None => drop_key(text, section, key),
    }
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

/// Lines of `[section]`, as the range after its header.
fn table(lines: &[&str], section: &str) -> Option<(usize, usize)> {
    let head = lines
        .iter()
        .position(|l| l.trim() == format!("[{section}]"))?;
    let end = lines[head + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| head + 1 + i);
    Some((head, end))
}

/// The lines `key` takes in `lines[range]`, a list that runs over several
/// lines included.
fn key_lines(lines: &[&str], range: (usize, usize), key: &str) -> Option<(usize, usize)> {
    let at = (range.0 + 1..range.1).find(|i| {
        lines[*i]
            .trim_start()
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })?;
    let value = lines[at].split_once('=').map_or("", |(_, v)| v).trim();
    if !value.starts_with('[') || value.contains(']') {
        return Some((at, at + 1));
    }
    let close = (at + 1..range.1)
        .find(|i| lines[*i].contains(']'))
        .unwrap_or(at);
    Some((at, close + 1))
}

/// Set `key` in `[section]` to `value`, writing the table or the key when it
/// isn't there yet; the second value is what was there before.
fn set_key(config: &str, section: &str, key: &str, value: &str) -> (String, Option<String>) {
    let lines: Vec<&str> = config.lines().collect();
    let line = format!("{key} = {value}");
    let Some(range) = table(&lines, section) else {
        let mut text = config.trim_end().to_string();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!("[{section}]\n{line}\n"));
        return (text, None);
    };
    let Some((from, to)) = key_lines(&lines, range, key) else {
        let mut out = lines[..=range.0].to_vec();
        out.push(&line);
        out.extend(&lines[range.0 + 1..]);
        return (joined(&out, config), None);
    };
    let was = lines[from..to]
        .iter()
        .map(|l| l.split_once('=').map_or(*l, |(_, v)| v))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let mut out = lines[..from].to_vec();
    out.push(&line);
    out.extend(&lines[to..]);
    (joined(&out, config), Some(was))
}

/// Take `key` out of `[section]`, and the table with it once it is empty.
fn drop_key(config: &str, section: &str, key: &str) -> String {
    let lines: Vec<&str> = config.lines().collect();
    let Some(range) = table(&lines, section) else {
        return config.to_string();
    };
    let Some((from, to)) = key_lines(&lines, range, key) else {
        return config.to_string();
    };
    let alone =
        (range.0 + 1..range.1).all(|i| (from..to).contains(&i) || lines[i].trim().is_empty());
    let (from, to) = if alone {
        // The table header was written with a blank line before it; take that back too.
        let head = range.0 - usize::from(range.0 > 0 && lines[range.0 - 1].trim().is_empty());
        (head, range.1)
    } else {
        (from, to)
    };
    let mut out = lines[..from].to_vec();
    out.extend(&lines[to..]);
    joined(&out, config)
}

fn joined(lines: &[&str], like: &str) -> String {
    let mut s = lines.join("\n");
    if like.ends_with('\n') {
        s.push('\n');
    }
    s
}

fn found(session_id: &str) -> Found {
    Found {
        session_id: session_id.into(),
        title: String::new(),
        online: true,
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
    let saved = dir().join("sessions").join(format!("{name}.json"));
    let mut head = [0u8; 8192];
    let read = std::fs::File::open(saved).and_then(|mut f| f.read(&mut head));
    let Ok(n) = read else {
        // Not saved yet: this directory is the runtime one.
        return name.to_string();
    };
    runtime_dir(&String::from_utf8_lossy(&head[..n])).unwrap_or_else(|| name.to_string())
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
        if let Ok(s) = UnixStream::connect(&socket)
            && let Some(pid) = peer_pid(&s)
        {
            out.push((lasting_id(&name), pid, socket));
        }
    }
    out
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
        let mut s = tokio::net::UnixStream::connect(socket)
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
    fn a_saved_session_points_back_at_the_directory_it_started_in() {
        let head = r#"{"schema_version":2,"metadata":{"id":"13b3522f-2636-41c7-a057-de345ccdc95e","runtime_store":{"data_dir":"/home/node/.codewhale/sessions/724878a3-a515-4e18-994e-24fc310bc5e2/runtime","execution_scope":"b6a9"},"title":"say ok"#;
        assert_eq!(
            runtime_dir(head).as_deref(),
            Some("724878a3-a515-4e18-994e-24fc310bc5e2")
        );
        assert_eq!(runtime_dir("{\"schema_version\":2}"), None);
    }

    #[test]
    fn turning_the_control_socket_on_keeps_what_was_there() {
        let (text, was) = set_key(CONFIG, "control_socket", "enabled", "true");
        assert_eq!(was.as_deref(), Some("false"));
        assert!(text.contains("[control_socket]\nenabled = true\n"));
        assert!(text.contains("trust_level = \"trusted\""));
        let back = put_back(
            &text,
            "control_socket",
            "enabled",
            &json!({ "control_socket.enabled": was }),
        );
        assert_eq!(back, CONFIG);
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

    #[test]
    fn a_table_imbo_added_goes_away_with_its_key() {
        let plain = "provider = \"deepseek\"\n";
        let (text, was) = set_key(plain, "control_socket", "enabled", "true");
        assert_eq!(was, None);
        assert_eq!(
            text,
            "provider = \"deepseek\"\n\n[control_socket]\nenabled = true\n"
        );
        assert_eq!(drop_key(&text, "control_socket", "enabled"), plain);
    }
}
