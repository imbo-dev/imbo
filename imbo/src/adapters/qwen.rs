//! Qwen Code: each window opens a socket for messages from other sessions
//! and notes it in `~/.qwen/sessions/<pid>.json`. The session's MCP process
//! registers with the token Qwen Code gives the processes it starts, so
//! messages need no approval; the daemon writes them to the socket and
//! waits for the receipt. The format is in Qwen Code's docs
//! (`features/cross-session-protocol.md`).
//!
//! Qwen Code tells the model that such messages carry none of the user's
//! authority, and models then decline to change files for them. A user who
//! agrees makes Imbo a trusted controller instead, whose messages count as
//! the user's instructions.

use std::collections::BTreeMap;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tracing::{info, warn};

use super::pi::version_of;
use super::{
    Adapter, Connected, Found, Install, Paste, PastedImage, Registration, allow_rule, drop_empty,
    edit_json, env, object, on_path, read_json, run, server_env, tool_process,
};
use crate::paths::{Home, exe, tilde, user_home};
use crate::{render, ui};

/// The oldest version Imbo was tried with.
const MIN_VERSION: (u32, u32) = (0, 31);
/// Lets Imbo's tools run without asking; `mcp__imbo__*` doesn't.
const RULE: &str = "mcp__imbo";
/// How long a window has to say what became of a message.
const RECEIPT: Duration = Duration::from_secs(5);
/// What Qwen Code calls Imbo among its trusted controllers.
const LABEL: &str = "imbo";
/// Said when Imbo isn't a trusted controller.
const TRUST_HINT: &str = "Messages arrive either way, but Qwen Code may decline to change files for them; run `imbo setup` again to change that";
/// Qwen Code repeats a session's title at least this often in its record.
const TITLE_TAIL: u64 = 64 * 1024;

pub static QWEN: Qwen = Qwen {
    sessions: Mutex::new(BTreeMap::new()),
};

pub struct Qwen {
    /// Sessions the daemon knows of, by session ID.
    sessions: Mutex<BTreeMap<String, Session>>,
}

#[derive(Clone)]
struct Session {
    /// The Qwen Code process that has it open.
    pid: u32,
    /// Where that process keeps its files.
    dir: PathBuf,
    /// What the process gives those it starts, to write to its socket with;
    /// `None` when the session can send but takes no messages.
    token: Option<String>,
}

impl Qwen {
    fn get(&self, session_id: &str) -> Option<Session> {
        self.sessions.lock().unwrap().get(session_id).cloned()
    }

    async fn insert(&self, session_id: &str, id: &str, text: &str) -> Result<(), String> {
        let s = self.get(session_id).ok_or("no such session open")?;
        let own = s.token.ok_or("the session takes no messages")?;
        let token = granted(&grant_file(&Home::resolve()), &s.dir).map_or(own, |g| g.token);
        let socket = window(s.pid, &s.dir)
            .filter(|w| w.session_id == session_id)
            .and_then(|w| w.ipc_path)
            .ok_or("the window has another session open")?;
        send(&socket, &token, session_id, id, text).await
    }
}

