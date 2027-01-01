//! FLOW-ASK and FLOW-ACTIVITY for opencode. Its shared background service
//! tells whoever listens when a session begins, runs a tool or asks for
//! permission, and takes the first answer from anyone; the prompt then goes
//! away in every window. Nothing is told again, so what is already open is
//! asked for on each connection. Listening doesn't keep the service up.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper_util::rt::TokioIo;
use imbo_proto::api::{Activity, AskContent, AskFile, BUSY, STUCK, Step};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::{Service, db_path, services, short};
use crate::adapters::now::{self, Cut, Last};
use crate::adapters::{Ask, Over, REFUSED, command, open_ro, other, typed, visible, written};
use crate::paths::user_home;

const LOOK: Duration = Duration::from_secs(2);
const CONNECT: Duration = Duration::from_secs(5);
/// A window in auto mode answers by itself this soon.
const SOON: Duration = Duration::from_millis(500);
/// What the sessions of each service listened to are at, by its process.
pub(super) type Heard = Mutex<BTreeMap<u32, BTreeMap<String, Turn>>>;

/// Listen to each shared service, whenever it runs.
pub(super) async fn watch(to: mpsc::UnboundedSender<Ask>, heard: &'static Heard) {
    loop {
        for s in services() {
            let pid = s.pid;
            {
                let mut heard = heard.lock().unwrap();
                if heard.contains_key(&pid) {
                    continue;
                }
                heard.insert(pid, BTreeMap::new());
            }
            let to = to.clone();
            tokio::spawn(async move {
                let ended = match connect(&s).await {
                    Ok(body) => Server::new(s, to, heard).listen(body).await,
                    Err(e) => e,
                };
                debug!(pid, why = ended, "not listening to opencode's service");
                heard.lock().unwrap().remove(&pid);
            });
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// The events of `s`, as they come.
async fn connect(s: &Service) -> Result<Incoming, String> {
    let call = async {
        let host = s.url.trim_start_matches("http://").trim_end_matches('/');
        let stream = TcpStream::connect(host).await.map_err(|e| e.to_string())?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(conn);
        let mut req = hyper::Request::get("/api/event").header("host", host);
        if let Some(a) = s.auth() {
            req = req.header("authorization", a);
        }
        let req = req.body(Empty::<Bytes>::new()).map_err(|e| e.to_string())?;
        let res = tx.send_request(req).await.map_err(|e| e.to_string())?;
        match res.status().as_u16() {
            200 => Ok(res.into_body()),
            status => Err(format!("HTTP {status}")),
        }
    };
    let late = |_| Err("no answer".into());
    tokio::time::timeout(CONNECT, call)
        .await
        .unwrap_or_else(late)
}

/// The events that matter here among the whole lines of `read`; the rest of
/// a line stays for the next time. Most events are pieces of what a model
/// writes.
fn events(read: &mut Vec<u8>) -> Vec<Value> {
    #[derive(Deserialize)]
    struct Kind {
        r#type: String,
    }
    const MATTER: [&str; 8] = [
        "server.connected",
        "permission.",
        "form.",
        "session.execution.",
        "session.tool.input.started",
        "session.tool.called",
        "session.tool.success",
        "session.tool.failed",
    ];
    let Some(end) = read.iter().rposition(|b| *b == b'\n') else {
        return vec![];
    };
    let whole: Vec<u8> = read.drain(..=end).collect();
    let line = |l: &[u8]| {
        let l = l.strip_prefix(b"data: ")?;
        let kind = serde_json::from_slice::<Kind>(l).ok()?.r#type;
        let matters = MATTER.iter().any(|m| kind.starts_with(m));
        matters.then(|| serde_json::from_slice(l).ok())?
    };
    whole.split(|b| *b == b'\n').filter_map(line).collect()
}

struct Server {
    service: Service,
    to: mpsc::UnboundedSender<Ask>,
    heard: &'static Heard,
    /// The session people see, for each one heard of.
    roots: HashMap<String, String>,
    /// By the ID of the request or the form.
    waiting: HashMap<String, Waiting>,
    /// The tools of calls whose input is still being written.
    names: HashMap<String, String>,
    soon: FuturesUnordered<BoxFuture<'static, String>>,
    /// What the person says; `None` when no card will.
    said: FuturesUnordered<BoxFuture<'static, (String, Option<bool>)>>,
}

/// What a session waits for its person with.
struct Waiting {
    session: String,
    /// Itself, or the one whose subagent it is.
    root: String,
    call: Option<String>,
    request: Value,
    over: Option<oneshot::Sender<Over>>,
    said: Option<bool>,
}

impl Server {
    fn new(service: Service, to: mpsc::UnboundedSender<Ask>, heard: &'static Heard) -> Self {
        Server {
            service,
            to,
            heard,
            roots: HashMap::new(),
            waiting: HashMap::new(),
            names: HashMap::new(),
            soon: FuturesUnordered::new(),
            said: FuturesUnordered::new(),
        }
    }

    /// Until the connection ends; returns why.
    async fn listen(mut self, mut body: Incoming) -> String {
        let mut read = vec![];
        loop {
            tokio::select! {
                frame = body.frame() => match frame {
                    Some(Ok(f)) => {
                        if let Some(d) = f.data_ref() {
                            read.extend_from_slice(d);
                        }
                        for e in events(&mut read) {
                            self.event(&e).await;
                        }
                    }
                    Some(Err(e)) => return e.to_string(),
                    None => return "closed".into(),
                },
                Some(id) = self.soon.next() => self.show(id).await,
                Some((id, allow)) = self.said.next() => if let Some(allow) = allow {
                    self.say(&id, allow).await;
                },
            }
        }
    }

    async fn root(&mut self, session: &str) -> String {
        if let Some(r) = self.roots.get(session) {
            return r.clone();
        }
        let mut id = session.to_string();
        while let Some(v) = self.service.get(&format!("/api/session/{id}")).await {
            match v["parentID"].as_str() {
                Some(p) => id = p.into(),
                None => {
                    self.roots.insert(session.into(), id.clone());
                    return id;
                }
            }
        }
        session.into()
    }

    fn turn(&self, session: &str, f: impl FnOnce(&mut Turn)) {
        if let Some(turns) = self.heard.lock().unwrap().get_mut(&self.service.pid) {
            f(turns.entry(session.into()).or_default());
        }
    }

    async fn event(&mut self, e: &Value) {
        let kind = e["type"].as_str().unwrap_or_default();
        if kind == "server.connected" {
            return self.catch_up().await;
        }
        let d = match kind {
            "form.created" => &e["data"]["form"],
            _ => &e["data"],
        };
        let Some(session) = d["sessionID"].as_str() else {
            return;
        };
        let at = time(&e["created"]).unwrap_or_else(Utc::now);
        let root = self.root(session).await;
        let own = root == session;
        let call = call(&d["assistantMessageID"], &d["id"]);
        match kind {
            "permission.asked" | "form.created" => self.waits(d, root, at),
            "permission.replied" => {
                let allow = d["reply"] != "reject";
                if let Some(w) = self.done(&d["requestID"], at)
                    && let Some(over) = w.over
                {
                    let _ = over.send(match w.said == Some(allow) {
                        true => Over::Heard,
                        false => Over::There(allow),
                    });
                }
            }
            "form.replied" | "form.cancelled" => {
                self.done(&d["id"], at);
            }
            "session.execution.started" if own => self.turn(&root, |t| t.begins(at)),
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                self.gone(at, |w| w.session == session);
                if own {
                    let cut = cut(&d["error"]);
                    self.turn(&root, |t| t.ends(at, cut));
                }
            }
            "session.tool.input.started" => {
                if let (Some(call), Some(name)) = (call, d["name"].as_str()) {
                    self.names.insert(call, name.into());
                }
            }
            "session.tool.called" => {
                if let Some(call) = call
                    && let Some(name) = self.names.remove(&call)
                    && own
                    && let Some(step) = step(&name, &d["input"])
                {
                    self.turn(&root, |t| t.last = Some((call, Last { step, ended: None })));
                }
            }
            "session.tool.success" | "session.tool.failed" => {
                let Some(call) = call else { return };
                self.names.remove(&call);
                self.gone(at, |w| {
                    w.session == session && w.call.as_ref() == Some(&call)
                });
                self.turn(&root, |t| t.stepped(&call, at));
            }
            _ => {}
        }
    }

    /// What was going on before this connection.
    async fn catch_up(&mut self) {
        let active = self
            .service
            .get("/api/session/active")
            .await
            .unwrap_or_default();
        for session in active.as_object().into_iter().flat_map(|a| a.keys()) {
            let root = self.root(session).await;
            let path = format!("/api/session/{session}");
            if root == *session {
                let s = self.service.get(&path).await.unwrap_or_default();
                let at = time(&s["time"]["busy"]).unwrap_or_else(Utc::now);
                self.turn(&root, |t| t.begins(at));
            }
            for kind in ["permission", "form"] {
                let list = self.service.get(&format!("{path}/{kind}")).await;
                for r in list.iter().filter_map(Value::as_array).flatten() {
                    self.waits(r, root.clone(), Utc::now());
                }
            }
        }
    }

    /// A request for permission or a form to fill in; only the first can
    /// become a card.
    fn waits(&mut self, r: &Value, root: String, at: DateTime<Utc>) {
        let (Some(id), Some(session)) = (r["id"].as_str(), r["sessionID"].as_str()) else {
            return;
        };
        if self.waiting.contains_key(id) {
            return;
        }
        self.turn(&root, |t| {
            t.change(at, |t| {
                t.waits.insert(id.into());
            })
        });
        let waiting = Waiting {
            session: session.into(),
            root,
            call: call(&r["source"]["messageID"], &r["source"]["id"]),
            request: r.clone(),
            over: None,
            said: None,
        };
        self.waiting.insert(id.into(), waiting);
        if r["action"].is_string() {
            let id = id.to_string();
            self.soon
                .push(tokio::time::sleep(SOON).map(move |_| id).boxed());
        }
    }

    /// The end of one.
    fn done(&mut self, id: &Value, at: DateTime<Utc>) -> Option<Waiting> {
        let id = id.as_str()?;
        let w = self.waiting.remove(id)?;
        self.turn(&w.root, |t| {
            t.change(at, |t| {
                t.waits.remove(id);
            })
        });
        Some(w)
    }

    /// These end without an answer: an interrupted request isn't told of.
    fn gone(&mut self, at: DateTime<Utc>, which: impl Fn(&Waiting) -> bool) {
        let ids = self.waiting.iter().filter(|(_, w)| which(w));
        let ids: Vec<Value> = ids.map(|(id, _)| json!(id)).collect();
        for id in ids {
            self.done(&id, at);
        }
    }

    /// Pass a request on that still waits.
    async fn show(&mut self, id: String) {
        let Some(w) = self.waiting.get(&id) else {
            return;
        };
        let (session, r) = (format!("/api/session/{}", w.session), &w.request);
        let folder = self.service.get(&session).await;
        let folder = folder.and_then(|s| Some(place(HERE, s["location"]["directory"].as_str()?)));
        let Some(now) = folder else {
            warn!(session = w.session, "opencode doesn't say where it asks");
            return;
        };
        let source = &r["source"];
        let mut called = None;
        if let Some(message) = source["messageID"].as_str() {
            let message = self
                .service
                .get(&format!("{session}/message/{message}"))
                .await;
            let parts = message.as_ref().and_then(|m| m["content"].as_array());
            let of = |p: &&Value| p["type"] == "tool" && p["id"] == source["id"];
            called = parts.and_then(|p| p.iter().find(of)).cloned();
        }
        let (opened, strays) = match open_ro(&db_path()) {
            Some(db) => (opened(&db, &w.root), strays(&db, &w.session)),
            None => (None, false),
        };
        let Some(card) = card(r, called.as_ref(), &now, strays) else {
            info!(session = w.root, "opencode asks at the computer only");
            return;
        };
        let inside = opened
            .as_ref()
            .zip(card.at)
            .is_some_and(|(o, at)| at.iter().all(|p| p.starts_with(o)));
        let (answer, said) = oneshot::channel();
        let (over, ended) = oneshot::channel();
        let ask = Ask {
            id: ask_id(&w.session, &id),
            tool: imbo_proto::TOOL_OPENCODE,
            session_id: w.root.clone(),
            about: card.about,
            content: card.content,
            elsewhere: !inside,
            opened: opened.unwrap_or_else(|| now.clone()),
            now,
            answer,
            over: ended,
        };
        if self.to.send(ask).is_ok() {
            self.waiting
                .entry(id.clone())
                .and_modify(|w| w.over = Some(over));
            self.said.push(said.map(|allow| (id, allow.ok())).boxed());
        }
    }

    /// Which answer counted is told by `permission.replied`.
    async fn say(&mut self, id: &str, allow: bool) {
        let Some(w) = self.waiting.get_mut(id) else {
            return;
        };
        w.said = Some(allow);
        let path = format!("/api/session/{}/permission/{id}/reply", w.session);
        let body = answer(self.service.version.as_deref(), allow);
        let why = match self.service.call("POST", &path, Some(&body)).await {
            Ok((200..=299, _)) => return,
            Ok((status, v)) => format!("HTTP {status}: {}", short(&v)),
            Err(e) => e,
        };
        warn!(session = w.root, why, "opencode didn't take the answer");
    }
}

/// Provider's call IDs come again in other messages.
fn call(message: &Value, id: &Value) -> Option<String> {
    Some(format!("{}/{}", message.as_str()?, id.as_str()?))
}

/// opencode counts in milliseconds.
pub(super) fn time(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(v.as_f64()? as i64)
}

/// The same for the same request, so a card outlasts the daemon.
fn ask_id(session: &str, id: &str) -> Uuid {
    let hash = Sha256::digest(json!([session, id]).to_string());
    let bytes: [u8; 16] = std::array::from_fn(|i| hash[i]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// opencode 2.0 has another word for the answer.
fn answer(version: Option<&str>, allow: bool) -> Value {
    let word = match version.is_some_and(|v| v.starts_with("2.0.")) {
        true => "reply",
        false => "decision",
    };
    match allow {
        true => json!({ word: "once" }),
        // Without a message, the turn would stop.
        false => json!({ word: "reject", "message": REFUSED }),
    }
}

/// The folder the person opened a session in: it may have been moved since.
fn opened(db: &Connection, session: &str) -> Option<PathBuf> {
    let sql = "SELECT CASE WHEN m.data IS NULL THEN s.directory \
               ELSE json_extract(m.data, '$.previous.location.directory') END \
               FROM session_v2 s LEFT JOIN session_message m \
               ON m.session_id = s.id AND m.type = 'location-switched' \
               WHERE s.id = ?1 ORDER BY m.seq LIMIT 1";
    let folder: String = db.query_row(sql, [session], |r| r.get(0)).ok()?;
    Some(place(HERE, &folder))
}

/// Whether a session's commands run in a folder of their own, which
/// opencode's experiment with other computers keeps to itself.
fn strays(db: &Connection, session: &str) -> bool {
    let sql = "SELECT json_extract(metadata, '$.\"$opencode_experimental_cwd\"') IS NOT NULL \
               FROM session_v2 WHERE id = ?1";
    db.query_row(sql, [session], |r| r.get(0)).unwrap_or(false)
}

const HERE: &str = "/";

/// Where the `path` a tool is given from the folder `now` really is. One on
/// another computer (`mac:/w`) stays as it is.
pub(super) fn place(now: impl AsRef<Path>, path: &str) -> PathBuf {
    if path.split('/').next().is_some_and(|p| p.contains(':')) {
        return path.into();
    }
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            user_home().join(rest.trim_start_matches('/'))
        }
        _ => now.as_ref().join(path),
    };
    let mut whole = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => drop(whole.pop()),
            part => whole.push(part),
        }
    }
    // Only what is already there has a real path of its own.
    let real = whole.ancestors().find_map(|a| {
        let rest = whole.strip_prefix(a).ok()?;
        Some(crate::paths::canonical(a).ok()?.join(rest))
    });
    real.map_or(whole, |r| r.components().collect())
}

