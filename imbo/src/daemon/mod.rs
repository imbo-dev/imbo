//! `imbo daemon`: one per computer. Holds the device token, keeps the
//! WebSocket to the server, tracks sessions and puts messages into them.

mod activity;
mod asks;
mod consult;
mod controls;
mod dedupe;
mod draft;
mod end;
mod files;
mod folders;
mod inbox;
pub mod jobs;
mod link;
pub mod listen;
mod models;
pub mod resume;
mod sends;
mod sessions;
mod socket;
pub mod spawn;
pub mod taken;
mod tools;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::Context;
use imbo_proto::frames::{ClientFrame, Delivery, Notice};
use tokio::sync::{Notify, mpsc, watch};
use tracing::{info, warn};
use uuid::Uuid;

use crate::adapters;
use crate::paths::{Credentials, Home};
use sessions::{Key, Sessions};

#[derive(Default)]
pub struct LinkState {
    pub connected: bool,
    pub revoked: bool,
    pub last_error: Option<String>,
    /// The server's minimum client version, when this program is older (REQ-048).
    pub outdated: Option<String>,
}

pub struct Daemon {
    pub home: Home,
    creds: RwLock<Option<Credentials>>,
    pub sessions: Mutex<Sessions>,
    out: Mutex<Option<mpsc::UnboundedSender<ClientFrame>>>,
    pub link: Mutex<LinkState>,
    pub notices: Mutex<VecDeque<Notice>>,
    dedupe: Mutex<dedupe::Dedupe>,
    queues: Mutex<HashMap<Key, mpsc::UnboundedSender<Delivery>>>,
    canceled: Mutex<HashSet<(i64, Uuid)>>,
    /// Deliveries whose first ack `IMBO_FAULT_INJECT=lose-ack` dropped.
    lost_acks: Mutex<HashSet<(i64, Uuid)>>,
    /// Sessions with a delivery sent back to the server: only these pull in
    /// the prompt hooks (API-LOCAL-003).
    pub nacked: Mutex<HashSet<Key>>,
    taking: Mutex<inbox::Taking>,
    sends: Mutex<sends::Sends>,
    /// The server heard, or won't, of messages that arrived.
    told: Notify,
    /// Closed sessions being opened, each by one at a time.
    opening: Mutex<resume::Opening>,
    uploads: Mutex<files::Recent>,
    fetch_locks: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    model_locks: Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>,
    /// One upload at a time per file (SHA-256, name): a caller that gave up
    /// waiting and asks again joins the upload still running.
    upload_locks: Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>,
    jobs: Mutex<jobs::Jobs>,
    taken: Mutex<taken::Taken>,
    asks: Mutex<asks::Asks>,
    compacts: controls::Compacts,
    spawns: Mutex<spawn::Spawns>,
    drafts: Mutex<draft::Drafts>,
    /// The credentials changed.
    pub reload: watch::Sender<()>,
    pub presence_dirty: Notify,
    pub shutdown: Notify,
}

pub type D = Arc<Daemon>;

impl Daemon {
    fn new(home: Home) -> Self {
        Self {
            creds: RwLock::new(home.credentials()),
            dedupe: Mutex::new(dedupe::Dedupe::load(home.state().join("delivered.log"))),
            sessions: Mutex::new(Sessions::new(home.folders_key(), folders::loose(&home))),
            out: Mutex::new(None),
            link: Mutex::new(LinkState::default()),
            notices: Mutex::new(VecDeque::new()),
            queues: Mutex::new(HashMap::new()),
            canceled: Mutex::new(HashSet::new()),
            lost_acks: Mutex::new(HashSet::new()),
            nacked: Mutex::new(HashSet::new()),
            taking: Mutex::default(),
            sends: Mutex::default(),
            told: Notify::new(),
            opening: Mutex::default(),
            uploads: Mutex::new(HashMap::new()),
            fetch_locks: Mutex::new(HashMap::new()),
            model_locks: Mutex::new(HashMap::new()),
            upload_locks: Mutex::new(HashMap::new()),
            jobs: Mutex::new(jobs::Jobs::load(&home)),
            taken: Mutex::new(taken::Taken::load(&home)),
            asks: Mutex::default(),
            compacts: Default::default(),
            spawns: Mutex::default(),
            drafts: Mutex::default(),
            home,
            reload: watch::Sender::new(()),
            presence_dirty: Notify::new(),
            shutdown: Notify::new(),
        }
    }

