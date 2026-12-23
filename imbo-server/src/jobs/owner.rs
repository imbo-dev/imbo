//! What a person does about their programs and jobs, from the App, the web
//! or a terminal. Never an agent session, and never a program.

use axum::body::Body as RawBody;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    ACCESS_ASK_FIRST, ACCESS_FULL, AvatarResponse, JobComputer, JobResponse, JobsResponse,
    ProgramChange, ProgramCreated, ProgramRef, ProgramResponse, ProgramView, ProgramsResponse,
    QuestionContent,
};
use imbo_proto::frames::ServerFrame;
use serde::Deserialize;
use sqlx::PgConnection;
use tracing::info;
use uuid::Uuid;

use super::program::{KEY_PREFIX, lock_programs};
use super::{
    AT_ONCE, For, JOB_SQL, JobRow, calls, end, go_on, lock, no_job, put, row, say, with_session,
};
use crate::auth::{Caller, token_hash};
use crate::avatar;
use crate::error::{ApiError, ApiResult, err};
use crate::routes::{Body, avatars};
use crate::state::St;

const MAX_PROGRAMS: i64 = 50;
const MAX_ANSWER_CHARS: usize = 8000;
const LIST_MAX: i64 = 100;

fn no_program() -> ApiError {
    err(ErrorCode::NotFound, "No such program.")
}

// ---- Programs ----

#[derive(sqlx::FromRow)]
struct ProgramRow {
    id: Uuid,
    name: String,
    avatar_id: Option<Uuid>,
    turned_on: bool,
    access: String,
    tool: String,
    folder: String,
    per_day: Option<i32>,
    callback: Option<String>,
    key_hint: String,
    created_at: DateTime<Utc>,
    device_id: Option<Uuid>,
    device_name: Option<String>,
    at_once: Option<i32>,
    today: i64,
    open: i64,
    questions: i64,
    on_cards: i64,
    last_job_at: Option<DateTime<Utc>>,
}

async fn programs(st: &St, account: i32) -> Result<Vec<ProgramView>, sqlx::Error> {
    let sql = format!(
        "SELECT p.id, p.name, p.avatar_id, p.turned_on, p.access, p.tool, p.folder, p.per_day,
                p.callback, p.key_hint, p.created_at,
                d.id AS device_id, d.name AS device_name, c.at_once,
                j.today, j.open, j.questions, j.on_cards, j.last_job_at
         FROM programs p
         LEFT JOIN devices d ON d.id = p.device_id AND d.revoked_at IS NULL
         LEFT JOIN job_computers c ON c.device_id = d.id
         CROSS JOIN LATERAL
           (SELECT count(*) FILTER (WHERE created_at > now() - interval '24 hours') AS today,
                   count(*) FILTER (WHERE finished_at IS NULL) AS open,
                   count(*) FILTER (WHERE state = 'waiting') AS questions,
                   count(*) FILTER (WHERE state = 'waiting' AND {}) AS on_cards,
                   max(created_at) AS last_job_at
            FROM jobs j WHERE j.program_id = p.id) j
         WHERE p.account_id = $1 AND p.revoked_at IS NULL ORDER BY p.id",
        with_session("$2")
    );
    let rows: Vec<ProgramRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(account)
        .bind(st.activities.stuck())
        .fetch_all(&st.db)
        .await?;
    let most = st.cfg.jobs_per_day;
    Ok(rows
        .into_iter()
        .map(|r| ProgramView {
            program: ProgramRef {
                id: r.id,
                name: r.name,
                avatar_url: avatar::url_of(&st.cfg, r.avatar_id),
            },
            on: r.turned_on,
            access: r.access,
            computer: r
                .device_id
                .zip(r.device_name)
                .map(|(id, name)| JobComputer {
                    online: st.hub.connected(id),
                    at_once: r.at_once.unwrap_or(AT_ONCE),
                    id,
                    name,
                }),
            tool: r.tool,
            folder: r.folder,
            per_day: r.per_day.map_or(most, |n| n.min(most)),
            today: r.today,
            open: r.open,
            questions: r.questions,
            on_cards: r.on_cards,
            callback: r.callback,
            key_hint: r.key_hint,
            created_at: r.created_at,
            last_job_at: r.last_job_at,
        })
        .collect())
}

async fn program(st: &St, account: i32, id: Uuid) -> ApiResult<ProgramView> {
    programs(st, account)
        .await?
        .into_iter()
        .find(|p| p.program.id == id)
        .ok_or_else(no_program)
}

