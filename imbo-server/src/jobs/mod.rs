//! Jobs: a program the account's owner set up hands work to one of their
//! computers, which opens a new session for each. The program holds a key
//! that starts jobs and sees its own, and nothing else. The server works
//! with a job's envelope (state, clock, who asks what kind of thing); what
//! was written about it goes through unread, in [`JobContent`].

pub mod calls;
pub mod channel;
pub mod computer;
pub mod owner;
pub mod program;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    ASK_COMPUTER, JobBy, JobChannel, JobContent, JobQuestion, JobSession, JobView, ProgramRef,
    QuestionContent, SheetFile,
};
use imbo_proto::frames::{JobOrder, ServerFrame};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::PgConnection;
use tokio::sync::{Notify, broadcast};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{ApiResult, err};
use crate::state::St;

/// Jobs a computer works on at once unless its owner set another number.
const AT_ONCE: i32 = 3;
/// Sessions a computer has open for jobs, those that wait for the owner
/// included.
const MAX_OPEN: i64 = 10;
/// A job that isn't started, and a question that isn't answered, for this
/// long end the job.
const PATIENCE: &str = "interval '24 hours'";
/// Results that don't fit before the job fails.
const MAX_REJECTIONS: i32 = 5;
/// Records are kept this many days after the job is over.
const KEEP_DAYS: i32 = 30;
/// A computer that comes back within this long wasn't offline.
const GONE: Duration = Duration::from_secs(5);
/// After a restart every computer has to connect again first.
const SETTLE: Duration = Duration::from_secs(30);

pub struct Jobs {
    changed: broadcast::Sender<Uuid>,
    work: Notify,
    /// Computers with open jobs that aren't connected, since when.
    gone: Mutex<HashMap<Uuid, Instant>>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            changed: broadcast::channel(1024).0,
            work: Notify::new(),
            gone: Default::default(),
        }
    }
}

// ---- What was written ----

async fn put<T: Serialize>(
    tx: &mut PgConnection,
    job: Uuid,
    part: &str,
    n: i32,
    body: &Option<T>,
) -> Result<(), sqlx::Error> {
    let Some(body) = body else {
        return Ok(());
    };
    sqlx::query("INSERT INTO job_contents (job_id, part, n, body) VALUES ($1, $2, $3, $4)")
        .bind(job)
        .bind(part)
        .bind(n)
        .bind(serde_json::to_string(body).unwrap_or_default())
        .execute(&mut *tx)
        .await?;
    Ok(())
}

type Parts = HashMap<(Uuid, String, i32), String>;

async fn parts(st: &St, jobs: &[Uuid], which: &[&str]) -> Result<Parts, sqlx::Error> {
    let rows: Vec<(Uuid, String, i32, String)> = sqlx::query_as(
        "SELECT job_id, part, n, body FROM job_contents WHERE job_id = ANY($1) AND part = ANY($2)",
    )
    .bind(jobs)
    .bind(which)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(job, part, n, body)| ((job, part, n), body))
        .collect())
}

fn take<T: DeserializeOwned>(parts: &mut Parts, job: Uuid, part: &str, n: i32) -> Option<T> {
    let body = parts.remove(&(job, part.to_string(), n))?;
    serde_json::from_str(&body).ok()
}

// ---- Views ----

/// Who a job is shown to: what the program sees leaves out the owner's
/// side, a list leaves out the long parts.
#[derive(Clone, Copy, PartialEq)]
enum For {
    Program,
    /// The session that took it in a channel, whoever's it is.
    Taker,
    List,
    Owner,
}