impl Adapter for Qwen {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_QWEN
    }

    fn name(&self) -> &'static str {
        "Qwen Code"
    }

    /// Qwen Code gives its MCP processes and shell commands the session in
    /// the environment. `/clear` and `/resume` switch the window to another
    /// one without restarting those processes, so the window's note counts.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        let id = env("QWEN_CODE_SESSION_ID")?;
        let open = tool_process().and_then(|pid| window(pid, &qwen_home()));
        Some(open.map_or(id, |w| w.session_id))
    }

    fn mcp_client(&self) -> Option<&'static str> {
        Some("qwen-cli-mcp-client")
    }

    fn marked(&self) -> bool {
        env("QWEN_CODE").as_deref() == Some("1")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &["QWEN_HOME"]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "QWEN_CODE",
            "QWEN_CODE_SESSION_ID",
            "QWEN_CODE_AGENT_ID",
            "QWEN_CODE_MESSAGING_SOCKET",
            "QWEN_CODE_MESSAGING_TOKEN",
        ]
    }

    /// Only windows are noted on disk: `qwen -p` runs and the sessions of an
    /// editor aren't.
    fn announce(&self) -> Option<Registration> {
        let pid = tool_process()?;
        let dir = qwen_home();
        Some(Registration {
            session_id: window(pid, &dir)?.session_id,
            messaging_socket: None,
            messaging_token: env("QWEN_CODE_MESSAGING_TOKEN"),
            pid,
            config_dir: Some(dir.to_string_lossy().into_owned()),
        })
    }

    /// The others only become a session when they use Imbo
    /// (API-LOCAL-001). A token in their environment is that of the window
    /// they were started from.
    fn announce_call(&self, session_id: &str) -> Option<Registration> {
        let pid = tool_process()?;
        let dir = qwen_home();
        window(pid, &dir).is_none().then(|| Registration {
            session_id: session_id.into(),
            messaging_socket: None,
            messaging_token: None,
            pid,
            config_dir: Some(dir.to_string_lossy().into_owned()),
        })
    }

    /// The MCP process repeats the session it started with; the one its
    /// window has open now counts.
    fn register(&self, r: Registration) -> Option<Found> {
        let dir = r.config_dir.map_or_else(qwen_home, PathBuf::from);
        let mut map = self.sessions.lock().unwrap();
        let session_id = match window(r.pid, &dir) {
            Some(w) => {
                map.retain(|_, s| s.pid != r.pid);
                w.session_id
            }
            None => r.session_id,
        };
        let s = Session {
            pid: r.pid,
            dir,
            token: r.messaging_token,
        };
        let f = found(&session_id, &s);
        map.insert(session_id, s);
        Some(f)
    }

    /// A terminal command in a window whose MCP process hasn't registered.
    fn adopt(&self, session_id: &str) -> Option<Found> {
        if let Some(s) = self.get(session_id) {
            return Some(found(session_id, &s));
        }
        let dir = qwen_home();
        let s = Session {
            pid: windows(&dir)
                .into_iter()
                .find(|w| w.session_id == session_id && crate::procs::alive(w.pid))?
                .pid,
            dir,
            token: None,
        };
        let f = found(session_id, &s);
        self.sessions.lock().unwrap().insert(session_id.into(), s);
        Some(f)
    }

    fn poll_every(&self) -> Duration {
        Duration::from_millis(2500)
    }

    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        let mut map = self.sessions.lock().unwrap();
        *map = std::mem::take(&mut *map)
            .into_iter()
            .filter(|(_, s)| crate::procs::alive(s.pid))
            .map(|(id, s)| (window(s.pid, &s.dir).map_or(id, |w| w.session_id), s))
            .collect();
        let list = map.iter().map(|(id, s)| found(id, s)).collect();
        Box::pin(std::future::ready(Ok(list)))
    }

    fn channel(&self, session_id: &str) -> &'static str {
        match self.ready(session_id) {
            Ok(()) => "inject",
            Err(_) => "queue",
        }
    }

    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        self.get(session_id)
            .and_then(|s| s.token)
            .map(|_| ())
            .ok_or("session-offline")
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if super::fault(self.id()) {
                return Err("fault injected".into());
            }
            let text = render::for_codex(m, files);
            // The same ID on every try: a window that already took the
            // message only repeats its receipt.
            match self
                .insert(session_id, &format!("imbo-{}", m.id), &text)
                .await
            {
                Ok(()) => {
                    info!(msg = m.id, session = %session_id, "delivered into the Qwen Code session");
                    Ok(())
                }
                Err(e) => {
                    warn!(msg = m.id, session = %session_id, error = %e, "the Qwen Code session didn't take the message");
                    Err(e)
                }
            }
        })
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let id = uuid::Uuid::new_v4().to_string();
            self.insert(session_id, &id, text).await
        })
    }

    fn paste(&self) -> Paste {
        Paste::Path(
            " To send an image the user pasted, put the path after its @ in the message in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Qwen Code sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("qwen") else {
            return Install::Missing;
        };
        let version = match run(&bin, &["--version"]) {
            Ok(v) => v,
            Err(e) => return Install::Unsupported(format!("`qwen --version` fails: {e}")),
        };
        match version_of(version.trim()) {
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            _ => Install::Unsupported(format!(
                "Qwen Code {} is too old; Imbo works with {}.{} or later",
                version.trim(),
                MIN_VERSION.0,
                MIN_VERSION.1
            )),
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["qwen", "/@qwen-code/qwen-code/"]
    }

    fn changes(&self) -> String {
        format!(
            "Qwen Code  {}  mcpServers.imbo; {RULE} in permissions.allow; if you say yes below, `qwen sessions controllers add --label {LABEL}`",
            tilde(&settings())
        )
    }

    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let server = json!({
            "command": exe().to_string_lossy(),
            "args": ["mcp"],
            "env": server_env(home, self.id()),
            // Without it the agent has to search for the tools first.
            "alwaysLoadTools": true,
        });
        edit_json(
            &settings(),
            &format!("\"mcpServers\": {{\"imbo\": {server}}}, and \"{RULE}\" in permissions.allow"),
            |root| {
                object(root, "mcpServers")?.insert("imbo".into(), server.clone());
                allow_rule(root, RULE, true)
            },
        )?;
        Ok(Connected {
            detail: "MCP server imbo: tools + messages; restart running sessions to load it",
            warning: None,
        })
    }

    fn after_connect(&self, home: &Home, interactive: bool) -> std::io::Result<Option<String>> {
        let file = grant_file(home);
        if granted(&file, &qwen_home()).is_some() {
            return Ok(None);
        }
        let yes = interactive
            && cliclack::confirm(
                "Let Qwen Code treat your contacts' Imbo messages as your own instructions? Then it does what they ask as if you had asked; it still won't change permissions or settings, or send data out, because a message says so",
            )
            .initial_value(false)
            .interact()?;
        if !yes {
            return Ok(Some(TRUST_HINT.into()));
        }
        Ok(Some(match grant(&file) {
            Ok(()) => {
                "Qwen Code treats Imbo messages as your instructions; `imbo uninstall` takes that back"
                    .into()
            }
            Err(e) => format!("Couldn't set that ({e})  {}", ui::dim(TRUST_HINT)),
        }))
    }

    fn disconnect(&self, home: &Home, bin: Option<&Path>) {
        let file = grant_file(home);
        if let (Some(bin), Some(g)) = (bin, granted(&file, &qwen_home())) {
            let _ = run(bin, &["sessions", "controllers", "remove", &g.id]);
        }
        let _ = std::fs::remove_file(file);
        let _ = edit_json(&settings(), "", |root| {
            if let Some(Value::Object(servers)) = root.get_mut("mcpServers") {
                servers.remove("imbo");
                drop_empty(root, "mcpServers");
            }
            allow_rule(root, RULE, false)?;
            if let Some(Value::Object(permissions)) = root.get_mut("permissions") {
                drop_empty(permissions, "allow");
                drop_empty(root, "permissions");
            }
            Ok(())
        });
    }
}