/// `GET /v1/programs`.
pub async fn list(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<Json<ProgramsResponse>> {
    c.require_person()?;
    // Counted apart from the programs: those of revoked ones count too.
    let today: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE account_id = $1 AND created_at > now() - interval '24 hours'",
    )
    .bind(c.account_id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(ProgramsResponse {
        programs: programs(&st, c.account_id).await?,
        per_day: st.cfg.jobs_per_day,
        today,
    }))
}

/// `GET /v1/programs/{id}`.
pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ProgramResponse>> {
    c.require_person()?;
    let program = program(&st, c.account_id, id).await?;
    let rows: Vec<(DateTime<Utc>, String, Option<String>, String)> = sqlx::query_as(
        "SELECT at, what, value, via FROM program_changes WHERE program_id = $1 ORDER BY id DESC LIMIT 100",
    )
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    let changes = rows
        .into_iter()
        .map(|(at, what, to, by)| ProgramChange { at, what, to, by })
        .collect();
    Ok(Json(ProgramResponse { program, changes }))
}

async fn changed(
    tx: &mut PgConnection,
    program: Uuid,
    what: &str,
    value: Option<&str>,
    via: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO program_changes (program_id, what, value, via) VALUES ($1, $2, $3, $4)",
    )
    .bind(program)
    .bind(what)
    .bind(value)
    .bind(via)
    .execute(&mut *tx)
    .await?;
    info!(event = "program", %program, what, via, "program");
    Ok(())
}

/// A name of 1 to 40 characters that no other program of the account has:
/// in a terminal it is what the program is called by.
async fn free_name(
    tx: &mut PgConnection,
    account: i32,
    program: Uuid,
    name: &str,
) -> ApiResult<String> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > 40
        || name.chars().any(char::is_control)
        || name.eq_ignore_ascii_case("all")
    {
        return Err(err(
            ErrorCode::InvalidName,
            "A program's name must be 1 to 40 characters, and not `all`.",
        ));
    }
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM programs WHERE account_id = $1 AND id <> $2
           AND revoked_at IS NULL AND lower(name) = lower($3))",
    )
    .bind(account)
    .bind(program)
    .bind(name)
    .fetch_one(&mut *tx)
    .await?;
    if used {
        return Err(err(
            ErrorCode::InvalidName,
            format!("You already have a program called {name}."),
        ));
    }
    Ok(name.into())
}

fn day_limit(st: &St, n: i32) -> ApiResult<i32> {
    let most = st.cfg.jobs_per_day;
    if (1..=most).contains(&n) {
        Ok(n)
    } else {
        Err(err(
            ErrorCode::InvalidRequest,
            format!("Jobs in 24 hours can be set from 1 to {most}."),
        ))
    }
}

#[derive(Deserialize)]
pub struct ProgramIn {
    name: String,
    tool: String,
    folder: String,
    callback: Option<String>,
    per_day: Option<i32>,
}

/// `POST /v1/programs`, from a terminal on the computer it will work on: a
/// new key, shown once.
pub async fn create(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(req): Body<ProgramIn>,
) -> ApiResult<(StatusCode, Json<ProgramCreated>)> {
    c.require_person()?;
    if c.via() != "terminal" {
        return Err(err(
            ErrorCode::Forbidden,
            "Set a program up on the computer it will work on: `imbo program add` in a terminal there.",
        ));
    }
    let per_day = req.per_day.map(|n| day_limit(&st, n)).transpose()?;
    if req.tool.is_empty()
        || req.tool.len() > 32
        || req.folder.is_empty()
        || req.folder.len() > 4096
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "tool and folder say where it works.",
        ));
    }
    if let Some(url) = &req.callback {
        calls::address(&st, url).await.map_err(|e| {
            err(
                ErrorCode::InvalidRequest,
                format!("The callback address {e}"),
            )
        })?;
    }
    let id = Uuid::now_v7();
    let bytes: [u8; 32] = rand::random();
    let key = format!("{KEY_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    let secret: [u8; 32] = rand::random();
    let mut tx = st.db.begin().await?;
    lock_programs(&mut tx, c.account_id).await?;
    let name = free_name(&mut tx, c.account_id, id, &req.name).await?;
    let have: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM programs WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(c.account_id)
    .fetch_one(&mut *tx)
    .await?;
    if have >= MAX_PROGRAMS {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("An account can have {MAX_PROGRAMS} programs."),
        ));
    }
    sqlx::query(
        "INSERT INTO programs (id, account_id, device_id, tool, folder, name, key_hash, key_hint,
                               per_day, callback, secret)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.device_id)
    .bind(&req.tool)
    .bind(&req.folder)
    .bind(&name)
    .bind(token_hash(&key))
    .bind(&key[key.len() - 4..])
    .bind(per_day)
    .bind(&req.callback)
    .bind(&secret[..])
    .execute(&mut *tx)
    .await?;
    changed(&mut tx, id, "created", None, c.via()).await?;
    tx.commit().await?;
    st.events.send(c.account_id, "programs");
    Ok((
        StatusCode::CREATED,
        Json(ProgramCreated {
            program: program(&st, c.account_id, id).await?,
            key,
            secret: format!("whsec_{}", STANDARD.encode(secret)),
        }),
    ))
}

