//! What a program does with its key: start a job, look at it, cancel it.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use imbo_proto::API_PROGRAMS;
use imbo_proto::ErrorCode;
use imbo_proto::api::{JobContent, JobResponse, SheetFile};
use imbo_proto::sheet::{By, Sheet};
use serde::Deserialize;
use sqlx::PgConnection;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout_at};
use tracing::info;
use uuid::Uuid;

use super::{For, JobRow, PATIENCE, Sent, channel, end, no_job, put, row, say, view};
use crate::auth::token_hash;
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::routes::Body;
use crate::state::St;

pub(super) const KEY_PREFIX: &str = "imbojob_";
const DEFAULT_TIMEOUT_S: i32 = 30 * 60;
const MAX_TASK_CHARS: usize = 8000;
const MAX_INPUT_BYTES: usize = 200_000;
const MAX_SCHEMA_BYTES: usize = 50_000;
/// `?wait=` holds a request at most this long.
const MAX_WAIT_S: u64 = 60;

struct Program {
    id: Uuid,
    account_id: i32,
}

fn bad_key() -> ApiError {
    err(
        ErrorCode::KeyInvalid,
        "The program's key is wrong, or was taken back.",
    )
}

/// The key is right, but its program can't take a job until the owner does
/// something. Whoever wrote the program reads this and isn't the owner, so
/// the title is about the key.
fn shut(detail: &str) -> ApiError {
    let mut e = err(ErrorCode::Forbidden, detail);
    e.0.title = "This key can't start jobs right now".into();
    e
}

async fn program(st: &St, headers: &HeaderMap) -> ApiResult<Program> {
    let key = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|k| k.starts_with(KEY_PREFIX))
        .ok_or_else(bad_key)?;
    let (id, account_id): (Uuid, i32) = sqlx::query_as(
        "SELECT p.id, p.account_id FROM programs p JOIN accounts a ON a.id = p.account_id
         WHERE p.key_hash = $1 AND p.revoked_at IS NULL AND a.banned_at IS NULL",
    )
    .bind(token_hash(key))
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(bad_key)?;
    if let Err(wait) = st
        .limiter
        .hit(&format!("program:{id}"), 600, Duration::from_secs(60))
    {
        return Err(rate_limited(
            "program",
            Some(account_id),
            "Too many requests.",
            wait,
        ));
    }
    Ok(Program { id, account_id })
}

/// The account's programs, locked: what decides whether a job may start and
/// what stops one from starting go one after the other.
pub(super) async fn lock_programs(tx: &mut PgConnection, account: i32) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM programs WHERE account_id = $1 ORDER BY id FOR UPDATE")
        .bind(account)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct JobIn {
    /// The same key from the same program is the same job.
    key: Option<String>,
    timeout_s: Option<i32>,
    #[serde(default)]
    content: JobContent,
}

