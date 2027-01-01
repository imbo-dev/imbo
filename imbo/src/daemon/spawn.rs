//! FLOW-SPAWN on the computer: the account's owner opens a new session here
//! from the App, the web or another computer. Off until it is turned on
//! here, with `imbo spawn on` or in the desktop App; the switch is kept on
//! this computer, so nothing the server sends can turn it on. In a folder
//! nobody has used, someone here has to allow it first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use imbo_proto::api::{AccountRef, MessageView, SpawnTool};
use imbo_proto::frames::{ClientFrame, SpawnOrder};
use imbo_proto::local::{FolderAsk, LocalResponse};
use imbo_proto::{ErrorCode, Problem};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;
use tracing::{info, warn};
use uuid::Uuid;

use super::sessions::{Key, Sessions};
use super::{D, folders};
use crate::adapters::models::Pick;
use crate::adapters::{self, Adapter, Folder, Quiet};
use crate::hc;
use crate::paths::{Config, Home, write_private};

/// A new session has this long to come online.
const ONLINE_WITHIN: Duration = Duration::from_secs(45);
/// Someone has this long to allow a folder.
const ALLOW_WITHIN: Duration = Duration::from_secs(3600);
/// The desktop App's request reaches the server and comes back within this.
const HERE_WITHIN: Duration = Duration::from_secs(120);
/// How the last ones went, told again after a reconnect in case the server
/// missed it.
const KEEP_DONE: usize = 20;
/// A longer first message doesn't fit on a command line.
const ON_COMMAND_LINE: usize = 100_000;
/// Said instead of one that can't be.
const NEXT: &str =
    "Your user's first message comes next, through Imbo. Until it is here, do only what Imbo asks.";

pub const OFF: &str = "Opening sessions is off on this computer.";

#[derive(Default)]
pub struct Spawns {
    going: HashMap<Uuid, Going>,
    done: VecDeque<(Uuid, ClientFrame)>,
    /// What the desktop App here said it is about to open.
    here: Vec<(String, Instant)>,
    /// First messages sessions were opened with, which the server still
    /// sends them.
    said: Vec<(Key, String)>,
}

#[derive(Default)]
struct Going {
    ask: Option<(FolderAsk, oneshot::Sender<Result<(), Fail>>)>,
    opens: Option<Opens>,
}

/// A session that is being opened, until it is known which one it is: the
/// server hears of it only then.
pub(super) struct Opens {
    tool: &'static str,
    folder: PathBuf,
    /// Those of the tool from before.
    before: HashSet<String>,
}

impl Opens {
    pub fn new(d: &D, tool: &'static str, folder: &Path) -> Self {
        Self {
            tool,
            folder: folder.into(),
            before: d.sessions.lock().unwrap().ids_of(tool),
        }
    }

    pub fn may_be(&self, sessions: &Sessions) -> Vec<Key> {
        sessions.new_in(self.tool, &self.folder, &self.before)
    }
}

/// A session `quiet` opened, on disk until something else here knows to
/// close it: a daemon that stops before that closes it when it is back.
pub(super) struct Opening(PathBuf);

#[derive(Serialize, Deserialize)]
struct HalfOpen {
    tool: String,
    folder: Folder,
    session: Option<String>,
}

impl Opening {
    fn note(&self, a: &dyn Adapter, folder: &Folder, session: Option<&str>) {
        let half = HalfOpen {
            tool: a.id().into(),
            folder: folder.clone(),
            session: session.map(String::from),
        };
        let _ = self.0.parent().map(std::fs::create_dir_all);
        if let Err(e) = write_private(&self.0, &serde_json::to_vec(&half).unwrap_or_default()) {
            warn!(error = %e, "couldn't save the session being opened");
        }
    }

    pub fn over(self) {
        let _ = std::fs::remove_file(self.0);
    }
}

fn openings(home: &Home) -> PathBuf {
    home.state().join("opening")
}