    pub fn creds(&self) -> Option<Credentials> {
        self.creds.read().unwrap().clone()
    }

    pub fn reload_creds(&self) {
        let device = |c: &Option<Credentials>| c.as_ref().map(|c| c.device_id.clone());
        let moved = {
            let mut creds = self.creds.write().unwrap();
            let before = device(&creds);
            *creds = self.home.credentials();
            device(&creds) != before
        };
        if moved {
            self.asks.lock().unwrap().drop_all();
            self.spawns.lock().unwrap().drop_asks();
            self.drafts.lock().unwrap().drop_all();
        }
        self.uploads.lock().unwrap().clear();
        {
            let mut l = self.link.lock().unwrap();
            l.revoked = false;
            l.outdated = None;
        }
        self.reload.send_replace(());
    }

    /// Keep the name and email shown on this computer as the server has them.
    fn known_as(&self, a: &imbo_proto::api::Account) {
        let mut creds = self.creds.write().unwrap();
        if let Some(c) = creds.as_mut().filter(|c| c.account_id == a.id) {
            let email = a.email.clone().unwrap_or_else(|| c.email.clone());
            if (&c.name, &c.email) != (&a.name, &email) {
                (c.name, c.email) = (a.name.clone(), email);
                let _ = self.home.save_credentials(c);
            }
        }
    }

    /// End this computer's sign-in on the server. `false` when the server
    /// couldn't be told; here it ends either way.
    async fn end_sign_in(&self, c: &Credentials) -> bool {
        let r = crate::net::request(
            &c.server,
            "POST",
            "/v1/auth/logout",
            Some(&c.token),
            None,
            None,
        )
        .await;
        match r {
            Err(p) if !p.is(imbo_proto::ErrorCode::Unauthorized) => {
                warn!(account = c.account_id, error = %p.detail, "couldn't sign out on the server");
                false
            }
            _ => true,
        }
    }

    /// The desktop App signed in as `new`: the old sign-in ends first.
    pub async fn sign_in(&self, new: Credentials) -> anyhow::Result<()> {
        if let Some(old) = self.creds().filter(|o| o.device_id != new.device_id) {
            self.end_sign_in(&old).await;
            if old.account_id != new.account_id {
                self.notices.lock().unwrap().clear();
            }
        }
        let config = self.home.config();
        if config.server != new.server {
            self.home.save_config(&crate::paths::Config {
                server: new.server.clone(),
                ..config
            })?;
        }
        self.home.save_credentials(&new)?;
        info!(account = new.account_id, "signed in");
        self.reload_creds();
        Ok(())
    }

    pub async fn sign_out(&self) {
        if let Some(c) = self.creds() {
            self.end_sign_in(&c).await;
            self.home.clear_credentials();
            self.notices.lock().unwrap().clear();
            info!(account = c.account_id, "signed out");
            self.reload_creds();
        }
    }

    /// The server refused `token`; not news once another one is in use.
    pub fn revoked(&self, token: &str) {
        let mut l = self.link.lock().unwrap();
        if self.creds().is_some_and(|c| c.token == token) {
            l.revoked = true;
            l.last_error = Some("this computer's sign-in was revoked; run `imbo login`".into());
        }
    }

    pub fn send_frame(&self, f: ClientFrame) -> bool {
        match self.out.lock().unwrap().as_ref() {
            Some(tx) => tx.send(f).is_ok(),
            None => false,
        }
    }

    pub fn push_notice(&self, n: Notice) {
        info!(kind = %n.kind, note = n.note.as_deref().unwrap_or(""), "notice: {}", n.text);
        let mut q = self.notices.lock().unwrap();
        q.push_front(n);
        q.truncate(20);
    }

