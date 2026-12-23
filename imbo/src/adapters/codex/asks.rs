//! FLOW-ASK and FLOW-ACTIVITY for Codex. Its app-server tells every client
//! which threads are busy or wait for the person, and gives a client that
//! joins one its steps and the requests they are shown in the terminal; the
//! first answer from any client counts, and the prompt goes away everywhere.
//! The daemon joins a thread only while it is busy.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, SinkExt, StreamExt};
use imbo_proto::api::{AskContent, AskFile};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::turn::Turn;
use super::{Rpc, real, socket_path};
use crate::adapters::{Ask, Over, command, other, written};
use crate::paths::tilde;

const LOOK: Duration = Duration::from_secs(2);
/// What was turned down in the terminal ends as declined within this long
/// after its request.
const LATE: Duration = Duration::from_millis(400);

type Turns = &'static Mutex<BTreeMap<String, Turn>>;

/// Listen to the app-server of each of `homes`, whenever it runs.
pub(super) async fn watch(
    homes: impl Fn() -> Vec<PathBuf>,
    to: mpsc::UnboundedSender<Ask>,
    turns: Turns,
) {
    let on: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
    loop {
        for home in homes() {
            if !socket_path(&home).exists() || !on.lock().unwrap().insert(home.clone()) {
                continue;
            }
            let (on, to) = (on.clone(), to.clone());
            tokio::spawn(async move {
                let ended = match Rpc::connect(&home).await {
                    Ok(rpc) => Server::new(rpc, to, turns).listen().await,
                    Err(e) => e,
                };
                debug!(home = %home.display(), why = ended, "not listening to Codex's server");
                on.lock().unwrap().remove(&home);
            });
        }
        tokio::time::sleep(LOOK).await;
    }
}

struct Server {
    rpc: Rpc,
    to: mpsc::UnboundedSender<Ask>,
    turns: Turns,
    /// Which of `turns` are its threads'.
    threads: HashSet<String>,
    /// Calls not answered yet.
    calls: HashMap<u64, Call>,
    joined: HashMap<String, Joined>,
    /// By the ID of the request.
    waiting: HashMap<String, Waiting>,
    /// What the person says to them; `None` when no card will.
    said: FuturesUnordered<BoxFuture<'static, (String, Option<bool>)>>,
    late: FuturesUnordered<BoxFuture<'static, String>>,
}

enum Call {
    Loaded,
    Read(String),
    Join(String),
    Leave,
}

/// A thread the daemon is subscribed to.
struct Joined {
    /// Itself, or the one whose helper it is.
    session: String,
    /// The folder it was begun in, and the one it is in now.
    opened: PathBuf,
    now: PathBuf,
    /// Edits and tool calls that haven't ended.
    items: HashMap<String, Value>,
    busy: bool,
    /// Its turn's end came, which says what went wrong; it comes after the
    /// thread stops being busy.
    over: bool,
}

/// Nobody can tell any more what its threads are at.
impl Drop for Server {
    fn drop(&mut self) {
        let mut turns = self.turns.lock().unwrap();
        turns.retain(|id, _| !self.threads.contains(id));
    }
}

struct Waiting {
    id: Value,
    thread: String,
    item: Option<String>,
    answers: Answers,
    over: oneshot::Sender<Over>,
    said: bool,
    /// Its prompt went away without our answer.
    gone: bool,
    /// How its item ended.
    allowed: Option<bool>,
}

/// The form an answer takes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answers {
    Decision,
    Action,
}

impl Answers {
    fn with(self, allow: bool) -> Value {
        match (self, allow) {
            (Answers::Decision, true) => json!({ "decision": "accept" }),
            // The turn goes on, and the agent is told.
            (Answers::Decision, false) => json!({ "decision": "decline" }),
            (Answers::Action, true) => json!({ "action": "accept", "content": {} }),
            (Answers::Action, false) => json!({ "action": "decline", "content": null }),
        }
    }
}

