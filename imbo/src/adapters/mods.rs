//! FLOW-MODEL for tools whose plugins run inside the window: only the
//! plugin can change what the window runs on, and it can't be called from
//! outside. So it starts a helper of ours, `imbo hook <tool> attend`, which
//! holds a connection to the daemon and prints what the daemon wants of the
//! window; the plugin does that and says how it went with `imbo hook <tool>
//! runs-on`.
//!
//! The tool also writes a change to its settings, for new sessions. The
//! plugin has us note them before, with `imbo hook <tool> keep`, and put them
//! back after, with `put-back`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use imbo_proto::api::{DoneResponse, Model, ModelOffer};
use imbo_proto::local::{Errand, LocalRequest, RunsOn};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::models::{NoModel, Pick, claude_name};
use super::{as_json, complaint, read_text, write_json, write_text};
use crate::local::Local;
use crate::paths::{Home, exe, tilde};
use crate::procs::{alive, my_parent};
use crate::service::answered;

/// The helper looks this often whether its window is still there, and for a
/// daemon that went away.
const LOOK: Duration = Duration::from_secs(3);

const LISTS_WITHIN: Duration = Duration::from_secs(15);
const SETS_WITHIN: Duration = Duration::from_secs(10);
const SAYS_WITHIN: Duration = Duration::from_secs(2);
const COMPACTS_WITHIN: Duration = Duration::from_secs(600);

/// How long a list is good for; what there is changes with an update or a
/// new sign-in.
pub const LISTED_FOR: Duration = Duration::from_secs(300);

/// One of the models a window could go on with.
#[derive(Debug, Clone)]
pub struct Choice {
    pub offer: ModelOffer,
    /// What the plugin sets it by.
    pub value: String,
    /// What else a window calls it.
    pub also: Vec<String>,
}

/// The windows of one tool, by its process.
pub struct Mods {
    /// Makes out what the tool lists.
    read: fn(Value) -> Vec<Choice>,
    windows: Mutex<BTreeMap<u32, Window>>,
    asked: Mutex<BTreeMap<Uuid, (u32, oneshot::Sender<RunsOn>)>>,
}

#[derive(Default)]
struct Window {
    helper: Option<(u64, mpsc::UnboundedSender<Errand>)>,
    /// The model's ID and how hard it thinks, as the plugin said last.
    on: Option<(String, Option<String>)>,
    /// Its plugin takes an [`Errand::Compact`].
    compacts: bool,
    /// What was listed last, also when it is no longer good enough to offer.
    choices: Vec<Choice>,
    listed: Option<Instant>,
}