impl For {
    fn parts(self) -> &'static [&'static str] {
        match self {
            For::Program => &["question", "command", "result", "note", "reason"],
            For::Taker => &["task", "input", "schema"],
            For::List => &["task", "question", "command", "note", "reason"],
            For::Owner => &[
                "task", "input", "schema", "question", "command", "result", "note", "reason",
                "answer",
            ],
        }
    }

    fn its_owner(self) -> bool {
        matches!(self, For::List | For::Owner)
    }
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    key: String,
    program_id: Uuid,
    account_id: i32,
    name: String,
    avatar_id: Option<Uuid>,
    access: String,
    state: String,
    rev: i32,
    error: Option<String>,
    rejections: i32,
    offline: bool,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    due_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    agent_id: Option<Uuid>,
    short_id: Option<String>,
    title: Option<String>,
    online: Option<bool>,
    picture: Option<i16>,
    sheet: Option<String>,
    made_by: Option<sqlx::types::Json<JobBy>>,
    channel_id: Option<i64>,
    channel_name: Option<String>,
    group_name: Option<String>,
    message_id: Option<i64>,
    topic_id: Option<i64>,
}

const JOB_SQL: &str =
    "SELECT j.id, j.key, j.program_id, j.account_id, p.name, p.avatar_id, j.access, j.state, j.rev,
            j.error, j.rejections, j.offline, j.created_at, j.started_at, j.due_at, j.finished_at,
            a.id AS agent_id, a.short_id, coalesce(a.custom_title, a.title) AS title, a.online,
            a.avatar AS picture, j.sheet, j.made_by, j.channel_id, j.message_id, j.topic_id,
            CASE WHEN imbo_reads(c, j.account_id) THEN c.name END AS channel_name,
            CASE WHEN imbo_reads(c, j.account_id) THEN g.name END AS group_name
     FROM jobs j JOIN programs p ON p.id = j.program_id LEFT JOIN agents a ON a.id = j.agent_id
     LEFT JOIN conversations c ON c.id = j.channel_id LEFT JOIN chat_groups g ON g.id = c.in_group";

#[derive(sqlx::FromRow)]
struct QuestionRow {
    job_id: Uuid,
    n: i32,
    about: String,
    asked_at: DateTime<Utc>,
    answered_at: Option<DateTime<Utc>>,
    allow: Option<bool>,
    via: Option<String>,
    ask_id: Option<Uuid>,
}

async fn row(st: &St, id: Uuid) -> Result<Option<JobRow>, sqlx::Error> {
    let sql = format!("{JOB_SQL} WHERE j.id = $1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&st.db)
        .await
}

async fn views(st: &St, rows: Vec<JobRow>, whose: For) -> Result<Vec<JobView>, sqlx::Error> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut parts = parts(st, &ids, whose.parts()).await?;
    let asked: Vec<QuestionRow> = sqlx::query_as(
        "SELECT job_id, n, about, asked_at, answered_at, allow, via, ask_id FROM job_questions
         WHERE job_id = ANY($1) ORDER BY job_id, n",
    )
    .bind(&ids)
    .fetch_all(&st.db)
    .await?;
    let mut out = vec![];
    for r in rows {
        let mut v = JobView {
            id: r.id,
            // Without one the job's ID took its place.
            key: Some(r.key).filter(|k| whose == For::Program && *k != r.id.to_string()),
            rev: r.rev,
            error: r.error,
            rejections: r.rejections,
            computer_online: !r.offline,
            question: None,
            created_at: r.created_at,
            started_at: r.started_at,
            due_at: r.due_at,
            finished_at: r.finished_at,
            sheet: r.sheet,
            by: r.made_by.map(|b| b.0),
            channel: r.channel_id.map(|id| JobChannel {
                id,
                name: r.channel_name,
                group: r.group_name,
                message: r.message_id,
                topic: r.topic_id,
            }),
            content: JobContent {
                sheet: None,
                dev: false,
                task: take(&mut parts, r.id, "task", 0),
                input: take(&mut parts, r.id, "input", 0),
                schema: take(&mut parts, r.id, "schema", 0),
                question: None,
                command: None,
                result: take(&mut parts, r.id, "result", 0),
                note: take(&mut parts, r.id, "note", 0),
                reason: take(&mut parts, r.id, "reason", 0),
            },
            program: None,
            access: None,
            session: None,
            questions: None,
            calls: None,
            state: r.state,
        };
        let mine = || asked.iter().filter(|q| q.job_id == r.id);
        let question = |q: &QuestionRow| JobQuestion {
            n: q.n,
            about: q.about.clone(),
            asked_at: q.asked_at,
            answered_at: q.answered_at,
            allow: q.allow,
            by: q.via.clone(),
            ask_id: q.ask_id.filter(|_| whose.its_owner()),
            content: None,
        };
        if v.state == "waiting"
            && let Some(q) = mine().next_back()
        {
            v.question = Some(question(q));
            let part = |name: &str| {
                let text = parts.get(&(r.id, name.into(), q.n));
                text.and_then(|t| serde_json::from_str(t).ok())
            };
            v.content.question = part("question");
            v.content.command = part("command");
        }
        if whose != For::Program {
            // For the taker too: it says in the channel what it is about.
            v.program = Some(ProgramRef {
                id: r.program_id,
                name: r.name,
                avatar_url: crate::avatar::url_of(&st.cfg, r.avatar_id),
            });
        }
        if whose.its_owner() {
            v.access = Some(r.access);
            if let (Some(agent_id), Some(short_id), Some(title)) = (r.agent_id, r.short_id, r.title)
            {
                v.session = Some(JobSession {
                    agent_id,
                    short_id,
                    title,
                    online: r.online.unwrap_or_default(),
                    avatar: crate::views::picture(r.picture),
                });
            }
        }
        if whose == For::Owner {
            let mut all: Vec<JobQuestion> = mine().map(question).collect();
            for q in &mut all {
                q.content = Some(QuestionContent {
                    text: take(&mut parts, r.id, "question", q.n),
                    command: take(&mut parts, r.id, "command", q.n),
                    answer: take(&mut parts, r.id, "answer", q.n),
                });
            }
            v.questions = Some(all);
            v.calls = Some(calls::of(st, r.id).await?);
        }
        out.push(v);
    }
    Ok(out)
}