/// `POST /v1/jobs`.
pub async fn start(
    State(st): State<St>,
    headers: HeaderMap,
    Body(req): Body<JobIn>,
) -> ApiResult<(StatusCode, Json<JobResponse>)> {
    let p = program(&st, &headers).await?;
    let bad = |d: &str| Err(err(ErrorCode::InvalidRequest, d));
    let mut c = req.content;
    let sheet = match c.sheet.take() {
        Some(file) => Some(read(&mut c, file, req.timeout_s)?),
        None => None,
    };
    let task = c.task.as_deref().unwrap_or_default();
    if task.trim().is_empty() || task.chars().count() > MAX_TASK_CHARS {
        return bad("content.task must be 1 to 8000 characters.");
    }
    let size = |v: &Option<serde_json::Value>| v.as_ref().map_or(0, |v| v.to_string().len());
    if size(&c.input) > MAX_INPUT_BYTES {
        return bad("content.input can be at most 200 KB.");
    }
    if size(&c.schema) > MAX_SCHEMA_BYTES {
        return bad("content.schema can be at most 50 KB.");
    }
    let work_s = match &sheet {
        Some((sheet, _)) => sheet.within_s,
        None => req.timeout_s.unwrap_or(DEFAULT_TIMEOUT_S),
    };
    if !(10..=24 * 3600).contains(&work_s) {
        return bad("timeout_s must be 10 to 86400.");
    }
    let id = Uuid::now_v7();
    let key = req.key.unwrap_or_else(|| id.to_string());
    if key.is_empty() || key.chars().count() > 200 {
        return bad("key must be 1 to 200 characters.");
    }
    let paid = crate::billing::require_active(&st, p.account_id, "API-JOB").await;

    let mut tx = st.db.begin().await?;
    lock_programs(&mut tx, p.account_id).await?;
    let before: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM jobs WHERE program_id = $1 AND key = $2")
            .bind(p.id)
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(id) = before {
        drop(tx);
        return Ok((StatusCode::ACCEPTED, shown(&st, &p, id).await?));
    }
    paid?;
    let now: Option<(bool, String, Option<Uuid>, Option<i16>, Option<i32>)> = sqlx::query_as(
        "SELECT p.turned_on, p.access, d.id, d.api, p.per_day FROM programs p
         LEFT JOIN devices d ON d.id = p.device_id AND d.revoked_at IS NULL
         WHERE p.id = $1 AND p.revoked_at IS NULL",
    )
    .bind(p.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((on, access, device, api, per_day)) = now else {
        return Err(bad_key());
    };
    if !on {
        return Err(shut(
            "The owner turned this program off. They can turn it back on in the Imbo app, on their phone or computer.",
        ));
    }
    let Some(device) = device else {
        return Err(shut(
            "The computer this program works on is signed out of Imbo. The owner needs to sign in there again.",
        ));
    };
    if sheet.is_some() && api.unwrap_or(1) < API_PROGRAMS {
        return Err(shut(
            "The computer this program works on has an Imbo that doesn't know task sheets yet. Its owner needs to run `imbo update` there.",
        ));
    }
    // Before a job counts: who wrote the sheet can put its channel right.
    let to = match &sheet {
        Some((sheet, sent)) if !sent.dev => match &sheet.by {
            By::Channel(to) => {
                let comes_back = !sheet.returns.is_empty();
                Some(channel::find(&mut tx, p.account_id, to, comes_back).await?)
            }
            By::Session(_) => None,
        },
        _ => None,
    };
    room_today(&st, &mut tx, &p, per_day).await?;
    let sql = format!(
        "INSERT INTO jobs (id, program_id, account_id, key, access, offline, work_s, sheet, channel_id, due_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                 now() + CASE WHEN $8::text IS NULL THEN {PATIENCE} ELSE make_interval(secs => $7) END)"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(p.id)
        .bind(p.account_id)
        .bind(&key)
        .bind(&access)
        .bind(!st.hub.connected(device))
        .bind(work_s)
        .bind(sheet.as_ref().map(|(s, _)| &s.name))
        .bind(to)
        .execute(&mut *tx)
        .await?;
    put(&mut tx, id, "sheet", 0, &sheet.map(|(_, sent)| sent)).await?;
    put(&mut tx, id, "task", 0, &c.task).await?;
    put(&mut tx, id, "input", 0, &c.input).await?;
    put(&mut tx, id, "schema", 0, &c.schema).await?;
    tx.commit().await?;
    info!(event = "job_started", job = %id, program = %p.id, access, "job");
    st.jobs.work.notify_one();
    st.events.send(p.account_id, "programs");
    Ok((StatusCode::ACCEPTED, shown(&st, &p, id).await?))
}

/// What a sheet says of a job stands in for what a program would.
fn read(c: &mut JobContent, file: SheetFile, timeout_s: Option<i32>) -> ApiResult<(Sheet, Sent)> {
    if c.task.is_some() || c.schema.is_some() || timeout_s.is_some() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "With content.sheet, the task, the schema and the time are what the sheet says: leave out content.task, content.schema and timeout_s.",
        ));
    }
    let sheet = Sheet::parse(&file.name, &file.text).map_err(|w| {
        let place = format!("{}/{}.md", imbo_proto::sheet::FOLDER, file.name);
        err(ErrorCode::InvalidRequest, format!("{place}, {w}."))
    })?;
    c.task = Some(sheet.task.clone());
    c.schema = sheet.schema();
    Ok((sheet, Sent { file, dev: c.dev }))
}