/// A new session without a terminal.
pub(super) async fn quiet(
    d: &D,
    a: &dyn Adapter,
    folder: &Folder,
    pick: Option<&Pick>,
) -> Result<(Quiet, Opening), String> {
    let key = Uuid::new_v4().to_string();
    let opening = Opening(openings(&d.home).join(format!("{key}.json")));
    opening.note(a, folder, None);
    match a.launch_quiet(folder, &key, pick).await {
        Ok(q) => {
            opening.note(a, folder, Some(&q.session_id));
            Ok((q, opening))
        }
        Err(e) => {
            opening.over();
            Err(e)
        }
    }
}

/// Close what the daemon before this one was opening when it stopped.
pub fn close_half_open(d: &D) {
    let left = std::fs::read_dir(openings(&d.home)).into_iter().flatten();
    for path in left.flatten().map(|e| e.path()) {
        let half: Option<HalfOpen> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        tokio::spawn(async move {
            if let Some((h, a)) = half.and_then(|h| adapters::get(&h.tool).map(|a| (h, a))) {
                let key = path.file_stem().unwrap_or_default().to_string_lossy();
                let session = match h.session {
                    Some(s) => Some(s),
                    None => a.half_open(&key).await,
                };
                if let Some(s) = session {
                    shut(a, &h.folder, &s).await;
                }
            }
            Opening(path).over();
        });
    }
}

