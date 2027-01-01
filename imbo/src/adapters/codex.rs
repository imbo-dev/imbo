//! Codex: sessions loaded in an app-server the daemon watches count as online
//! (ADR-005). Codex runs one app-server per `CODEX_HOME`; the daemon watches
//! its own and the ones its tool processes report (ADR-083). Busy sessions get
//! `turn/steer`, idle ones `turn/start`; sessions open in something else, like
//! Codex's App, get `codex queue`.

mod asks;
#[cfg(windows)]
mod control;
mod model;
mod turn;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use imbo_proto::api::{
    Activity, DRAFT_OTHER, DRAFT_QUOTA, DRAFT_SIGNED_OUT, DoneResponse, MessageView, Model,
    ModelOffer,
};
use imbo_proto::local::{LocalFile, NoResume, ResumeCommand};
use serde_json::{Map, Value, json};
#[cfg(unix)]
use tokio::net::UnixStream as Control;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use super::homes::{self, Homes};
use super::models::{NoModel, Pick};
use super::{
    Adapter, Ask, CONNECTED, Change, Connected, Doing, Drafter, Folder, Found, Install, Launch,
    NoDraft, Paste, PastedImage, Quiet, Registration, clean_argv, complaint, env, in_a_window,
    new_enough, no_record, open_elsewhere, run_in,
};
use crate::paths::{Home, exe, user_home};
use crate::render;
#[cfg(windows)]
use control::Control;

/// 0.148.0 has no `codex queue --thread`, the one way into a window that
/// isn't on Codex's server, and doesn't start that server unless it is
/// [`installed`].
const MIN_VERSION: [u32; 3] = [0, 149, 0];
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// What someone waits for, a session opened or a job handed over, isn't given
/// up on before this: on a busy computer Codex's server is that slow to start
/// and to answer.
const SERVE_TIMEOUT: Duration = Duration::from_secs(20);
/// The first time, Codex copies itself to where its server runs from: 500 MB,
/// 22 seconds on a Windows that has just started.
const FIRST_SERVE_TIMEOUT: Duration = Duration::from_secs(45);
/// Codex may look for new models when asked for them; whoever asked waits
/// for 20 seconds.
const MODEL_WITHIN: Duration = Duration::from_secs(15);
/// A session seen only through its own tool calls stays online this long:
/// nothing tells when it closes.
const ADOPTED_TTL: Duration = Duration::from_secs(30 * 60);
/// A reported `CODEX_HOME` is watched this long after its last report; tool
/// processes report every 15 seconds.
const HOME_TTL: Duration = Duration::from_secs(2 * 60);
const TOO_OLD: &str = "This Codex can't run in the background; update it to 0.156.0 or later.";
/// How Codex answers `thread/read` for a thread it has no record of.
const NO_RECORD: &str = "thread not loaded";
/// The `CODEX_HOME` each session was seen in, and those Imbo was connected in.
const HOMES: &str = "codex-homes";
/// Where, in a `CODEX_HOME`, there is a file for each thread that whatever
/// has it loaded holds locked.
const LOCKS: &str = "thread-writer-locks";

/// What a thread says word by word, which comes whole at the end.
const PIECES: [&str; 6] = [
    "item/agentMessage/delta",
    "item/commandExecution/outputDelta",
    "item/fileChange/outputDelta",
    "item/plan/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/textDelta",
];

pub static CODEX: Codex = Codex {
    state: Mutex::new(State {
        adopted: BTreeMap::new(),
        loaded: BTreeMap::new(),
        elsewhere: BTreeMap::new(),
        models: BTreeMap::new(),
        homes: BTreeMap::new(),
        noted: BTreeSet::new(),
    }),
    turns: Mutex::new(BTreeMap::new()),
};

pub struct Codex {
    state: Mutex<State>,
    /// By thread; those of the app-servers it listens to.
    turns: Mutex<BTreeMap<String, turn::Turn>>,
}

struct State {
    /// Threads that called the daemon, when they last did, and the
    /// `CODEX_HOME` they called from when their tool process said.
    adopted: BTreeMap<String, Adopted>,
    /// Threads loaded in a watched app-server at the last discovery, and
    /// the `CODEX_HOME` of that app-server.
    loaded: BTreeMap<String, PathBuf>,
    /// Threads something else has open: Codex's App, or a window without the
    /// app-server.
    elsewhere: BTreeMap<String, Elsewhere>,
    /// What each of these goes on with, and when that was asked (FLOW-MODEL).
    models: BTreeMap<String, (Instant, Model)>,
    /// `CODEX_HOME`s tool processes reported, and when they last did.
    homes: BTreeMap<PathBuf, Instant>,
    /// Threads whose `CODEX_HOME` is on disk in `HOMES`.
    noted: BTreeSet<String>,
}

struct Adopted {
    at: Instant,
    home: Option<PathBuf>,
}

struct Elsewhere {
    home: PathBuf,
    /// The folder it was begun in; `None` when it isn't a person's, or has
    /// no message yet.
    folder: Option<PathBuf>,
}