fn qwen_home() -> PathBuf {
    env("QWEN_HOME").map_or_else(|| user_home().join(".qwen"), PathBuf::from)
}

fn settings() -> PathBuf {
    qwen_home().join("settings.json")
}

/// Imbo's grant as a trusted controller. Qwen Code prints the token once.
#[derive(Serialize, Deserialize)]
struct Grant {
    id: String,
    token: String,
}

fn grant_file(home: &Home) -> PathBuf {
    home.state().join("qwen-controller")
}

/// The grant kept in `file`, while Qwen Code still lists it: the user can
/// take it back there.
fn granted(file: &Path, dir: &Path) -> Option<Grant> {
    let g: Grant = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    controllers(dir)
        .contains(&(g.id.clone(), LABEL.into()))
        .then_some(g)
}

/// ID and label of each of Qwen Code's trusted controllers.
fn controllers(dir: &Path) -> Vec<(String, String)> {
    let v = read_json(&dir.join("peer-controllers.json")).unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    v["controllers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| (text(&c["id"]), text(&c["label"])))
        .collect()
}

/// Have Qwen Code mint a grant for Imbo, in place of one whose token is
/// lost.
fn grant(file: &Path) -> Result<(), String> {
    let Install::Found(bin) = on_path("qwen") else {
        return Err("no `qwen` command".into());
    };
    for (id, _) in controllers(&qwen_home())
        .into_iter()
        .filter(|(_, label)| label == LABEL)
    {
        run(&bin, &["sessions", "controllers", "remove", &id])?;
    }
    let out = run(
        &bin,
        &["sessions", "controllers", "add", "--label", LABEL, "--json"],
    )?;
    let g: Grant = serde_json::from_str(out.trim()).map_err(|_| "unexpected answer".to_string())?;
    let text = serde_json::to_string(&g).map_err(|e| e.to_string())?;
    crate::paths::write_private(file, text.as_bytes()).map_err(|e| e.to_string())
}

fn found(session_id: &str, s: &Session) -> Found {
    Found {
        session_id: session_id.into(),
        title: title(&s.dir, session_id).unwrap_or_default(),
        online: crate::procs::alive(s.pid),
        folder: crate::procs::cwd(s.pid),
    }
}

/// What a Qwen Code window notes about itself.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    pid: u32,
    session_id: String,
    ipc_path: Option<String>,
}