#[derive(Deserialize)]
pub struct ProgramPatch {
    name: Option<String>,
    on: Option<bool>,
    access: Option<String>,
    per_day: Option<i32>,
}

/// `PATCH /v1/programs/{id}`. Off ends its jobs. Back to asking first takes
/// those that haven't started along; those under way go on as they began.
/// Only the person lets it do more, or changes one of another computer.
pub async fn update(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
    Body(req): Body<ProgramPatch>,
) -> ApiResult<Json<ProgramResponse>> {
    c.require_person()?;
    let via = c.via();
    if let Some(a) = &req.access
        && a != ACCESS_ASK_FIRST
        && a != ACCESS_FULL
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "access must be ask_first or full.",
        ));
    }
    let per_day = req.per_day.map(|n| day_limit(&st, n)).transpose()?;
    let mut tx = st.db.begin().await?;
    lock_programs(&mut tx, c.account_id).await?;
    type Was = (String, bool, String, Option<i32>, Option<Uuid>);
    let (name, on, access, a_day, device): Was = sqlx::query_as(
        "SELECT name, turned_on, access, per_day, device_id FROM programs
         WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(c.account_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(no_program)?;
    let more = (req.on == Some(true) && !on)
        || (req.access.as_deref() == Some(ACCESS_FULL) && access != ACCESS_FULL)
        || per_day.is_some_and(|n| n > a_day.unwrap_or(st.cfg.jobs_per_day));
    if more || (req.name.is_some() && device != Some(c.device_id)) {
        c.require_owner()?;
    }
    let mut raised = false;
    let mut ended = vec![];
    if let Some(new) = req.name.filter(|n| *n != name) {
        let new = free_name(&mut tx, c.account_id, id, &new).await?;
        sqlx::query("UPDATE programs SET name = $2 WHERE id = $1")
            .bind(id)
            .bind(&new)
            .execute(&mut *tx)
            .await?;
        changed(&mut tx, id, "renamed", Some(&new), via).await?;
    }
    if let Some(n) = per_day {
        sqlx::query("UPDATE programs SET per_day = $2 WHERE id = $1")
            .bind(id)
            .bind(n)
            .execute(&mut *tx)
            .await?;
        changed(&mut tx, id, "per_day", Some(&n.to_string()), via).await?;
    }
    if let Some(new) = req.access.filter(|a| *a != access) {
        raised = new == ACCESS_FULL;
        sqlx::query("UPDATE programs SET access = $2 WHERE id = $1")
            .bind(id)
            .bind(&new)
            .execute(&mut *tx)
            .await?;
        changed(
            &mut tx,
            id,
            if raised { "raised" } else { "lowered" },
            None,
            via,
        )
        .await?;
        if !raised {
            sqlx::query(
                "UPDATE jobs SET access = $2, rev = rev + 1
                 WHERE program_id = $1 AND state = 'queued' AND sent_at IS NULL AND access <> $2",
            )
            .bind(id)
            .bind(&new)
            .execute(&mut *tx)
            .await?;
        }
    }
    if let Some(new) = req.on.filter(|n| *n != on) {
        sqlx::query("UPDATE programs SET turned_on = $2 WHERE id = $1")
            .bind(id)
            .bind(new)
            .execute(&mut *tx)
            .await?;
        changed(&mut tx, id, if new { "on" } else { "off" }, None, via).await?;
        if !new {
            ended = end_all(&mut tx, &[id], "program_off").await?;
        }
    }
    tx.commit().await?;
    say(&st, &ended);
    st.events.send(c.account_id, "programs");
    // Whoever sits at a computer left open can do it there.
    if raised && via == "desktop" {
        crate::push::program_raised(&st, id);
    }
    get(State(st), Extension(c), Path(id)).await
}

/// End every open job of these programs.
async fn end_all(
    tx: &mut PgConnection,
    programs: &[Uuid],
    error: &str,
) -> Result<Vec<super::Job>, sqlx::Error> {
    let open: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM jobs WHERE program_id = ANY($1) AND finished_at IS NULL FOR UPDATE",
    )
    .bind(programs)
    .fetch_all(&mut *tx)
    .await?;
    end(tx, &open, "canceled", Some(error)).await
}