impl Adapter for Codex {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_CODEX
    }

    fn name(&self) -> &'static str {
        "Codex"
    }

    /// The thread is in each call's `_meta["x-codex-turn-metadata"]`; shell
    /// commands get `CODEX_THREAD_ID`.
    fn session(&self, meta: &[&Map<String, Value>]) -> Option<String> {
        meta.iter()
            .find_map(|m| turn_thread(m))
            .or_else(|| env("CODEX_THREAD_ID"))
    }

    /// Codex's MCP client says `codex-mcp-client` at initialize; its MCP
    /// processes get no session in the environment.
    fn mcp_client(&self) -> Option<&'static str> {
        Some("codex")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &["CODEX_HOME"]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &["CODEX_THREAD_ID"]
    }

    /// The tool process's `CODEX_HOME`, with no session: it serves every
    /// thread of its app-server (API-LOCAL-001).
    fn announce(&self) -> Option<Registration> {
        if env("IMBO_HOST").as_deref() != Some(self.id()) {
            return None;
        }
        registration(String::new())
    }

    fn announce_call(&self, session_id: &str) -> Option<Registration> {
        registration(session_id.into())
    }

    /// Remembers the reported `CODEX_HOME`; the thread itself shows up
    /// through discovery or its call.
    fn register(&self, r: Registration) -> Option<Found> {
        let home = real(&PathBuf::from(r.config_dir?));
        let mut st = self.state.lock().unwrap();
        st.homes.insert(home.clone(), Instant::now());
        if !r.session_id.is_empty() {
            st.adopted
                .entry(r.session_id)
                .or_insert(Adopted {
                    at: Instant::now(),
                    home: None,
                })
                .home = Some(home);
        }
        None
    }

    /// A thread on none of the watched app-servers, seen through its own
    /// calls.
    fn adopt(&self, session_id: &str) -> Option<Found> {
        let mut st = self.state.lock().unwrap();
        st.adopted
            .entry(session_id.into())
            .or_insert(Adopted {
                at: Instant::now(),
                home: None,
            })
            .at = Instant::now();
        Some(Found {
            session_id: session_id.into(),
            title: String::new(),
            online: true,
            folder: None,
        })
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        Box::pin(self.open_in(self.homes()))
    }

    /// `codex queue` keeps a message until the turn is over, and a
    /// `codex exec` is over with its turn.
    fn occupied(&self, session_id: &str) -> bool {
        match self.home_of(session_id) {
            Where::Loaded(_) | Where::Called(None) => false,
            Where::Elsewhere(home) | Where::Called(Some(home)) => {
                is_held(&home, session_id)
                    && (in_turn(&home, session_id) || by_exec(&lock_of(&home, session_id)))
            }
        }
    }

    fn channel(&self, session_id: &str) -> &'static str {
        if self.state.lock().unwrap().loaded.contains_key(session_id) {
            "inject"
        } else {
            "queue"
        }
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let text = render::for_codex(m, files);
            match deliver(session_id, &text, self.home_of(session_id)).await {
                Ok(how) => {
                    info!(msg = m.id, session = %session_id, how, "delivered into Codex session");
                    Ok(())
                }
                Err(e) => {
                    warn!(msg = m.id, session = %session_id, error = %e, "codex delivery failed");
                    Err(e)
                }
            }
        })
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            deliver(session_id, text, self.home_of(session_id))
                .await
                .map(|_| ())
        })
    }

    /// Codex unloads a thread nobody has open a minute after its last turn.
    fn tell<'a>(
        &'a self,
        folder: &'a Folder,
        session_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if super::fault(imbo_proto::TOOL_CODEX) {
                return Err("fault injected".into());
            }
            let mut rpc = serve(&folder.config).await?;
            if !rpc.loaded_ids().await?.iter().any(|id| id == session_id) {
                rpc.call("thread/resume", json!({ "threadId": session_id }))
                    .await?;
            }
            let r = inject(&mut rpc, session_id, text).await;
            rpc.close().await;
            r.map(|_| ())
        })
    }

    /// Codex's background server doesn't start from the copy in its App.
    fn opens(&self) -> bool {
        self.app().is_none()
    }

    /// Trust covers this folder only.
    fn trust<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Folder, String>> {
        Box::pin(async move {
            let folders = self.folders();
            if let Some(f) = folders.iter().find(|f| f.path == path) {
                return Ok(f.clone());
            }
            let config = super::nearest(&folders, path)
                .map_or_else(|| real(&config_dir()), |f| f.config.clone());
            let key = path.to_string_lossy();
            let key = key.replace('\\', "\\\\").replace('"', "\\\"");
            let mut rpc = serve(&config).await?;
            let write = json!({
                "keyPath": format!("projects.\"{key}\".trust_level"),
                "value": "trusted",
                "mergeStrategy": "upsert",
            });
            let r = rpc.call("config/value/write", write).await;
            rpc.close().await;
            r?;
            Ok(Folder {
                path: path.into(),
                config,
            })
        })
    }

    fn folders(&self) -> Vec<Folder> {
        let mut out: Vec<Folder> = vec![];
        for config in self.homes() {
            for path in trusted_in(&config) {
                if !out.iter().any(|f| f.path == path) {
                    out.push(Folder {
                        path,
                        config: config.clone(),
                    });
                }
            }
        }
        out
    }

    fn opens_free(&self) -> bool {
        true
    }

    fn launch(
        &self,
        folder: &Folder,
        _first: &str,
        pick: Option<&Pick>,
        _free: bool,
    ) -> Option<Launch> {
        let codex = bin()?.to_string_lossy().into_owned();
        let more = model::args(pick);
        let mut argv = vec![codex.as_str()];
        argv.extend(more.iter().map(String::as_str));
        Some(Launch {
            argv: clean_argv(&[("CODEX_HOME", &folder.config)], &[], &argv),
            session_id: None,
            said: false,
        })
    }

    /// Codex names its threads itself, so the new one is the first begun in
    /// the folder since the launch.
    fn launched<'a>(
        &'a self,
        folder: &'a Folder,
        since: u64,
        _pid: Option<u32>,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let (_, threads) = loaded_threads(&folder.config).await.ok()??;
            first_since(threads, &real(&folder.path), since)
        })
    }

    /// A thread begun in the app-server itself.
    fn launch_quiet<'a>(
        &'a self,
        folder: &'a Folder,
        _key: &'a str,
        pick: Option<&'a Pick>,
    ) -> BoxFuture<'a, Result<Quiet, String>> {
        Box::pin(async move {
            let mut rpc = serve(&folder.config).await?;
            let start = model::start(&folder.path, pick);
            let r = rpc.call("thread/start", start).await?;
            rpc.close().await;
            let id = r["thread"]["id"]
                .as_str()
                .ok_or("Codex opened it but didn't say which session it is.")?;
            Ok(Quiet {
                session_id: id.into(),
                attach: format!("codex resume {id}"),
            })
        })
    }

    fn opens_quietly(&self) -> bool {
        true
    }

    fn model(&self, session_id: &str) -> Option<Model> {
        let st = self.state.lock().unwrap();
        st.models.get(session_id).map(|(_, m)| m.clone())
    }

    fn models<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let mut rpc = self.server_of(session_id).await?;
            let read = model::read(&mut rpc, session_id).await;
            let listed = model::offers(&mut rpc).await;
            rpc.close().await;
            self.goes_on(session_id, read?.0);
            listed
        })
    }

    fn set_model<'a>(
        &'a self,
        session_id: &'a str,
        pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(async move {
            let mut rpc = self.server_of(session_id).await?;
            let set = model::set(&mut rpc, session_id, pick).await;
            rpc.close().await;
            let (on, busy) = set?;
            self.goes_on(session_id, on);
            Ok(busy)
        })
    }

    fn picks(&self) -> bool {
        true
    }

    fn models_for_new<'a>(
        &'a self,
        folder: Option<&'a Folder>,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let config = folder.map_or_else(|| real(&config_dir()), |f| f.config.clone());
            let mut rpc = serve(&config).await.map_err(model::why)?;
            let listed = model::for_new(&mut rpc, folder).await;
            rpc.close().await;
            listed
        })
    }

    /// The window it is open in says so, and offers to open it again.
    fn end<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), Option<String>>> {
        Box::pin(async move {
            let Where::Loaded(config) = self.home_of(session_id) else {
                return Err(None);
            };
            let folder = Folder {
                path: PathBuf::new(),
                config,
            };
            self.close(&folder, session_id).await?;
            // Its tool process may still count it as open.
            self.state.lock().unwrap().adopted.remove(session_id);
            Ok(())
        })
    }

    /// Archiving takes the thread out of the server, which ends what it is
    /// doing; `codex resume` still opens it.
    fn close<'a>(
        &'a self,
        folder: &'a Folder,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut rpc = Rpc::connect(&folder.config).await?;
            let r = rpc
                .call("thread/archive", json!({ "threadId": session_id }))
                .await;
            rpc.close().await;
            r.map(|_| ())
        })
    }

    fn closed(&self, session_id: &str) -> Result<Folder, NoResume> {
        bin().ok_or_else(no_program)?;
        closed_in(self.config_of(session_id), session_id)
    }

    /// An archived one asks in the window whether to take it out again.
    fn resume(&self, folder: &Folder, session_id: &str) -> Result<ResumeCommand, NoResume> {
        let codex = bin().ok_or_else(no_program)?;
        Ok(resuming(&codex, folder, session_id))
    }

    fn doing<'a>(
        &'a self,
        folder: &'a Folder,
        session_id: &'a str,
    ) -> BoxFuture<'a, Option<Doing>> {
        Box::pin(async move {
            let mut rpc = Rpc::connect(&folder.config).await.ok()?;
            let r = rpc
                .call("thread/read", json!({ "threadId": session_id }))
                .await;
            rpc.close().await;
            let r = match r {
                Ok(r) => r,
                Err(e) if e.contains(NO_RECORD) => return Some(Doing::Gone),
                Err(_) => return None,
            };
            if archived(&r["thread"]) {
                return Some(Doing::Gone);
            }
            let status = &r["thread"]["status"];
            let flags = status["activeFlags"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            Some(match status["type"].as_str()? {
                "active" if !flags.is_empty() => {
                    let what: Vec<&str> = flags.iter().filter_map(Value::as_str).collect();
                    Doing::Waiting(what.join(", "))
                }
                "active" => Doing::Working,
                _ => Doing::Idle,
            })
        })
    }

    fn asks(&'static self, to: mpsc::UnboundedSender<Ask>) -> BoxFuture<'static, ()> {
        Box::pin(asks::watch(|| self.homes(), to, &self.turns))
    }

    fn activity(&self, session_id: &str) -> Option<Activity> {
        Some(self.turns.lock().unwrap().get(session_id)?.activity())
    }

    /// Only what its shared app-server has open.
    fn asks_imbo(&self, session_id: &str) -> bool {
        self.turns.lock().unwrap().contains_key(session_id)
    }

    fn compacts(&self, session_id: &str) -> bool {
        self.asks_imbo(session_id)
    }

    fn compact<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), DoneResponse>> {
        Box::pin(async move {
            let no = |e: NoModel| DoneResponse::no(e.0, e.1);
            let mut rpc = self.server_of(session_id).await.map_err(no)?;
            let done = compact(&mut rpc, session_id).await;
            rpc.close().await;
            done.map_err(|e| DoneResponse::no("refused", Some(e)))
        })
    }

    fn endpoints(&self, folder: &Folder) -> Vec<String> {
        let text = std::fs::read_to_string(folder.config.join("config.toml")).unwrap_or_default();
        let v: toml::Table = toml::from_str(&text).unwrap_or_default();
        v.get("model_providers")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
            .filter_map(|(_, p)| p.get("base_url")?.as_str().map(String::from))
            .collect()
    }

    fn drafter(&self) -> Option<&dyn Drafter> {
        Some(self)
    }

    fn paste(&self) -> Paste {
        Paste::Path(
            " Images the user pasted in this session: the image tag <image … path=…> has the path; put it in files to send it as an attachment.",
        )
    }

    /// Codex names the file of each pasted image in the message, so the
    /// agent sends that path as a file instead.
    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Images pasted in this session carry their path in the image tag; put that path in files.".into())
    }

    fn find(&self) -> Install {
        match bin() {
            Some(bin) if installed(&config_dir()) => Install::Found(bin),
            Some(bin) => new_enough(Adapter::name(self), bin, MIN_VERSION),
            None => Install::Missing,
        }
    }

    fn app(&self) -> Option<&'static str> {
        let on_path = crate::paths::which("codex").is_some();
        in_app().filter(|_| !on_path).map(|_| "ChatGPT")
    }

    /// New sessions in it have Imbo's tools at once, those from before don't.
    /// It reads the one `CODEX_HOME` of its own.
    fn restart(&self, dirs: &[PathBuf]) -> Option<&'static str> {
        if dirs.iter().any(|d| real(d) != real(&config_dir())) {
            return None;
        }
        let codex = real(&in_app()?);
        let runs = |pid| crate::procs::exe(pid).is_some_and(|exe| exe == codex);
        let mut pids = crate::procs::pids().into_iter();
        pids.any(runs).then_some("ChatGPT")
    }

    fn processes(&self) -> &'static [&'static str] {
        &["codex", "/@openai/codex/"]
    }

    fn changes(&self) -> Vec<Change> {
        self.changes_in(&config_dir())
    }

    fn connect(&self, home: &Home, bin: &Path) -> Result<Connected, String> {
        self.connect_in(home, bin, &[config_dir()])
    }

    fn disconnect(&self, home: &Home, bin: Option<&Path>) {
        self.disconnect_in(home, bin, &imbo_homes(home));
    }

    fn left(&self, home: &Home) -> Vec<Change> {
        let files = imbo_homes(home).into_iter().map(|d| d.join(CONFIG));
        let what = "[mcp_servers.imbo] and what is under it";
        files.map(|f| (f, what.into())).collect()
    }

    fn homes(&self) -> Option<&dyn Homes> {
        Some(self)
    }
}