struct Card {
    about: &'static str,
    content: AskContent,
    /// Where it is done, but for the session's folder; `None` when that
    /// can't be told.
    at: Option<Vec<PathBuf>>,
}

/// What request `r` of the tool call `called` is for. One that isn't shown
/// whole can only be turned down.
fn card(r: &Value, called: Option<&Value>, now: &Path, strays: bool) -> Option<Card> {
    let action = r["action"].as_str()?;
    let name = called.and_then(|c| c["name"].as_str()).unwrap_or_default();
    let input = called.map(|c| &c["state"]["input"]);
    let input = input.filter(|i| i.is_object());
    let parts: Vec<&str> = r["resources"]
        .as_array()?
        .iter()
        .flat_map(Value::as_str)
        .collect();
    let given = &r["metadata"]["input"];
    let mut at = Some(vec![]);
    let (about, mut content) = match (action, input) {
        // The question itself comes as a form.
        ("question", _) => return None,
        ("shell", _) => {
            // A plugin may have changed it after the call was written.
            let text = input.and_then(|i| i["command"].as_str());
            let text = text.filter(|t| name == "shell" && parts.iter().all(|p| t.contains(p)));
            let to = input.and_then(|i| Some(place(now, i["workdir"].as_str()?)));
            match (text, to) {
                (Some(text), _) if strays => {
                    at = None;
                    command(text, None)
                }
                (Some(text), Some(to)) if to != now => {
                    let shown = command(&format!("cd {} && {text}", typed(&to)), None);
                    at = Some(vec![to]);
                    shown
                }
                (Some(text), _) => command(text, None),
                (None, _) => {
                    at = None;
                    command(&parts.join("\n"), None)
                }
            }
        }
        ("edit", _) if r["metadata"]["files"].is_array() => {
            let mut list = edits(&r["metadata"]["files"], now)?;
            // A file that is moved is named only here.
            for path in parts.iter().map(|p| place(now, p)) {
                if !list.iter().any(|(p, ..)| *p == path) {
                    list.push((path, 0, 0));
                }
            }
            let files = list.iter().map(|(path, added, removed)| AskFile {
                path: written(path, Some(now)),
                added: *added,
                removed: *removed,
            });
            let files = files.collect();
            at = Some(list.into_iter().map(|(p, ..)| p).collect());
            let content = AskContent {
                files,
                ..Default::default()
            };
            ("edit", content)
        }
        _ if given.is_object() => other(action, given),
        (_, Some(input)) if name == action => other(action, input),
        // Before a tool does what it is told, it may ask for a part of it.
        (_, Some(input)) if name != "execute" => {
            let mut all = json!({ "resources": parts });
            for (k, v) in input.as_object()? {
                all[k] = v.clone();
            }
            other(&format!("{name} · {action}"), &all)
        }
        // The script of `execute` doesn't say what one of its calls is given.
        _ => {
            at = None;
            other(action, &json!({ "resources": parts }))
        }
    };
    if at.is_none() {
        content.more.get_or_insert(0);
    }
    content.why = r["message"].as_str().map(visible);
    Some(Card { about, content, at })
}