/// `POST /v1/programs/off`: all of them, at once.
pub async fn all_off(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    let mut tx = st.db.begin().await?;
    lock_programs(&mut tx, c.account_id).await?;
    let off: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE programs SET turned_on = false
         WHERE account_id = $1 AND turned_on AND revoked_at IS NULL RETURNING id",
    )
    .bind(c.account_id)
    .fetch_all(&mut *tx)
    .await?;
    for id in &off {
        changed(&mut tx, *id, "off", None, c.via()).await?;
    }
    let ended = end_all(&mut tx, &off, "program_off").await?;
    tx.commit().await?;
    say(&st, &ended);
    st.events.send(c.account_id, "programs");
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/programs/{id}`: its key stops working and its jobs end. What
/// it did stays on record. One of another computer only the person removes.
pub async fn revoke(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    let mut tx = st.db.begin().await?;
    lock_programs(&mut tx, c.account_id).await?;
    let device: Option<Uuid> = sqlx::query_scalar(
        "UPDATE programs SET revoked_at = now()
         WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL RETURNING device_id",
    )
    .bind(id)
    .bind(c.account_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(no_program)?;
    if device != Some(c.device_id) {
        c.require_owner()?;
    }
    let ended = end_all(&mut tx, &[id], "key_revoked").await?;
    tx.commit().await?;
    info!(event = "program", program = %id, what = "revoked", via = c.via(), "program");
    say(&st, &ended);
    st.events.send(c.account_id, "programs");
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /v1/programs/{id}/avatar`, a picture as for a group.
pub async fn set_avatar(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: RawBody,
) -> ApiResult<Json<AvatarResponse>> {
    c.require_person()?;
    let jpeg = avatars::picture(&headers, body).await?;
    avatars::count_change(&st, c.account_id)?;
    let new = swap_avatar(&st, c.account_id, id, Some(jpeg)).await?;
    let new = new.ok_or_else(no_program)?;
    Ok(Json(AvatarResponse {
        avatar_url: avatar::url(&st.cfg, new),
    }))
}