fn no_job() -> crate::error::ApiError {
    err(ErrorCode::NotFound, "No such job.")
}

async fn view(st: &St, r: JobRow, whose: For) -> ApiResult<JobView> {
    views(st, vec![r], whose).await?.pop().ok_or_else(no_job)
}

// ---- Changes ----

/// A job that changed, and who has to hear of it.
#[derive(sqlx::FromRow, Clone)]
struct Job {
    id: Uuid,
    account_id: i32,
    /// The computer that works on it: the program's, and once a channel has
    /// it, that of the session that took it.
    device_id: Option<Uuid>,
    agent_id: Option<Uuid>,
    state: String,
    rejections: i32,
    calls_back: bool,
}

/// A [`Job`], of `jobs j` and its `programs p`.
const JOB: &str = "j.id, j.account_id, CASE WHEN j.vouched_at IS NULL THEN p.device_id
      ELSE (SELECT a.device_id FROM agents a WHERE a.id = j.agent_id) END AS device_id,
    j.agent_id, j.state, j.rejections, p.callback IS NOT NULL AS calls_back";

/// One of the account's jobs, locked; `RequestClosed` once it is over.
async fn lock(tx: &mut PgConnection, account: i32, id: Uuid) -> ApiResult<Job> {
    let sql = format!(
        "SELECT {JOB} FROM jobs j JOIN programs p ON p.id = j.program_id
         WHERE j.id = $1 AND j.account_id = $2 FOR UPDATE OF j"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(account)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(no_job)
}

impl Job {
    fn over(&self) -> bool {
        !matches!(self.state.as_str(), "queued" | "working" | "waiting")
    }

    fn still_open(&self) -> ApiResult<()> {
        if self.over() {
            return Err(err(
                ErrorCode::RequestClosed,
                format!("This job is already over ({}).", self.state),
            ));
        }
        Ok(())
    }
}

/// End those of `ids` that aren't over.
async fn end(
    tx: &mut PgConnection,
    ids: &[Uuid],
    state: &str,
    error: Option<&str>,
) -> Result<Vec<Job>, sqlx::Error> {
    let sql = format!(
        "UPDATE jobs j SET state = $2, error = $3, rev = rev + 1, finished_at = now(),
                due_at = NULL, left_s = NULL
         FROM programs p WHERE p.id = j.program_id AND j.id = ANY($1) AND j.finished_at IS NULL
         RETURNING {JOB}"
    );
    let ended: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .bind(state)
        .bind(error)
        .fetch_all(&mut *tx)
        .await?;
    calls::add(tx, &ended, Some(&format!("job.{state}"))).await?;
    Ok(ended)
}

/// End one, with why in words, and say so.
async fn end_one(
    st: &St,
    job: Uuid,
    state: &str,
    error: &str,
    reason: Option<String>,
) -> Result<(), sqlx::Error> {
    let mut tx = st.db.begin().await?;
    let ended = end(&mut tx, &[job], state, Some(error)).await?;
    if !ended.is_empty() {
        put(&mut tx, job, "reason", 0, &reason).await?;
    }
    tx.commit().await?;
    say(st, &ended);
    Ok(())
}

/// The program has asked its owner something: the clock stops. `card`: what
/// it asks is on this one (FLOW-ASK).
async fn ask(
    tx: &mut PgConnection,
    job: Uuid,
    about: &str,
    text: &Option<String>,
    command: &Option<String>,
    card: Option<Uuid>,
) -> Result<Vec<Job>, sqlx::Error> {
    let n: i32 = sqlx::query_scalar(
        "INSERT INTO job_questions (job_id, n, about, ask_id)
         SELECT $1, coalesce(max(n), 0) + 1, $2, $3 FROM job_questions WHERE job_id = $1 RETURNING n",
    )
    .bind(job)
    .bind(about)
    .bind(card)
    .fetch_one(&mut *tx)
    .await?;
    put(tx, job, "question", n, text).await?;
    put(tx, job, "command", n, command).await?;
    let sql = format!(
        "UPDATE jobs j SET state = 'waiting', rev = rev + 1, due_at = now() + {PATIENCE},
                left_s = greatest(1, ceil(extract(epoch FROM j.due_at - now())))::int
         FROM programs p WHERE p.id = j.program_id AND j.id = $1 RETURNING {JOB}"
    );
    let asked: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(job)
        .fetch_all(&mut *tx)
        .await?;
    calls::add(tx, &asked, Some("job.waiting")).await?;
    Ok(asked)
}

/// The question is settled: the clock goes on.
async fn go_on(tx: &mut PgConnection, job: Uuid) -> Result<Vec<Job>, sqlx::Error> {
    let sql = format!(
        "UPDATE jobs j SET state = 'working', rev = rev + 1,
                due_at = now() + make_interval(secs => j.left_s), left_s = NULL
         FROM programs p WHERE p.id = j.program_id AND j.id = $1 RETURNING {JOB}"
    );
    let on: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(job)
        .fetch_all(&mut *tx)
        .await?;
    calls::add(tx, &on, None).await?;
    Ok(on)
}

/// Tell everyone who watches these jobs, once the change is committed.
fn say(st: &St, jobs: &[Job]) {
    let mut accounts: Vec<i32> = vec![];
    for j in jobs {
        info!(event = "job", job = %j.id, account_id = j.account_id, state = %j.state, "job");
        if let Some(device) = j.device_id.filter(|_| j.over()) {
            let stop = ServerFrame::JobStop {
                job_id: j.id,
                goes_on: false,
            };
            st.hub.send(device, stop);
        }
        let _ = st.jobs.changed.send(j.id);
        if !accounts.contains(&j.account_id) {
            accounts.push(j.account_id);
            st.events.send(j.account_id, "programs");
        }
    }
    // The worker says what it did too: for nothing it would wake itself.
    if !jobs.is_empty() {
        st.jobs.work.notify_one();
    }
}

/// Whether what the job `j` waits for is at its session, which counts by
/// itself: a card of its is open, or it is one of `stuck`, a parameter with
/// [`crate::activity::Activities::stuck`]. As in the badge, a session that
/// is long gone or whose computer is signed out doesn't.
pub fn with_session(stuck: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM job_questions q JOIN agents s ON s.id = j.agent_id
           WHERE q.job_id = j.id AND q.answered_at IS NULL AND q.about = '{ASK_COMPUTER}'
             AND (s.online OR s.last_online_at > now() - interval '7 days')
             AND (s.id = ANY ({stuck}::uuid[])
                  OR EXISTS (SELECT 1 FROM asks card JOIN devices d ON d.id = card.device_id
                             WHERE card.agent_id = s.id AND card.answered_at IS NULL AND card.ended_at IS NULL
                               AND d.revoked_at IS NULL)))"
    )
}