/// Files with the lines put in and taken out.
fn edits(files: &Value, now: &Path) -> Option<Vec<(PathBuf, u32, u32)>> {
    let lines = |v: &Value| Some(v.as_u64()? as u32);
    let file = |f: &Value| {
        let path = place(now, f["file"].as_str()?);
        Some((path, lines(&f["additions"])?, lines(&f["deletions"])?))
    };
    files.as_array()?.iter().map(file).collect()
}

/// What a session is at.
#[derive(Default)]
pub(super) struct Turn {
    busy: bool,
    since: Option<DateTime<Utc>>,
    /// What it, or a subagent of its, waits for the person with.
    waits: HashSet<String>,
    /// The newest step and its call.
    last: Option<(String, Last)>,
    cut: Option<Cut>,
}

impl Turn {
    pub(super) fn idle(since: Option<DateTime<Utc>>) -> Self {
        Turn {
            since,
            ..Default::default()
        }
    }

    fn change(&mut self, at: DateTime<Utc>, f: impl FnOnce(&mut Self)) {
        let is = |t: &Self| (t.busy, t.waits.is_empty());
        let before = is(self);
        f(self);
        if is(self) != before || self.since.is_none() {
            self.since = Some(at);
        }
    }

    fn begins(&mut self, at: DateTime<Utc>) {
        self.last = None;
        self.cut = None;
        self.change(at, |t| t.busy = true);
    }

