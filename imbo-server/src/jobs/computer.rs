//! The computer's side of a job: the frames of its connection, and what the
//! job's session reports through it.

use axum::extract::{Path, State};
use axum::{Extension, Json};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    ASK_ABOUT, ASK_COMPUTER, JobContent, JobReport, JobResponse, QuestionContent,
};
use imbo_proto::frames::ServerFrame;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    For, Job, MAX_REJECTIONS, RETURNING, ask, end, end_one, go_on, lock, no_job, put, row, say,
    view,
};
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult, err};
use crate::routes::Body;
use crate::state::St;

const MAX_RESULT_BYTES: usize = 200_000;
const MAX_TEXT_CHARS: usize = 8000;

/// What this computer has: its programs, and the jobs it knows of. Both
/// sides may have missed something while it was away.
pub async fn hello(
    st: &St,
    c: &Caller,
    programs: &[Uuid],
    jobs: &[Uuid],
) -> Result<(), sqlx::Error> {
    // A new sign-in is a new device; what was set up here moves along.
    sqlx::query(
        "INSERT INTO job_computers (device_id, at_once)
         SELECT $1, c.at_once FROM programs p JOIN job_computers c ON c.device_id = p.device_id
         WHERE p.id = ANY($2) AND p.account_id = $3 AND p.device_id <> $1 LIMIT 1
         ON CONFLICT DO NOTHING",
    )
    .bind(c.device_id)
    .bind(programs)
    .bind(c.account_id)
    .execute(&st.db)
    .await?;
    sqlx::query(
        "UPDATE programs SET device_id = $1
         WHERE id = ANY($2) AND account_id = $3 AND device_id IS DISTINCT FROM $1",
    )
    .bind(c.device_id)
    .bind(programs)
    .bind(c.account_id)
    .execute(&st.db)
    .await?;
    // Orders that never arrived go out again; a program lowered meanwhile
    // lowers them too.
    sqlx::query(
        "UPDATE jobs j SET sent_at = NULL,
                access = CASE p.access WHEN 'ask_first' THEN p.access ELSE j.access END
         FROM programs p
         WHERE p.id = j.program_id AND p.device_id = $1 AND j.state = 'queued'
           AND j.sent_at IS NOT NULL AND j.id <> ALL($2)",
    )
    .bind(c.device_id)
    .bind(jobs)
    .execute(&st.db)
    .await?;
    st.hub.set_takes_jobs(c.device_id);
    let mut tx = st.db.begin().await?;
    let lost: Vec<Uuid> = sqlx::query_scalar(
        "SELECT j.id FROM jobs j JOIN programs p ON p.id = j.program_id
         WHERE p.device_id = $1 AND j.state IN ('working', 'waiting') AND j.id <> ALL($2)
         FOR UPDATE OF j",
    )
    .bind(c.device_id)
    .bind(jobs)
    .fetch_all(&mut *tx)
    .await?;
    let ended = end(&mut tx, &lost, "failed", Some("session_closed")).await?;
    tx.commit().await?;
    say(st, &ended);

    let over: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM unnest($1::uuid[]) AS t (id) WHERE NOT EXISTS
           (SELECT 1 FROM jobs j WHERE j.id = t.id AND j.account_id = $2 AND j.finished_at IS NULL)",
    )
    .bind(jobs)
    .bind(c.account_id)
    .fetch_all(&st.db)
    .await?;
    for job_id in over {
        st.hub.send(c.device_id, ServerFrame::JobStop { job_id });
    }
    let unheard: Vec<(Uuid, i32, String, bool, Option<String>)> = sqlx::query_as(
        "SELECT q.job_id, q.n, q.about, q.allow, b.body
         FROM job_questions q JOIN jobs j ON j.id = q.job_id
         LEFT JOIN job_contents b ON b.job_id = q.job_id AND b.part = 'answer' AND b.n = q.n
         WHERE q.job_id = ANY($1) AND j.account_id = $2 AND j.finished_at IS NULL
           AND q.answered_at IS NOT NULL AND q.heard_at IS NULL ORDER BY q.job_id, q.n",
    )
    .bind(jobs)
    .bind(c.account_id)
    .fetch_all(&st.db)
    .await?;
    for (job_id, n, about, allow, answer) in unheard {
        let content = QuestionContent {
            answer: answer.and_then(|a| serde_json::from_str(&a).ok()),
            ..Default::default()
        };
        st.hub.send(
            c.device_id,
            ServerFrame::JobAnswer {
                job_id,
                n,
                about,
                allow,
                content,
            },
        );
    }
    st.jobs.work.notify_one();
    Ok(())
}