/// These sessions wait for their owner now, or no longer do. Where a job
/// waits for the same, whether it counts too changed with it.
pub async fn session_waits(st: &St, account_id: i32, agents: &[Uuid]) -> Result<(), sqlx::Error> {
    if agents.is_empty() {
        return Ok(());
    }
    let any: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs j JOIN job_questions q ON q.job_id = j.id
           WHERE j.agent_id = ANY($1) AND j.state = 'waiting' AND q.answered_at IS NULL AND q.about = $2)",
    )
    .bind(agents)
    .bind(ASK_COMPUTER)
    .fetch_one(&st.db)
    .await?;
    if any {
        st.events.send(account_id, "programs");
    }
    Ok(())
}

// ---- The worker ----

pub fn spawn_worker(st: St) {
    let begun = Instant::now();
    {
        let st = st.clone();
        tokio::spawn(async move {
            loop {
                let _ = tokio::time::timeout(Duration::from_secs(1), st.jobs.work.notified()).await;
                if let Err(e) = tick(&st, begun.elapsed() > SETTLE).await {
                    warn!(error = %e, "jobs.tick");
                }
                if let Err(e) = calls::due(&st).await {
                    warn!(error = %e, "jobs.calls");
                }
            }
        });
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            if let Err(e) = cleanup(&st).await {
                warn!(error = %e, "jobs.cleanup");
            }
        }
    });
}