impl Window {
    fn choice(&self, id: &str) -> Option<&Choice> {
        let same = self.choices.iter().find(|c| c.offer.id == id);
        same.or_else(|| {
            let mut all = self.choices.iter();
            all.find(|c| c.also.iter().any(|a| a == id))
        })
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Changes nothing, and is answered like any change.
fn say(id: Uuid) -> Errand {
    Errand::Set {
        id,
        model: None,
        effort: None,
    }
}

impl Mods {
    pub const fn new(read: fn(Value) -> Vec<Choice>) -> Self {
        Self {
            read,
            windows: Mutex::new(BTreeMap::new()),
            asked: Mutex::new(BTreeMap::new()),
        }
    }

    /// A helper came to window `pid`; what it is wanted for comes out, first
    /// that its plugin says what the window runs on. One that was there
    /// before leaves.
    pub fn attend(&self, pid: u32) -> (u64, mpsc::UnboundedReceiver<Errand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(say(Uuid::new_v4()));
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut map = self.windows.lock().unwrap();
        map.retain(|p, _| *p == pid || alive(*p));
        let old = map.entry(pid).or_default().helper.replace((id, tx));
        if let Some((_, old)) = old {
            let _ = old.send(Errand::Leave);
        }
        (id, rx)
    }

    /// Nobody answers what the helper was still asked.
    pub fn left(&self, pid: u32, id: u64) {
        let mut map = self.windows.lock().unwrap();
        if let Some(w) = map.get_mut(&pid)
            && w.helper.as_ref().is_some_and(|(h, _)| *h == id)
        {
            w.helper = None;
            self.asked.lock().unwrap().retain(|_, (p, _)| *p != pid);
        }
    }

    pub fn attended(&self, pid: u32) -> bool {
        let map = self.windows.lock().unwrap();
        map.get(&pid).is_some_and(|w| w.helper.is_some())
    }

    /// The window's plugin or helper says what it runs on, or how an errand
    /// went.
    pub fn says(&self, pid: u32, says: RunsOn) {
        if says.compacts {
            let mut map = self.windows.lock().unwrap();
            map.entry(pid).or_default().compacts = true;
        }
        if let Some(model) = &says.model {
            let on = (model.clone(), says.effort.clone());
            self.windows.lock().unwrap().entry(pid).or_default().on = Some(on);
        }
        let asked = says
            .id
            .and_then(|id| self.asked.lock().unwrap().remove(&id));
        if let Some((_, tx)) = asked {
            let _ = tx.send(says);
        }
    }

    /// What a window goes on with.
    pub fn model(&self, pid: u32) -> Option<Model> {
        let map = self.windows.lock().unwrap();
        let w = map.get(&pid)?;
        let (id, effort) = w.on.clone()?;
        Some(match w.choice(&id).map(|c| &c.offer) {
            Some(m) => Model {
                // It keeps one it had for the next model that takes it.
                effort: effort.filter(|_| !m.efforts.is_empty()),
                id: Some(m.id.clone()),
                name: Some(m.name.clone()),
                fixed: None,
            },
            None => Model {
                name: claude_name(&id),
                id: Some(id),
                effort,
                fixed: None,
            },
        })
    }

    /// What a window could go on with. The person may have changed it there
    /// since its plugin last said, so that is asked along with it.
    pub async fn models(&self, pid: u32) -> Result<Vec<ModelOffer>, NoModel> {
        let listed = {
            let map = self.windows.lock().unwrap();
            map.get(&pid).and_then(|w| w.listed)
        };
        let list = async {
            if listed.is_some_and(|at| at.elapsed() < LISTED_FOR) {
                return Ok(());
            }
            let says = self
                .ask(pid, |id| Errand::List { id }, LISTS_WITHIN)
                .await?;
            let choices = (self.read)(says.offers.unwrap_or_default());
            let mut map = self.windows.lock().unwrap();
            let w = map.entry(pid).or_default();
            (w.choices, w.listed) = (choices, Some(Instant::now()));
            Ok(())
        };
        let (listed, _) = tokio::join!(list, self.ask(pid, say, SAYS_WITHIN));
        listed?;
        let map = self.windows.lock().unwrap();
        let choices = map.get(&pid).into_iter().flat_map(|w| &w.choices);
        Ok(choices.map(|c| c.offer.clone()).collect())
    }

    /// Whether what it is at now still ends on what it had.
    pub async fn set(&self, pid: u32, pick: &Pick) -> Result<bool, NoModel> {
        let value = {
            let map = self.windows.lock().unwrap();
            let w = map.get(&pid).ok_or(NoModel("closed", None))?;
            let to = w.choice(&pick.model.id).ok_or(NoModel("gone", None))?;
            let on = w.on.as_ref().and_then(|(id, _)| w.choice(id));
            let other = on.is_none_or(|on| on.offer.id != to.offer.id);
            other.then(|| to.value.clone())
        };
        let errand = |id| Errand::Set {
            id,
            model: value,
            effort: pick.effort.clone(),
        };
        Ok(self.ask(pid, errand, SETS_WITHIN).await?.later)
    }

    pub fn compacts(&self, pid: u32) -> bool {
        let map = self.windows.lock().unwrap();
        map.get(&pid)
            .is_some_and(|w| w.compacts && w.helper.is_some())
    }

    pub async fn compact(&self, pid: u32) -> Result<(), DoneResponse> {
        let errand = |id| Errand::Compact { id };
        match self.ask(pid, errand, COMPACTS_WITHIN).await {
            Ok(says) if says.later => Err(DoneResponse::no("busy", None)),
            Ok(_) => Ok(()),
            Err(e) => Err(DoneResponse::no(e.0, e.1)),
        }
    }

    async fn ask(
        &self,
        pid: u32,
        errand: impl FnOnce(Uuid) -> Errand,
        within: Duration,
    ) -> Result<RunsOn, NoModel> {
        let (id, (tx, rx)) = (Uuid::new_v4(), oneshot::channel());
        self.asked.lock().unwrap().insert(id, (pid, tx));
        let sent = {
            let map = self.windows.lock().unwrap();
            let helper = map.get(&pid).and_then(|w| w.helper.as_ref());
            helper.is_some_and(|(_, h)| h.send(errand(id)).is_ok())
        };
        let answer = match sent {
            true => tokio::time::timeout(within, rx).await.ok(),
            false => None,
        };
        self.asked.lock().unwrap().remove(&id);
        let says = answer.and_then(Result::ok).ok_or(NoModel("silent", None))?;
        match says.error {
            Some(e) => Err(NoModel("refused", Some(e))),
            None => Ok(says),
        }
    }
}

/// The models `cmd`, the tool's own program, answers `ask` with, in `field`.
/// That starts no session and asks no model.
pub fn listed(mut cmd: Command, ask: &str, field: &str) -> Result<Value, NoModel> {
    let ask = json!({
        "type": "control_request",
        "request_id": "models",
        "request": { "subtype": ask }
    });
    cmd.args(["-p", "--verbose", "--input-format", "stream-json"])
        .args(["--output-format", "stream-json"])
        .env("DISABLE_AUTOUPDATER", "1");
    let is_answer = |line: &str| {
        let v: Value = serde_json::from_str(line).ok()?;
        (v["type"] == "control_response").then_some(v)
    };
    let ask = format!("{ask}\n");
    let mut said = match answered(cmd, ask.as_bytes(), LISTS_WITHIN, is_answer) {
        Ok(Ok(mut answer)) => answer["response"].take(),
        Ok(Err(out)) => return Err(NoModel::other(complaint(&out))),
        Err(e) if e.kind() == ErrorKind::TimedOut => return Err(NoModel("silent", None)),
        Err(e) => return Err(NoModel::other(e.to_string())),
    };
    match said["response"][field].take() {
        models @ Value::Array(_) => Ok(models),
        _ => {
            let why = said["error"].as_str().unwrap_or("It lists no models.");
            Err(NoModel::other(why))
        }
    }
}

/// Writes at `dir` what a tool installs Imbo's plugin from: a marketplace
/// with nothing else in it. `plugin` writes the plugin at the folder it is
/// given.
pub fn marketplace(
    home: &Home,
    dir: &Path,
    plugin: impl FnOnce(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join(".claude-plugin"))?;
    let market = json!({
        "name": marketplace_name(home),
        "owner": { "name": "Imbo" },
        "plugins": [ {
            "name": "imbo",
            "source": "./plugin",
            "description": ABOUT,
            "version": crate::VERSION
        } ]
    });
    std::fs::write(
        dir.join(".claude-plugin/marketplace.json"),
        serde_json::to_string_pretty(&market)?,
    )?;
    plugin(&dir.join("plugin"))
}

const ABOUT: &str = "Messages between agent sessions, across people and computers.";

/// Writes the plugin's manifest at `root`, with a folder for its hooks.
pub fn manifest(root: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(root.join(".claude-plugin"))?;
    std::fs::create_dir_all(root.join("hooks"))?;
    let manifest = json!({
        "name": "imbo",
        "version": crate::VERSION,
        "description": ABOUT,
        "author": { "name": "Imbo" },
        "homepage": "https://imbo.dev",
        "license": "Apache-2.0"
    });
    std::fs::write(
        root.join(".claude-plugin/plugin.json"),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    Ok(())
}

pub fn marketplace_name(home: &Home) -> String {
    if home.is_primary() {
        "imbo".into()
    } else {
        home.label().replace("dev.imbo.daemon.", "imbo-")
    }
}

/// The plugin's module for `tool`.
pub fn module(home: &Home, tool: &str) -> String {
    let argv = json!([exe(), "hook", tool]).to_string();
    let to = match home.is_primary() {
        true => String::new(),
        false => format!(",{}", json!(format!("IMBO_HOME={}", home.dir.display()))),
    };
    let argv = format!("{},event{to}]", &argv[..argv.len() - 1]);
    include_str!("mods.ts").replace("__IMBO__", &argv)
}

/// A tool whose windows have the plugin, for what that starts itself.
pub struct Ours {
    pub tool: &'static str,
    /// Asks the tool what models there are. That works out in the helper: it
    /// has the window's environment, sign-in and all.
    pub list: fn() -> Result<Value, String>,
    /// The settings a change is written to as well.
    pub settings: fn() -> PathBuf,
    /// What a change is there.
    pub kept: &'static [&'static str],
}

/// What the plugin starts itself, so the window is its parent.
pub const EVENTS: [&str; 4] = ["attend", "runs-on", "keep", "put-back"];

/// A window keeps the plugin it opened with: what these take and print has to
/// stay good for the ones before.
pub async fn hook(ours: &Ours, event: &str, input: &Value) -> Option<String> {
    let window = my_parent();
    let turn = Turn {
        file: Home::resolve()
            .state()
            .join(format!("{}-settings", ours.tool)),
        window,
    };
    let answer = match event {
        "attend" => {
            attend(ours.tool, window, ours.list).await;
            return None;
        }
        "runs-on" => {
            runs_on(ours.tool, window, input).await;
            return None;
        }
        "keep" => keep(&turn, &(ours.settings)()),
        "put-back" => match input["was"].as_str() {
            Some(was) => put_back(&turn, &(ours.settings)(), ours.kept, was),
            None => Err("Imbo didn't note the settings before.".into()),
        },
        _ => return None,
    };
    Some(answer.unwrap_or_else(|e| json!({ "error": e })).to_string())
}

/// One window at a time changes a tool's settings and puts them back: another
/// would take what is there meanwhile for what its person has.
struct Turn {
    /// Says whose turn it is while it is somebody's.
    file: PathBuf,
    window: u32,
}

impl Turn {
    /// Much longer than a change takes: one that didn't end is over by then.
    const LASTS: Duration = Duration::from_secs(5);
    const COMES_WITHIN: Duration = Duration::from_secs(8);

    /// Whether it was this window's already.
    fn take(&self) -> Result<bool, String> {
        let since = Instant::now();
        while since.elapsed() < Self::COMES_WITHIN {
            match File::create_new(&self.file) {
                Ok(mut f) => {
                    let said = write!(f, "{}", self.window);
                    return said.map(|()| false).map_err(|e| e.to_string());
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                // So says Windows while the one before is being deleted.
                Err(e) if cfg!(windows) && e.kind() == ErrorKind::PermissionDenied => {}
                Err(e) => return Err(e.to_string()),
            }
            let whose = self.whose();
            let at = self.file.metadata().and_then(|m| m.modified());
            if at.is_ok_and(|at| at.elapsed().is_ok_and(|e| e > Self::LASTS))
                || whose.is_some_and(|w| !alive(w))
            {
                let _ = std::fs::remove_file(&self.file);
            } else if whose == Some(self.window) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("Other sessions are being changed; try again.".into())
    }

    fn whose(&self) -> Option<u32> {
        read_text(&self.file).ok()?.parse().ok()
    }

    fn leave(&self) {
        if self.whose() == Some(self.window) {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// The settings word for word, to be put back, and nobody else changes them
/// until then. Only `{}` when it was this window's turn already: there may be
/// a change of its own in them by now.
fn keep(turn: &Turn, settings: &Path) -> Result<Value, String> {
    if turn.take()? {
        return Ok(json!({}));
    }
    read_whole(settings)
        .map(|(was, _)| json!({ "was": was }))
        .inspect_err(|_| turn.leave())
}

fn put_back(turn: &Turn, settings: &Path, kept: &[&str], was: &str) -> Result<Value, String> {
    // They go back whether its turn came or not.
    let _ = turn.take();
    let done = restore(settings, kept, was);
    turn.leave();
    done.map(|()| json!({}))
}

/// What is `kept` there goes back to what it `was`; the rest may have been
/// changed by somebody else since.
fn restore(settings: &Path, kept: &[&str], was: &str) -> Result<(), String> {
    let old = as_json(was)?;
    let (_, mut now) = read_whole(settings)?;
    let moved: Vec<_> = kept.iter().filter(|k| now.get(k) != old.get(k)).collect();
    if moved.is_empty() {
        return Ok(());
    }
    let map = now.as_object_mut().expect("as_json returns an object");
    for k in moved {
        match old.get(k) {
            Some(v) => map.insert(k.to_string(), v.clone()),
            None => map.shift_remove(*k),
        };
    }
    if now != old {
        write_json(settings, &now)
    } else if was.trim().is_empty() {
        write_text(settings, "{}\n")
    } else {
        write_text(settings, was)
    }
}

/// A tool's settings. One may be emptied right before it is written.
fn read_whole(settings: &Path) -> Result<(String, Value), String> {
    let mut tries = 0;
    loop {
        let text = read_text(settings);
        let read = text.and_then(|t| Ok((as_json(&t)?, t)));
        tries += 1;
        match read {
            Ok((v, text)) if tries == 5 || !text.trim().is_empty() || !settings.exists() => {
                return Ok((text, v));
            }
            Err(e) if tries == 5 => return Err(format!("{}: {e}", tilde(settings))),
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// `imbo hook <tool> attend`, as long as its window is open.
async fn attend(tool: &str, pid: u32, list: fn() -> Result<Value, String>) {
    let local = Local::new();
    let req = LocalRequest::Attend {
        tool: tool.into(),
        pid,
    };
    let mut hello = serde_json::to_vec(&req).unwrap_or_default();
    hello.push(b'\n');
    while alive(pid) {
        let Some(stream) = local.connect().await else {
            tokio::time::sleep(LOOK).await;
            continue;
        };
        let (r, mut w) = stream.into_split();
        let mut lines = BufReader::new(r).lines();
        let (tx, mut listed) = mpsc::unbounded_channel::<RunsOn>();
        if w.write_all(&hello).await.is_ok() {
            loop {
                let line = tokio::select! {
                    line = lines.next_line() => match line {
                        Ok(Some(line)) => line,
                        // The daemon stopped, as in an upgrade.
                        _ => break,
                    },
                    Some(says) = listed.recv() => {
                        let mut out = serde_json::to_vec(&says).unwrap_or_default();
                        out.push(b'\n');
                        if w.write_all(&out).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    _ = tokio::time::sleep(LOOK) => match alive(pid) {
                        true => continue,
                        false => return,
                    },
                };
                match serde_json::from_str(&line) {
                    Ok(Errand::Leave) => return,
                    Ok(Errand::List { id }) => {
                        let tx = tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let (offers, error) = match list() {
                                Ok(v) => (Some(v), None),
                                Err(e) => (None, Some(e)),
                            };
                            let _ = tx.send(RunsOn {
                                id: Some(id),
                                offers,
                                error,
                                ..Default::default()
                            });
                        });
                    }
                    // The plugin's to do.
                    _ => {
                        let mut out = std::io::stdout();
                        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// `imbo hook <tool> runs-on`: pass on what the plugin wrote to stdin.
async fn runs_on(tool: &str, pid: u32, says: &Value) {
    let Ok(says) = serde_json::from_value(says.clone()) else {
        return;
    };
    let req = LocalRequest::RunsOn {
        tool: tool.into(),
        pid,
        says,
    };
    let _ = Local::new().send(&req).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(id: Option<Uuid>, model: &str) -> RunsOn {
        RunsOn {
            id,
            model: Some(model.into()),
            effort: Some("high".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn an_errand_is_answered_by_the_window_it_went_to() {
        static M: Mods = Mods::new(|_| vec![]);
        let me = std::process::id();
        let soon = Duration::from_millis(200);
        let list = |id| Errand::List { id };
        // Nobody is there yet.
        assert_eq!(M.ask(me, list, soon).await, Err(NoModel("silent", None)));
        let (_, mut rx) = M.attend(me);
        assert!(M.attended(me));
        // First it hears what the window runs on.
        assert!(matches!(
            rx.recv().await,
            Some(Errand::Set {
                model: None,
                effort: None,
                ..
            })
        ));
        let asked = tokio::spawn(M.ask(me, list, soon));
        let Some(Errand::List { id }) = rx.recv().await else {
            panic!()
        };
        M.says(me, says(None, "a"));
        let on = |id: &str| Some((Some(id.to_string()), Some("high".to_string())));
        let now = || M.model(me).map(|m| (m.id, m.effort));
        assert_eq!(now(), on("a"));
        M.says(me, says(Some(id), "b"));
        assert_eq!(asked.await.unwrap().unwrap().model.as_deref(), Some("b"));
        assert_eq!(now(), on("b"));
    }

    #[tokio::test]
    async fn a_helper_that_leaves_leaves_no_one_waiting() {
        static M: Mods = Mods::new(|_| vec![]);
        let me = std::process::id();
        let (first, mut rx) = M.attend(me);
        let (second, mut again) = M.attend(me);
        let _ = (rx.recv().await, again.recv().await);
        assert!(matches!(rx.recv().await, Some(Errand::Leave)));
        // The first one is gone for good, which takes nothing from the second.
        M.left(me, first);
        assert!(M.attended(me));
        let since = std::time::Instant::now();
        let list = |id| Errand::List { id };
        let asked = tokio::spawn(M.ask(me, list, Duration::from_secs(30)));
        assert!(matches!(again.recv().await, Some(Errand::List { .. })));
        M.left(me, second);
        assert_eq!(asked.await.unwrap(), Err(NoModel("silent", None)));
        assert!(since.elapsed() < Duration::from_secs(5) && !M.attended(me));
    }

    #[tokio::test]
    async fn the_tool_says_no() {
        static M: Mods = Mods::new(|_| vec![]);
        let me = std::process::id();
        let (_, mut rx) = M.attend(me);
        let _ = rx.recv().await;
        let set = |id| Errand::Set {
            id,
            model: Some("x".into()),
            effort: None,
        };
        let asked = tokio::spawn(M.ask(me, set, Duration::from_secs(5)));
        let Some(Errand::Set { id, .. }) = rx.recv().await else {
            panic!()
        };
        let no = RunsOn {
            id: Some(id),
            error: Some("not allowed".into()),
            ..Default::default()
        };
        M.says(me, no);
        let refused = Err(NoModel("refused", Some("not allowed".into())));
        assert_eq!(asked.await.unwrap(), refused);
        assert_eq!(M.model(me), None);
    }

    /// What a window calls its model may not be what the tool lists it by.
    #[tokio::test]
    async fn a_window_is_set_by_the_name_its_tool_takes() {
        static M: Mods = Mods::new(|v| {
            let listed = v.as_array().cloned().unwrap_or_default();
            let choice = |v: &Value| {
                let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
                let efforts = v["efforts"].as_array().into_iter().flatten();
                Choice {
                    offer: ModelOffer {
                        id: text("id"),
                        name: text("name"),
                        efforts: efforts.map(|e| e.as_str().unwrap().into()).collect(),
                        ..Default::default()
                    },
                    value: text("value"),
                    also: vec![text("also")],
                }
            };
            listed.iter().map(choice).collect()
        });
        let me = std::process::id();
        let (_, mut rx) = M.attend(me);
        let plugin = tokio::spawn(async move {
            let mut wanted = vec![];
            while let Some(e) = rx.recv().await {
                let (id, offers, model) = match e {
                    Errand::List { id } => (
                        id,
                        Some(json!([
                            { "id": "big", "name": "Big", "value": "b", "also": "big[1m]", "efforts": ["low", "high"] },
                            { "id": "small", "name": "Small", "value": "s" },
                        ])),
                        None,
                    ),
                    Errand::Set { id, model, .. } => {
                        wanted.extend(model.clone());
                        let on = if wanted.is_empty() {
                            "big[1m]"
                        } else {
                            "small"
                        };
                        (id, None, Some(on.to_string()))
                    }
                    Errand::Leave | Errand::Compact { .. } => break,
                };
                let effort = model.is_some().then(|| "high".into());
                let says = RunsOn {
                    id: Some(id),
                    offers,
                    model,
                    effort,
                    ..Default::default()
                };
                M.says(me, says);
                if !wanted.is_empty() {
                    break;
                }
            }
            wanted
        });
        let listed = M.models(me).await.unwrap();
        let names: Vec<_> = listed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Big", "Small"]);
        let now = || M.model(me).map(|m| (m.name.unwrap(), m.effort));
        assert_eq!(now(), Some(("Big".into(), Some("high".into()))));
        let to = |model: &ModelOffer| Pick {
            model: model.clone(),
            effort: None,
        };
        assert_eq!(M.set(me, &to(&listed[1])).await, Ok(false));
        assert_eq!(plugin.await.unwrap(), ["s"]);
        // It has nothing to choose there.
        assert_eq!(now(), Some(("Small".into(), None)));
        let gone = ModelOffer {
            id: "x".into(),
            ..Default::default()
        };
        assert_eq!(M.set(me, &to(&gone)).await, Err(NoModel("gone", None)));
    }

    /// Settings that a window changes in its turn.
    struct Lab {
        dir: PathBuf,
        settings: PathBuf,
    }

    impl Lab {
        fn new(name: &str, text: Option<&str>) -> Self {
            let dir = std::env::temp_dir().join(format!("imbo-mods-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let settings = dir.join("settings.json");
            if let Some(text) = text {
                std::fs::write(&settings, text).unwrap();
            }
            Self { dir, settings }
        }

        fn turn(&self, window: u32) -> Turn {
            let file = self.dir.join("turn");
            Turn { file, window }
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.settings).unwrap()
        }

        /// What is in the settings after a change of ours and `theirs`, by
        /// somebody else, and putting them back.
        fn after(&self, theirs: &str) -> String {
            let turn = self.turn(std::process::id());
            let was = keep(&turn, &self.settings).unwrap()["was"].take();
            std::fs::write(&self.settings, theirs).unwrap();
            put_back(&turn, &self.settings, &KEPT, was.as_str().unwrap()).unwrap();
            assert_eq!(turn.whose(), None);
            self.text()
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const KEPT: [&str; 2] = ["model", "efforts"];

    #[test]
    fn settings_go_back_word_for_word() {
        let was =
            "{\"model\":\"opus\",\n\n  \"efforts\": {\"b\": 1, \"a\": 2},   \"theme\": \"dark\"}";
        let lab = Lab::new("words", Some(was));
        let now = r#"{ "theme": "dark", "model": "haiku", "efforts": { "a": 2, "b": 3 } }"#;
        assert_eq!(lab.after(now), was);
        // The tool wrote the same in its own way.
        let same = r#"{ "theme": "dark", "model": "opus", "efforts": { "a": 2, "b": 1 } }"#;
        assert_eq!(lab.after(same), same);
        assert_eq!(
            Lab::new("none", None).after(r#"{ "model": "haiku" }"#),
            "{}\n"
        );
        assert_eq!(
            Lab::new("empty", Some("")).after(r#"{ "model": "haiku" }"#),
            "{}\n"
        );
    }

    #[test]
    fn what_somebody_else_changed_meanwhile_stays() {
        let lab = Lab::new(
            "theirs",
            Some(r#"{ "model": "opus", "theme": "dark", "a": 1 }"#),
        );
        let now = r#"{ "efforts": {}, "model": "haiku", "theme": "light", "a": 1, "b": 2 }"#;
        let left =
            "{\n  \"model\": \"opus\",\n  \"theme\": \"light\",\n  \"a\": 1,\n  \"b\": 2\n}\n";
        assert_eq!(lab.after(now), left);
    }

    #[test]
    fn settings_nobody_can_read_stop_a_change() {
        for text in ["{ \"model\": \"opus\", // mine\n }", "[]"] {
            let lab = Lab::new("broken", Some(text));
            let turn = lab.turn(std::process::id());
            assert!(keep(&turn, &lab.settings).is_err());
            assert_eq!((lab.text().as_str(), turn.whose()), (text, None));
        }
    }

    #[test]
    fn windows_take_turns() {
        let lab = Lab::new("turns", Some("{}"));
        let (one, two) = (lab.turn(std::process::id()), lab.turn(my_parent()));
        assert_eq!(one.take(), Ok(false));
        // Its settings may have its own change in them by now.
        assert_eq!(keep(&one, &lab.settings), Ok(json!({})));
        let since = Instant::now();
        std::thread::scope(|s| {
            let waits = s.spawn(|| two.take().map(|had| (had, since.elapsed())));
            std::thread::sleep(Duration::from_millis(200));
            one.leave();
            let (had, waited) = waits.join().unwrap().unwrap();
            assert!(!had && waited >= Duration::from_millis(200));
        });
        one.leave();
        assert_eq!(two.whose(), Some(two.window));
        // It never came back for them.
        let long_ago = std::time::SystemTime::now() - Turn::LASTS * 2;
        let file = File::options().write(true).open(&two.file).unwrap();
        file.set_modified(long_ago).unwrap();
        drop(file);
        assert_eq!(one.take(), Ok(false));
    }

    /// One deleted while somebody still reads it stays there until they are
    /// done, and its name with it.
    #[cfg(windows)]
    #[test]
    fn a_turn_comes_when_the_one_before_is_all_gone() {
        use std::os::windows::fs::OpenOptionsExt;

        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_GENERIC_WRITE,
        };
        let lab = Lab::new("going", Some("{}"));
        let turn = lab.turn(std::process::id());
        let before = File::options()
            .write(true)
            .create_new(true)
            .access_mode(FILE_GENERIC_WRITE | DELETE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&turn.file)
            .unwrap();
        let read = File::open(&turn.file).unwrap();
        drop(before);
        let no = File::create_new(&turn.file).unwrap_err();
        assert_eq!(no.kind(), ErrorKind::PermissionDenied);
        std::thread::scope(|s| {
            let waits = s.spawn(|| turn.take());
            std::thread::sleep(Duration::from_millis(200));
            drop(read);
            assert_eq!(waits.join().unwrap(), Ok(false));
        });
    }

    #[test]
    fn a_window_that_is_gone_takes_no_turn() {
        let lab = Lab::new("gone", Some("{}"));
        let mut gone = std::process::Command::new(exe())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        gone.wait().unwrap();
        assert_eq!(lab.turn(gone.id()).take(), Ok(false));
        let since = Instant::now();
        assert_eq!(lab.turn(std::process::id()).take(), Ok(false));
        assert!(since.elapsed() < Turn::LASTS);
    }

    #[test]
    fn the_plugin_in_a_window_calls_this_program() {
        let of = |dir: std::path::PathBuf| {
            let text = module(&Home { dir }, "codebuddy");
            assert!(!text.contains("__"));
            let line = text.lines().find_map(|l| l.split_once("string[] => "));
            line.unwrap().1.to_string()
        };
        let program = json!(exe()).to_string();
        let own = format!(r#"[{program},"hook","codebuddy",event]"#);
        assert_eq!(of(crate::paths::user_home().join(".imbo")), own);
        let other = r#""codebuddy",event,"IMBO_HOME=/tmp/another one"]"#;
        assert!(of("/tmp/another one".into()).ends_with(other));
    }
}