/// 24 hours, counted for all the account's programs together and for this
/// one.
async fn room_today(
    st: &St,
    tx: &mut PgConnection,
    p: &Program,
    per_day: Option<i32>,
) -> ApiResult<()> {
    let most = st.cfg.jobs_per_day;
    let (all, own): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE program_id = $2) FROM jobs
         WHERE account_id = $1 AND created_at > now() - interval '24 hours'",
    )
    .bind(p.account_id)
    .bind(p.id)
    .fetch_one(&mut *tx)
    .await?;
    let own_most = per_day.map_or(most, |n| n.min(most));
    let (over, only, limit) = if own >= own_most.into() {
        (true, true, own_most)
    } else {
        (all >= most.into(), false, most)
    };
    if !over {
        return Ok(());
    }
    // Room again when enough of the counted ones are a day old.
    let wait: Option<f64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM created_at + interval '24 hours' - now())::float8 FROM jobs
         WHERE account_id = $1 AND (NOT $2 OR program_id = $3)
         ORDER BY created_at DESC OFFSET $4 LIMIT 1",
    )
    .bind(p.account_id)
    .bind(only)
    .bind(p.id)
    .bind(i64::from(limit) - 1)
    .fetch_optional(&mut *tx)
    .await?;
    let who = if only {
        "This program"
    } else {
        "All programs of this account together"
    };
    Err(rate_limited(
        "jobs-day",
        Some(p.account_id),
        format!(
            "{who} can start {limit} {} in 24 hours.",
            if limit == 1 { "job" } else { "jobs" }
        ),
        wait.unwrap_or(3600.0).ceil() as u64,
    ))
}

async fn own(st: &St, p: &Program, id: Uuid) -> ApiResult<JobRow> {
    row(st, id)
        .await?
        .filter(|r| r.program_id == p.id)
        .ok_or_else(no_job)
}

async fn shown(st: &St, p: &Program, id: Uuid) -> ApiResult<Json<JobResponse>> {
    let job = view(st, own(st, p, id).await?, For::Program).await?;
    Ok(Json(JobResponse { job }))
}

#[derive(Deserialize)]
pub struct GetQuery {
    /// Hold the answer up to this many seconds, until the job isn't as in
    /// `rev` any more; without `rev`, as it is now.
    wait: Option<u64>,
    rev: Option<i32>,
}

/// `GET /v1/jobs/{id}`.
pub async fn get(
    State(st): State<St>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<GetQuery>,
) -> ApiResult<Json<JobResponse>> {
    let p = program(&st, &headers).await?;
    let until = Instant::now() + Duration::from_secs(q.wait.unwrap_or_default().min(MAX_WAIT_S));
    let mut changed = st.jobs.changed.subscribe();
    let mut rev = q.rev;
    loop {
        let r = own(&st, &p, id).await?;
        if r.finished_at.is_some() || r.rev != *rev.get_or_insert(r.rev) {
            break;
        }
        // Until this one changes; look again too when some were missed.
        let heard = async {
            loop {
                match changed.recv().await {
                    Ok(job) if job != id => continue,
                    Ok(_) | Err(RecvError::Lagged(_)) => return,
                    Err(RecvError::Closed) => std::future::pending().await,
                }
            }
        };
        if timeout_at(until, heard).await.is_err() {
            break;
        }
    }
    shown(&st, &p, id).await
}

/// `POST /v1/jobs/{id}/cancel`; one that is over stays as it is.
pub async fn cancel(
    State(st): State<St>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<JobResponse>> {
    let p = program(&st, &headers).await?;
    own(&st, &p, id).await?;
    let mut tx = st.db.begin().await?;
    let ended = end(&mut tx, &[id], "canceled", Some("by_program")).await?;
    tx.commit().await?;
    say(&st, &ended);
    shown(&st, &p, id).await
}