async fn tick(st: &St, settled: bool) -> Result<(), sqlx::Error> {
    let mut tx = st.db.begin().await?;
    let late: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, state, channel_id IS NOT NULL AND agent_id IS NULL FROM jobs WHERE finished_at IS NULL AND due_at < now()
         FOR UPDATE SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut ended = vec![];
    for (id, state, nobodys) in late {
        let error = match state.as_str() {
            "queued" => "never_started",
            "waiting" => "no_answer",
            _ if nobodys => "no_taker",
            _ => "too_long",
        };
        ended.extend(end(&mut tx, &[id], "expired", Some(error)).await?);
    }
    tx.commit().await?;
    say(st, &ended);
    presence(st, settled).await?;
    hand_out(st).await?;
    channel::tick(st, settled).await
}

/// Whether the computers with open jobs are there, for the programs that
/// wait for them.
async fn presence(st: &St, settled: bool) -> Result<(), sqlx::Error> {
    let devices: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT p.device_id FROM jobs j JOIN programs p ON p.id = j.program_id
         WHERE j.finished_at IS NULL AND j.vouched_at IS NULL AND p.device_id IS NOT NULL",
    )
    .fetch_all(&st.db)
    .await?;
    let (mut here, mut gone) = (vec![], vec![]);
    {
        let mut since = st.jobs.gone.lock().unwrap();
        since.retain(|d, _| devices.contains(d));
        for d in devices {
            if st.hub.connected(d) {
                since.remove(&d);
                here.push(d);
            } else if since.entry(d).or_insert_with(Instant::now).elapsed() > GONE && settled {
                gone.push(d);
            }
        }
    }
    for (offline, devices) in [(true, gone), (false, here)] {
        let sql = format!(
            "UPDATE jobs j SET offline = $1, rev = rev + 1 FROM programs p
             WHERE p.id = j.program_id AND p.device_id = ANY($2)
               AND j.finished_at IS NULL AND j.vouched_at IS NULL AND j.offline <> $1 RETURNING {JOB}"
        );
        let mut tx = st.db.begin().await?;
        let changed: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(offline)
            .bind(&devices)
            .fetch_all(&mut *tx)
            .await?;
        if changed.is_empty() {
            continue;
        }
        if offline {
            calls::add(&mut tx, &changed, Some("job.offline")).await?;
        } else {
            calls::drop_kind(&mut tx, &changed, "job.offline").await?;
        }
        tx.commit().await?;
        say(st, &changed);
    }
    Ok(())
}