impl Homes for Codex {
    fn var(&self) -> &'static str {
        "CODEX_HOME"
    }

    fn name(&self) -> &'static str {
        ".codex"
    }

    fn settings(&self) -> &'static str {
        CONFIG
    }

    fn own(&self) -> PathBuf {
        config_dir()
    }

    fn known(&self) -> Vec<(String, PathBuf)> {
        super::dirs_by_session(HOMES)
    }

    fn is_one(&self, dir: &Path) -> bool {
        let has = |name: &str| dir.join(name).exists();
        let used = [
            "sessions",
            "installation_id",
            "history.jsonl",
            "version.json",
        ];
        has("auth.json") || has(CONFIG) && used.into_iter().any(has)
    }

    fn has_imbo(&self, home: &Home, dir: &Path) -> bool {
        std::fs::read_to_string(dir.join(CONFIG)).is_ok_and(|text| names(&text, home))
    }

    fn changes_in(&self, dir: &Path) -> Vec<Change> {
        vec![(
            dir.join(CONFIG),
            format!("[mcp_servers.imbo] with {}", keys_text()),
        )]
    }

    fn connect_in(&self, home: &Home, bin: &Path, dirs: &[PathBuf]) -> Result<Connected, String> {
        super::remember_dir(HOMES, CONNECTED, &dirs[0]);
        add_server(home, bin, &dirs[0])?;
        Ok(Connected {
            detail: "MCP server imbo",
            warning: None,
        })
    }

    fn disconnect_in(&self, _home: &Home, bin: Option<&Path>, dirs: &[PathBuf]) {
        // One too old to connect can still take Imbo out.
        let Some(bin) = bin.map(Path::to_path_buf).or_else(self::bin) else {
            return;
        };
        let mut seen = BTreeSet::new();
        for dir in dirs {
            if seen.insert(homes::settings_of(self, dir)) {
                let _ = run_in(&bin, &["mcp", "remove", "imbo"], |cmd| {
                    cmd.env("CODEX_HOME", dir);
                });
            }
        }
    }
}

impl Codex {
    /// The daemon's own `CODEX_HOME` first, then the ones reported within
    /// `HOME_TTL`, each once by its real path.
    fn homes(&self) -> Vec<PathBuf> {
        let mut st = self.state.lock().unwrap();
        st.homes.retain(|_, at| at.elapsed() < HOME_TTL);
        let mut out = vec![real(&config_dir())];
        for home in st.homes.keys() {
            if !out.contains(home) {
                out.push(home.clone());
            }
        }
        out
    }

    /// FLOW-WAKE: load a closed session in the app-server of its
    /// `CODEX_HOME`, with the model and permissions it had (ADR-049). Nobody
    /// has it open there, so Codex unloads it a minute after its last turn.
    pub async fn wake(&self, session_id: &str) -> Result<(), String> {
        let home = last_home(session_id);
        let mut rpc = serve(&home).await?;
        let r = load(&mut rpc, session_id).await;
        rpc.close().await;
        r?;
        self.state
            .lock()
            .unwrap()
            .homes
            .insert(home, Instant::now());
        Ok(())
    }

    /// The app-server that has a thread loaded: nothing else takes another
    /// model for one.
    async fn server_of(&self, thread: &str) -> Result<Rpc, NoModel> {
        let Where::Loaded(home) = self.home_of(thread) else {
            return Err(NoModel("by_hand", None));
        };
        let connected = Rpc::connect_within(&home, MODEL_WITHIN).await;
        connected.map_err(model::why)
    }

    fn goes_on(&self, thread: &str, with: Model) {
        let mut st = self.state.lock().unwrap();
        st.models.insert(thread.into(), (Instant::now(), with));
    }

    /// Threads loaded in the watched app-servers, those open elsewhere, plus
    /// threads that called within `ADOPTED_TTL`. One that was seen closing is
    /// offline however lately it called; Codex unloads one a minute after its
    /// last window closed.
    async fn open_in(&self, homes: Vec<PathBuf>) -> Result<Vec<Found>, String> {
        let began = Instant::now();
        let mut loaded = BTreeMap::new();
        let mut threads = vec![];
        let mut held = vec![];
        for home in homes {
            let (ids, top) = loaded_threads(&home).await?.unwrap_or_default();
            loaded.extend(ids.into_iter().map(|id| (id, home.clone())));
            threads.extend(top);
            held.extend(held_in(&home).into_iter().map(|id| (id, home.clone())));
        }
        held.retain(|(id, _)| !loaded.contains_key(id));
        let mut st = self.state.lock().unwrap();
        let ttl = if super::fault("short-stay") {
            Duration::from_secs(10)
        } else {
            ADOPTED_TTL
        };
        let mut open = std::mem::take(&mut st.elsewhere);
        for (id, home) in held {
            let folder = open.remove(&id).and_then(|e| e.folder);
            let folder = folder.or_else(|| begun_by_a_person(&home, &id));
            st.elsewhere.insert(id, Elsewhere { home, folder });
        }
        let before = std::mem::replace(&mut st.loaded, loaded);
        let State {
            adopted,
            loaded,
            elsewhere,
            models,
            noted,
            ..
        } = &mut *st;
        adopted.retain(|id, a| {
            let open_now = loaded.contains_key(id) || elsewhere.contains_key(id);
            // One that has its threads locked says when they close.
            let home = a.home.as_ref().filter(|h| h.join(LOCKS).exists());
            let unlocked = home.is_some_and(|h| !is_held(h, id));
            let closed = unlocked || before.contains_key(id) || open.contains_key(id);
            a.at.elapsed() < ttl && (open_now || !closed)
        });
        let mut titles = HashMap::new();
        for (id, e) in elsewhere.iter() {
            let Some(folder) = &e.folder else { continue };
            let of = titles
                .entry(&e.home)
                .or_insert_with(|| index_titles(&e.home));
            threads.push(Thread {
                id: id.clone(),
                title: of.remove(id).unwrap_or_default(),
                cwd: folder.clone(),
                // A turn may be so long that its start isn't found.
                on: model::ran_on(&e.home, id)
                    .or_else(|| Some(model::by_hand(models.get(id)?.1.clone()))),
            });
        }
        let mut told = std::mem::take(models);
        for t in &threads {
            let last = told.remove(&t.id).filter(|(at, _)| *at > began);
            let now = last.or_else(|| Some((began, t.on.clone()?)));
            models.extend(now.map(|now| (t.id.clone(), now)));
        }
        let called = adopted
            .iter()
            .filter_map(|(id, a)| Some((id, a.home.as_ref()?)));
        let home_of = |id| loaded.get(id).unwrap_or_else(|| &elsewhere[id].home);
        let open = threads.iter().map(|t| (&t.id, home_of(&t.id)));
        for (id, home) in open.chain(called) {
            if noted.insert(id.clone()) {
                super::remember_dir(HOMES, id, home);
            }
        }
        let mut list: Vec<Found> = adopted
            .keys()
            .filter(|id| !threads.iter().any(|t| t.id == **id))
            .map(|id| Found {
                session_id: id.clone(),
                title: String::new(),
                online: true,
                folder: None,
            })
            .collect();
        list.extend(threads.into_iter().map(|t| Found {
            session_id: t.id,
            title: t.title,
            online: true,
            folder: Some(t.cwd),
        }));
        Ok(list)
    }