/// The computer opened this session for the job, and it has it: from here
/// the job's time runs.
pub async fn opened(
    st: &St,
    c: &Caller,
    job_id: Uuid,
    tool: &str,
    session: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = st.db.begin().await?;
    let sql = format!(
        "UPDATE jobs j SET state = 'working', rev = rev + 1, agent_id = a.id, started_at = now(),
                due_at = now() + make_interval(secs => j.work_s)
         FROM programs p, agents a
         WHERE p.id = j.program_id AND j.id = $1 AND j.state = 'queued' AND p.device_id = $2
           AND a.account_id = $3 AND a.tool = $4 AND a.session_id = $5 {RETURNING}"
    );
    let begun: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(job_id)
        .bind(c.device_id)
        .bind(c.account_id)
        .bind(tool)
        .bind(session)
        .fetch_all(&mut *tx)
        .await?;
    let agent = begun.first().and_then(|j| j.agent_id);
    if let Some(agent) = agent {
        sqlx::query("INSERT INTO job_sessions (agent_id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(agent)
            .execute(&mut *tx)
            .await?;
        // Contacts may have been told of it when it came online.
        sqlx::query(
            "SELECT imbo_notify(array(SELECT account_id FROM contacts WHERE peer_id = $1), 'contacts')",
        )
        .bind(c.account_id)
        .execute(&mut *tx)
        .await?;
    }
    // In the lists it goes by the program's name.
    sqlx::query(
        "UPDATE agents a SET custom_title = p.name FROM jobs j JOIN programs p ON p.id = j.program_id
         WHERE j.id = $1 AND a.id = j.agent_id AND a.custom_title IS NULL",
    )
    .bind(job_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if begun.is_empty() {
        // Repeated after a reconnect, or canceled while it was opening.
        let r = row(st, job_id).await?;
        if r.is_none_or(|r| r.finished_at.is_some()) {
            st.hub.send(c.device_id, ServerFrame::JobStop { job_id });
        }
        return Ok(());
    }
    say(st, &begun);
    st.events.send(c.account_id, "agents");
    Ok(())
}

/// Whether the job is one this computer works on.
async fn here(st: &St, c: &Caller, job: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs j JOIN programs p ON p.id = j.program_id
           WHERE j.id = $1 AND p.device_id = $2)",
    )
    .bind(job)
    .bind(c.device_id)
    .fetch_one(&st.db)
    .await
}

/// The computer can't go on with it.
pub async fn ended(
    st: &St,
    c: &Caller,
    job: Uuid,
    error: &str,
    content: JobContent,
) -> Result<(), sqlx::Error> {
    let error = match error {
        "not_opened" | "bad_schema" => error,
        _ => "session_closed",
    };
    if here(st, c, job).await? {
        end_one(st, job, "failed", error, cut(content.reason)).await?;
    }
    Ok(())
}

pub async fn heard(st: &St, c: &Caller, job: Uuid, n: i32) -> Result<(), sqlx::Error> {
    if here(st, c, job).await? {
        sqlx::query("UPDATE job_questions SET heard_at = now() WHERE job_id = $1 AND n = $2")
            .bind(job)
            .bind(n)
            .execute(&st.db)
            .await?;
    }
    Ok(())
}