/// Give each connected computer the jobs it has room for, oldest first.
async fn hand_out(st: &St) -> Result<(), sqlx::Error> {
    let waiting: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(
        "SELECT j.id, p.device_id, j.channel_id IS NOT NULL FROM jobs j JOIN programs p ON p.id = j.program_id
         WHERE j.state = 'queued' AND j.sent_at IS NULL AND p.device_id IS NOT NULL ORDER BY j.id",
    )
    .fetch_all(&st.db)
    .await?;
    let mut room: HashMap<Uuid, i64> = HashMap::new();
    for (job, device, channel) in waiting {
        if !st.hub.takes_jobs(device) {
            continue;
        }
        if channel {
            // It only has to vouch for the sheet.
            order(st, job, device).await?;
            continue;
        }
        let left = match room.get(&device) {
            Some(n) => *n,
            None => {
                let n: i64 = sqlx::query_scalar(
                    "SELECT least(
                       coalesce((SELECT at_once FROM job_computers WHERE device_id = $1), $2)
                         - count(*) FILTER (WHERE j.state <> 'waiting'),
                       $3 - count(*))
                     FROM jobs j JOIN programs p ON p.id = j.program_id
                     WHERE p.device_id = $1 AND j.finished_at IS NULL AND j.sent_at IS NOT NULL
                       AND j.channel_id IS NULL",
                )
                .bind(device)
                .bind(AT_ONCE)
                .bind(MAX_OPEN)
                .fetch_one(&st.db)
                .await?;
                n
            }
        };
        if left > 0 && order(st, job, device).await? {
            room.insert(device, left - 1);
        } else {
            room.insert(device, left);
        }
    }
    Ok(())
}

/// The sheet a job was started with, as it is kept.
#[derive(Serialize, serde::Deserialize)]
struct Sent {
    #[serde(flatten)]
    file: SheetFile,
    /// `imbo dev` sent it.
    dev: bool,
}

async fn order(st: &St, job: Uuid, device: Uuid) -> Result<bool, sqlx::Error> {
    let mut parts = parts(st, &[job], &["sheet", "task", "input", "schema"]).await?;
    let sent: Option<(Uuid, String, String)> = sqlx::query_as(
        "UPDATE jobs j SET sent_at = now() FROM programs p
         WHERE p.id = j.program_id AND j.id = $1 AND j.state = 'queued' AND j.sent_at IS NULL
         RETURNING p.id, p.name, j.access",
    )
    .bind(job)
    .fetch_optional(&st.db)
    .await?;
    let Some((program_id, program, access)) = sent else {
        return Ok(false);
    };
    let sheet: Option<Sent> = take(&mut parts, job, "sheet", 0);
    let order = JobOrder {
        job_id: job,
        program_id,
        program,
        access,
        content: JobContent {
            dev: sheet.as_ref().is_some_and(|s| s.dev),
            sheet: sheet.map(|s| s.file),
            task: take(&mut parts, job, "task", 0),
            input: take(&mut parts, job, "input", 0),
            schema: take(&mut parts, job, "schema", 0),
            ..Default::default()
        },
    };
    // Not sent when it just left: its next `hello` asks for it again.
    Ok(st.hub.send(device, ServerFrame::Job(order)))
}

async fn cleanup(st: &St) -> Result<(), sqlx::Error> {
    let old = sqlx::query("DELETE FROM jobs WHERE finished_at < now() - make_interval(days => $1)")
        .bind(KEEP_DAYS)
        .execute(&st.db)
        .await?;
    if old.rows_affected() > 0 {
        info!(deleted = old.rows_affected(), "jobs.cleanup");
    }
    let mut tx = st.db.begin().await?;
    let pictures: Vec<Option<Uuid>> = sqlx::query_scalar(
        "DELETE FROM programs p WHERE revoked_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.program_id = p.id)
           AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.from_program = p.id) RETURNING avatar_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    let pictures: Vec<Uuid> = pictures.into_iter().flatten().collect();
    crate::avatar::delete(&mut tx, &pictures).await?;
    tx.commit().await
}