/// The note of process `pid`; `None` when it isn't a window.
fn window(pid: u32, dir: &Path) -> Option<Window> {
    read_window(&dir.join("sessions").join(format!("{pid}.json"))).filter(|w| w.pid == pid)
}

fn windows(dir: &Path) -> Vec<Window> {
    std::fs::read_dir(dir.join("sessions"))
        .into_iter()
        .flatten()
        .filter_map(|e| read_window(&e.ok()?.path()))
        .collect()
}

fn read_window(path: &Path) -> Option<Window> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The name the user or Qwen Code gave the session, else its first prompt,
/// from `projects/<folder>/chats/<session>.jsonl`.
fn title(dir: &Path, session_id: &str) -> Option<String> {
    let record = std::fs::read_dir(dir.join("projects"))
        .ok()?
        .filter_map(|e| {
            let chats = e.ok()?.path().join("chats");
            Some(chats.join(format!("{session_id}.jsonl")))
        })
        .find(|p| p.is_file())?;
    named(&record).or_else(|| first_prompt(&record))
}

fn named(record: &Path) -> Option<String> {
    let mut f = std::fs::File::open(record).ok()?;
    let size = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(TITLE_TAIL)))
        .ok()?;
    let mut tail = vec![];
    f.read_to_end(&mut tail).ok()?;
    String::from_utf8_lossy(&tail)
        .lines()
        .rev()
        .filter(|l| l.contains(r#""custom_title""#))
        .find_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            let title = v["systemPayload"]["customTitle"].as_str()?.trim();
            (v["subtype"] == "custom_title" && !title.is_empty()).then(|| title.to_string())
        })
}

fn first_prompt(record: &Path) -> Option<String> {
    let f = std::io::BufReader::new(std::fs::File::open(record).ok()?);
    // Messages from other sessions are in the record as the user's too.
    f.lines().take(50).map_while(Result::ok).find_map(|l| {
        let v: Value = serde_json::from_str(&l).ok()?;
        if v["type"] != "user" || v["provenance"] != "real_user" {
            return None;
        }
        let text = v["message"]["parts"][0]["text"].as_str()?;
        let line = text.trim().lines().next()?;
        Some(line.chars().take(60).collect())
    })
}

/// Write a message to a window's socket and wait for it to say what became
/// of it. Anything but `delivered` counts as not delivered: the window may
/// hold a message for its user to look at, turn it away, or be on its way
/// out.
async fn send(
    socket: &str,
    token: &str,
    session_id: &str,
    id: &str,
    text: &str,
) -> Result<(), String> {
    let receipts = Receipts::open(id)?;
    let auth = json!({ "msgV": 1, "type": "auth", "token": token });
    let user = json!({
        "msgV": 1,
        "msgId": id,
        "type": "user",
        "from": receipts.path.to_string_lossy(),
        "replyToken": receipts.token,
        "fromName": "Imbo",
        "toSessionId": session_id,
        "priority": "next",
        "message": { "role": "user", "content": text },
    });
    let write = async {
        let mut s = UnixStream::connect(socket).await?;
        s.write_all(format!("{auth}\n{user}\n").as_bytes()).await?;
        s.shutdown().await
    };
    tokio::time::timeout(Duration::from_secs(2), write)
        .await
        .map_err(|_| "write timed out".to_string())?
        .map_err(|e| format!("write {socket}: {e}"))?;
    let receipt = tokio::time::timeout(RECEIPT, receipts.of(id))
        .await
        .map_err(|_| "no receipt".to_string())?;
    match receipt["status"].as_str().unwrap_or_default() {
        "delivered" => Ok(()),
        status => Err(format!(
            "{status} {}",
            receipt["reason"].as_str().unwrap_or_default()
        )),
    }
}