pub(super) async fn shut(a: &dyn Adapter, folder: &Folder, session: &str) {
    for _ in 0..3 {
        match a.close(folder, session).await {
            Ok(()) => {
                info!(session, "session closed");
                break;
            }
            Err(e) => warn!(session, error = %e, "session not closed"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Why it failed: one of [`imbo_proto::api::SPAWN_FAILS`], and more about it.
struct Fail(&'static str, Option<String>);

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail("other", Some(e))
    }
}

impl Spawns {
    /// For `hello`.
    pub fn ids(&self) -> Vec<Uuid> {
        let done = self.done.iter().map(|(id, _)| *id);
        self.going.keys().copied().chain(done).collect()
    }

    pub fn asks(&self) -> Vec<FolderAsk> {
        let asks = self.going.values().filter_map(|g| g.ask.as_ref());
        let mut asks: Vec<_> = asks.map(|(a, _)| a.clone()).collect();
        asks.sort_by_key(|a| a.id);
        asks
    }

    /// Nobody may open anything here from elsewhere any more.
    pub fn drop_asks(&mut self) {
        for g in self.going.values_mut() {
            if let Some((_, tx)) = g.ask.take() {
                let _ = tx.send(Err(Fail("off", None)));
            }
        }
    }

    /// Sessions being opened that nobody can say yet for whom.
    pub fn unknown(&self, sessions: &Sessions) -> Vec<Key> {
        let opens = self.going.values().filter_map(|g| g.opens.as_ref());
        opens.flat_map(|o| o.may_be(sessions)).collect()
    }

    fn take_here(&mut self, client_msg_id: &str) -> bool {
        self.here.retain(|(_, at)| at.elapsed() < HERE_WITHIN);
        let at = self.here.iter().position(|(id, _)| id == client_msg_id);
        at.map(|i| self.here.remove(i)).is_some()
    }
}

/// Everything the server may have missed.
pub fn connected(d: &D) {
    let spawns = d.spawns.lock().unwrap();
    for (id, _) in spawns.going.iter().filter(|(_, g)| g.ask.is_some()) {
        d.send_frame(ClientFrame::Spawning {
            spawn_id: *id,
            asking: true,
        });
    }
    for (_, f) in &spawns.done {
        d.send_frame(f.clone());
    }
}

/// `LocalRequest::OpenHere`.
pub fn open_here(d: &D, client_msg_id: String) -> LocalResponse {
    let mut spawns = d.spawns.lock().unwrap();
    spawns.here.push((client_msg_id, Instant::now()));
    done()
}

/// `LocalRequest::AnswerFolder`.
pub fn answer_folder(d: &D, id: Uuid, allow: bool) -> LocalResponse {
    let mut spawns = d.spawns.lock().unwrap();
    let Some((ask, tx)) = spawns.going.get_mut(&id).and_then(|g| g.ask.take()) else {
        return LocalResponse::err(Problem::new(
            ErrorCode::RequestClosed,
            "Nobody waits for this any more.",
        ));
    };
    info!(folder = ask.path, allow, "answered for a folder");
    let _ = tx.send(if allow {
        Ok(())
    } else {
        Err(Fail("denied", None))
    });
    done()
}

/// The owner took it back.
pub fn stop(d: &D, id: Uuid) {
    if let Some(g) = d.spawns.lock().unwrap().going.get_mut(&id) {
        g.ask = None;
    }
}

/// `LocalRequest::AllowPhone`.
pub fn allow(d: &D, on: bool) -> LocalResponse {
    let account = d.creds().map(|c| c.account_id);
    if on && account.is_none() {
        return LocalResponse::err(Problem::new(
            ErrorCode::NotLoggedIn,
            "Sign in on this computer first.",
        ));
    }
    let saved = d.home.save_config(&Config {
        spawn_for: account.filter(|_| on),
        ..d.home.config()
    });
    if let Err(e) = saved {
        return LocalResponse::err(Problem::new(
            ErrorCode::Unavailable,
            format!("This couldn't be saved on this computer: {e:#}"),
        ));
    }
    if !on {
        d.spawns.lock().unwrap().drop_asks();
    }
    super::tools::tell(d);
    done()
}

fn done() -> LocalResponse {
    LocalResponse::ok(200, Value::Null, None)
}

/// Whether the owner of the account signed in here turned it on.
pub fn allowed(home: &Home) -> bool {
    home.credentials()
        .is_some_and(|c| home.config().spawn_for == Some(c.account_id))
}

/// Whether `key` was opened with this message.
pub fn is_said(d: &D, key: &Key, m: &MessageView) -> bool {
    let mut spawns = d.spawns.lock().unwrap();
    let first = |(k, body): &(Key, String)| k == key && m.from_me && *body == m.body;
    let at = spawns.said.iter().position(first);
    at.map(|i| spawns.said.remove(i)).is_some()
}

/// Tools new sessions can be opened of on this computer: connected ones, as a
/// session of any other never tells Imbo it has opened.
pub fn opens(home: &Home) -> Vec<SpawnTool> {
    let terminals = hc::find().is_some();
    let connected = home.tools();
    let found = adapters::all().iter().filter(|a| {
        a.opens()
            && connected.iter().any(|t| t == a.id())
            && (terminals || a.opens_quietly())
            && matches!(a.find(), adapters::Install::Found(_))
    });
    let one = |a: &&dyn Adapter| SpawnTool {
        tool: a.id().into(),
        name: a.name().into(),
        models: a.picks(),
        bypass: a.opens_free(),
    };
    found.map(one).collect()
}

/// Those that may be opened from elsewhere; empty while it is off.
pub fn offer(home: &Home) -> Vec<SpawnTool> {
    if allowed(home) { opens(home) } else { vec![] }
}

/// Tools besides Claude Code whose closed sessions the owner can open again
/// here; empty while it is off.
pub fn wakes(home: &Home) -> Vec<String> {
    let codex = &adapters::codex::CODEX;
    if allowed(home) && codex.opens() && matches!(codex.find(), adapters::Install::Found(_)) {
        vec![codex.id().into()]
    } else {
        vec![]
    }
}

pub fn log_path(home: &Home) -> std::path::PathBuf {
    home.logs().join("spawn.log")
}

pub fn begin(d: D, o: SpawnOrder) {
    let mut spawns = d.spawns.lock().unwrap();
    spawns.going.insert(o.spawn_id, Going::default());
    let here = spawns.take_here(&o.client_msg_id);
    drop(spawns);
    tokio::spawn(async move {
        let mut at = None;
        let done = open(&d, &o, here, &mut at).await;
        let result = match &done {
            Ok((session, attach)) => format!("opened {session} ({attach})"),
            Err(Fail(why, more)) => format!("{why}: {}", more.as_deref().unwrap_or("-")),
        };
        info!(spawn_id = %o.spawn_id, result, "spawn");
        let line = format!(
            "{}  {}  {}  {}  {result}\n",
            chrono::Utc::now().format("%FT%TZ"),
            o.by,
            o.tool,
            at.as_deref().unwrap_or(Path::new("-")).display(),
        );
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path(&d.home))
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = log {
            warn!(error = %e, "spawn.log");
        }
        let (session_id, attach, reason, error) = match done {
            Ok((s, a)) => (Some(s), Some(a), None, None),
            Err(Fail(why, more)) => (None, None, Some(why.to_string()), more),
        };
        if let Some(s) = &session_id {
            let key = (o.tool.clone(), s.clone());
            let mut sessions = d.sessions.lock().unwrap();
            sessions.opened_for(&key, o.spawn_id, first_words(&o.body));
        }
        let frame = ClientFrame::Spawned {
            spawn_id: o.spawn_id,
            session_id,
            attach,
            reason,
            error,
        };
        {
            let mut spawns = d.spawns.lock().unwrap();
            spawns.going.remove(&o.spawn_id);
            spawns.done.push_back((o.spawn_id, frame.clone()));
            if spawns.done.len() > KEEP_DONE {
                spawns.done.pop_front();
            }
        }
        // The server looks the session up by this presence.
        d.flush_presence();
        d.send_frame(frame);
    });
}

/// The first short phrase of what was said, as the clients call a session
/// that isn't open yet (RULE-CHANNEL-011).
fn first_words(said: &str) -> String {
    let said = said.replace(['*', '`'], "");
    let marks = |c: char| c.is_whitespace() || matches!(c, '#' | '>' | '-');
    let mut lines = said.lines().map(|l| l.trim_start_matches(marks).trim_end());
    let line = lines.find(|l| !l.is_empty()).unwrap_or_default();
    let ends = |(at, c): &(usize, char)| match c {
        '，' | '。' | '？' | '！' | '；' => true,
        ',' | '.' | '?' | '!' => !line[at + 1..].starts_with(|c: char| !c.is_whitespace()),
        _ => false,
    };
    let end = line.char_indices().find(ends).map_or(line.len(), |e| e.0);
    let first = match line[..end].trim() {
        "" => line,
        first => first,
    };
    let mut wide = 0;
    let over = first.char_indices().find(|(_, c)| {
        wide += if *c <= '\u{24f}' { 1 } else { 2 };
        wide > 32
    });
    let Some((at, next)) = over else {
        return first.into();
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let name = &first[..at];
    let cut = name.ends_with(word) && word(next);
    let whole = name.rfind(' ').filter(|_| cut).map(|at| &name[..at]);
    whole.unwrap_or(name).trim_end().into()
}

/// The new session and the command that joins it in a terminal. `at` is the
/// folder, once it is settled.
async fn open(
    d: &D,
    o: &SpawnOrder,
    here: bool,
    at: &mut Option<PathBuf>,
) -> Result<(String, String), Fail> {
    if !here && !allowed(&d.home) {
        return Err(Fail("off", None));
    }
    let a = adapters::get(&o.tool)
        .filter(|a| a.opens() && matches!(a.find(), adapters::Install::Found(_)))
        .ok_or(Fail("tool", None))?;
    let none = Fail("folder", None);
    let (path, made) = match (&o.folder, &o.project) {
        (Some(f), _) => (adapters::openable(folders::written(f)).ok_or(none)?, false),
        (_, Some(key)) => (folders::of_project(d, key).ok_or(none)?, false),
        _ => (folders::make(d).map_err(|e| e.to_string())?, true),
    };
    *at = Some(path.clone());
    if !here && !made && !folders::is_used(&folders::used(d), &path) {
        ask(d, o, &path).await?;
    }
    let opened = opened(d, o, a, &path).await;
    if made && opened.is_err() {
        // Only while there is nothing in it.
        let _ = std::fs::remove_dir(&path);
    }
    opened
}

/// Wait for someone here to allow it.
async fn ask(d: &D, o: &SpawnOrder, path: &Path) -> Result<(), Fail> {
    let (tx, rx) = oneshot::channel();
    let ask = FolderAsk {
        id: o.spawn_id,
        path: crate::paths::tilde(path),
        tool: o.tool.clone(),
        by: o.by.clone(),
        from: o.from.clone(),
        first: o.body.clone(),
    };
    let asking = |asking| {
        d.send_frame(ClientFrame::Spawning {
            spawn_id: o.spawn_id,
            asking,
        })
    };
    if let Some(g) = d.spawns.lock().unwrap().going.get_mut(&o.spawn_id) {
        g.ask = Some((ask, tx));
    }
    asking(true);
    let said = tokio::time::timeout(ALLOW_WITHIN, rx).await;
    stop(d, o.spawn_id);
    match said {
        Ok(Ok(said)) => said?,
        Ok(Err(_)) => return Err(Fail("canceled", None)),
        Err(_) => return Err(Fail("unanswered", None)),
    }
    asking(false);
    Ok(())
}

async fn opened(
    d: &D,
    o: &SpawnOrder,
    a: &'static dyn Adapter,
    path: &Path,
) -> Result<(String, String), Fail> {
    let folder = a.trust(path).await?;
    let pick = super::models::picked(a, &folder, &o.pick).await;
    let pick = pick.map_err(|no| match no.0 {
        "gone" => Fail("model", None),
        // What it has may still be the same: it couldn't be asked.
        _ => Fail("other", Some(no.said())),
    })?;
    let opens = Opens::new(d, a.id(), path);
    if let Some(g) = d.spawns.lock().unwrap().going.get_mut(&o.spawn_id) {
        g.opens = Some(opens);
    }
    if hc::find().is_none() {
        let (q, opening) = quiet(d, a, &folder, pick.as_ref()).await?;
        let session = online(d, a, &q.session_id).await;
        if session.is_none() {
            let _ = a.close(&folder, &q.session_id).await;
        }
        opening.over();
        let session = session.ok_or(Fail("slow", None))?;
        free(d, o, a, &session);
        return Ok((session, q.attach));
    }
    let name = format!("imbo-{}", &o.spawn_id.simple().to_string()[24..]);
    let whole = !o.files && o.body.len() < ON_COMMAND_LINE;
    let first = match d.creds() {
        Some(c) if whole => {
            let owner = AccountRef {
                id: c.account_id,
                name: c.name,
            };
            crate::render::first(owner, &o.by, &o.body)
        }
        _ => NEXT.into(),
    };
    let launch = a.launch(&folder, &first, pick.as_ref(), o.bypass);
    let launch = launch.ok_or(Fail("tool", None))?;
    // Its first turn may ask before anyone has seen the session.
    if let Some(id) = &launch.session_id {
        free(d, o, a, id);
    }
    let since = chrono::Utc::now().timestamp_millis() as u64;
    let t = hc::run(&launch.argv, &folder.path.to_string_lossy(), &name).await?;
    match in_terminal(d, a, &folder, launch.session_id.clone(), since, &t).await {
        Ok(session) => {
            remember_terminal(&d.home, &session, &t);
            free(d, o, a, &session);
            if launch.said && whole {
                let key = (a.id().to_string(), session.clone());
                d.spawns.lock().unwrap().said.push((key, o.body.clone()));
            }
            Ok((session, format!("hc attach {}", t.name)))
        }
        Err(e) => {
            hc::kill(&t.address).await;
            // With a background service, it may go on without its window.
            if let Some(id) = &launch.session_id {
                let _ = a.close(&folder, id).await;
            }
            Err(e)
        }
    }
}

/// The new session needn't ask first, if its owner wanted it so.
fn free(d: &D, o: &SpawnOrder, a: &dyn Adapter, session: &str) {
    let key = (a.id().to_string(), session.to_string());
    if o.bypass
        && !a.opened_free(session)
        && !super::controls::bypasses(d, &key)
        && let Err(e) = super::controls::bypass(d, &key, true)
    {
        warn!(%session, "{e}");
    }
}

/// The terminal each session was opened in, one `<session id> <address>`
/// line each.
fn terminals(home: &Home) -> PathBuf {
    home.state().join("terminals")
}

fn remember_terminal(home: &Home, session: &str, t: &hc::Terminal) {
    let known = std::fs::read_to_string(terminals(home)).unwrap_or_default();
    let line = format!("{known}{session} {}\n", t.address);
    if let Err(e) = std::fs::write(terminals(home), line) {
        warn!(error = %e, "terminals");
    }
}

/// The terminal Imbo opened `session` in, if it did.
pub fn terminal(home: &Home, session: &str) -> Option<String> {
    let known = std::fs::read_to_string(terminals(home)).ok()?;
    let mut lines = known.lines().filter_map(|l| l.split_once(' '));
    let (_, address) = lines.find(|(s, _)| *s == session)?;
    Some(address.into())
}

/// Wait for the session in `t`; an answer the tool waits for at the
/// computer, or its end, is an error with what the screen says.
async fn in_terminal(
    d: &D,
    a: &'static dyn Adapter,
    folder: &Folder,
    mut session: Option<String>,
    since: u64,
    t: &hc::Terminal,
) -> Result<String, Fail> {
    let deadline = tokio::time::Instant::now() + ONLINE_WITHIN;
    let mut blocked = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if session.is_none() {
            session = a.launched(folder, since, t.pid).await;
        }
        if let Some(s) = session.as_deref().and_then(|s| known(d, a, s)) {
            return Ok(s);
        }
        let why = match hc::state(t).await? {
            hc::State::Ended => "ended",
            hc::State::Blocked if blocked == 4 => "stuck",
            hc::State::Blocked => {
                // Its first turn may ask for something before the session
                // has been seen here.
                d.presence_dirty.notify_one();
                blocked += 1;
                continue;
            }
            hc::State::Running if tokio::time::Instant::now() > deadline => "slow",
            hc::State::Running => continue,
        };
        return Err(Fail(why, Some(hc::screen(t).await)));
    }
}

/// The online session of `a` whose ID is or starts with `id`.
fn known(d: &D, a: &'static dyn Adapter, id: &str) -> Option<String> {
    let s = d.sessions.lock().unwrap();
    s.map
        .values()
        .find(|e| e.online && e.tool == a.id() && e.session_id.starts_with(id))
        .map(|e| e.session_id.clone())
}

pub(super) async fn online(d: &D, a: &'static dyn Adapter, id: &str) -> Option<String> {
    let deadline = tokio::time::Instant::now() + ONLINE_WITHIN;
    while tokio::time::Instant::now() < deadline {
        if let Some(s) = known(d, a, id) {
            return Some(s);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::first_words;

    #[test]
    fn a_session_is_called_by_the_first_short_phrase_said_to_it() {
        for (said, name) in [
            ("登录页改一下，按钮太小", "登录页改一下"),
            ("把版本升到 2.0.1 再发", "把版本升到 2.0.1 再发"),
            ("Fix the login page, then ship it", "Fix the login page"),
            ("修复：支付回调重试", "修复：支付回调重试"),
            (
                "Look into why the build keeps failing",
                "Look into why the build keeps",
            ),
            ("迁移 migration_0042_add_index_on_orders", "迁移"),
            ("\n## **先停写**，再迁移", "先停写"),
            ("？这是什么", "？这是什么"),
            ("", ""),
        ] {
            assert_eq!(first_words(said), name);
        }
    }
}