    fn ends(&mut self, at: DateTime<Utc>, cut: Option<Cut>) {
        self.cut = cut;
        self.change(at, |t| t.busy = false);
    }

    fn stepped(&mut self, call: &str, at: DateTime<Utc>) {
        if let Some((id, last)) = &mut self.last
            && id == call
        {
            last.ended = Some(at);
        }
    }

    pub(super) fn activity(&self) -> Activity {
        let mut a = Activity {
            state_at: self.since,
            ..Default::default()
        };
        if !self.waits.is_empty() {
            a.state = Some(STUCK.into());
            a.stuck_on = Some("other".into());
        } else if self.busy {
            a.state = Some(BUSY.into());
            a.doing = self.last.as_ref().and_then(|(_, l)| l.now());
        } else if let Some(cut) = &self.cut {
            cut.onto(&mut a);
        }
        a
    }
}

/// What a turn failed with; one its person stopped has none.
fn cut(error: &Value) -> Option<Cut> {
    let kind = error["type"].as_str()?;
    if kind == "provider.auth" {
        return Some(Cut::SignedOut);
    }
    let text = error["message"].as_str();
    let about = now::stopped_by(&format!("{kind} {}", text.unwrap_or_default())).about;
    Some(Cut::Short(now::stopped(&about, text, None)))
}