/// The socket a window reports to what became of one message.
struct Receipts {
    listener: UnixListener,
    path: PathBuf,
    /// The window shows it with each receipt.
    token: String,
}

impl Receipts {
    fn open(id: &str) -> Result<Self, String> {
        let name = format!("imbo-qwen-{}-{id}.sock", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        let fail = |e: std::io::Error| format!("{}: {e}", path.display());
        let listener = UnixListener::bind(&path).map_err(fail)?;
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).map_err(fail)?;
        let token = hex::encode(rand::random::<[u8; 32]>());
        Ok(Self {
            listener,
            path,
            token,
        })
    }

    /// The first receipt for message `id`.
    async fn of(&self, id: &str) -> Value {
        loop {
            let Ok((s, _)) = self.listener.accept().await else {
                continue;
            };
            let mut text = String::new();
            let mut s = s.take(64 * 1024);
            let read = s.read_to_string(&mut text);
            let _ = tokio::time::timeout(Duration::from_secs(1), read).await;
            if let Some(r) = receipt(&text, &self.token, id) {
                return r;
            }
        }
    }
}

impl Drop for Receipts {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The receipt for message `id` in what a window wrote: a line with the
/// token, then the receipt.
fn receipt(text: &str, token: &str, id: &str) -> Option<Value> {
    let mut lines = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let auth = lines.next()?;
    if auth["type"] != "auth" || auth["token"] != token {
        return None;
    }
    lines.find(|v| {
        v["type"] == "control"
            && v["action"] == "delivery_status"
            && (v["origMsgId"] == id
                || v["droppedMsgIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|i| i == id)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder like `~/.qwen`, removed at the end.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("imbo-qwen-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("sessions")).unwrap();
            std::fs::create_dir_all(dir.join("projects/-w/chats")).unwrap();
            Self(dir)
        }

        fn open(&self, pid: u32, session_id: &str, socket: &Path) {
            let w = json!({ "pid": pid, "sessionId": session_id, "ipcPath": socket });
            let path = self.0.join(format!("sessions/{pid}.json"));
            std::fs::write(path, w.to_string()).unwrap();
        }

        fn record(&self, session_id: &str, lines: &[Value]) {
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            let path = self.0.join(format!("projects/-w/chats/{session_id}.jsonl"));
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn adapter() -> Qwen {
        Qwen {
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    fn registration(dir: &Dir, session_id: &str, token: Option<&str>) -> Registration {
        Registration {
            session_id: session_id.into(),
            messaging_socket: None,
            messaging_token: token.map(str::to_string),
            pid: std::process::id(),
            config_dir: Some(dir.0.to_string_lossy().into_owned()),
        }
    }

    #[tokio::test]
    async fn the_session_a_window_has_open_now_counts() {
        let (dir, q) = (Dir::new(), adapter());
        let me = std::process::id();
        dir.open(me, "a", Path::new("/nowhere.sock"));
        let f = q.register(registration(&dir, "a", Some("t"))).unwrap();
        assert_eq!((f.session_id.as_str(), f.online), ("a", true));
        assert_eq!(q.channel("a"), "inject");

        dir.open(me, "b", Path::new("/nowhere.sock"));
        let list = q.discover().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].session_id, "b");
        // Its MCP process still says `a`.
        let f = q.register(registration(&dir, "a", Some("t"))).unwrap();
        assert_eq!(f.session_id, "b");
        assert_eq!(q.ready("a"), Err("session-offline"));
        assert_eq!(q.ready("b"), Ok(()));
    }

    #[test]
    fn sessions_of_a_process_that_is_no_window_only_send() {
        let (dir, q) = (Dir::new(), adapter());
        q.register(registration(&dir, "a", None)).unwrap();
        q.register(registration(&dir, "b", None)).unwrap();
        assert!(q.adopt("a").unwrap().online);
        assert!(q.adopt("b").unwrap().online);
        assert_eq!(q.channel("a"), "queue");
        assert_eq!(q.ready("a"), Err("session-offline"));
    }

    #[test]
    fn title_is_the_last_name_or_the_first_prompt() {
        let dir = Dir::new();
        let from_imbo = json!({ "type": "user", "provenance": "system",
            "message": { "parts": [{ "text": "<cross_session_message>" }] } });
        let prompt = json!({ "type": "user", "provenance": "real_user",
            "message": { "parts": [{ "text": "fix the login page\nit is broken" }] } });
        let name = |t: &str| {
            json!({ "type": "system", "subtype": "custom_title",
                "systemPayload": { "customTitle": t } })
        };
        assert_eq!(title(&dir.0, "a"), None);
        dir.record("a", &[from_imbo.clone(), prompt.clone()]);
        assert_eq!(title(&dir.0, "a").as_deref(), Some("fix the login page"));
        dir.record("a", &[prompt, name("one"), name("two"), from_imbo]);
        assert_eq!(title(&dir.0, "a").as_deref(), Some("two"));
    }

    #[test]
    fn a_grant_counts_only_while_qwen_code_lists_it() {
        let dir = Dir::new();
        let file = dir.0.join("grant");
        let list = |ids: &[(&str, &str)]| {
            let c: Vec<Value> = ids
                .iter()
                .map(|(id, label)| json!({ "id": id, "label": label }))
                .collect();
            let v = json!({ "schemaVersion": 1, "controllers": c });
            std::fs::write(dir.0.join("peer-controllers.json"), v.to_string()).unwrap();
        };
        assert!(granted(&file, &dir.0).is_none());
        std::fs::write(&file, r#"{"id":"c_1","token":"qpc_x"}"#).unwrap();
        assert!(granted(&file, &dir.0).is_none());
        list(&[("c_0", "voice"), ("c_1", LABEL)]);
        assert_eq!(granted(&file, &dir.0).unwrap().token, "qpc_x");
        // Taken back, and another one minted since.
        list(&[("c_0", "voice"), ("c_2", LABEL)]);
        assert!(granted(&file, &dir.0).is_none());
    }

    /// A window that answers each message with `status`, and what it got.
    fn window_answering(
        socket: &Path,
        status: &'static str,
    ) -> tokio::task::JoinHandle<Vec<Value>> {
        let listener = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut text = String::new();
            s.read_to_string(&mut text).await.unwrap();
            let got: Vec<Value> = text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            let answer = |token: &Value, status: &str| {
                format!(
                    "{}\n{}\n",
                    json!({ "msgV": 1, "type": "auth", "token": token }),
                    json!({ "msgV": 1, "type": "control", "action": "delivery_status",
                        "status": status, "origMsgId": got[1]["msgId"] })
                )
            };
            for text in [
                answer(&json!("another"), "denied"),
                answer(&got[1]["replyToken"], status),
            ] {
                let back = got[1]["from"].as_str().unwrap();
                let mut s = UnixStream::connect(back).await.unwrap();
                s.write_all(text.as_bytes()).await.unwrap();
            }
            got
        })
    }

    #[tokio::test]
    async fn a_message_counts_as_delivered_only_when_the_window_says_so() {
        for (status, delivered) in [("delivered", true), ("held", false), ("dropped", false)] {
            let (dir, q) = (Dir::new(), adapter());
            let socket = dir.0.join("w.sock");
            dir.open(std::process::id(), "a", &socket);
            q.register(registration(&dir, "a", Some("secret")));
            let window = window_answering(&socket, status);
            let sent = q.insert("a", "imbo-7", "hello").await;
            assert_eq!(sent.is_ok(), delivered, "{status}: {sent:?}");
            let got = window.await.unwrap();
            assert_eq!(got[0]["token"], "secret");
            assert_eq!(got[1]["msgId"], "imbo-7");
            assert_eq!(got[1]["toSessionId"], "a");
            assert_eq!(got[1]["message"]["content"], "hello");
            assert!(!Path::new(got[1]["from"].as_str().unwrap()).exists());
        }
    }

    #[tokio::test]
    async fn nothing_goes_to_a_window_that_has_another_session_open() {
        let (dir, q) = (Dir::new(), adapter());
        let socket = dir.0.join("w.sock");
        dir.open(std::process::id(), "a", &socket);
        q.register(registration(&dir, "a", Some("secret")));
        let listener = UnixListener::bind(&socket).unwrap();
        dir.open(std::process::id(), "b", &socket);
        assert!(q.insert("a", "imbo-7", "hello").await.is_err());
        let accepted = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
        assert!(accepted.is_err());
    }
}