    /// Where a thread is: what it was open in at the last discovery, else the
    /// `CODEX_HOME` it called from.
    fn home_of(&self, thread: &str) -> Where {
        let st = self.state.lock().unwrap();
        if let Some(home) = st.loaded.get(thread) {
            return Where::Loaded(home.clone());
        }
        if let Some(e) = st.elsewhere.get(thread) {
            return Where::Elsewhere(e.home.clone());
        }
        Where::Called(st.adopted.get(thread).and_then(|a| a.home.clone()))
    }

    /// The `CODEX_HOME` a thread belongs to, open or closed.
    fn config_of(&self, thread: &str) -> PathBuf {
        match self.home_of(thread) {
            Where::Loaded(home) | Where::Elsewhere(home) | Where::Called(Some(home)) => home,
            Where::Called(None) => last_home(thread),
        }
    }
}

/// What `codex exec` could act with, each off by name: a message in a topic
/// may ask for anything. A version that doesn't know one of these says so
/// and stops; one that brings new ones needs them added here.
const OFF: [&str; 14] = [
    "shell_tool",
    "unified_exec",
    "code_mode_host",
    "view_image",
    "multi_agent",
    "multi_agent_v2",
    "goals",
    "apps",
    "plugins",
    "hooks",
    "image_generation",
    "tool_suggest",
    "sleep_tool",
    "model_catalog_lookup",
];

impl Drafter for Codex {
    /// Codex takes no account from a folder's own settings, so the folder
    /// doesn't matter.
    fn folder(&self, session_id: &str) -> Option<Folder> {
        Some(Folder {
            path: PathBuf::new(),
            config: self.config_of(session_id),
        })
    }

    fn command(
        &self,
        folder: &Folder,
        rules: &str,
        _scratch: &Path,
    ) -> Result<std::process::Command, String> {
        let codex = bin().ok_or("Codex isn't on PATH.")?;
        let mut cmd = std::process::Command::new(codex);
        cmd.args(["exec", "--json", "--ephemeral", "--skip-git-repo-check"])
            .args(["--sandbox", "read-only", "--no-subagents"])
            .args(["-c", "approval_policy=\"never\""])
            .args(["-c", "web_search=\"disabled\""]);
        // A JSON string is a TOML one too.
        cmd.args(["-c", &format!("developer_instructions={}", json!(rules))]);
        for name in OFF {
            cmd.args(["--disable", name]);
        }
        for path in [
            folder.config.join("config.toml"),
            PathBuf::from("/etc/codex/config.toml"),
        ] {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            for name in servers(&text) {
                cmd.args(["-c", &format!("mcp_servers.{name}.enabled=false")]);
            }
        }
        cmd.arg("-")
            .env("CODEX_HOME", &folder.config)
            .env_remove("CODEX_THREAD_ID");
        Ok(cmd)
    }

    fn read(&self, out: &std::process::Output) -> Result<String, NoDraft> {
        let (mut wrote, mut error) = (None, None);
        for v in String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        {
            let text = |v: &Value| v.as_str().map(String::from);
            match v["type"].as_str() {
                Some("item.completed") if v["item"]["type"] == "agent_message" => {
                    wrote = text(&v["item"]["text"]);
                }
                Some("turn.failed") => error = text(&v["error"]["message"]),
                _ => {}
            }
        }
        match (error, wrote) {
            (None, Some(text)) if out.status.success() => Ok(text),
            (error, _) => {
                let words = error.unwrap_or_else(|| complaint(out));
                Err(NoDraft(failed(&words), words))
            }
        }
    }
}

/// The MCP servers in a `config.toml`. Codex itself skips those with other
/// names.
fn servers(config: &str) -> Vec<String> {
    let v: toml::Table = toml::from_str(config).unwrap_or_default();
    let known = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    v.get("mcp_servers")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(toml::Table::keys)
        .filter(|name| !name.is_empty() && name.chars().all(known))
        .cloned()
        .collect()
}

/// Why a run failed, from Codex's words for it, which are not in its public
/// docs (risk in DESIGN §28).
fn failed(text: &str) -> &'static str {
    const QUOTA: [&str; 4] = [
        "hit your usage limit",
        "hit your spend cap",
        "quota exceeded",
        "out of credits",
    ];
    const SIGNED_OUT: [&str; 4] = [
        "401 unauthorized",
        "not logged in",
        "codex login",
        "log out and sign in again",
    ];
    let text = text.to_lowercase();
    let says = |any: &[&str]| any.iter().any(|t| text.contains(t));
    if says(&QUOTA) {
        DRAFT_QUOTA
    } else if says(&SIGNED_OUT) {
        DRAFT_SIGNED_OUT
    } else {
        DRAFT_OTHER
    }
}

/// The `CODEX_HOME` a session was last seen in, else the daemon's own.
fn last_home(session_id: &str) -> PathBuf {
    super::remembered_dirs(HOMES)
        .lines()
        .rev()
        .filter_map(|l| l.split_once(' '))
        .find(|(id, _)| *id == session_id)
        .map_or_else(|| real(&config_dir()), |(_, home)| PathBuf::from(home))
}

/// Every `CODEX_HOME` with Imbo in it. Several can share one `config.toml`;
/// one of those is enough.
fn imbo_homes(home: &Home) -> Vec<PathBuf> {
    let rows = homes::find(&CODEX, &[]).into_iter();
    rows.map(|row| row.dir)
        .filter(|dir| CODEX.has_imbo(home, dir))
        .collect()
}

/// Whether the server in this `config.toml` is the one of `home`.
fn names(config: &str, home: &Home) -> bool {
    let config: toml::Table = toml::from_str(config).unwrap_or_default();
    let server = config.get("mcp_servers").and_then(|s| s.get("imbo"));
    server.is_some_and(|s| {
        let of = s.get("env").and_then(|e| e.get("IMBO_HOME"));
        match of.and_then(toml::Value::as_str) {
            Some(dir) => Path::new(dir) == home.dir,
            None => home.is_primary(),
        }
    })
}

/// `Adapter::closed`, with the thread's record in the `CODEX_HOME` `config`.
fn closed_in(config: PathBuf, session_id: &str) -> Result<Folder, NoResume> {
    let path = record(&config, session_id)
        .and_then(|r| begun_in(&r))
        .ok_or_else(no_record)?;
    // A second program could only read along.
    if is_held(&config, session_id) {
        return Err(open_elsewhere());
    }
    Ok(Folder { path, config })
}

fn resuming(codex: &Path, folder: &Folder, session_id: &str) -> ResumeCommand {
    let argv = [&*codex.to_string_lossy(), "resume", session_id];
    in_a_window(folder, &[("CODEX_HOME", &folder.config)], &[], &argv)
}

fn no_program() -> NoResume {
    NoResume::new("program", "Codex isn't on PATH.")
}

/// Where Codex keeps what was said in a thread: under the day it began,
/// which is in its ID (a UUIDv7), as the clock here had it, or with the
/// archived ones. There is none before the first message.
fn record(home: &Path, thread: &str) -> Option<PathBuf> {
    let (began, _) = uuid::Uuid::parse_str(thread)
        .ok()?
        .get_timestamp()?
        .to_unix();
    let began = chrono::DateTime::from_timestamp(began as i64, 0)?;
    let end = format!("-{thread}.jsonl");
    [-1, 0, 1]
        .map(|d| (began + chrono::Duration::days(d)).format("sessions/%Y/%m/%d"))
        .into_iter()
        .map(|day| home.join(day.to_string()))
        .chain([home.join("archived_sessions")])
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(&end))
        .map(|e| e.path())
}

/// How a thread began: what the first line of its record says.
fn beginning(record: &Path) -> Option<Value> {
    let mut first = String::new();
    std::io::BufReader::new(std::fs::File::open(record).ok()?)
        .read_line(&mut first)
        .ok()?;
    let mut v: Value = serde_json::from_str(&first).ok()?;
    Some(v["payload"].take())
}

/// The folder a thread was begun in.
fn begun_in(record: &Path) -> Option<PathBuf> {
    beginning(record)?["cwd"].as_str().map(PathBuf::from)
}

/// Its folder, unless it is a script's (`codex exec`) or belongs to another
/// thread.
fn begun_by_a_person(home: &Path, thread: &str) -> Option<PathBuf> {
    let began = beginning(&record(home, thread)?)?;
    let own = began["parent_thread_id"].is_null() && began["source"] != "exec";
    began["cwd"].as_str().filter(|_| own).map(PathBuf::from)
}

fn lock_of(home: &Path, thread: &str) -> PathBuf {
    home.join(LOCKS).join(format!("{thread}.lock"))
}