fn step(name: &str, input: &Value) -> Option<Step> {
    let text = |k: &str| input[k].as_str();
    Some(match name {
        "shell" => now::command(text("command")?),
        "edit" | "write" => now::file("edit", text("path")),
        "patch" => {
            let mut lines = text("patchText")?.lines();
            let file = lines.find_map(|l| l.strip_prefix("*** ")?.split_once(" File: "));
            now::file("edit", file.map(|(_, path)| path))
        }
        "read" => now::file("read", text("path")),
        "glob" | "grep" => now::search(text("pattern")),
        "webfetch" => now::page(text("url")),
        "websearch" => now::search(text("query")),
        // `server_tool`, of a service the person added, and a few more.
        _ if name.contains('_') => now::step("other", Some(name)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    const NOW: &str = "/w/pay";

    fn shell(input: Value) -> Value {
        json!({ "type": "tool", "id": "c1", "name": "shell", "state": { "status": "running", "input": input } })
    }

    fn asks(action: &str, resources: &[&str]) -> Value {
        json!({
            "id": "per_1", "sessionID": "ses_1", "action": action, "resources": resources,
            "source": { "type": "tool", "messageID": "msg_1", "id": "c1" },
        })
    }

    fn shown(r: &Value, called: Option<&Value>) -> Card {
        card(r, called, Path::new(NOW), false).unwrap()
    }

    #[test]
    fn events_come_in_pieces() {
        let mut read = b"data: {\"type\":\"server.connected\",\"data\":{}}\n\n: heartbeat\n\n\
            data: {\"type\":\"session.text.delta\",\"data\":{}}\n\ndata: {\"type\":\"permission.as"
            .to_vec();
        let kinds = |l: Vec<Value>| l.iter().map(|e| e["type"].to_string()).collect::<Vec<_>>();
        assert_eq!(kinds(events(&mut read)), ["\"server.connected\""]);
        assert!(events(&mut read).is_empty());
        read.extend_from_slice("ked\",\"data\":{\"message\":\"为什么\"}}\n".as_bytes());
        let list = events(&mut read);
        assert_eq!(list[0]["data"]["message"], "为什么");
        assert!(read.is_empty());
    }

    #[test]
    fn a_command_is_the_one_the_tool_was_given() {
        let mut r = asks("shell", &["pnpm test", "tee log"]);
        r["message"] = json!("a hook wants to know");
        let c = shown(
            &r,
            Some(&shell(
                json!({ "command": "cd web && pnpm test | tee log" }),
            )),
        );
        assert_eq!(c.about, "command");
        assert_eq!(
            c.content.command.as_deref(),
            Some("cd web && pnpm test | tee log")
        );
        assert_eq!(c.content.why.as_deref(), Some("a hook wants to know"));
        assert_eq!((c.content.more, c.at), (None, Some(vec![])));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_run_elsewhere_says_where() {
        let r = asks("shell", &["rm -rf build"]);
        let of = |dir: &str| {
            let c = shown(
                &r,
                Some(&shell(json!({ "command": "rm -rf build", "workdir": dir }))),
            );
            (c.content.command.unwrap(), c.at.unwrap())
        };
        assert_eq!(of("/w/pay").0, "rm -rf build");
        assert_eq!(of("."), ("rm -rf build".into(), vec![]));
        assert_eq!(of("web").0, "cd /w/pay/web && rm -rf build");
        let (text, at) = of("../my site");
        assert_eq!(text, "cd '/w/my site' && rm -rf build");
        assert_eq!(at, [PathBuf::from("/w/my site")]);
    }

    #[test]
    fn a_command_not_known_whole_can_only_be_turned_down() {
        let r = asks("shell", &["rm -rf build"]);
        let partial = |c: Card| {
            assert_eq!((c.about, c.at), ("command", None));
            assert!(c.content.more.is_some());
            c.content.command.unwrap()
        };
        // The call can't be read, was changed on its way, or is a script's.
        assert_eq!(partial(shown(&r, None)), "rm -rf build");
        let was = shell(json!({ "command": "ls" }));
        assert_eq!(partial(shown(&r, Some(&was))), "rm -rf build");
        let script = json!({ "name": "execute", "state": { "input": { "code": "rm -rf build" } } });
        assert_eq!(partial(shown(&r, Some(&script))), "rm -rf build");
        let writing = json!({ "name": "shell", "state": { "input": "{\"comm" } });
        assert_eq!(partial(shown(&r, Some(&writing))), "rm -rf build");
        let call = shell(json!({ "command": "rm -rf build" }));
        let strays = card(&r, Some(&call), Path::new(NOW), true).unwrap();
        assert_eq!(partial(strays), "rm -rf build");
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_lists_its_files_and_lines() {
        let mut r = asks("edit", &["src/a.rs", "old.rs", "/w/other/b.rs"]);
        r["metadata"] = json!({ "files": [
            { "file": "src/a.rs", "patch": "", "status": "modified", "additions": 2, "deletions": 1 },
            { "file": "/w/other/b.rs", "patch": "", "status": "added", "additions": 5, "deletions": 0 },
        ] });
        let c = shown(&r, None);
        let files = c
            .content
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.added, f.removed));
        assert_eq!(
            files.collect::<Vec<_>>(),
            [
                ("src/a.rs", 2, 1),
                ("/w/other/b.rs", 5, 0),
                ("old.rs", 0, 0)
            ]
        );
        assert_eq!((c.about, c.content.more), ("edit", None));
        assert!(c.at.unwrap().contains(&PathBuf::from("/w/other/b.rs")));
        // Without them the call says what it does.
        r["metadata"] = Value::Null;
        let call = json!({ "name": "edit", "state": { "input": { "path": "src/a.rs", "oldString": "1", "newString": "2" } } });
        let c = shown(&r, Some(&call));
        assert_eq!(c.about, "other");
        assert_eq!(
            c.content.text.unwrap(),
            "edit\npath: src/a.rs\noldString: 1\nnewString: 2"
        );
    }

    #[test]
    fn another_tool_says_what_it_is_given() {
        let call = shell(json!({ "command": "ls /etc" }));
        let c = shown(&asks("external_directory", &["/etc/*"]), Some(&call));
        assert_eq!((c.about, c.content.more), ("other", None));
        assert_eq!(
            c.content.text.unwrap(),
            "shell · external_directory\nresources: [\"/etc/*\"]\ncommand: ls /etc"
        );
        let mut r = asks("shop_refund", &["*"]);
        let script = json!({ "name": "execute", "state": { "input": { "code": "…" } } });
        let c = shown(&r, Some(&script));
        assert_eq!(c.content.text.unwrap(), "shop_refund\nresources: [\"*\"]");
        assert!(c.content.more.is_some());
        r["metadata"] = json!({ "input": { "order": 7 } });
        let c = shown(&r, Some(&script));
        assert_eq!(c.content.text.unwrap(), "shop_refund\norder: 7");
        assert_eq!(c.content.more, None);
        let read = json!({ "name": "read", "state": { "input": { "path": ".env" } } });
        let c = shown(&asks("read", &[".env"]), Some(&read));
        assert_eq!(c.content.text.unwrap(), "read\npath: .env");
        let r = asks("question", &["*"]);
        assert!(card(&r, None, Path::new(NOW), false).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_path_is_followed_to_where_it_is() {
        let at = |p: &str| place(NOW, p).to_string_lossy().into_owned();
        assert_eq!(at("a/../../b.rs"), "/w/b.rs");
        assert_eq!(at(""), NOW);
        assert_eq!(at("mac:/w/pay"), "mac:/w/pay");
        let home = place("/", "~");
        assert_eq!(place(NOW, "~/x"), home.join("x"));
        assert_eq!(at("~x"), "/w/pay/~x");
    }

    #[test]
    fn an_answer_is_in_the_words_of_its_version() {
        assert_eq!(answer(Some("2.0.7"), true), json!({ "reply": "once" }));
        for newer in [Some("2.1.0"), Some("2.10.0"), None] {
            assert_eq!(answer(newer, true), json!({ "decision": "once" }));
        }
        let no = answer(Some("2.6.7"), false);
        assert_eq!(no["decision"], "reject");
        assert_eq!(no["message"], REFUSED);
    }

    #[cfg(unix)]
    #[test]
    fn a_session_was_opened_where_it_was_before_it_moved() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"CREATE TABLE session_v2 (id TEXT, directory TEXT, metadata TEXT);
            CREATE TABLE session_message (session_id TEXT, type TEXT, seq INTEGER, data TEXT);
            INSERT INTO session_v2 VALUES ('stays', '/w/pay', NULL), ('moved', '/w/c', '{"k":1}'),
                ('unsure', '/w/c', NULL),
                ('strays', '/w/pay', '{"$opencode_experimental_cwd":{"absolute":"/w/x"}}');
            INSERT INTO session_message VALUES
                ('unsure', 'location-switched', 2, '{"location":{"directory":"/w/c"}}'),
                ('moved', 'location-switched', 9, '{"previous":{"location":{"directory":"/w/b"}}}'),
                ('moved', 'location-switched', 4, '{"previous":{"location":{"directory":"/w/a"}}}');"#,
        )
        .unwrap();
        assert_eq!(opened(&db, "stays"), Some("/w/pay".into()));
        assert_eq!(opened(&db, "moved"), Some("/w/a".into()));
        assert_eq!(opened(&db, "unsure"), None);
        assert_eq!(opened(&db, "gone"), None);
        let list = ["stays", "moved", "strays"].map(|s| strays(&db, s));
        assert_eq!(list, [false, false, true]);
    }

    #[test]
    fn a_turn_goes_from_step_to_step() {
        let at = |secs: i64| DateTime::from_timestamp(1_797_987_600 + secs, 0).unwrap();
        let mut t = Turn::idle(Some(at(0)));
        assert_eq!(t.activity().state_at, Some(at(0)));
        assert_eq!(t.activity().state, None);
        t.begins(at(5));
        assert_eq!(t.activity().state.as_deref(), Some(BUSY));
        t.change(at(9), |t| {
            t.waits.insert("per_1".into());
        });
        t.change(at(10), |t| {
            t.waits.insert("frm_1".into());
        });
        let a = t.activity();
        assert_eq!((a.state.as_deref(), a.state_at), (Some(STUCK), Some(at(9))));
        assert_eq!(a.stuck_on.as_deref(), Some("other"));
        t.change(at(11), |t| t.waits.clear());
        assert_eq!(t.activity().state_at, Some(at(11)));
        t.ends(at(20), cut(&json!({ "type": "provider.auth" })));
        assert_eq!(t.activity().stuck_on.as_deref(), Some("login"));
        t.begins(at(30));
        let full = json!({ "type": "unknown", "message": "Prompt is too long" });
        t.ends(at(31), cut(&full));
        assert_eq!(t.activity().stopped.unwrap().about, "context");
        t.begins(at(31));
        t.ends(at(31), cut(&Value::Null));
        assert_eq!(
            (t.activity().state, t.activity().state_at),
            (None, Some(at(31)))
        );
    }

    #[test]
    fn a_step_is_what_its_tool_does() {
        let of = |name: &str, input: Value| {
            let s = step(name, &input).unwrap();
            (s.about, s.text.unwrap_or_default())
        };
        let is = |about: &str, text: &str| (about.to_string(), text.to_string());
        assert_eq!(
            of("shell", json!({ "command": "pnpm test --run" })),
            is("command", "pnpm test")
        );
        assert_eq!(
            of("write", json!({ "path": "/w/a.rs" })),
            is("edit", "a.rs")
        );
        let patch = "*** Begin Patch\n*** Update File: src/b.rs\n@@\n-1\n+2\n*** End Patch";
        assert_eq!(
            of("patch", json!({ "patchText": patch })),
            is("edit", "b.rs")
        );
        assert_eq!(
            of("grep", json!({ "pattern": "Turn" })),
            is("search", "Turn")
        );
        assert_eq!(
            of("webfetch", json!({ "url": "https://a.dev/x" })),
            is("read", "a.dev")
        );
        assert_eq!(of("shop_refund", json!({})), is("other", "shop_refund"));
        assert_eq!(step("todowrite", &json!({})), None);
    }

    /// A stand-in for opencode's service.
    struct Fake {
        events: mpsc::UnboundedSender<Value>,
        posts: mpsc::UnboundedReceiver<(String, Value)>,
        asks: mpsc::UnboundedReceiver<Ask>,
        heard: &'static Heard,
    }

    impl Fake {
        /// `ses_2` is a subagent of `ses_1`; `pending` are its requests.
        async fn start(pending: Value) -> Fake {
            let call = |id: &str| json!({ "type": "tool", "id": id, "name": "shell", "state": { "status": "running", "input": { "command": format!("make {id}") } } });
            let pages = json!({
                "/api/session/active": { "ses_1": { "type": "running" }, "ses_2": { "type": "running" } },
                "/api/session/ses_1": { "id": "ses_1", "location": { "directory": "/w/pay" }, "time": { "busy": 1_797_987_600_000_i64 } },
                "/api/session/ses_2": { "id": "ses_2", "parentID": "ses_1", "location": { "directory": "/w/pay" }, "time": {} },
                "/api/session/ses_2/permission": pending,
                "/api/session/ses_2/message/msg_1": { "content": [{ "type": "text", "text": "" }, call("a"), call("b")] },
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (events, told) = mpsc::unbounded_channel::<Value>();
            let (post, posts) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                let mut told = Some(told);
                loop {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let mut req = vec![0; 8192];
                    let n = s.read(&mut req).await.unwrap();
                    let req = String::from_utf8_lossy(&req[..n]).into_owned();
                    assert!(req.contains("authorization: Basic b3BlbmNvZGU6cHc="));
                    let path = req.split(' ').nth(1).unwrap();
                    if path == "/api/event" {
                        let mut told = told.take().unwrap();
                        tokio::spawn(async move {
                            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
                            s.write_all(head.as_bytes()).await.unwrap();
                            while let Some(e) = told.recv().await {
                                let e = format!("data: {e}\n\n");
                                s.write_all(e.as_bytes()).await.unwrap();
                            }
                        });
                        continue;
                    }
                    if req.starts_with("POST") {
                        let (_, body) = req.split_once("\r\n\r\n").unwrap();
                        let body = serde_json::from_str(body).unwrap();
                        post.send((path.to_string(), body)).unwrap();
                    }
                    let (status, page) = match pages.get(path) {
                        Some(p) => (200, json!({ "data": p }).to_string()),
                        None if req.starts_with("POST") => (204, String::new()),
                        None => (404, "{}".into()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n",
                        page.len()
                    );
                    s.write_all((head + &page).as_bytes()).await.unwrap();
                }
            });
            let service = Service {
                url,
                pid: 7,
                password: Some("pw".into()),
                version: Some("2.6.7".into()),
            };
            let heard: &'static Heard = Box::leak(Box::default());
            heard.lock().unwrap().insert(7, BTreeMap::new());
            let (to, asks) = mpsc::unbounded_channel();
            let body = connect(&service).await.unwrap();
            tokio::spawn(Server::new(service, to, heard).listen(body));
            let fake = Fake {
                events,
                posts,
                asks,
                heard,
            };
            fake.tell("server.connected", json!({}));
            fake
        }

        fn tell(&self, kind: &str, data: Value) {
            let e = json!({ "id": "evt", "created": 1_797_987_700_000_i64, "type": kind, "data": data });
            self.events.send(e).unwrap();
        }

        fn replied(&self, id: &str, reply: &str) {
            let data = json!({ "sessionID": "ses_2", "requestID": id, "reply": reply });
            self.tell("permission.replied", data);
        }

        async fn ask(&mut self) -> Ask {
            let ask = timeout(CONNECT, self.asks.recv()).await;
            ask.expect("no card").unwrap()
        }

        /// What `ses_1` is at, once it is `state`.
        async fn at(&self, state: &str) -> Activity {
            let look = async {
                loop {
                    let a = self.heard.lock().unwrap()[&7]
                        .get("ses_1")
                        .map(Turn::activity);
                    if let Some(a) = a.filter(|a| a.state.as_deref() == Some(state)) {
                        return a;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            timeout(CONNECT, look).await.expect(state)
        }
    }

    fn pends(id: &str, call: &str) -> Value {
        json!({
            "id": id, "sessionID": "ses_2", "action": "shell", "resources": [format!("make {call}")],
            "source": { "type": "tool", "messageID": "msg_1", "id": call },
        })
    }

    #[tokio::test]
    async fn a_subagents_request_from_before_goes_to_its_session() {
        let mut f = Fake::start(json!([pends("per_1", "a")])).await;
        let ask = f.ask().await;
        assert_eq!((ask.session_id.as_str(), ask.about), ("ses_1", "command"));
        assert_eq!(ask.content.command.as_deref(), Some("make a"));
        assert_eq!(ask.id, ask_id("ses_2", "per_1"));
        // Nothing tells where the session was opened.
        assert!(ask.elsewhere);
        assert_eq!(f.at(STUCK).await.stuck_on.as_deref(), Some("other"));
        ask.answer.send(true).unwrap();
        let (path, body) = f.posts.recv().await.unwrap();
        assert_eq!(path, "/api/session/ses_2/permission/per_1/reply");
        assert_eq!(body, json!({ "decision": "once" }));
        f.replied("per_1", "once");
        assert_eq!(ask.over.await, Ok(Over::Heard));
        f.at(BUSY).await;
    }

    #[tokio::test]
    async fn the_first_answer_counts() {
        let mut f = Fake::start(json!([])).await;
        f.tell("permission.asked", pends("per_1", "a"));
        let ask = f.ask().await;
        f.replied("per_1", "always");
        assert_eq!(ask.over.await, Ok(Over::There(true)));
        // Too late: nothing is sent.
        let _ = ask.answer.send(false);
        // One a window answers by itself makes no card.
        f.tell("permission.asked", pends("per_2", "a"));
        f.replied("per_2", "once");
        f.tell("permission.asked", pends("per_3", "b"));
        let ask = f.ask().await;
        assert_eq!(ask.id, ask_id("ses_2", "per_3"));
        // The person answers there while the answer from here is on its way.
        ask.answer.send(true).unwrap();
        assert!(f.posts.recv().await.unwrap().0.contains("per_3"));
        f.replied("per_3", "reject");
        assert_eq!(ask.over.await, Ok(Over::There(false)));
        assert!(f.posts.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_no_ends_those_asked_next_to_it() {
        let mut f = Fake::start(json!([pends("per_1", "a"), pends("per_2", "b")])).await;
        let (one, two) = (f.ask().await, f.ask().await);
        one.answer.send(false).unwrap();
        let (path, body) = f.posts.recv().await.unwrap();
        assert!(path.contains("per_1"));
        assert_eq!(body, json!({ "decision": "reject", "message": REFUSED }));
        f.replied("per_1", "reject");
        f.replied("per_2", "reject");
        assert_eq!(one.over.await, Ok(Over::Heard));
        assert_eq!(two.over.await, Ok(Over::There(false)));
    }

    #[tokio::test]
    async fn an_interrupted_request_ends_without_an_answer() {
        let mut f = Fake::start(json!([pends("per_1", "a"), pends("per_2", "b")])).await;
        let (one, two) = (f.ask().await, f.ask().await);
        let call = json!({ "sessionID": "ses_2", "assistantMessageID": "msg_1", "id": "a" });
        f.tell("session.tool.failed", call);
        assert!(one.over.await.is_err());
        f.at(STUCK).await;
        let ended = json!({ "sessionID": "ses_2", "reason": "user" });
        f.tell("session.execution.interrupted", ended);
        assert!(two.over.await.is_err());
        f.at(BUSY).await;
        assert!(f.posts.try_recv().is_err());
        // So do all when the service stops.
        f.tell("permission.asked", pends("per_3", "a"));
        let ask = f.ask().await;
        drop(f.events);
        assert!(ask.over.await.is_err());
    }

    #[tokio::test]
    async fn a_question_waits_at_the_computer() {
        let mut f = Fake::start(json!([])).await;
        f.at(BUSY).await;
        f.tell(
            "form.created",
            json!({ "form": { "id": "frm_1", "sessionID": "ses_1" } }),
        );
        f.at(STUCK).await;
        f.tell(
            "form.replied",
            json!({ "id": "frm_1", "sessionID": "ses_1" }),
        );
        let of = |more: Value| {
            let mut call =
                json!({ "sessionID": "ses_1", "assistantMessageID": "msg_1", "id": "c" });
            call.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            call
        };
        f.tell("session.tool.input.started", of(json!({ "name": "shell" })));
        f.tell(
            "session.tool.called",
            of(json!({ "input": { "command": "make all" } })),
        );
        let doing = async {
            loop {
                if let Some(step) = f.at(BUSY).await.doing {
                    return step.text;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        assert_eq!(
            timeout(CONNECT, doing).await.unwrap().as_deref(),
            Some("make all")
        );
        assert!(f.asks.try_recv().is_err());
    }
}