    /// Send presence changes now (if connected). Once this returns they are
    /// on their way, whichever caller took them: a job's session has to be
    /// known before the job is said to be open.
    pub fn flush_presence(&self) {
        if self.out.lock().unwrap().is_none() {
            return;
        }
        self.told(|sessions, hidden| {
            let changes = sessions.changes(hidden);
            if !changes.is_empty() {
                for c in &changes {
                    info!(tool = %c.tool, session = %c.session_id, title = %c.title, online = c.online, "presence");
                }
                self.send_frame(ClientFrame::Presence { sessions: changes });
            }
        });
    }

    /// What `list` makes of the sessions, given those the server doesn't
    /// hear of yet.
    fn told<T>(&self, list: impl FnOnce(&mut Sessions, &[Key]) -> T) -> T {
        let jobs = self.jobs.lock().unwrap();
        let spawns = self.spawns.lock().unwrap();
        let mut sessions = self.sessions.lock().unwrap();
        let mut hidden = jobs.not_begun(&sessions);
        hidden.extend(spawns.unknown(&sessions));
        let begun = jobs.begun();
        hidden.retain(|k| !begun.contains(k));
        sessions.have_jobs(&begun);
        list(&mut sessions, &hidden)
    }

    /// FLOW-WAKE: open a closed session in the background, wait for it to
    /// come online and tell the server how it went. Once per session at a
    /// time, and not while a terminal window opens it.
    fn wake(self: &Arc<Self>, agent_id: Uuid, tool: String, session_id: String) {
        let key = (tool, session_id);
        let begun = self.opening.lock().unwrap().wake(&key);
        match begun {
            Ok(()) => {}
            Err(resume::By::Waking) => {
                info!(session = %key.1, "already opening this session");
                return;
            }
            Err(by @ resume::By::Window(_)) => {
                let error = Some(by.no().why);
                self.send_frame(ClientFrame::Woken { agent_id, error });
                return;
            }
        }
        let me = self.clone();
        tokio::spawn(async move {
            let error = me.open(&key).await.err();
            me.opening.lock().unwrap().woken(&key);
            match &error {
                Some(e) => warn!(session = %key.1, error = %e, "couldn't open the session"),
                None => info!(session = %key.1, "session opened"),
            }
            me.send_frame(ClientFrame::Woken { agent_id, error });
        });
    }