type Asked = (&'static str, AskContent);

impl Server {
    fn new(rpc: Rpc, to: mpsc::UnboundedSender<Ask>, turns: Turns) -> Self {
        Server {
            rpc,
            to,
            turns,
            threads: HashSet::new(),
            calls: HashMap::new(),
            joined: HashMap::new(),
            waiting: HashMap::new(),
            said: FuturesUnordered::new(),
            late: FuturesUnordered::new(),
        }
    }

    /// Until the connection ends; returns why.
    async fn listen(mut self) -> String {
        // What began before this connection isn't told again.
        let loaded = self.call("thread/loaded/list", json!({}), Call::Loaded);
        if let Err(e) = loaded.await {
            return e;
        }
        loop {
            let done = tokio::select! {
                m = self.rpc.ws.next() => match m {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str(&t) {
                        Ok(v) => self.heard(v).await,
                        Err(_) => Ok(()),
                    },
                    Some(Ok(_)) => Ok(()),
                    Some(Err(e)) => Err(e.to_string()),
                    None => Err("closed".into()),
                },
                Some((key, allow)) = self.said.next() => self.say(key, allow).await,
                Some(key) = self.late.next() => self.settle(&key, Over::There(true)).await,
            };
            if let Err(e) = done {
                return e;
            }
        }
    }

    async fn send(&mut self, v: Value) -> Result<(), String> {
        let sent = self.rpc.ws.send(Message::Text(v.to_string().into())).await;
        sent.map_err(|e| e.to_string())
    }

    async fn call(&mut self, method: &str, params: Value, what: Call) -> Result<(), String> {
        let id = self.rpc.next;
        self.rpc.next += 1;
        self.calls.insert(id, what);
        self.send(json!({ "id": id, "method": method, "params": params }))
            .await
    }

    async fn heard(&mut self, v: Value) -> Result<(), String> {
        let p = &v["params"];
        let thread = p["threadId"].as_str().unwrap_or_default();
        let Some(method) = v["method"].as_str() else {
            let call = v["id"].as_u64().and_then(|id| self.calls.remove(&id));
            return match call {
                Some(call) => self.answered(call, &v).await,
                None => Ok(()),
            };
        };
        if !v["id"].is_null() {
            self.asked(&v["id"], method, p);
            return Ok(());
        }
        match method {
            "thread/status/changed" => self.status(thread, &p["status"], Utc::now()).await,
            "item/started" => {
                let item = &p["item"];
                self.turn(thread, |t| t.begins(item));
                if let Some(j) = self.joined.get_mut(thread)
                    && matches!(item["type"].as_str(), Some("fileChange" | "mcpToolCall"))
                    && let Some(id) = item["id"].as_str()
                {
                    j.items.insert(id.into(), item.clone());
                }
                Ok(())
            }
            "item/completed" => {
                let id = p["item"]["id"].as_str().unwrap_or_default();
                if let Some(j) = self.joined.get_mut(thread) {
                    j.items.remove(id);
                }
                self.turn(thread, |t| t.ended(id));
                let allowed = !turned_down(&p["item"]);
                self.ended(thread, allowed, |w| w.item.as_deref() == Some(id))
                    .await
            }
            "turn/started" => {
                if let Some(j) = self.joined.get_mut(thread) {
                    j.over = false;
                }
                Ok(())
            }
            "turn/completed" => {
                let turn = &p["turn"];
                if let Some(j) = self.joined.get_mut(thread) {
                    j.over = true;
                }
                self.turn(thread, |t| t.failed(&turn["error"]));
                if turn["status"] == "interrupted" {
                    self.ended(thread, false, |w| w.allowed.is_none()).await?;
                }
                self.leave(thread).await
            }
            "serverRequest/resolved" => self.resolved(&p["requestId"]).await,
            _ => Ok(()),
        }
    }

    async fn answered(&mut self, call: Call, v: &Value) -> Result<(), String> {
        let r = &v["result"];
        match call {
            Call::Loaded => {
                for id in r["data"].as_array().into_iter().flatten() {
                    let Some(id) = id.as_str() else { continue };
                    self.call(
                        "thread/read",
                        json!({ "threadId": id }),
                        Call::Read(id.into()),
                    )
                    .await?;
                }
                match &r["nextCursor"] {
                    Value::Null => Ok(()),
                    next => {
                        let params = json!({ "cursor": next });
                        self.call("thread/loaded/list", params, Call::Loaded).await
                    }
                }
            }
            Call::Read(thread) => {
                let t = &r["thread"];
                let at = t["updatedAt"].as_i64();
                let at = at.and_then(|s| DateTime::from_timestamp(s, 0));
                self.status(&thread, &t["status"], at.unwrap_or_else(Utc::now))
                    .await
            }
            Call::Join(thread) => {
                if let Some(e) = v.get("error") {
                    warn!(session = thread, error = %e, "couldn't join a busy Codex session");
                    return Ok(());
                }
                let t = &r["thread"];
                let root = (!t["parentThreadId"].is_null()).then_some(&t["sessionId"]);
                let session = root.and_then(Value::as_str).unwrap_or(&thread).to_string();
                let folder = |v: &Value| real(Path::new(v.as_str().unwrap_or_default()));
                let joined = Joined {
                    session,
                    opened: folder(&t["cwd"]),
                    now: folder(&r["cwd"]),
                    items: HashMap::new(),
                    // It may have ended before this answer.
                    busy: t["status"]["type"] == "active",
                    over: t["status"]["type"] != "active",
                };
                self.joined.insert(thread.clone(), joined);
                self.leave(&thread).await
            }
            Call::Leave => Ok(()),
        }
    }

    fn turn(&self, thread: &str, f: impl FnOnce(&mut Turn)) {
        if let Some(t) = self.turns.lock().unwrap().get_mut(thread) {
            f(t);
        }
    }

    /// What a thread is at since `at`.
    async fn status(
        &mut self,
        thread: &str,
        status: &Value,
        at: DateTime<Utc>,
    ) -> Result<(), String> {
        let busy = status["type"] == "active";
        {
            let mut turns = self.turns.lock().unwrap();
            if status["type"] == "notLoaded" {
                self.joined.remove(thread);
                turns.remove(thread);
            } else {
                self.threads.insert(thread.into());
                turns.entry(thread.into()).or_default().status(status, at);
            }
        }
        if let Some(j) = self.joined.get_mut(thread) {
            j.busy = busy;
            return self.leave(thread).await;
        }
        let joining = |c: &Call| matches!(c, Call::Join(t) if t == thread);
        if !busy || self.calls.values().any(joining) {
            return Ok(());
        }
        let params = json!({ "threadId": thread, "excludeTurns": true });
        self.call("thread/resume", params, Call::Join(thread.into()))
            .await
    }

    /// Unsubscribe from a thread that is idle: Codex unloads one nobody has
    /// open.
    async fn leave(&mut self, thread: &str) -> Result<(), String> {
        let done = self.joined.get(thread).is_some_and(|j| !j.busy && j.over)
            && !self.waiting.values().any(|w| w.thread == thread);
        if !done {
            return Ok(());
        }
        self.joined.remove(thread);
        let params = json!({ "threadId": thread });
        self.call("thread/unsubscribe", params, Call::Leave).await
    }

    /// A request of the server's. One that isn't passed on is answered in
    /// the terminal.
    fn asked(&mut self, id: &Value, method: &str, p: &Value) {
        let thread = p["threadId"].as_str().unwrap_or_default();
        let Some(j) = self.joined.get(thread) else {
            return;
        };
        let item = p["itemId"].as_str().map(String::from);
        let at = p["cwd"].as_str().map(|c| real(Path::new(c)));
        let (asked, item, answers) = match method {
            "item/commandExecution/requestApproval" => {
                let asked = command_asked(p, at.as_deref(), &j.now);
                (asked, item, Answers::Decision)
            }
            "item/fileChange/requestApproval" => {
                let change = item.as_ref().and_then(|i| j.items.get(i));
                (edit_asked(p, change, &j.now), item, Answers::Decision)
            }
            "mcpServer/elicitation/request" => {
                let of = |i: &&Value| {
                    i["server"] == p["serverName"]
                        && i["tool"] == p["_meta"]["tool_name"]
                        && i["arguments"] == p["_meta"]["tool_params"]
                };
                let call = j.items.values().find(of);
                let item = call.and_then(|i| i["id"].as_str()).map(String::from);
                (tool_asked(p), item, Answers::Action)
            }
            _ => (None, item, Answers::Decision),
        };
        let Some((about, content)) = asked else {
            info!(
                session = j.session,
                method, "Codex asks in the terminal only"
            );
            return;
        };
        let key = id.to_string();
        if self.waiting.contains_key(&key) {
            return;
        }
        let (answer, said) = oneshot::channel();
        let (over, ended) = oneshot::channel();
        let ask = Ask {
            id: ask_id(id, p),
            tool: imbo_proto::TOOL_CODEX,
            session_id: j.session.clone(),
            about,
            content,
            elsewhere: at.is_some_and(|at| !at.starts_with(&j.opened)),
            opened: j.opened.clone(),
            now: j.now.clone(),
            answer,
            over: ended,
        };
        if self.to.send(ask).is_err() {
            return;
        }
        let waiting = Waiting {
            id: id.clone(),
            thread: thread.into(),
            item,
            answers,
            over,
            said: false,
            gone: false,
            allowed: None,
        };
        self.waiting.insert(key.clone(), waiting);
        self.said
            .push(said.map(move |allow| (key, allow.ok())).boxed());
    }

    async fn say(&mut self, key: String, allow: Option<bool>) -> Result<(), String> {
        let Some(w) = self.waiting.get_mut(&key).filter(|w| !w.gone) else {
            return Ok(());
        };
        let Some(allow) = allow else {
            let thread = w.thread.clone();
            self.waiting.remove(&key);
            return self.leave(&thread).await;
        };
        w.said = true;
        let answer = json!({ "id": w.id, "result": w.answers.with(allow) });
        self.send(answer).await
    }

    /// The request needs no answer any more.
    async fn resolved(&mut self, id: &Value) -> Result<(), String> {
        let key = id.to_string();
        let Some(w) = self.waiting.get_mut(&key) else {
            return Ok(());
        };
        w.gone = true;
        match (w.said, w.allowed) {
            (true, _) => self.settle(&key, Over::Heard).await,
            (_, Some(allow)) => self.settle(&key, Over::There(allow)).await,
            _ => {
                self.late
                    .push(tokio::time::sleep(LATE).map(move |_| key).boxed());
                Ok(())
            }
        }
    }

    /// What some of a thread's requests were about is over.
    async fn ended(
        &mut self,
        thread: &str,
        allowed: bool,
        which: impl Fn(&Waiting) -> bool,
    ) -> Result<(), String> {
        let mut gone = vec![];
        for (key, w) in &mut self.waiting {
            if w.thread == thread && which(w) {
                w.allowed = Some(allowed);
                if w.gone {
                    gone.push(key.clone());
                }
            }
        }
        for key in gone {
            self.settle(&key, Over::There(allowed)).await?;
        }
        Ok(())
    }

    async fn settle(&mut self, key: &str, end: Over) -> Result<(), String> {
        let Some(w) = self.waiting.remove(key) else {
            return Ok(());
        };
        let _ = w.over.send(end);
        self.leave(&w.thread).await
    }
}

/// The same for the same request, so a card outlasts the daemon.
fn ask_id(id: &Value, p: &Value) -> Uuid {
    let of = ["threadId", "turnId", "itemId", "approvalId"].map(|k| &p[k]);
    let hash = Sha256::digest(json!([id, of]).to_string());
    let bytes: [u8; 16] = std::array::from_fn(|i| hash[i]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// Whether the person said no to an item that ended.
fn turned_down(item: &Value) -> bool {
    // A tool call has no status of its own for it.
    let why = item["error"]["message"].as_str().unwrap_or_default();
    item["status"] == "declined"
        || [
            "user rejected MCP tool call",
            "user cancelled MCP tool call",
        ]
        .contains(&why)
}

/// A command, or a host one of them wants to reach. `at` is where it runs,
/// `now` the folder the session is in.
fn command_asked(p: &Value, at: Option<&Path>, now: &Path) -> Option<Asked> {
    // The other kind is typed into a program that already runs.
    if !p["kind"].is_null() && p["kind"] != "command" {
        return None;
    }
    // A yes would allow more than its text says.
    if !p["additionalPermissions"].is_null() {
        return None;
    }
    let text = p["command"].as_str().map(script);
    if let Some(host) = p["networkApprovalContext"]["host"].as_str() {
        let given = json!({
            "protocol": p["networkApprovalContext"]["protocol"],
            "command": text,
        });
        return Some(other(&format!("network · {host}"), &given));
    }
    let text = match at.filter(|at| *at != now) {
        Some(at) => format!("cd {} && {}", typed(at), text?),
        None => text?,
    };
    Some(command(&text, p["reason"].as_str()))
}

/// What the shell is given to run: Codex says `/bin/zsh -lc '…'`.
pub(super) fn script(line: &str) -> String {
    let parts = shlex::split(line).unwrap_or_default();
    let [shell, flag, script] = &parts[..] else {
        return line.into();
    };
    let shell = Path::new(shell).file_name().unwrap_or_default();
    let is_it = ["sh", "bash", "zsh"].iter().any(|s| shell == *s)
        && ["-c", "-lc"].contains(&flag.as_str())
        && shlex::try_join(parts.iter().map(String::as_str)).as_deref() == Ok(line);
    if is_it { script.clone() } else { line.into() }
}

/// A folder as it is typed in a shell.
fn typed(folder: &Path) -> String {
    let short = tilde(folder);
    let plain = |c: char| c.is_alphanumeric() || "~/._-".contains(c);
    if short.chars().all(plain) {
        return short;
    }
    let path = folder.to_string_lossy();
    let quoted = shlex::try_quote(&path).map(|q| q.into_owned());
    quoted.unwrap_or_else(|_| path.into_owned())
}

/// The files of the edit `item` is.
fn edit_asked(p: &Value, item: Option<&Value>, now: &Path) -> Option<Asked> {
    // A yes would let it write in there from now on.
    if !p["grantRoot"].is_null() {
        return None;
    }
    let mut files = vec![];
    for c in item?["changes"].as_array()? {
        let path = |v: &Value| Some(written(Path::new(v.as_str()?), Some(now)));
        let diff = c["diff"].as_str()?;
        let begins = |with: char| diff.lines().filter(|l| l.starts_with(with)).count() as u32;
        let all = diff.lines().count() as u32;
        let (added, removed) = match c["kind"]["type"].as_str()? {
            "add" => (all, 0),
            "delete" => (0, all),
            "update" => (begins('+'), begins('-')),
            _ => return None,
        };
        let file = |path, added, removed| AskFile {
            path,
            added,
            removed,
        };
        match path(&c["kind"]["move_path"]) {
            Some(to) => {
                files.push(file(path(&c["path"])?, 0, 0));
                files.push(file(to, added, removed));
            }
            None => files.push(file(path(&c["path"])?, added, removed)),
        }
    }
    let content = AskContent {
        files,
        why: p["reason"].as_str().map(crate::adapters::visible),
        ..Default::default()
    };
    (!content.files.is_empty()).then_some(("edit", content))
}

/// A call of another service's tool. Codex asks through a form with nothing
/// to fill in; a form of the service's own takes more than yes or no.
fn tool_asked(p: &Value) -> Option<Asked> {
    let meta = &p["_meta"];
    let empty = p["requestedSchema"]["properties"].as_object();
    if meta["codex_approval_kind"] != "mcp_tool_call" || !empty.is_some_and(|e| e.is_empty()) {
        return None;
    }
    let name = format!(
        "{} · {}",
        p["serverName"].as_str()?,
        meta["tool_name"].as_str()?
    );
    Some(other(&name, &meta["tool_params"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_shown_without_the_shell_that_runs_it() {
        assert_eq!(
            script("/bin/zsh -lc 'rm -rf build && ls'"),
            "rm -rf build && ls"
        );
        assert_eq!(script("/bin/bash -lc ls"), "ls");
        assert_eq!(script("bash -c \"echo 'hi'\""), "echo 'hi'");
        for whole in [
            "/bin/zsh -lc 'ls' extra",
            "/bin/zsh -lc 'ls' # rm",
            "/bin/zsh -lc 'ls",
            "/bin/zsh -ic ls",
            "/tmp/evil -lc ls",
            "git push",
        ] {
            assert_eq!(script(whole), whole);
        }
    }

    #[test]
    fn a_command_run_elsewhere_says_where() {
        let p = json!({ "kind": "command", "command": "/bin/zsh -lc 'rm -rf build'", "reason": "clean" });
        let now = Path::new("/w/pay");
        let shown = |at: &str| {
            let (about, c) = command_asked(&p, Some(Path::new(at)), now).unwrap();
            assert_eq!((about, c.why.as_deref()), ("command", Some("clean")));
            c.command.unwrap()
        };
        assert_eq!(shown("/w/pay"), "rm -rf build");
        assert_eq!(shown("/w/pay/web"), "cd /w/pay/web && rm -rf build");
        assert_eq!(shown("/w/my site"), "cd '/w/my site' && rm -rf build");
    }

    #[test]
    fn a_host_is_not_a_command() {
        let p = json!({
            "kind": "command", "command": "/bin/zsh -lc 'curl x.dev'",
            "networkApprovalContext": { "host": "x.dev", "protocol": "https" },
        });
        let (about, c) = command_asked(&p, None, Path::new("/w")).unwrap();
        assert_eq!(about, "other");
        assert_eq!(
            c.text.unwrap(),
            "network · x.dev\nprotocol: https\ncommand: curl x.dev"
        );
        let typed = json!({ "kind": "writeStdin", "command": "y" });
        assert!(command_asked(&typed, None, Path::new("/w")).is_none());
        let wider = json!({
            "kind": "command", "command": "ls",
            "additionalPermissions": { "network": { "enabled": true }, "fileSystem": null },
        });
        assert!(command_asked(&wider, None, Path::new("/w")).is_none());
    }

    #[test]
    fn an_edit_lists_its_files_and_lines() {
        let item = json!({ "changes": [
            { "path": "/w/pay/a.rs", "kind": { "type": "add" }, "diff": "一\n二\n" },
            { "path": "/w/pay/b.rs", "kind": { "type": "update", "move_path": null },
              "diff": "@@ -1,2 +1,3 @@\n 前\n-旧\n+新\n+--多\n" },
            { "path": "/w/pay/c.rs", "kind": { "type": "delete" }, "diff": "x\n" },
            { "path": "/w/pay/d.rs", "kind": { "type": "update", "move_path": "/w/other/d.rs" },
              "diff": "@@ -1 +1 @@\n-1\n+2\n" },
        ] });
        let files = |p: Value| {
            let (about, c) = edit_asked(&p, Some(&item), Path::new("/w/pay"))?;
            assert_eq!(about, "edit");
            let each = c.files.into_iter().map(|f| (f.path, f.added, f.removed));
            Some(each.collect::<Vec<_>>())
        };
        let list = files(json!({})).unwrap();
        let list: Vec<_> = list.iter().map(|(p, a, r)| (p.as_str(), *a, *r)).collect();
        assert_eq!(
            list,
            [
                ("a.rs", 2, 0),
                ("b.rs", 2, 1),
                ("c.rs", 0, 1),
                ("d.rs", 0, 0),
                ("/w/other/d.rs", 1, 1),
            ]
        );
        assert_eq!(files(json!({ "grantRoot": "/w/pay" })), None);
        assert!(edit_asked(&json!({}), None, Path::new("/w/pay")).is_none());
    }

    #[test]
    fn only_codexs_own_empty_form_is_a_tool_call() {
        let mut p = json!({
            "serverName": "shop",
            "_meta": { "codex_approval_kind": "mcp_tool_call", "tool_name": "refund",
                       "tool_params": { "order": 7, "note": "全额" } },
            "requestedSchema": { "type": "object", "properties": {} },
        });
        let (about, c) = tool_asked(&p).unwrap();
        assert_eq!(about, "other");
        assert_eq!(c.text.unwrap(), "shop · refund\norder: 7\nnote: 全额");
        p["requestedSchema"]["properties"] = json!({ "email": { "type": "string" } });
        assert!(tool_asked(&p).is_none());
        p["requestedSchema"]["properties"] = json!({});
        p["_meta"] = Value::Null;
        assert!(tool_asked(&p).is_none());
    }

    #[test]
    fn the_same_request_has_the_same_id() {
        let p = json!({ "threadId": "t", "turnId": "u", "itemId": "i" });
        assert_eq!(ask_id(&json!(3), &p), ask_id(&json!(3), &p));
        assert_ne!(ask_id(&json!(3), &p), ask_id(&json!(4), &p));
    }
}