fn is_held(home: &Path, thread: &str) -> bool {
    !crate::procs::locked(vec![lock_of(home, thread)]).is_empty()
}

/// Whether a `codex exec` has the thread of this lock open. It is over with
/// its turn, and what is queued for it by then is never seen.
fn by_exec(lock: &Path) -> bool {
    let lock = real(lock);
    let exec = |pid: &u32| {
        let args = crate::procs::args(*pid);
        args.iter().skip(1).any(|a| a == "exec" || a == "e")
    };
    let mut pids = crate::procs::pids().into_iter().filter(exec);
    pids.any(|pid| crate::procs::has_open(pid, &lock))
}

/// Whether the program that has the thread open is at a turn of it. Codex
/// touches the lock when it opens a thread, which tells a turn it is at from
/// one that ended with the program before.
fn in_turn(home: &Path, thread: &str) -> bool {
    let opened = std::fs::metadata(lock_of(home, thread)).and_then(|m| m.modified());
    let Some((opened, mut file)) = opened
        .ok()
        .zip(record(home, thread).and_then(|p| std::fs::File::open(p).ok()))
    else {
        return false;
    };
    type Time = chrono::DateTime<chrono::Utc>;
    let opened = Time::from(opened) - chrono::Duration::seconds(1);
    let about = file.metadata().ok();
    let size = about.as_ref().map_or(0, |m| m.len());
    let tail = tail(&mut file, size);
    let lines = tail.lines().rev();
    let mut lines = lines
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .peekable();
    let at = |v: &Value| v["timestamp"].as_str()?.parse::<Time>().ok();
    let last = match lines.peek() {
        Some(v) => at(v),
        // One line longer than that.
        None => about.and_then(|m| m.modified().ok()).map(Time::from),
    };
    if last.is_none_or(|at| at < opened) {
        return false;
    }
    let mark = lines
        .take_while(|v| at(v).is_some_and(|at| at >= opened))
        .find_map(|v| match v["payload"]["type"].as_str()? {
            "task_started" | "turn_started" => Some(true),
            "task_complete" | "turn_complete" | "turn_aborted" => Some(false),
            _ => None,
        });
    // The end of a turn is near the end of the file, its start need not be.
    mark.unwrap_or(size > TAIL)
}

/// How much of the end of a record is read.
const TAIL: u64 = 256 << 10;

fn tail(record: &mut std::fs::File, size: u64) -> String {
    let mut tail = vec![];
    let _ = record.seek(SeekFrom::Start(size.saturating_sub(TAIL)));
    let _ = record.read_to_end(&mut tail);
    String::from_utf8_lossy(&tail).into_owned()
}

/// The threads any program has open in `home`. A program that was killed
/// leaves its files behind, unlocked.
fn held_in(home: &Path) -> Vec<String> {
    let id = |p: &Path| {
        let name = p.file_name()?.to_str()?.strip_suffix(".lock")?;
        uuid::Uuid::parse_str(name).ok().map(|_| name.to_string())
    };
    let files = std::fs::read_dir(home.join(LOCKS)).into_iter().flatten();
    let files = files.flatten().map(|e| e.path());
    let held = crate::procs::locked(files.filter(|p| id(p).is_some()).collect());
    held.iter().filter_map(|p| id(p)).collect()
}

/// The command, or the one Codex's App brings along.
fn bin() -> Option<PathBuf> {
    crate::paths::which("codex").or_else(in_app)
}

/// Whether Codex's own installer put one in for `home`. Before 0.156.0 its
/// server starts from there or not at all: not from Homebrew's or npm's.
fn installed(home: &Path) -> bool {
    home.join("packages/standalone/current").exists()
}

fn in_app() -> Option<PathBuf> {
    super::in_app(
        Path::new("/"),
        &user_home(),
        "ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
        "usr/lib/chatgpt/resources/codex",
    )
}

enum Where {
    Loaded(PathBuf),
    /// Open in something other than a watched app-server.
    Elsewhere(PathBuf),
    /// Only its calls tell of it; the home is unknown when its tool process
    /// didn't get `CODEX_HOME`.
    Called(Option<PathBuf>),
}

/// What a tool process started by Codex reports; `None` when Codex didn't
/// pass it `CODEX_HOME` (`env_vars` in `[mcp_servers.imbo]`), since the
/// default home could belong to another daemon.
fn registration(session_id: String) -> Option<Registration> {
    Some(Registration {
        session_id,
        messaging_socket: None,
        messaging_token: None,
        pid: std::process::id(),
        config_dir: Some(env("CODEX_HOME")?),
    })
}