/// The tool itself waits for an answer at the computer, or no longer does.
pub async fn stuck(st: &St, c: &Caller, id: Uuid, question: Option<String>) -> ApiResult<()> {
    if !here(st, c, id).await? {
        return Ok(());
    }
    let mut tx = st.db.begin().await?;
    let job = lock(&mut tx, c.account_id, id).await?;
    let changed = match (job.state.as_str(), question) {
        ("working", Some(text)) => ask(&mut tx, id, ASK_COMPUTER, &cut(Some(text)), &None).await?,
        ("waiting", None) => {
            let done = sqlx::query(
                "UPDATE job_questions SET answered_at = now(), heard_at = now(), via = 'terminal'
                 WHERE job_id = $1 AND about = $2 AND answered_at IS NULL",
            )
            .bind(id)
            .bind(ASK_COMPUTER)
            .execute(&mut *tx)
            .await?;
            if done.rows_affected() == 0 {
                return Ok(());
            }
            go_on(&mut tx, id).await?
        }
        _ => return Ok(()),
    };
    let asked = changed.iter().any(|j| j.state == "waiting");
    tx.commit().await?;
    say(st, &changed);
    if asked {
        crate::push::job_asks(st, id);
    }
    Ok(())
}

fn cut(text: Option<String>) -> Option<String> {
    text.map(|t| t.chars().take(MAX_TEXT_CHARS).collect())
}

fn bad(detail: impl Into<String>) -> ApiError {
    err(ErrorCode::InvalidRequest, detail)
}

/// `POST /v1/jobs/{id}/report`, from the session the job went to and no
/// other. Its computer has checked the result against the schema; here
/// only whether it fit counts.
pub async fn report(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
    Body(req): Body<JobReport>,
) -> ApiResult<Json<JobResponse>> {
    let actor = c.actor.as_ref().map(|a| a.id).ok_or_else(no_job)?;
    let mut tx = st.db.begin().await?;
    let job = lock(&mut tx, c.account_id, id).await?;
    if job.agent_id != Some(actor) {
        return Err(no_job());
    }
    job.still_open()?;
    let changed = match req.action.as_str() {
        "done" => done(&mut tx, id, req.content).await?,
        "fail" => {
            put(&mut tx, id, "reason", 0, &cut(req.content.reason)).await?;
            end(&mut tx, &[id], "failed", Some("gave_up")).await?
        }
        "misfit" => misfit(&mut tx, &job, req.content).await?,
        "ask" => {
            if job.state == "waiting" {
                return Err(bad("This job already waits for an answer."));
            }
            let about = req.about.as_deref().unwrap_or_default();
            if !ASK_ABOUT.contains(&about) {
                return Err(bad(format!(
                    "about must be one of {}.",
                    ASK_ABOUT.join(", ")
                )));
            }
            if req
                .content
                .question
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                return Err(bad("content.question must have the question."));
            }
            let c = req.content;
            ask(&mut tx, id, about, &cut(c.question), &cut(c.command)).await?
        }
        _ => return Err(bad("action must be done, fail, ask or misfit.")),
    };
    tx.commit().await?;
    say(&st, &changed);
    if req.action == "ask" {
        crate::push::job_asks(&st, id);
    }
    let r = row(&st, id).await?.ok_or_else(no_job)?;
    let job = view(&st, r, For::Program).await?;
    Ok(Json(JobResponse { job }))
}

async fn done(tx: &mut PgConnection, id: Uuid, c: JobContent) -> ApiResult<Vec<Job>> {
    let size = c.result.as_ref().map_or(0, |r| r.to_string().len());
    if size > MAX_RESULT_BYTES {
        return Err(bad("The result can be at most 200 KB."));
    }
    put(tx, id, "result", 0, &c.result).await?;
    put(tx, id, "note", 0, &cut(c.note)).await?;
    // Done while a question was open: nobody needs the answer any more.
    Ok(end(tx, &[id], "done", None).await?)
}

async fn misfit(tx: &mut PgConnection, job: &Job, c: JobContent) -> ApiResult<Vec<Job>> {
    let sql = format!(
        "UPDATE jobs j SET rejections = rejections + 1, rev = rev + 1 FROM programs p
         WHERE p.id = j.program_id AND j.id = $1 {RETURNING}"
    );
    let changed: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(job.id)
        .fetch_all(&mut *tx)
        .await?;
    if job.rejections + 1 < MAX_REJECTIONS {
        return Ok(changed);
    }
    put(tx, job.id, "reason", 0, &cut(c.reason)).await?;
    Ok(end(tx, &[job.id], "failed", Some("bad_result")).await?)
}
