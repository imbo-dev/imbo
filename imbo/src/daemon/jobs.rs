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
use imbo_proto::{ErrorCode, Problem, fit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};
use uuid::Uuid;

use super::{D, socket, spawn};
use crate::adapters::{self, Adapter, Doing, Folder};
use crate::job;
use crate::paths::{Home, write_private};

/// Where a program set up here works.
#[derive(Clone, Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub tool: String,
    #[serde(flatten)]
    pub folder: Folder,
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
    /// The server was told whether the tool waits at the computer.
    told: Option<bool>,
    /// An answer is on its way into the session.
    busy: bool,
}

pub struct Jobs {
    home: Home,
    since: Instant,
    /// Sessions being opened; `true` once the job was stopped meanwhile.
    opening: HashMap<Uuid, bool>,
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

fn tool_name(a: &dyn Adapter) -> String {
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
        let opened = open(&d, &order).await;
        let begun = {
            let mut jobs = d.jobs.lock().unwrap();
            let stopped = jobs.opening.remove(&id) == Some(true);
            match &opened {
                Ok(()) if !stopped => jobs.change(id, |h| h.closing = false),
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

/// A new session that has the job, kept as one to close until the job has
/// begun; the error is the job's, with a reason.
async fn open(d: &D, o: &JobOrder) -> Result<(), (String, String)> {
    let no = |why: String| ("not_opened".to_string(), why);
    if let Some(s) = &o.content.schema {
        fit::schema(s).map_err(|e| ("bad_schema".to_string(), e))?;
    }
    let place = places(&d.home)
        .remove(&o.program_id)
        .ok_or_else(|| no("This program isn't set up on this computer.".into()))?;
    let a = adapters::get(&place.tool)
        .filter(|a| a.opens_quietly())
        .ok_or_else(|| no("Imbo can't open this tool.".into()))?;
    let folder = place.folder;
    if !folder.path.is_dir() {
        return Err(no(format!("Its folder {} is gone.", folder.path.display())));
    }
    if on_a_plan(a, &folder) {
        return Err(no(format!("{} {ON_A_PLAN}", a.name())));
    }
    let q = a.launch_quiet(&folder).await.map_err(no)?;
    {
        let held = Held {
            tool: place.tool,
            folder,
            session: q.session_id.clone(),
            schema: o.content.schema.clone(),
            owed: None,
            asked: false,
            answers: vec![],
            heard: vec![],
            handed_in: false,
            closing: true,
            seen: Seen::default(),
        };
        let mut jobs = d.jobs.lock().unwrap();
        jobs.held.insert(o.job_id, held);
        jobs.change(o.job_id, |_| ());
    }
    let session = spawn::online(d, a, &q.session_id)
        .await
        .ok_or_else(|| no("It opened but didn't connect to Imbo within 45 seconds.".into()))?;
    let id = session.clone();
    d.jobs.lock().unwrap().change(o.job_id, |h| h.session = id);
    a.note(&session, &job::first(o, &tool_name(a)))
        .await
        .map_err(|e| no(format!("It opened but didn't take the job: {e}")))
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
        if a.doing(&h.session).await != Some(Doing::Working) {
            break;
        }
    }
    for _ in 0..3 {
        match a.close(&h.folder, &h.session).await {
            Ok(()) => {
                info!(session = %h.session, "job session closed");
                break;
            }
            Err(e) => warn!(session = %h.session, error = %e, "job session not closed"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    d.jobs.lock().unwrap().forget(id);
}

// ---- The server's side ----

/// The server is there again: it may have missed what happened meanwhile,
/// and answers what is already over with `job_stop`.
pub fn connected(d: &D) {
    let jobs = d.jobs.lock().unwrap();
    for (id, h) in jobs.held.iter().filter(|(_, h)| !h.closing) {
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

/// The job is over.
pub fn stop(d: &D, id: Uuid) {
    {
        let mut jobs = d.jobs.lock().unwrap();
        jobs.refused.remove(&id);
        if let Some(stopped) = jobs.opening.get_mut(&id) {
            *stopped = true;
            return;
        }
        if jobs.held.get(&id).is_none_or(|h| h.closing) {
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
/// Looks a session may be missing before it counts as closed.
const MISSING: u32 = 3;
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
    let online = d
        .sessions
        .lock()
        .unwrap()
        .get(&key)
        .is_some_and(|e| e.online);
    let closed = {
        let mut jobs = d.jobs.lock().unwrap();
        let settled = jobs.since.elapsed() > SETTLE;
        jobs.see(id, |s| {
            s.online |= online;
            s.missing = if online { 0 } else { s.missing + 1 };
            s.missing >= MISSING && (s.online || settled)
        })
        .unwrap_or_default()
    };
    if !h.answers.is_empty() {
        if online || closed {
            d.jobs.lock().unwrap().see(id, |s| s.busy = true);
            tokio::spawn(hear(d.clone(), id, key, h.answers));
        }
        return;
    }
    if closed {
        // Claude Code puts idle sessions to sleep; one that waits for the
        // owner is opened again when their answer comes.
        if !(h.asked && h.tool == imbo_proto::TOOL_CLAUDE) {
            lost(d, id, "");
        }
        return;
    }
    if online && looks.is_multiple_of(ASK_EVERY) {
        let doing = a.doing(&h.session).await;
        notice(d, a, id, &h, doing).await;
    }
}

/// The session is gone, and the job with it.
fn lost(d: &D, id: Uuid, reason: &str) {
    let error = "session_closed".to_string();
    let reason = reason.to_string();
    d.jobs.lock().unwrap().change(id, |h| {
        h.owed = Some(Owed::Ended {
            error: error.clone(),
            reason: reason.clone(),
        });
    });
    warn!(job = %id, reason, "job session closed");
    d.send_frame(ended_frame(id, error, reason));
}

/// Put the owner's answers into the session, opened again if need be.
async fn hear(d: D, id: Uuid, key: super::Key, answers: Vec<(i32, String)>) {
    let a = adapters::get(&key.0);
    if let Err(e) = d.open(&key).await {
        lost(&d, id, &e);
    } else if let Some(a) = a {
        for (n, text) in answers {
            if let Err(e) = a.note(&key.1, &text).await {
                warn!(job = %id, n, error = %e, "the answer didn't go in; trying again");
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

/// The tool stuck at the computer is a question for the owner; a turn that
/// ended with the job open gets a reminder.
async fn notice(d: &D, a: &'static dyn Adapter, id: Uuid, h: &Held, doing: Option<Doing>) {
    let (say, remind) = {
        let mut jobs = d.jobs.lock().unwrap();
        jobs.see(id, |s| {
            let at = match &doing {
                Some(Doing::Waiting(what)) => Some(what.clone()),
                _ => None,
            };
            s.waits = if at.is_some() { s.waits + 1 } else { 0 };
            let stuck = s.waits >= 2;
            let settled = at.is_none() || stuck;
            let say = (settled && s.told != Some(stuck)).then(|| at.filter(|_| stuck));
            if say.is_some() {
                s.told = Some(stuck);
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
    if let Some(what) = say {
        let question = what.map(|w| format!("{}: {w}", a.name()));
        let content = JobContent {
            question,
            ..Default::default()
        };
        d.send_frame(ClientFrame::JobStuck {
            job_id: id,
            content,
        });
    }
    if remind {
        info!(job = %id, "reminded the session of its open job");
        if let Err(e) = a.note(&h.session, &job::nudge(&tool_name(a))).await {
            warn!(job = %id, error = %e, "couldn't remind the session");
        }
    }
}

// ---- What the session says ----

const OVER: &str =
    "This session has no open job: it wasn't opened for one, or its job is over. End your turn.";

/// `Report` from the session's job tool.
pub async fn report(d: &D, tool: &str, session: &str, mut r: JobReport) -> LocalResponse {
    let no = |code, detail: &str| LocalResponse::err(Problem::new(code, detail));
    let held = d.jobs.lock().unwrap().of_session(tool, session);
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
            match fitted(h.schema.as_ref(), result) {
                Ok(v) => r.content.result = Some(v),
                Err(wrong) => return misfit(d, id, tool, session, wrong).await,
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

/// The result as it is, or as the JSON a string holds, whichever fits.
fn fitted(schema: Option<&Value>, result: Value) -> Result<Value, Vec<String>> {
    // One that isn't valid never gets this far.
    let Some(schema) = schema.and_then(|s| fit::schema(s).ok()) else {
        return Ok(result);
    };
    let wrong = fit::misfits(&schema, &result);
    if wrong.is_empty() {
        return Ok(result);
    }
    result
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .filter(|v| fit::misfits(&schema, v).is_empty())
        .ok_or(wrong)
}

async fn tell(d: &D, id: Uuid, tool: &str, session: &str, r: &JobReport) -> LocalResponse {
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
    let wrong = wrong.join("\n- ");
    let r = JobReport {
        action: "misfit".into(),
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
        d.jobs.lock().unwrap().change(id, |h| h.handed_in = true);
        return LocalResponse::err(Problem::new(
            ErrorCode::RequestClosed,
            "The result still doesn't fit, and this was the last try: the job is over. End your turn.",
        ));
    }
    let tries = job.map_or(String::new(), |j| format!(" (try {} of 5)", j.rejections));
    LocalResponse::err(Problem::new(
        ErrorCode::InvalidRequest,
        format!(
            "The result doesn't fit <result-schema>, so it wasn't handed in{tries}. Put this right and call again:\n- {wrong}"
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_written_as_a_string_is_read() {
        let schema = json!({ "type": "object", "required": ["n"] });
        let fit = |v| fitted(Some(&schema), v);
        assert_eq!(fit(json!({ "n": 1 })), Ok(json!({ "n": 1 })));
        assert_eq!(fit(json!("{\"n\": 1}")), Ok(json!({ "n": 1 })));
        assert!(fit(json!("{\"m\": 1}")).unwrap_err()[0].contains("object"));
        assert_eq!(fitted(None, json!("{}")), Ok(json!("{}")));
    }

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