/// The path Codex itself uses: it resolves links in `CODEX_HOME`.
fn real(path: &Path) -> PathBuf {
    crate::paths::canonical(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `_meta["x-codex-turn-metadata"]`, an object or a JSON string.
fn turn_thread(meta: &Map<String, Value>) -> Option<String> {
    let v = meta.get("x-codex-turn-metadata")?;
    let obj = match v {
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        other => other.clone(),
    };
    obj.get("thread_id")
        .or_else(|| obj.get("threadId"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Codex's home directory (`~/.codex`).
fn config_dir() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".codex"))
}

/// Its settings file.
const CONFIG: &str = "config.toml";

/// Add Imbo's MCP server in the `CODEX_HOME` `dir`.
fn add_server(home: &Home, codex: &Path, dir: &Path) -> Result<(), String> {
    // Codex makes `~/.codex` the first time it runs, but turns down a
    // `CODEX_HOME` that isn't there.
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let run = |args: &[&str]| {
        run_in(codex, args, |cmd| {
            cmd.env("CODEX_HOME", dir);
        })
    };
    let _ = run(&["mcp", "remove", "imbo"]);
    let exe = exe().to_string_lossy().into_owned();
    let env = format!("IMBO_HOME={}", home.dir.display());
    let host = format!("IMBO_HOST={}", imbo_proto::TOOL_CODEX);
    let mut args = vec!["mcp", "add", "imbo", "--env", host.as_str()];
    if !home.is_primary() {
        args.extend(["--env", env.as_str()]);
    }
    args.extend(["--", exe.as_str(), "mcp"]);
    run(&args)?;
    let config = dir.join(CONFIG);
    let text = std::fs::read_to_string(&config).map_err(|e| e.to_string())?;
    let with_keys = add_keys(&text);
    if with_keys != text {
        std::fs::write(&config, with_keys).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Folders marked trusted in the `config.toml` of `home`, the last added
/// first.
fn trusted_in(home: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(home.join("config.toml")).unwrap_or_default();
    let v: toml::Table = toml::from_str(&text).unwrap_or_default();
    v.get("projects")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|(_, p)| p.get("trust_level").and_then(toml::Value::as_str) == Some("trusted"))
        .filter_map(|(path, _)| super::openable(path))
        .collect()
}

/// Keys `codex mcp add` has no flags for: uploads can outlast Codex's default
/// 60 s tool timeout (API-MCP-001), Imbo's tools run without asking each
/// time (ADR-013), and the tool process learns which `CODEX_HOME` it serves
/// (ADR-083).
const CODEX_KEYS: [(&str, &str); 3] = [
    ("tool_timeout_sec", "600"),
    ("default_tools_approval_mode", "\"approve\""),
    ("env_vars", "[\"CODEX_HOME\"]"),
];

fn keys_text() -> String {
    CODEX_KEYS
        .iter()
        .map(|(k, v)| format!("{k} = {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Put the missing `CODEX_KEYS` into the `[mcp_servers.imbo]` table that
/// `codex mcp add` wrote.
fn add_keys(config: &str) -> String {
    let lines: Vec<&str> = config.lines().collect();
    let Some(start) = lines.iter().position(|l| l.trim() == "[mcp_servers.imbo]") else {
        return config.to_string();
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| start + 1 + i);
    let missing: Vec<String> = CODEX_KEYS
        .iter()
        .filter(|(k, _)| {
            !lines[start + 1..end]
                .iter()
                .any(|l| l.trim_start().starts_with(k))
        })
        .map(|(k, v)| format!("{k} = {v}"))
        .collect();
    if missing.is_empty() {
        return config.to_string();
    }
    let mut out = lines[..=start].to_vec();
    out.extend(missing.iter().map(String::as_str));
    out.extend(&lines[start + 1..]);
    let mut s = out.join("\n");
    if config.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// The control socket of the app-server Codex runs for `home`.
pub fn socket_path(home: &Path) -> PathBuf {
    home.join("app-server-control")
        .join("app-server-control.sock")
}

pub struct Rpc {
    ws: WebSocketStream<Control>,
    next: u64,
    /// How long one answer may take.
    within: Duration,
}

impl Rpc {
    pub async fn connect(home: &Path) -> Result<Self, String> {
        Self::connect_within(home, CALL_TIMEOUT).await
    }

    async fn connect_within(home: &Path, within: Duration) -> Result<Self, String> {
        let path = socket_path(home);
        let stream = tokio::time::timeout(Duration::from_secs(2), Control::connect(&path))
            .await
            .map_err(|_| "connect timed out".to_string())?
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let (ws, _) = tokio::time::timeout(
            within,
            tokio_tungstenite::client_async("ws://localhost/", stream),
        )
        .await
        .map_err(|_| "handshake timed out".to_string())?
        .map_err(|e| format!("handshake: {e}"))?;
        let mut rpc = Rpc {
            ws,
            next: 1,
            within,
        };
        rpc.call(
            "initialize",
            json!({
                "clientInfo": { "name": "imbo", "version": crate::VERSION },
                "capabilities": {
                    // Without it an approval doesn't say what else it allows.
                    "experimentalApi": true,
                    "optOutNotificationMethods": PIECES,
                },
            }),
        )
        .await?;
        rpc.notify("initialized").await?;
        Ok(rpc)
    }

    async fn notify(&mut self, method: &str) -> Result<(), String> {
        let text = json!({ "method": method }).to_string();
        self.ws
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        let text = json!({ "id": id, "method": method, "params": params }).to_string();
        self.ws
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| e.to_string())?;
        let wait = async {
            while let Some(msg) = self.ws.next().await {
                let msg = msg.map_err(|e| e.to_string())?;
                let Message::Text(t) = msg else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&t) else {
                    continue;
                };
                if v.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(err) = v.get("error") {
                    return Err(format!("{method}: {err}"));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            Err("app-server closed the connection".to_string())
        };
        tokio::time::timeout(self.within, wait)
            .await
            .map_err(|_| format!("{method} timed out"))?
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn loaded_ids(&mut self) -> Result<Vec<String>, String> {
        let mut ids = vec![];
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let r = self
                .call("thread/loaded/list", json!({ "cursor": cursor }))
                .await?;
            if let Some(data) = r.get("data").and_then(Value::as_array) {
                ids.extend(data.iter().filter_map(|v| v.as_str().map(str::to_string)));
            }
            cursor = r
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        Ok(ids)
    }
}

#[derive(Debug, Clone)]
struct Thread {
    pub id: String,
    pub title: String,
    /// The folder it was begun in.
    pub cwd: PathBuf,
    /// What it goes on with.
    pub on: Option<Model>,
}

/// The first of `threads` begun in `folder` at `since` or later, by the time
/// in its ID (a UUIDv7): `createdAt` of a thread nobody has written in yet is
/// the time it is read.
fn first_since(threads: Vec<Thread>, folder: &Path, since: u64) -> Option<String> {
    let begun = |t: &Thread| {
        let (s, ns) = uuid::Uuid::parse_str(&t.id)
            .ok()?
            .get_timestamp()?
            .to_unix();
        Some(s * 1000 + u64::from(ns) / 1_000_000)
    };
    threads
        .into_iter()
        .filter_map(|t| Some((begun(&t)?, t)))
        .filter(|(at, t)| *at >= since && real(&t.cwd) == folder)
        .min_by_key(|(at, _)| *at)
        .map(|(_, t)| t.id)
}

/// Titles Codex writes to `session_index.jsonl` (last entry per thread wins).
fn index_titles(home: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(s) = std::fs::read_to_string(home.join("session_index.jsonl")) {
        for line in s.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(line)
                && let (Some(id), Some(name)) = (v["id"].as_str(), v["thread_name"].as_str())
            {
                out.insert(id.to_string(), name.to_string());
            }
        }
    }
    out
}

/// The IDs of all threads loaded in the app-server of `home`, and the
/// top-level ones with titles. `Ok(None)` when that app-server isn't running.
async fn loaded_threads(home: &Path) -> Result<Option<(Vec<String>, Vec<Thread>)>, String> {
    if !socket_path(home).exists() {
        return Ok(None);
    }
    let mut rpc = match Rpc::connect(home).await {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    let ids = rpc.loaded_ids().await?;
    let titles = index_titles(home);
    let mut out = vec![];
    for id in ids.clone() {
        let Ok(r) = rpc.call("thread/read", json!({ "threadId": id })).await else {
            continue;
        };
        let t = &r["thread"];
        if !t["parentThreadId"].is_null() || t["ephemeral"].as_bool() == Some(true) {
            continue;
        }
        let title = t["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| titles.get(&id).cloned())
            .or_else(|| {
                t["preview"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.chars().take(60).collect())
            })
            .unwrap_or_default();
        out.push(Thread {
            id,
            title,
            cwd: PathBuf::from(t["cwd"].as_str().unwrap_or_default()),
            on: Some(model::on(t)),
        });
    }
    rpc.close().await;
    Ok(Some((ids, out)))
}

/// Deliver into one thread. Returns how ("steer", "start" or "queue").
async fn deliver(thread: &str, text: &str, at: Where) -> Result<&'static str, String> {
    if super::fault(imbo_proto::TOOL_CODEX) {
        return Err("fault injected".into());
    }
    let home = match &at {
        Where::Loaded(home) | Where::Elsewhere(home) => home.clone(),
        Where::Called(home) => home.clone().unwrap_or_else(config_dir),
    };
    if socket_path(&home).exists()
        && let Ok(mut rpc) = Rpc::connect(&home).await
    {
        let loaded = rpc.loaded_ids().await.unwrap_or_default();
        if loaded.iter().any(|id| id == thread) {
            let r = inject(&mut rpc, thread, text).await;
            rpc.close().await;
            return r;
        }
        rpc.close().await;
    }
    // Closed since the last discovery. `codex queue` would take the message,
    // and keep it unseen until someone opens the thread.
    let closed = match &at {
        Where::Loaded(_) => true,
        Where::Elsewhere(_) | Where::Called(_) => {
            home.join(LOCKS).exists()
                && (!is_held(&home, thread) || by_exec(&lock_of(&home, thread)))
        }
    };
    if closed {
        return Err("Codex closed the session".into());
    }
    queue(thread, text, &home).await
}

/// Into a loaded thread: its running turn, or a new one.
async fn inject(rpc: &mut Rpc, thread: &str, text: &str) -> Result<&'static str, String> {
    let input = json!([{ "type": "text", "text": text, "text_elements": [] }]);
    let read = rpc
        .call("thread/read", json!({ "threadId": thread }))
        .await?;
    let active = read["thread"]["status"]["type"].as_str() == Some("active");
    if active
        && let Ok(turns) = rpc
            .call(
                "thread/turns/list",
                json!({ "threadId": thread, "limit": 1, "itemsView": "notLoaded" }),
            )
            .await
    {
        let current = turns["data"]
            .as_array()
            .and_then(|d| {
                d.iter()
                    .find(|t| t["status"].as_str() == Some("inProgress"))
            })
            .and_then(|t| t["id"].as_str())
            .map(str::to_string);
        if let Some(turn) = current {
            let r = rpc
                .call(
                    "turn/steer",
                    json!({ "threadId": thread, "expectedTurnId": turn, "input": input }),
                )
                .await;
            if r.is_ok() {
                return Ok("steer");
            }
        }
    }
    rpc.call("turn/start", json!({ "threadId": thread, "input": input }))
        .await
        .map(|_| "start")
}

/// Compacting is a turn of its own; how one that fails ended is told with
/// every other turn's end.
async fn compact(rpc: &mut Rpc, thread: &str) -> Result<(), String> {
    const ENDS_WITHIN: Duration = Duration::from_secs(600);
    let id = json!({ "threadId": thread });
    rpc.call("thread/compact/start", id.clone()).await?;
    let end = Instant::now() + ENDS_WITHIN;
    while Instant::now() < end {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let r = rpc.call("thread/read", id.clone()).await?;
        if r["thread"]["status"]["type"] != "active" {
            return Ok(());
        }
    }
    Err("Codex was still at it after 10 minutes.".into())
}

/// Load a closed thread; the error is the reason to show.
async fn load(rpc: &mut Rpc, thread: &str) -> Result<(), String> {
    let id = json!({ "threadId": thread });
    let r = match rpc.call("thread/read", id.clone()).await {
        Err(e) if e.contains(NO_RECORD) => {
            return Err("No record of this session on this computer.".into());
        }
        r => r?,
    };
    let cwd = r["thread"]["cwd"].as_str().unwrap_or_default();
    if !Path::new(cwd).is_dir() {
        return Err(format!("Its folder {cwd} is gone."));
    }
    if archived(&r["thread"]) {
        rpc.call("thread/unarchive", id).await?;
    }
    let resume = json!({ "threadId": thread, "excludeTurns": true });
    match rpc.call("thread/resume", resume).await {
        // A Codex running without its server has it open.
        Err(e) if e.contains("active writer") => {
            Err("It's open in a window that isn't connected to Imbo.".into())
        }
        r => r.map(|_| ()),
    }
}

/// Whether a thread from `thread/read` is archived.
fn archived(thread: &Value) -> bool {
    let path = Path::new(thread["path"].as_str().unwrap_or_default());
    path.parent().and_then(Path::file_name) == Some("archived_sessions".as_ref())
}

/// Connect to the app-server of `home`, started if it isn't running.
async fn serve(home: &Path) -> Result<Rpc, String> {
    let codex = bin().ok_or("Codex isn't on PATH.")?;
    let (within, late) = if home.join("packages/app-server-daemon/current").exists() {
        (
            SERVE_TIMEOUT,
            "Codex's server didn't start within 20 seconds.",
        )
    } else {
        (
            FIRST_SERVE_TIMEOUT,
            "Codex's server didn't start: it was still being set up after 45 seconds.",
        )
    };
    let started = tokio::process::Command::new(codex)
        .args(["app-server", "daemon", "start"])
        .env("CODEX_HOME", home)
        .env("PATH", crate::paths::path())
        .stdin(std::process::Stdio::null())
        .output();
    let out = tokio::time::timeout(within, started)
        .await
        .map_err(|_| late.to_string())?
        .map_err(|e| format!("Codex's server didn't start: {e}"))?;
    let said = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && said.contains("standalone Codex install not found") {
        return Rpc::connect(home).await.map_err(|_| TOO_OLD.into());
    }
    let why = said.lines().find_map(|l| l.strip_prefix("Error: "));
    let connected = Rpc::connect_within(home, SERVE_TIMEOUT).await;
    connected.map_err(|e| why.map_or(e, |why| format!("Codex's server didn't start: {why}")))
}

async fn queue(thread: &str, text: &str, home: &Path) -> Result<&'static str, String> {
    let codex = bin().ok_or("Codex isn't on PATH.")?;
    let mut cmd = tokio::process::Command::new(codex);
    cmd.args(["queue", "--thread", thread, "--message", text])
        .env("PATH", crate::paths::path())
        .env("CODEX_HOME", home)
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "codex queue timed out".to_string())?
        .map_err(|e| format!("codex queue: {e}"))?;
    if out.status.success() {
        Ok("queue")
    } else {
        let mut msg = String::from_utf8_lossy(&out.stderr).to_string();
        msg.push_str(&String::from_utf8_lossy(&out.stdout));
        Err(format!(
            "codex queue failed: {}",
            msg.trim().chars().take(300).collect::<String>()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_server_of_this_home_is_removed() {
        let home = Home {
            dir: "/h/.imbo-b".into(),
        };
        let of = |env: &str| format!("[mcp_servers.imbo]\ncommand = \"/b/imbo\"\n{env}");
        let ours = of("[mcp_servers.imbo.env]\nIMBO_HOME = \"/h/.imbo-b\"\n");
        assert!(names(&ours, &home));
        assert!(!names(&ours.replace("-b\"", "-c\""), &home));
        // The person's own home isn't named.
        assert!(!names(&of(""), &home));
        assert!(!names("model = \"gpt\"\n", &home));
        assert!(!names("[mcp_servers.imbo", &home));
    }

    #[cfg(unix)]
    #[test]
    fn codex_that_has_never_run_connects() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = std::env::temp_dir().join(format!("imbo-codex-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        // Like Codex, it refuses a `CODEX_HOME` that isn't there.
        let codex = tmp.join("codex");
        let script = r#"#!/bin/sh
[ -d "$CODEX_HOME" ] || { echo "CODEX_HOME: path does not exist" >&2; exit 1; }
[ "$2" = remove ] || printf '[mcp_servers.imbo]\ncommand = "imbo"\n' > "$CODEX_HOME/config.toml"
"#;
        std::fs::write(&codex, script).unwrap();
        std::fs::set_permissions(&codex, PermissionsExt::from_mode(0o700)).unwrap();
        let home = Home {
            dir: tmp.join("imbo"),
        };
        let dir = tmp.join(".codex");
        assert_eq!(add_server(&home, &codex, &dir), Ok(()));
        let config = std::fs::read_to_string(dir.join(CONFIG)).unwrap();
        assert!(config.contains("tool_timeout_sec"), "{config}");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn a_draft_is_told_from_what_stopped_it() {
        #[cfg(unix)]
        let status = |code: i32| std::os::unix::process::ExitStatusExt::from_raw(code << 8);
        #[cfg(windows)]
        let status = |code: i32| std::os::windows::process::ExitStatusExt::from_raw(code as u32);
        let read = |code: i32, lines: &[Value], stderr: &str| {
            let lines: Vec<String> = lines.iter().map(Value::to_string).collect();
            Drafter::read(
                &CODEX,
                &std::process::Output {
                    status: status(code),
                    stdout: lines.join("\n").into_bytes(),
                    stderr: stderr.into(),
                },
            )
        };
        let said = |text: &str| json!({ "type": "item.completed", "item": { "type": "agent_message", "text": text } });
        let failed = |text: &str| json!({ "type": "turn.failed", "error": { "message": text } });
        let done = json!({ "type": "turn.completed" });
        assert_eq!(
            read(0, &[said("Let me see."), said("v1 停在 12-30。"), done], ""),
            Ok("v1 停在 12-30。".into())
        );
        for (text, reason) in [
            (
                "You’ve hit your usage limit. Upgrade to Pro or try again at 2:55 PM.",
                DRAFT_QUOTA,
            ),
            (
                "Quota exceeded. Check your plan and billing details.",
                DRAFT_QUOTA,
            ),
            (
                "unexpected status 401 Unauthorized: Missing bearer",
                DRAFT_SIGNED_OUT,
            ),
            (
                "Your access token could not be refreshed. Please log out and sign in again.",
                DRAFT_SIGNED_OUT,
            ),
            ("stream disconnected before completion", DRAFT_OTHER),
        ] {
            let out = read(1, &[said("Let me see."), failed(text)], "");
            assert_eq!(out, Err(NoDraft(reason, text.into())));
        }
        let old = "error: Unknown feature flag: sleep_tool";
        assert_eq!(read(1, &[], old), Err(NoDraft(DRAFT_OTHER, old.into())));
    }

    #[test]
    fn every_mcp_server_is_turned_off_for_a_draft() {
        let config = "[mcp_servers.imbo]\ncommand = \"imbo\"\n[mcp_servers.my-shop_2]\nurl = \"https://a.test\"\n[mcp_servers.\"no name.d\"]\ncommand = \"x\"\n";
        assert_eq!(servers(config), ["imbo", "my-shop_2"]);
        assert!(servers("model = \"x\"").is_empty());
    }

    #[test]
    fn codex_keys_go_into_the_imbo_table() {
        let before = "[mcp_servers.other]\ntool_timeout_sec = 30\n\n[mcp_servers.imbo]\ncommand = \"/bin/imbo\"\nargs = [\"mcp\"]\n";
        let after = add_keys(before);
        assert_eq!(
            after,
            "[mcp_servers.other]\ntool_timeout_sec = 30\n\n[mcp_servers.imbo]\ntool_timeout_sec = 600\ndefault_tools_approval_mode = \"approve\"\nenv_vars = [\"CODEX_HOME\"]\ncommand = \"/bin/imbo\"\nargs = [\"mcp\"]\n"
        );
        assert_eq!(add_keys(&after), after);
        assert_eq!(add_keys("model = \"x\"\n"), "model = \"x\"\n");
    }

    #[test]
    fn a_new_thread_is_told_from_older_ones_in_the_folder() {
        let thread = |id: &str, cwd: &str| Thread {
            id: id.into(),
            title: String::new(),
            cwd: cwd.into(),
            on: None,
        };
        let threads = vec![
            thread("01a29e33-879e-7010-8164-1bbee8d41f33", "/w/demo"),
            thread("01a29e39-36df-76b1-bca1-cdc1373075d8", "/w/demo"),
            thread("01a29e39-36d0-76b1-bca1-cdc1373075d8", "/w/other"),
        ];
        let since = 0x01a2_9e39_3483;
        let folder = Path::new("/w/demo");
        assert_eq!(
            first_since(threads.clone(), folder, since).as_deref(),
            Some("01a29e39-36df-76b1-bca1-cdc1373075d8")
        );
        assert_eq!(first_since(threads, folder, since + 60_000), None);
    }

    #[test]
    fn a_closed_thread_goes_on_where_it_was_begun() {
        const ID: &str = "01a29e39-36df-76b1-bca1-cdc1373075d8";
        let home = std::env::temp_dir().join(format!("imbo-codex-{}", uuid::Uuid::new_v4()));
        let closed = || closed_in(home.clone(), ID).map_err(|no| no.reason);
        let begun = Path::new("/w/my work's 项目");
        let line = json!({ "type": "session_meta", "payload": { "id": ID, "cwd": begun } });
        let file = format!("rollout-2026-12-23T00-30-00-{ID}.jsonl");
        assert_eq!(closed(), Err("record".into()));

        let archived = home.join("archived_sessions");
        std::fs::create_dir_all(&archived).unwrap();
        std::fs::write(archived.join(&file), format!("{line}\nmore")).unwrap();
        let folder = closed().unwrap();
        assert_eq!((&*folder.path, &folder.config), (begun, &home));
        // Its day here isn't the one its ID gives in UTC.
        let (s, _) = uuid::Uuid::parse_str(ID)
            .unwrap()
            .get_timestamp()
            .unwrap()
            .to_unix();
        for day in [-1, 0, 1] {
            let day = chrono::DateTime::from_timestamp(s as i64 + day * 86400, 0).unwrap();
            let dir = home.join(day.format("sessions/%Y/%m/%d").to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::rename(archived.join(&file), dir.join(&file)).unwrap();
            assert_eq!(closed().as_ref(), Ok(&folder), "{}", dir.display());
            std::fs::rename(dir.join(&file), archived.join(&file)).unwrap();
        }

        let c = resuming(Path::new("/b/codex"), &folder, ID);
        assert_eq!(c.argv, ["/b/codex", "resume", ID]);
        assert_eq!(c.folder, begun);
        assert_eq!(c.set, [("CODEX_HOME".to_string(), home.clone())]);
        assert!(c.unset.iter().any(|k| k == "CODEX_THREAD_ID"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_thread_something_else_has_loaded_isnt_closed() {
        const ID: &str = "01a29e39-36df-76b1-bca1-cdc1373075d8";
        let home = std::env::temp_dir().join(format!("imbo-codex-{}", uuid::Uuid::new_v4()));
        for dir in ["archived_sessions", "thread-writer-locks"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        let record = home.join(format!("archived_sessions/rollout-{ID}.jsonl"));
        std::fs::write(record, r#"{"payload":{"cwd":"/w"}}"#).unwrap();
        let lock = home.join(format!("thread-writer-locks/{ID}.lock"));
        let lock = std::fs::File::create(lock).unwrap();
        // What a Codex that was killed leaves behind.
        assert!(closed_in(home.clone(), ID).is_ok());
        lock.lock().unwrap();
        assert_eq!(closed_in(home.clone(), ID).unwrap_err().reason, "window");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn a_message_to_a_thread_codex_unloaded_goes_back() {
        let home = PathBuf::from("/nonexistent/codex-home");
        let r = deliver("t1", "hi", Where::Loaded(home)).await;
        assert_eq!(r, Err("Codex closed the session".into()));
    }

    #[test]
    fn a_turn_cut_short_isnt_taken_for_one_it_is_at() {
        const THREAD: &str = "01a29e39-36d3-76b1-bca1-cdc1373075d8";
        let home = std::env::temp_dir().join(format!("imbo-codex-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(home.join("archived_sessions")).unwrap();
        std::fs::create_dir_all(home.join(LOCKS)).unwrap();
        let record = home.join(format!("archived_sessions/rollout-{THREAD}.jsonl"));
        let now = chrono::Utc::now();
        let line = |secs: i64, kind: &str, more: usize| {
            let at = (now + chrono::Duration::seconds(secs)).to_rfc3339();
            let payload = json!({ "type": kind, "text": "x".repeat(more) });
            json!({ "timestamp": at, "payload": payload }).to_string() + "\n"
        };
        let busy = |lines: &[String]| {
            std::fs::write(&record, lines.concat()).unwrap();
            in_turn(&home, THREAD)
        };
        let cut = line(-60, "task_started", 0);
        assert!(!busy(std::slice::from_ref(&cut)), "not open anywhere");
        std::fs::write(lock_of(&home, THREAD), "").unwrap();
        assert!(!busy(&[]));
        assert!(!busy(std::slice::from_ref(&cut)), "the program was killed");
        let started = line(1, "task_started", 0);
        assert!(busy(&[cut.clone(), started.clone()]));
        // What it has done since is more than what is read.
        let long = line(2, "function_call_output", 300 << 10);
        assert!(busy(&[started.clone(), long.clone()]));
        for end in ["task_complete", "turn_aborted"] {
            let end = line(3, end, 0);
            let after = line(4, "token_count", 0);
            assert!(!busy(&[started.clone(), long.clone(), end, after]));
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn a_thread_open_in_the_app_is_online_until_it_closes() {
        const CHAT: &str = "01a29e39-36df-76b1-bca1-cdc1373075d8";
        const SCRIPT: &str = "01a29e39-36d0-76b1-bca1-cdc1373075d8";
        const PART: &str = "01a29e39-36d1-76b1-bca1-cdc1373075d8";
        const NEW: &str = "01a29e39-36d2-76b1-bca1-cdc1373075d8";
        let home = std::env::temp_dir().join(format!("imbo-codex-{}", uuid::Uuid::new_v4()));
        for dir in ["archived_sessions", LOCKS] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        for (id, source, parent) in [
            (CHAT, json!("vscode"), Value::Null),
            (SCRIPT, json!("exec"), Value::Null),
            (PART, json!({ "subagent": {} }), json!(CHAT)),
        ] {
            let began = json!({ "cwd": "/w/demo", "source": source, "parent_thread_id": parent });
            let line = json!({ "type": "session_meta", "payload": began }).to_string();
            let record = home.join(format!("archived_sessions/rollout-{id}.jsonl"));
            std::fs::write(record, line).unwrap();
        }
        let name = json!({ "id": CHAT, "thread_name": "登录页" }).to_string();
        std::fs::write(home.join("session_index.jsonl"), name).unwrap();
        std::fs::write(home.join(LOCKS).join(".coordination.lock"), "").unwrap();
        let lock = |id| {
            let file = std::fs::File::create(lock_of(&home, id)).unwrap();
            file.lock().unwrap();
            file
        };
        let locks = [CHAT, SCRIPT, PART, NEW].map(lock);
        let c = codex();
        // What isn't noted yet goes into Imbo's own folder.
        c.state.lock().unwrap().noted.insert(CHAT.into());
        let open = async || {
            let mut all = c.open_in(vec![home.clone()]).await.unwrap();
            all.sort_by(|a, b| a.session_id.cmp(&b.session_id));
            all
        };
        let all = open().await;
        assert_eq!(all.len(), 1);
        assert_eq!((&*all[0].session_id, &*all[0].title), (CHAT, "登录页"));
        assert_eq!(all[0].folder.as_deref(), Some(Path::new("/w/demo")));
        assert_eq!(c.channel(CHAT), "queue");
        assert!(matches!(c.home_of(CHAT), Where::Elsewhere(h) if h == home));

        // A script is there once it has called, both go when they close.
        c.adopt(SCRIPT);
        c.adopt(CHAT);
        assert_eq!(open().await.len(), 2);
        // Closing the file isn't enough: a process another test starts at that
        // moment has it too.
        for file in locks {
            file.unlock().unwrap();
        }
        let r = deliver(CHAT, "hi", c.home_of(CHAT)).await;
        assert_eq!(r, Err("Codex closed the session".into()));
        assert!(open().await.is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }

    fn codex() -> Codex {
        Codex {
            state: Mutex::new(State {
                adopted: BTreeMap::new(),
                loaded: BTreeMap::new(),
                elsewhere: BTreeMap::new(),
                models: BTreeMap::new(),
                homes: BTreeMap::new(),
                noted: BTreeSet::new(),
            }),
            turns: Mutex::default(),
        }
    }

    #[cfg(unix)]
    fn reg(session_id: &str, home: Option<&Path>) -> Registration {
        Registration {
            session_id: session_id.into(),
            messaging_socket: None,
            messaging_token: None,
            pid: 1,
            config_dir: home.map(|h| h.to_string_lossy().into_owned()),
        }
    }

    #[cfg(unix)]
    #[test]
    fn reported_homes_are_watched_once_each() {
        let dir = std::env::temp_dir().join(format!("imbo-codex-homes-{}", std::process::id()));
        let home = dir.join("vin");
        let link = dir.join("vin-link");
        std::fs::create_dir_all(&home).unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let c = codex();
        assert!(c.register(reg("", Some(&home))).is_none());
        c.register(reg("", Some(&link)));
        c.register(reg("", None));
        let homes = c.homes();
        assert_eq!(homes[0], real(&config_dir()));
        assert_eq!(homes.iter().filter(|h| **h == real(&home)).count(), 1);
        assert_eq!(homes.len(), 2);
        c.register(reg("t1", Some(&link)));
        assert!(matches!(c.home_of("t1"), Where::Called(Some(h)) if h == real(&home)));
        assert!(matches!(c.home_of("t2"), Where::Called(None)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