    async fn open(&self, key: &Key) -> Result<(), String> {
        let online = || {
            self.sessions
                .lock()
                .unwrap()
                .get(key)
                .is_some_and(|e| e.online)
        };
        if online() {
            return Ok(());
        }
        match key.0.as_str() {
            imbo_proto::TOOL_CLAUDE => {
                let id = key.1.clone();
                tokio::task::spawn_blocking(move || adapters::claude::wake(&id))
                    .await
                    .map_err(|e| format!("Imbo couldn't open it: {e}"))??;
            }
            imbo_proto::TOOL_CODEX if spawn::allowed(&self.home) => {
                adapters::codex::CODEX.wake(&key.1).await?;
            }
            imbo_proto::TOOL_CODEX => return Err(spawn::OFF.into()),
            _ => return Err("Imbo can't open this tool's sessions.".into()),
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !online() {
            if tokio::time::Instant::now() > deadline {
                return Err("It didn't come online within 30 seconds.".into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    }

    fn enqueue(self: &Arc<Self>, d: Delivery) {
        let key = (d.tool.clone(), d.session_id.clone());
        let mut queues = self.queues.lock().unwrap();
        if let Some(tx) = queues.get(&key)
            && tx.send(d.clone()).is_ok()
        {
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(d);
        queues.insert(key.clone(), tx);
        let me = self.clone();
        tokio::spawn(async move { me.worker(key, rx).await });
    }

    fn ack(&self, d: &Delivery, via: &str) {
        self.dedupe.lock().unwrap().add(d.message.id, d.agent_id);
        if adapters::fault("lose-ack")
            && self
                .lost_acks
                .lock()
                .unwrap()
                .insert((d.message.id, d.agent_id))
        {
            info!(msg = d.message.id, "dropped the first ack (lose-ack)");
            return;
        }
        self.send_frame(ClientFrame::Ack {
            message_id: d.message.id,
            agent_id: d.agent_id,
            via: via.into(),
        });
    }

    /// Send the delivery back to the server; the session's prompt hooks
    /// then take its messages (API-LOCAL-003).
    fn nack(&self, d: &Delivery, reason: &str) {
        self.nacked
            .lock()
            .unwrap()
            .insert((d.tool.clone(), d.session_id.clone()));
        self.send_back(d, reason);
    }

    /// Send the delivery back to the server, which pushes it again later.
    fn send_back(&self, d: &Delivery, reason: &str) {
        self.send_frame(ClientFrame::Nack {
            message_id: d.message.id,
            agent_id: d.agent_id,
            reason: reason.into(),
        });
    }

    /// Attachments first, so the message can name local paths (ADR-012).
    async fn download(self: &Arc<Self>, d: &Delivery) -> Vec<imbo_proto::local::LocalFile> {
        if !crate::files::has_files(&d.message) {
            return vec![];
        }
        files::fetch(self, &d.message, None).await
    }

    fn is_canceled(&self, d: &Delivery) -> bool {
        let id = (d.message.id, d.agent_id);
        self.canceled.lock().unwrap().contains(&id)
    }

    /// Canceled or already put in: nothing to deliver (acked when it was put
    /// in before).
    fn settled(&self, d: &Delivery) -> bool {
        let id = (d.message.id, d.agent_id);
        if self.canceled.lock().unwrap().remove(&id) {
            info!(msg = id.0, "skipped canceled delivery");
            return true;
        }
        if self.dedupe.lock().unwrap().contains(id.0, id.1) {
            self.ack(d, "inject");
            return true;
        }
        false
    }

    /// One queue per session so its messages go in one at a time, in order.
    async fn worker(self: Arc<Self>, key: Key, mut rx: mpsc::UnboundedReceiver<Delivery>) {
        while let Some(d) = rx.recv().await {
            let tool = adapters::get(&key.0);
            while tool.is_some_and(|t| t.occupied(&key.1)) && !self.is_canceled(&d) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if self.settled(&d) {
                continue;
            }
            if spawn::is_said(&self, &key, &d.message) {
                self.ack(&d, "inject");
                continue;
            }
            let entry = self.sessions.lock().unwrap().get(&key).cloned();
            let Some(entry) = entry.filter(|e| e.online) else {
                self.nack(&d, "session-offline");
                continue;
            };
            let Some(tool) = adapters::get(&key.0).filter(|_| !entry.fake) else {
                self.nack(&d, "no-channel");
                continue;
            };
            if tool.listens() && !listen::waiting(&key.0, &key.1) {
                self.nack(&d, "no-listener");
                continue;
            }
            if let Err(reason) = tool.ready(&key.1) {
                self.nack(&d, reason);
                continue;
            }
            if tool.listens() {
                // Whatever arrived together goes into one notice. The
                // messages stay on the server until the agent takes them
                // with the inbox tool; ones announced too often wait for
                // the session's next prompt instead.
                let mut batch = vec![d];
                while let Ok(more) = rx.try_recv() {
                    if !self.settled(&more) {
                        batch.push(more);
                    }
                }
                let (batch, spent): (Vec<_>, Vec<_>) = batch
                    .into_iter()
                    .partition(|d| listen::may_notice(&key, d.message.id));
                spent.iter().for_each(|d| self.nack(d, "notice-limit"));
                if batch.is_empty() {
                    continue;
                }
                let ms: Vec<_> = batch.iter().map(|d| &d.message).collect();
                let text = crate::render::for_listen(&ms);
                match listen::hand_over(&key, text).await {
                    Ok(()) => {
                        info!(session = %key.1, count = batch.len(), "listener told of messages");
                        let ids: Vec<_> = batch.iter().map(|d| d.message.id).collect();
                        listen::noticed(&key, &ids);
                        for d in &batch {
                            self.send_back(d, "noticed");
                            consult::delivered(&self, &key, &d.message);
                        }
                    }
                    Err(reason) => batch.iter().for_each(|d| self.nack(d, &reason)),
                }
                continue;
            }
            let files = self.download(&d).await;
            match tool.deliver(&key.1, &d.message, &files).await {
                Ok(()) => {
                    self.ack(&d, "inject");
                    consult::delivered(&self, &key, &d.message);
                }
                Err(e) => self.nack(&d, &format!("inject-failed: {e}")),
            }
        }
    }
}

fn lock_single_instance(home: &Home) -> anyhow::Result<std::fs::File> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.dir.join("daemon.lock"))
        .context("open daemon.lock")?;
    if f.try_lock().is_err() {
        anyhow::bail!(
            "another imbo daemon is already running for {}",
            home.dir.display()
        );
    }
    Ok(f)
}

pub async fn run() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("IMBO_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(false)
        .with_target(false)
        .init();
    let home = crate::paths::Home::resolve();
    home.ensure()?;
    let _lock = match lock_single_instance(&home) {
        Ok(l) => l,
        Err(e) => {
            info!("{e}");
            return Ok(());
        }
    };
    std::fs::write(home.pid_file(), std::process::id().to_string())?;
    // On macOS and Linux nothing of an update stays.
    #[cfg(windows)]
    if let Some(dir) = crate::paths::exe().parent() {
        crate::update::clear(dir);
    }
    #[cfg(windows)]
    if let Err(e) = crate::procs::let_leave() {
        warn!(error = %e, "what the daemon starts can't leave its job");
    }
    crate::files::sweep_outbox(&home);
    resume::sweep(&home);
    let daemon = Arc::new(Daemon::new(home.clone()));
    info!(version = crate::VERSION, home = %home.dir.display(), "imbo daemon starting");
    let listener = imbo_proto::socket::bind(&home.socket())?;
    tokio::spawn(socket::serve(daemon.clone(), listener));
    spawn::close_half_open(&daemon);
    tokio::spawn(monitor(daemon.clone()));
    tokio::spawn(link::run(daemon.clone()));
    tokio::spawn(check_updates(daemon.clone()));
    tokio::spawn(jobs::watch(daemon.clone()));
    tokio::spawn(taken::watch(daemon.clone()));
    tokio::spawn(asks::watch(daemon.clone()));
    tokio::spawn(activity::watch(daemon.clone()));
    tokio::spawn(crate::bundle::watch(home.clone()));

    #[cfg(unix)]
    let mut term = {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::terminate())?
    };
    #[cfg(windows)]
    let mut term = tokio::signal::windows::ctrl_close()?;
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
        _ = daemon.shutdown.notified() => {}
    }
    info!("imbo daemon stopping");
    let _ = std::fs::remove_file(home.socket());
    let _ = std::fs::remove_file(home.pid_file());
    Ok(())
}

/// Session discovery: each tool as often as its adapter asks, counted in
/// ticks of 2.5 s.
async fn monitor(d: D) {
    const TICK: Duration = Duration::from_millis(2500);
    let mut tick: u64 = 0;
    loop {
        for a in adapters::all() {
            let every = (a.poll_every().as_millis() / TICK.as_millis()).max(1) as u64;
            if !tick.is_multiple_of(every) {
                continue;
            }
            match a.discover().await {
                Ok(found) => d.sessions.lock().unwrap().apply(a.id(), found),
                Err(e) => warn!(tool = a.id(), error = %e, "session discovery failed"),
            }
        }
        tick += 1;
        d.flush_presence();
        tokio::select! {
            _ = tokio::time::sleep(TICK) => {}
            _ = d.presence_dirty.notified() => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// Look for a newer release 10 s after start, then once a day (REQ-046).
async fn check_updates(d: D) {
    tokio::time::sleep(Duration::from_secs(10)).await;
    loop {
        match tokio::task::spawn_blocking(crate::update::fetch_latest).await {
            Ok(Ok(v)) => {
                info!(latest = %v, "checked for a new version");
                crate::update::save_latest(&d.home, &v);
            }
            Ok(Err(e)) => warn!(error = %format!("{e:#}"), "version check failed"),
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
    }
}
