//! Programs' jobs on this computer: each gets a session of its own, which is
//! watched while the job is open and closed when it is over. Which programs
//! may, with what tool and where, is kept on this computer, so nothing the
//! server sends can open anything else.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use imbo_proto::api::{JobContent, JobReport, JobResponse, QuestionContent};
use imbo_proto::frames::{ClientFrame, JobOrder};
use imbo_proto::local::LocalResponse;
use imbo_proto::sheet::{By, Sheet};
use imbo_proto::{ErrorCode, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};
use uuid::Uuid;

use super::sessions::Sessions;
use super::{D, socket, spawn};
use crate::adapters::models::{Pick, named, tidy};
use crate::adapters::{self, Adapter, Doing, Folder};
use crate::fit;
use crate::job;
use crate::paths::{Home, write_private};
use crate::sheets;

/// Where a program set up here works.
#[derive(Clone, Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub tool: String,
    #[serde(flatten)]
    pub folder: Folder,
    /// It does the task sheets committed there and nothing else.
    #[serde(default)]
    pub sheets: bool,
    /// It is for trying sheets out from this computer (`imbo dev`), before
    /// they are committed.
    #[serde(default)]
    pub dev: bool,
}

pub fn places(home: &Home) -> BTreeMap<Uuid, Place> {
    std::fs::read(home.programs_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// One command at a time, so that none loses what another just wrote.
pub fn change_places(
    home: &Home,
    f: impl FnOnce(&mut BTreeMap<Uuid, Place>),
) -> anyhow::Result<()> {
    let lock = std::fs::File::create(home.programs_path().with_extension("lock"))?;
    lock.lock()?;
    let mut all = places(home);
    f(&mut all);
    write_private(
        &home.programs_path(),
        &serde_json::to_vec_pretty(&all).unwrap_or_default(),
    )
}

/// Alibaba Cloud's Coding Plan forbids use by programs.
/// <https://help.aliyun.com/zh/model-studio/coding-plan>
const PLANS: [&str; 2] = [
    "coding.dashscope.aliyuncs.com",
    "coding-intl.dashscope.aliyuncs.com",
];
pub const ON_A_PLAN: &str = "is signed in with an Alibaba Cloud Coding Plan, which only allows use by a person at the tool, not by programs. Sign it in with an API key first.";

pub fn on_a_plan(a: &dyn Adapter, folder: &Folder) -> bool {
    a.endpoints(folder).iter().any(|url| is_plan(url))
}

fn is_plan(url: &str) -> bool {
    PLANS.iter().any(|p| url.contains(p))
}

/// What the server still has to be told about a job.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Owed {
    Report(JobReport),
    Ended { error: String, reason: String },
}

/// A job whose session is open.
#[derive(Clone, Serialize, Deserialize)]
struct Held {
    tool: String,
    folder: Folder,
    session: String,
    /// What its sheet had it opened with, by name.
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    schema: Option<Value>,
    #[serde(default)]
    owed: Option<Owed>,
    /// The session has asked the owner and has no answer yet.
    #[serde(default)]
    asked: bool,
    /// Answers the session doesn't have yet, by the question's number.
    #[serde(default)]
    answers: Vec<(i32, String)>,
    #[serde(default)]
    heard: Vec<i32>,
    /// The session has said its last word; all it does now is end its turn.
    #[serde(default)]
    handed_in: bool,
    /// The session is only here to be closed: the job is over, or didn't
    /// begin. On disk, so that a daemon that restarts still closes it.
    #[serde(default)]
    closing: bool,
    /// The session had the job.
    #[serde(default)]
    begun: bool,
    #[serde(skip)]
    seen: Seen,
}

/// What was seen of the session since this daemon started.
#[derive(Clone, Default)]
struct Seen {
    online: bool,
    /// Looks in a row that didn't find it, that found its turn over, and
    /// that found the tool waiting at the computer.
    missing: u32,
    idle: u32,
    waits: u32,
    nudges: u32,
    /// The card for what the tool waits for, if there is one.
    card: Option<Uuid>,
    /// The server was told whether the tool waits at the computer, and with
    /// which card.
    told: Option<(bool, Option<Uuid>)>,
    /// An answer is on its way into the session.
    busy: bool,
}

pub struct Jobs {
    home: Home,
    since: Instant,
    /// Sessions being opened; `true` once the job was stopped meanwhile.
    opening: HashMap<Uuid, bool>,
    /// Sessions the tool is opening and hasn't named: one it had ready is
    /// there before it says so.
    unnamed: HashMap<Uuid, spawn::Opens>,
    /// Jobs that got no session, and why, until the server says it knows.
    refused: HashMap<Uuid, (String, String)>,
    held: HashMap<Uuid, Held>,
}

impl Jobs {
    pub fn load(home: &Home) -> Self {
        let mut held = HashMap::new();
        for e in std::fs::read_dir(dir(home)).into_iter().flatten().flatten() {
            let path = e.path();
            let id = path.file_stem().and_then(|s| s.to_str()?.parse().ok());
            let job = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
            if let (Some(id), Some(job)) = (id, job) {
                held.insert(id, job);
            }
        }
        Self {
            home: home.clone(),
            since: Instant::now(),
            opening: HashMap::new(),
            unnamed: HashMap::new(),
            refused: HashMap::new(),
            held,
        }
    }

    /// Every job the server may count on being here.
    pub fn ids(&self) -> Vec<Uuid> {
        let open = self.held.iter().filter(|(_, h)| !h.closing);
        let all = open.map(|(id, _)| id).chain(self.opening.keys());
        all.chain(self.refused.keys()).copied().collect()
    }

    /// Sessions opened for a job that they don't have yet, or never got: the
    /// server doesn't hear of them, or the owner's contacts would see them.
    pub fn not_begun(&self, sessions: &Sessions) -> Vec<super::Key> {
        let new = self.held.values().filter(|h| !h.begun);
        let named = new.map(|h| (h.tool.clone(), h.session.clone()));
        let unnamed = self.unnamed.values().flat_map(|o| o.may_be(sessions));
        named.chain(unnamed).collect()
    }

    /// The sessions of the jobs that have begun.
    pub fn begun(&self) -> Vec<super::Key> {
        let begun = self.held.values().filter(|h| h.begun);
        begun.map(|h| (h.tool.clone(), h.session.clone())).collect()
    }

    /// Whether the job goes on here.
    fn goes_on(&self, id: Uuid) -> bool {
        self.held.get(&id).is_some_and(|h| !h.closing)
    }

    /// Change a held job, on disk too.
    fn change(&mut self, id: Uuid, f: impl FnOnce(&mut Held)) {
        let Some(h) = self.held.get_mut(&id) else {
            return;
        };
        f(h);
        let path = dir(&self.home).join(format!("{id}.json"));
        let _ = std::fs::create_dir_all(dir(&self.home));
        if let Err(e) = write_private(&path, &serde_json::to_vec(h).unwrap_or_default()) {
            warn!(job = %id, error = %e, "couldn't save the job");
        }
    }

    fn see<T>(&mut self, id: Uuid, f: impl FnOnce(&mut Seen) -> T) -> Option<T> {
        self.held.get_mut(&id).map(|h| f(&mut h.seen))
    }

    fn forget(&mut self, id: Uuid) {
        let _ = std::fs::remove_file(dir(&self.home).join(format!("{id}.json")));
        self.held.remove(&id);
    }

    fn of_session(&self, tool: &str, session: &str) -> Option<(Uuid, Held)> {
        self.held
            .iter()
            .find(|(_, h)| h.tool == tool && h.session == session)
            .map(|(id, h)| (*id, h.clone()))
    }
}

fn dir(home: &Home) -> PathBuf {
    home.state().join("jobs")
}

pub(super) fn tool_name(a: &dyn Adapter) -> String {
    format!("{}job", a.tool_prefix())
}

// ---- Opening ----

pub fn begin(d: D, order: JobOrder) {
    let id = order.job_id;
    {
        let mut jobs = d.jobs.lock().unwrap();
        if jobs.ids().contains(&id) {
            return;
        }
        jobs.opening.insert(id, false);
    }
    tokio::spawn(async move {
        // One from before a restart may still be closing.
        while d.jobs.lock().unwrap().held.contains_key(&id) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        {
            let mut jobs = d.jobs.lock().unwrap();
            if jobs.opening.get(&id) == Some(&true) {
                jobs.opening.remove(&id);
                return;
            }
        }
        let opened = match look_up(&d, order).await {
            Ok(Work::Here(work)) => open(&d, &work).await,
            Ok(Work::Channel) => {
                info!(job = %id, "sheet vouched for");
                d.jobs.lock().unwrap().opening.remove(&id);
                d.send_frame(ClientFrame::JobVouched { job_id: id });
                return;
            }
            Err(why) => Err(why),
        };
        let begun = {
            let mut jobs = d.jobs.lock().unwrap();
            let stopped = jobs.opening.remove(&id) == Some(true);
            match &opened {
                Ok(()) if !stopped => jobs.change(id, |h| {
                    h.closing = false;
                    h.begun = true;
                }),
                Err(why) if !stopped => {
                    jobs.refused.insert(id, why.clone());
                }
                _ => {}
            }
            jobs.held.get(&id).filter(|h| !h.closing).cloned()
        };
        if let Some(h) = begun {
            info!(job = %id, session = %h.session, "job opened");
            // The server looks the session up by this presence.
            d.flush_presence();
            d.send_frame(opened_frame(id, &h));
            return;
        }
        if let Err((error, reason)) = opened {
            warn!(job = %id, error, reason, "job not opened");
            d.send_frame(ended_frame(id, error, reason));
        }
        close(d, id).await;
    });
}

fn opened_frame(job_id: Uuid, h: &Held) -> ClientFrame {
    ClientFrame::JobOpened {
        job_id,
        tool: h.tool.clone(),
        session_id: h.session.clone(),
        model: h.model.clone(),
        effort: h.effort.clone(),
    }
}

fn ended_frame(job_id: Uuid, error: String, reason: String) -> ClientFrame {
    ClientFrame::JobEnded {
        job_id,
        error,
        content: JobContent {
            reason: (!reason.is_empty()).then_some(reason),
            ..Default::default()
        },
    }
}

fn no(why: impl Into<String>) -> (String, String) {
    ("not_opened".into(), why.into())
}

/// What an order comes down to on this computer.
enum Work {
    /// A session of its own.
    Here(Here),
    /// The channel's sessions do it; its sheet was all there was to look up.
    Channel,
}

struct Here {
    order: JobOrder,
    adapter: &'static dyn Adapter,
    folder: Folder,
    pick: Option<Pick>,
    /// A word on the task for the session.
    about: Option<String>,
}

/// Who does the job, and with what. What a sheet says is read here again:
/// the server's word for it doesn't count, nor for its being committed.
async fn look_up(d: &D, mut o: JobOrder) -> Result<Work, (String, String)> {
    let place = places(&d.home)
        .remove(&o.program_id)
        .ok_or_else(|| no("This program isn't set up on this computer."))?;
    let folder = place.folder;
    if !folder.path.is_dir() {
        return Err(no(format!("Its folder {} is gone.", folder.path.display())));
    }
    let adapter = |tool: &str| {
        let a = adapters::get(tool).filter(|a| a.opens_quietly());
        a.ok_or_else(|| no("Imbo can't open this tool."))
    };
    let Some(file) = o.content.sheet.take() else {
        if place.sheets {
            return Err(no(
                "This program only does the task sheets committed in its folder. Send one, or set the program up again with --any-task.",
            ));
        }
        return Ok(Work::Here(Here {
            adapter: adapter(&place.tool)?,
            order: o,
            folder,
            pick: None,
            about: None,
        }));
    };
    let sheet = Sheet::parse(&file.name, &file.text)
        .map_err(|w| no(format!("imbo/{}.md, {w}.", file.name)))?;
    if o.content.dev && !place.dev {
        return Err(no(
            "Only `imbo dev` on this computer can try out a sheet that isn't committed.",
        ));
    }
    let mut about = None;
    if !o.content.dev {
        let c = sheets::committed(&folder.path, &file.name, &file.text).await;
        let c = c.map_err(no)?;
        about = (!c.here).then(|| job::newer(&file.name, &c.commit));
    }
    o.content.task = Some(sheet.task.clone());
    o.content.schema = sheet.schema();
    let (adapter, folder, pick) = match &sheet.by {
        By::Channel(_) if !o.content.dev => return Ok(Work::Channel),
        // Trying it out bothers nobody else.
        By::Channel(_) => (adapter(&place.tool)?, folder, None),
        By::Session(uses) => {
            let a = adapter(uses.tool)?;
            let folder = match a.id() == place.tool {
                true => folder,
                false => a.trusted(&folder.path).ok_or_else(|| {
                    let (tool, folder) = (a.name(), folder.path.display());
                    no(format!(
                        "The sheet wants {tool}, which hasn't been used in {folder} on this computer. Open it there once and trust the folder."
                    ))
                })?,
            };
            let offers = a.models_for_new(Some(&folder)).await.map(tidy);
            let offers = offers.map_err(|e| {
                no(format!(
                    "{} didn't say which models there are: {}",
                    a.name(),
                    e.said()
                ))
            })?;
            let pick = named(&offers, &uses.model, uses.effort.as_deref())
                .map_err(|e| no(format!("{}: {e}", a.name())))?;
            (a, folder, Some(pick))
        }
    };
    Ok(Work::Here(Here {
        order: o,
        adapter,
        folder,
        pick,
        about,
    }))
}

/// A new session that has the job, kept as one to close until the job has
/// begun; the error is the job's, with a reason.
async fn open(d: &D, work: &Here) -> Result<(), (String, String)> {
    let Here {
        order: o,
        adapter: a,
        folder,
        pick,
        about,
    } = work;
    let a = *a;
    if let Some(s) = &o.content.schema {
        fit::schema(s)
            .await
            .map_err(|e| ("bad_schema".to_string(), e))?;
    }
    if on_a_plan(a, folder) {
        return Err(no(format!("{} {ON_A_PLAN}", a.name())));
    }
    let opens = spawn::Opens::new(d, a.id(), &folder.path);
    d.jobs.lock().unwrap().unnamed.insert(o.job_id, opens);
    let launched = spawn::quiet(d, a, folder, pick.as_ref()).await;
    let (q, opening) = {
        let mut jobs = d.jobs.lock().unwrap();
        jobs.unnamed.remove(&o.job_id);
        let (q, opening) = launched.map_err(no)?;
        let held = Held {
            tool: a.id().into(),
            folder: folder.clone(),
            session: q.session_id.clone(),
            model: pick.as_ref().map(|p| p.model.name.clone()),
            effort: pick.as_ref().and_then(|p| p.effort.clone()),
            schema: o.content.schema.clone(),
            owed: None,
            asked: false,
            answers: vec![],
            heard: vec![],
            handed_in: false,
            closing: true,
            begun: false,
            seen: Seen::default(),
        };
        jobs.held.insert(o.job_id, held);
        jobs.change(o.job_id, |_| ());
        (q, opening)
    };
    opening.over();
    let session = spawn::online(d, a, &q.session_id)
        .await
        .ok_or_else(|| no("It opened but didn't connect to Imbo within 45 seconds."))?;
    {
        let id = session.clone();
        let mut jobs = d.jobs.lock().unwrap();
        jobs.change(o.job_id, |h| h.session = id);
        if jobs.opening.get(&o.job_id) == Some(&true) {
            return Ok(());
        }
    }
    let first = job::first(o, &tool_name(a), about.as_deref());
    a.tell(folder, &session, &first)
        .await
        .map_err(|e| no(format!("It opened but didn't take the job: {e}")))
}

pub(super) fn is_online(d: &super::Daemon, key: &super::Key) -> bool {
    let sessions = d.sessions.lock().unwrap();
    sessions.get(key).is_some_and(|e| e.online)
}

/// Close a job's session, if it has one. One that has handed the job in
/// gets to end its turn first.
async fn close(d: D, id: Uuid) {
    let held = d.jobs.lock().unwrap().held.get(&id).cloned();
    let Some((h, a)) = held.and_then(|h| adapters::get(&h.tool).map(|a| (h, a))) else {
        return;
    };
    let until = Instant::now() + Duration::from_secs(20);
    while h.handed_in && Instant::now() < until {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if a.doing(&h.folder, &h.session).await != Some(Doing::Working) {
            break;
        }
    }
    spawn::shut(a, &h.folder, &h.session).await;
    // One the server never heard of stays unheard of until it is gone.
    let until = Instant::now() + Duration::from_secs(15);
    let key = (h.tool, h.session);
    while !h.begun && is_online(&d, &key) && Instant::now() < until {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    d.jobs.lock().unwrap().forget(id);
}

// ---- The server's side ----

/// The server is there again: it may have missed what happened meanwhile,
/// and answers what is already over with `job_stop`.
pub fn connected(d: &D) {
    let mut jobs = d.jobs.lock().unwrap();
    for (id, h) in jobs.held.iter_mut().filter(|(_, h)| !h.closing) {
        // Whether the tool waits at the computer is told again too.
        h.seen.told = None;
        d.send_frame(opened_frame(*id, h));
        if let Some(Owed::Ended { error, reason }) = &h.owed {
            d.send_frame(ended_frame(*id, error.clone(), reason.clone()));
        }
    }
    for (id, (error, reason)) in &jobs.refused {
        d.send_frame(ended_frame(*id, error.clone(), reason.clone()));
    }
}

pub fn answer(d: &D, id: Uuid, n: i32, about: &str, allow: bool, c: &QuestionContent) {
    let mut jobs = d.jobs.lock().unwrap();
    let Some(h) = jobs.held.get(&id).filter(|h| !h.closing) else {
        return;
    };
    if h.heard.contains(&n) {
        d.send_frame(ClientFrame::JobHeard { job_id: id, n });
    } else if !h.answers.iter().any(|(m, _)| *m == n) {
        let text = job::answered(n, about, allow, c);
        jobs.change(id, |h| {
            h.asked = false;
            h.answers.push((n, text));
        });
    }
}

/// Every job the server may count on this computer for.
pub fn ids(d: &D) -> Vec<Uuid> {
    let mut all = d.jobs.lock().unwrap().ids();
    all.extend(d.taken.lock().unwrap().ids());
    all
}

/// The job is over.
pub fn stop(d: &D, id: Uuid, goes_on: bool) {
    super::taken::stop(d, id, goes_on);
    if goes_on {
        return;
    }
    {
        let mut jobs = d.jobs.lock().unwrap();
        jobs.refused.remove(&id);
        if let Some(stopped) = jobs.opening.get_mut(&id) {
            *stopped = true;
            return;
        }
        if !jobs.goes_on(id) {
            return;
        }
        jobs.change(id, |h| h.closing = true);
    }
    info!(job = %id, "job over");
    tokio::spawn(close(d.clone(), id));
}

// ---- Watching ----

/// A look at each open job this often.
const LOOK: Duration = Duration::from_secs(1);
/// Looks a session may be missing before it counts as closed. Codex is asked
/// for its sessions every 5 seconds, and once may fail.
fn missing(tool: &str) -> u32 {
    if tool == imbo_proto::TOOL_CLAUDE {
        3
    } else {
        15
    }
}
/// Sessions connect to a new daemon again within this time.
const SETTLE: Duration = Duration::from_secs(60);
/// What the tool is doing is asked every so many looks.
const ASK_EVERY: u32 = 3;
/// Such looks a turn may be over with the job open before the session is
/// reminded: after 30 seconds, and once more after 5 minutes.
const REMIND_AFTER: [u32; 2] = [10, 100];

pub async fn watch(d: D) {
    let left: Vec<Uuid> = {
        let jobs = d.jobs.lock().unwrap();
        let closing = jobs.held.iter().filter(|(_, h)| h.closing);
        closing.map(|(id, _)| *id).collect()
    };
    for id in left {
        tokio::spawn(close(d.clone(), id));
    }
    let mut looks: u32 = 0;
    loop {
        tokio::time::sleep(LOOK).await;
        looks = looks.wrapping_add(1);
        // Signed out: nobody can cancel them or get what they hand in.
        if d.creds().is_none() || d.link.lock().unwrap().revoked {
            let open = d.jobs.lock().unwrap().ids();
            for id in open {
                stop(&d, id, false);
            }
            continue;
        }
        let held: Vec<(Uuid, Held)> = {
            let jobs = d.jobs.lock().unwrap();
            let open = jobs.held.iter().filter(|(_, h)| !h.closing);
            open.map(|(id, h)| (*id, h.clone())).collect()
        };
        for (id, h) in held {
            look(&d, id, h, looks).await;
        }
    }
}

async fn look(d: &D, id: Uuid, h: Held, looks: u32) {
    if let Some(owed) = h.owed {
        if let Owed::Report(r) = owed
            && looks.is_multiple_of(10)
            && d.link.lock().unwrap().connected
        {
            hand_over(d, id, &h.tool, &h.session, r).await;
        }
        return;
    }
    let Some(a) = adapters::get(&h.tool) else {
        return;
    };
    if h.handed_in || h.seen.busy {
        return;
    }
    let key = (h.tool.clone(), h.session.clone());
    let online = is_online(d, &key);
    let closed = {
        let mut jobs = d.jobs.lock().unwrap();
        let settled = jobs.since.elapsed() > SETTLE;
        jobs.see(id, |s| {
            s.online |= online;
            s.missing = if online { 0 } else { s.missing + 1 };
            s.missing >= missing(&h.tool) && (s.online || settled)
        })
        .unwrap_or_default()
    };
    // Both put idle sessions to sleep. Claude Code's go offline and are opened
    // again before anything goes in; Codex's are loaded again by `tell`, so
    // for those being online says nothing.
    let claude = h.tool == imbo_proto::TOOL_CLAUDE;
    if !h.answers.is_empty() {
        if online || closed || !claude {
            d.jobs.lock().unwrap().see(id, |s| s.busy = true);
            tokio::spawn(hear(d.clone(), id, h));
        }
        return;
    }
    if closed && claude {
        if !h.asked {
            over(d, id, "session_closed", "");
        }
        return;
    }
    if (online || !claude) && looks.is_multiple_of(ASK_EVERY) {
        let doing = a.doing(&h.folder, &h.session).await;
        let lost = closed && doing.is_none() && !h.asked;
        if lost || doing == Some(Doing::Gone) {
            over(d, id, "session_closed", "");
        } else {
            notice(d, a, id, &h, doing).await;
        }
    }
}

/// The job can't go on.
fn over(d: &D, id: Uuid, error: &str, reason: &str) {
    let (error, reason) = (error.to_string(), reason.to_string());
    d.jobs.lock().unwrap().change(id, |h| {
        h.owed = Some(Owed::Ended {
            error: error.clone(),
            reason: reason.clone(),
        });
    });
    warn!(job = %id, error, reason, "job can't go on");
    d.send_frame(ended_frame(id, error, reason));
}

/// Put the owner's answers into the session, opened again if need be.
async fn hear(d: D, id: Uuid, h: Held) {
    let key = (h.tool, h.session);
    let (folder, answers) = (h.folder, h.answers);
    let a = adapters::get(&key.0);
    let opened = if key.0 == imbo_proto::TOOL_CLAUDE {
        while d.opening.lock().unwrap().wake(&key).is_err() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let opened = d.open(&key).await;
        d.opening.lock().unwrap().woken(&key);
        opened
    } else {
        Ok(())
    };
    if let Err(e) = opened {
        over(&d, id, "session_closed", &e);
    } else if let Some(a) = a {
        for (n, text) in answers {
            // Ended while the session was opened again: closing it may have
            // come too early.
            if !d.jobs.lock().unwrap().goes_on(id) {
                if let Err(e) = a.close(&folder, &key.1).await {
                    warn!(job = %id, error = %e, "job session not closed");
                }
                break;
            }
            if let Err(e) = a.tell(&folder, &key.1, &text).await {
                if a.doing(&folder, &key.1).await == Some(Doing::Gone) {
                    over(&d, id, "session_closed", &e);
                } else {
                    warn!(job = %id, n, error = %e, "the answer didn't go in; trying again");
                }
                break;
            }
            d.jobs.lock().unwrap().change(id, |h| {
                h.answers.retain(|(m, _)| *m != n);
                h.heard.push(n);
            });
            d.send_frame(ClientFrame::JobHeard { job_id: id, n });
        }
    }
    d.jobs.lock().unwrap().see(id, |s| {
        s.busy = false;
        s.idle = 0;
        s.missing = 0;
    });
}

/// What the session waits for its owner to do, and the card that is on, if
/// any: `kept` while it is open. `cards` are the session's, each with whether
/// the tool shows its own prompt only after it.
fn waits_for(
    doing: Option<&Doing>,
    mut cards: Vec<(Uuid, bool)>,
    kept: Option<Uuid>,
) -> (Option<String>, Option<Uuid>) {
    let what = match doing {
        Some(Doing::Waiting(what)) => {
            cards.retain(|(_, held)| !held);
            Some(what.clone())
        }
        // A subagent asks, and the tool says it is working.
        _ if !cards.is_empty() => Some("waiting for approval".into()),
        _ => None,
    };
    let card = cards.iter().find(|(c, _)| kept == Some(*c));
    (what, card.or(cards.first()).map(|(c, _)| *c))
}

/// The tool stuck at the computer is a question for the owner; a turn that
/// ended with the job open gets a reminder.
async fn notice(d: &D, a: &'static dyn Adapter, id: Uuid, h: &Held, doing: Option<Doing>) {
    let key = (h.tool.clone(), h.session.clone());
    let cards = d.asks.lock().unwrap().of(&key);
    let (say, remind) = {
        let mut jobs = d.jobs.lock().unwrap();
        jobs.see(id, |s| {
            let (at, card) = waits_for(doing.as_ref(), cards, s.card);
            // Right after an answer the card is gone and the prompt isn't yet.
            if at.is_none() || s.card != card {
                s.waits = 0;
            }
            s.card = card;
            s.waits += u32::from(at.is_some());
            let stuck = s.waits >= 2;
            let settled = at.is_none() || stuck;
            let now = Some((stuck, card));
            let say = (settled && s.told != now).then(|| (at.filter(|_| stuck), card));
            if say.is_some() {
                s.told = now;
            }
            let open = doing == Some(Doing::Idle) && !h.asked;
            s.idle = if open { s.idle + 1 } else { 0 };
            let due = REMIND_AFTER.get(s.nudges as usize);
            let remind = due.is_some_and(|n| s.idle >= *n);
            if remind {
                s.nudges += 1;
            }
            (say, remind)
        })
        .unwrap_or_default()
    };
    if let Some((what, ask_id)) = say {
        let question = what.map(|w| format!("{}: {w}", a.name()));
        let content = JobContent {
            question,
            ..Default::default()
        };
        d.send_frame(ClientFrame::JobStuck {
            job_id: id,
            content,
            ask_id,
        });
    }
    if remind {
        info!(job = %id, "reminded the session of its open job");
        let text = job::nudge(&tool_name(a));
        if let Err(e) = a.tell(&h.folder, &h.session, &text).await {
            warn!(job = %id, error = %e, "couldn't remind the session");
        }
    }
}

// ---- What the session says ----

pub(super) const OVER: &str =
    "This session has no open job: it wasn't opened for one, or its job is over. End your turn.";

/// `Report` from the session's job tool.
pub async fn report(d: &D, tool: &str, session: &str, mut r: JobReport) -> LocalResponse {
    let no = |code, detail: &str| LocalResponse::err(Problem::new(code, detail));
    let held = d.jobs.lock().unwrap().of_session(tool, session);
    // One that was opened for a job has no other.
    if r.action == "take" || held.is_none() {
        return super::taken::report(d, tool, session, r).await;
    }
    let Some((id, h)) = held.filter(|(_, h)| !h.handed_in && !h.closing) else {
        return no(ErrorCode::NotFound, OVER);
    };
    match r.action.as_str() {
        "ask" => {
            let res = tell(d, id, tool, session, &r).await;
            if res.ok {
                d.jobs.lock().unwrap().change(id, |h| h.asked = true);
            }
            return res;
        }
        "done" => {
            let result = r.content.result.take().unwrap_or(Value::Null);
            let checked = match &h.schema {
                Some(s) => fit::result(s, result).await,
                None => Ok(Ok(result)),
            };
            match checked {
                Ok(Ok(v)) => r.content.result = Some(v),
                Ok(Err(wrong)) => return misfit(d, id, tool, session, wrong).await,
                Err(why) => {
                    d.jobs.lock().unwrap().change(id, |h| h.handed_in = true);
                    over(d, id, "bad_schema", &why);
                    let why = format!(
                        "The result can't be checked against <result-schema> ({why}), so the job is over. End your turn."
                    );
                    return no(ErrorCode::RequestClosed, &why);
                }
            }
        }
        "fail" => {}
        _ => {
            return no(
                ErrorCode::InvalidRequest,
                "action must be done, ask or fail.",
            );
        }
    }
    // Before the server knows, or its `job_stop` finds the session at work.
    d.jobs.lock().unwrap().change(id, |h| h.handed_in = true);
    hand_over(d, id, tool, session, r).await
}

pub(super) async fn tell(
    d: &D,
    id: Uuid,
    tool: &str,
    session: &str,
    r: &JobReport,
) -> LocalResponse {
    let path = format!("/v1/jobs/{id}/report");
    let actor = format!("{tool}:{session}");
    socket::call(d, "POST", &path, Some(json!(r)), Some(actor)).await
}

/// Give the server the session's last word. It stays here, and goes out
/// again later, for as long as the server can't take it.
async fn hand_over(d: &D, id: Uuid, tool: &str, session: &str, r: JobReport) -> LocalResponse {
    let res = tell(d, id, tool, session, &r).await;
    let refused = |p: &Problem| (400..500).contains(&p.status) && p.status != 429;
    let mut jobs = d.jobs.lock().unwrap();
    match &res.problem {
        None => jobs.change(id, |h| h.owed = None),
        Some(p) if p.is(ErrorCode::RequestClosed) => jobs.change(id, |h| h.owed = None),
        Some(p) if refused(p) && !p.is(ErrorCode::NotLoggedIn) => jobs.change(id, |h| {
            h.owed = None;
            h.handed_in = false;
        }),
        Some(p) => {
            warn!(job = %id, why = %p.detail, "the result waits for the server");
            jobs.change(id, |h| h.owed = Some(Owed::Report(r)));
            return LocalResponse::ok(202, Value::Null, None);
        }
    }
    res
}

async fn misfit(d: &D, id: Uuid, tool: &str, session: &str, wrong: Vec<String>) -> LocalResponse {
    let (res, over) = sent_back(d, id, tool, session, wrong).await;
    if over {
        d.jobs.lock().unwrap().change(id, |h| h.handed_in = true);
    }
    res
}

/// Has the server count a result that doesn't fit; `true` when it was the
/// last try.
pub(super) async fn sent_back(
    d: &D,
    id: Uuid,
    tool: &str,
    session: &str,
    wrong: Vec<String>,
) -> (LocalResponse, bool) {
    let wrong = wrong.join("\n- ");
    let r = JobReport {
        action: "misfit".into(),
        job: None,
        seen: None,
        about: None,
        content: JobContent {
            reason: Some(format!(
                "The result never fit the schema. Last time:\n- {wrong}"
            )),
            ..Default::default()
        },
    };
    let res = tell(d, id, tool, session, &r).await;
    let job = serde_json::from_value::<JobResponse>(res.body.clone()).map(|r| r.job);
    let over = res
        .problem
        .as_ref()
        .is_some_and(|p| p.is(ErrorCode::RequestClosed))
        || job.as_ref().is_ok_and(|j| j.finished_at.is_some());
    if over {
        let last = Problem::new(
            ErrorCode::RequestClosed,
            "The result still doesn't fit, and this was the last try: the job is over. End your turn.",
        );
        return (LocalResponse::err(last), true);
    }
    let tries = job.map_or(String::new(), |j| format!(" (try {} of 5)", j.rejections));
    let again = Problem::new(
        ErrorCode::InvalidRequest,
        format!(
            "The result doesn't fit <result-schema>, so it wasn't handed in{tries}. Put this right and call again:\n- {wrong}"
        ),
    );
    (LocalResponse::err(again), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_added_at_once_are_all_kept() {
        let dir = std::env::temp_dir().join(format!("imbo-places-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let home = Home { dir: dir.clone() };
        std::thread::scope(|s| {
            for _ in 0..20 {
                s.spawn(|| {
                    let place = Place {
                        name: "x".into(),
                        tool: "claude-code".into(),
                        folder: Folder {
                            path: "/x".into(),
                            config: "/y".into(),
                        },
                        sheets: false,
                        dev: false,
                    };
                    change_places(&home, |all| {
                        all.insert(Uuid::now_v7(), place);
                    })
                    .unwrap();
                });
            }
        });
        let kept = places(&home).len();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(kept, 20);
    }

    #[test]
    fn a_session_waits_for_its_prompt_and_for_its_cards() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let prompt = Doing::Waiting("approve Bash: ls".into());
        let waits = |doing, cards: &[(Uuid, bool)], kept| waits_for(doing, cards.to_vec(), kept);
        let what = Some("approve Bash: ls".to_string());
        let both = [(a, false), (b, false)];
        assert_eq!(
            waits(Some(&prompt), &both, Some(b)),
            (what.clone(), Some(b))
        );
        assert_eq!(waits(Some(&prompt), &both, None), (what.clone(), Some(a)));
        // A choice to make there, while a subagent's card is open.
        assert_eq!(waits(Some(&prompt), &[(a, true)], Some(a)), (what, None));
        // The subagent's card alone.
        let (what, card) = waits(Some(&Doing::Working), &[(a, true)], None);
        assert!(what.is_some() && card == Some(a));
        assert_eq!(waits(Some(&Doing::Working), &[], Some(a)), (None, None));
    }

    #[test]
    fn a_coding_plan_is_told_from_an_api_key() {
        for (url, plan) in [
            ("https://coding.dashscope.aliyuncs.com/apps/anthropic", true),
            ("https://coding-intl.dashscope.aliyuncs.com/v1", true),
            ("https://dashscope.aliyuncs.com/apps/anthropic", false),
            ("https://api.anthropic.com", false),
        ] {
            assert_eq!(is_plan(url), plan, "{url}");
        }
    }
}