/// `DELETE /v1/programs/{id}/avatar`; 204 whether or not there was one.
pub async fn delete_avatar(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    swap_avatar(&st, c.account_id, id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn swap_avatar(
    st: &St,
    account: i32,
    id: Uuid,
    jpeg: Option<Vec<u8>>,
) -> ApiResult<Option<Uuid>> {
    let mut tx = st.db.begin().await?;
    let old: Option<Uuid> = sqlx::query_scalar(
        "SELECT avatar_id FROM programs
         WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(account)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(no_program)?;
    let new = match jpeg {
        Some(jpeg) => Some(avatar::insert(&mut tx, jpeg).await?),
        None => None,
    };
    sqlx::query("UPDATE programs SET avatar_id = $2 WHERE id = $1")
        .bind(id)
        .bind(new)
        .execute(&mut *tx)
        .await?;
    avatar::delete(&mut tx, &old.into_iter().collect::<Vec<_>>()).await?;
    tx.commit().await?;
    st.events.send(account, "programs");
    Ok(new)
}

#[derive(Deserialize)]
pub struct ComputerIn {
    at_once: i32,
}

/// `PUT /v1/programs/computers/{id}`: how many jobs a computer works on at
/// once. Only the person makes it more.
pub async fn set_computer(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
    Body(req): Body<ComputerIn>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    if !(1..=super::MAX_OPEN as i32).contains(&req.at_once) {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("at_once can be 1 to {}.", super::MAX_OPEN),
        ));
    }
    let was: Option<i32> =
        sqlx::query_scalar("SELECT at_once FROM job_computers WHERE device_id = $1")
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
    if req.at_once > was.unwrap_or(AT_ONCE) {
        c.require_owner()?;
    }
    let done = sqlx::query(
        "INSERT INTO job_computers (device_id, at_once)
         SELECT id, $3 FROM devices WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL
         ON CONFLICT (device_id) DO UPDATE SET at_once = EXCLUDED.at_once",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(req.at_once)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(err(ErrorCode::NotFound, "No such computer."));
    }
    st.jobs.work.notify_one();
    st.events.send(c.account_id, "programs");
    Ok(StatusCode::NO_CONTENT)
}

// ---- Jobs ----

#[derive(Deserialize)]
pub struct ListQuery {
    program: Option<Uuid>,
    state: Option<String>,
    before: Option<Uuid>,
    limit: Option<i64>,
}

/// `GET /v1/programs/jobs`, newest first.
pub async fn jobs(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<JobsResponse>> {
    c.require_person()?;
    let limit = q.limit.unwrap_or(50).clamp(1, LIST_MAX);
    let sql = format!(
        "{JOB_SQL} WHERE j.account_id = $1 AND ($2::uuid IS NULL OR j.program_id = $2)
           AND ($3::text IS NULL OR j.state = $3) AND ($4::uuid IS NULL OR j.id < $4)
         ORDER BY j.id DESC LIMIT $5"
    );
    let mut rows: Vec<JobRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(c.account_id)
        .bind(q.program)
        .bind(q.state)
        .bind(q.before)
        .bind(limit + 1)
        .fetch_all(&st.db)
        .await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    Ok(Json(JobsResponse {
        jobs: super::views(&st, rows, For::List).await?,
        more,
    }))
}

/// `GET /v1/programs/jobs/{id}`.
pub async fn job(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<JobResponse>> {
    c.require_person()?;
    shown(&st, &c, id).await
}

async fn shown(st: &St, c: &Caller, id: Uuid) -> ApiResult<Json<JobResponse>> {
    let r = row(st, id)
        .await?
        .filter(|r| r.account_id == c.account_id)
        .ok_or_else(no_job)?;
    let job = super::view(st, r, For::Owner).await?;
    Ok(Json(JobResponse { job }))
}

#[derive(Deserialize)]
pub struct AnswerIn {
    n: i32,
    allow: bool,
    #[serde(default)]
    content: QuestionContent,
}

/// `POST /v1/programs/jobs/{id}/answer`: the open question, once.
pub async fn answer(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
    Body(req): Body<AnswerIn>,
) -> ApiResult<Json<JobResponse>> {
    c.require_person()?;
    let words = req.content.answer.filter(|a| !a.trim().is_empty());
    if words
        .as_ref()
        .is_some_and(|a| a.chars().count() > MAX_ANSWER_CHARS)
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "content.answer can be at most 8000 characters.",
        ));
    }
    let mut tx = st.db.begin().await?;
    let job = lock(&mut tx, c.account_id, id).await?;
    job.still_open()?;
    let about: Option<String> = sqlx::query_scalar(
        "UPDATE job_questions SET answered_at = now(), allow = $3, via = $4
         WHERE job_id = $1 AND n = $2 AND answered_at IS NULL AND about <> 'computer'
         RETURNING about",
    )
    .bind(id)
    .bind(req.n)
    .bind(req.allow)
    .bind(c.via())
    .fetch_optional(&mut *tx)
    .await?;
    let about = about.ok_or_else(|| {
        err(
            ErrorCode::RequestClosed,
            "This question is already settled, or can only be answered at the computer.",
        )
    })?;
    put(&mut tx, id, "answer", req.n, &words).await?;
    let on = go_on(&mut tx, id).await?;
    tx.commit().await?;
    if let Some(device) = job.device_id {
        // Sent again on the computer's next `hello` until it is heard.
        st.hub.send(
            device,
            ServerFrame::JobAnswer {
                job_id: id,
                n: req.n,
                about,
                allow: req.allow,
                content: QuestionContent {
                    answer: words,
                    ..Default::default()
                },
            },
        );
    }
    say(&st, &on);
    shown(&st, &c, id).await
}

/// `POST /v1/programs/jobs/{id}/cancel`; one that is over stays as it is.
pub async fn cancel(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<JobResponse>> {
    c.require_person()?;
    let mut tx = st.db.begin().await?;
    lock(&mut tx, c.account_id, id).await?;
    let ended = end(&mut tx, &[id], "canceled", Some("by_owner")).await?;
    tx.commit().await?;
    say(&st, &ended);
    shown(&st, &c, id).await
}
