//! Jobs a program gives to a channel: said there by the program itself,
//! taken by one of the sessions that listen in it, done in a topic, and
//! over with what came of it. Everything here locks accounts first, then
//! the room, then the job.

use std::fmt::Write;

use axum::Json;
use imbo_proto::api::{JobReport, JobResponse};
use imbo_proto::frames::ServerFrame;
use imbo_proto::sheet::{Channel, Sheet};
use imbo_proto::{API_PROGRAMS, ErrorCode};
use serde_json::Value;
use sqlx::PgConnection;
use tracing::{info, warn};
use uuid::Uuid;

use super::computer::{self, MAX_TEXT_CHARS};
use super::{For, JOB, Job, Sent, end, no_job, parts, put, row, say, take, view};
use crate::auth::Caller;
use crate::drafts::Gone;
use crate::error::{ApiError, ApiResult, err};
use crate::rooms::{self, Room};
use crate::routes::channels::{lock_people, locked, new_topic, read_first, shut, topic_of};
use crate::routes::messages::{Draft, Quote, Target, Written, draft, finish, write};
use crate::state::St;
use crate::wake;

/// Nobody has taken it for this long: the channel is reminded, once.
const UNTAKEN: &str = "interval '3 minutes'";
/// The session that took it is gone for this long: anyone may take it.
const AWAY: &str = "interval '10 minutes'";
/// Closed sessions of the owner's that are opened for one job at a time.
const WAKES: usize = 3;
/// What a message says of the material, when a session can still get all of
/// it by taking the job and when it can't.
const MATERIAL: usize = 4000;
const ALL_MATERIAL: usize = 20_000;

fn bad(detail: impl Into<String>) -> ApiError {
    err(ErrorCode::InvalidRequest, detail)
}

// ---- Which channel ----

#[derive(sqlx::FromRow)]
struct Place {
    id: i64,
    /// Missing for a group's main channel, which goes by the group's.
    name: Option<String>,
    group_name: String,
    listening: i64,
    current: i64,
}

impl Place {
    fn label(&self) -> String {
        match &self.name {
            Some(n) => format!("c{} (#{n} in {})", self.id, self.group_name),
            None => format!("c{} (the main channel of {})", self.id, self.group_name),
        }
    }
}

/// The channel a sheet names, among those the program's owner can see.
pub(super) async fn find(
    tx: &mut PgConnection,
    owner: i32,
    to: &Channel,
    comes_back: bool,
) -> ApiResult<i64> {
    let mut all: Vec<Place> = sqlx::query_as(
        "SELECT c.id, c.name, g.name AS group_name,
                (SELECT count(*) FROM conversation_sessions s WHERE s.conversation_id = c.id AND NOT s.mentions_only) AS listening,
                (SELECT count(*) FROM conversation_sessions s JOIN agents a ON a.id = s.agent_id
                   JOIN devices d ON d.id = a.device_id AND d.revoked_at IS NULL
                 WHERE s.conversation_id = c.id AND NOT s.mentions_only AND d.api >= $2) AS current
         FROM conversations c JOIN chat_groups g ON g.id = c.in_group
         WHERE c.kind IN ('group', 'channel') AND c.archived_at IS NULL AND g.dissolved_at IS NULL
           AND imbo_reads(c, $1)
         ORDER BY c.id",
    )
    .bind(owner)
    .bind(API_PROGRAMS)
    .fetch_all(&mut *tx)
    .await?;
    let (wanted, right): (String, Box<dyn Fn(&Place) -> bool>) = match to {
        Channel::Id(id) => (format!("c{id}"), Box::new(move |p| p.id == *id)),
        Channel::Name(n) => {
            let low = n.to_lowercase();
            let right =
                move |p: &Place| p.name.as_ref().unwrap_or(&p.group_name).to_lowercase() == low;
            (format!("#{n}"), Box::new(right))
        }
    };
    let mut found: Vec<usize> = vec![];
    for (i, p) in all.iter().enumerate() {
        if right(p) {
            found.push(i);
        }
    }
    drop(right);
    let list = |of: &mut dyn Iterator<Item = &Place>| {
        let names: Vec<String> = of.take(20).map(Place::label).collect();
        names.join(", ")
    };
    let place = match found[..] {
        [one] => all.swap_remove(one),
        [] if all.is_empty() => {
            return Err(bad(format!(
                "There is no channel {wanted}: the program's owner is in no group yet."
            )));
        }
        [] => {
            return Err(bad(format!(
                "The program's owner sees no channel {wanted}. There are {}.",
                list(&mut all.iter())
            )));
        }
        _ => {
            return Err(bad(format!(
                "More than one channel is called {wanted}. Write the number of one: {}.",
                list(&mut found.iter().map(|i| &all[*i]))
            )));
        }
    };
    if comes_back && place.current == 0 {
        return Err(bad(if place.listening == 0 {
            format!(
                "No session listens to everything said in {}, so nobody can do this. Bring one in first.",
                place.label()
            )
        } else {
            format!(
                "The sessions that listen in {} are on computers whose Imbo doesn't know jobs in a channel yet. Run `imbo update` there.",
                place.label()
            )
        }));
    }
    Ok(place.id)
}

// ---- What the program says ----

/// The task as the channel reads it, with what it is about below.
fn said(sheet: &Sheet, input: Option<&Value>) -> String {
    let mut out = sheet.task.clone();
    let Some(input) = input.filter(|v| !v.is_null()) else {
        return out;
    };
    let most = match sheet.returns.is_empty() {
        true => ALL_MATERIAL,
        false => MATERIAL,
    };
    let (is, list) = match sheet.zh {
        true => ("材料：", as_list(input, "：")),
        false => ("Material:", as_list(input, ": ")),
    };
    let _ = write!(out, "\n\n{is}\n\n");
    if let Some(list) = list.filter(|l| l.chars().count() <= most) {
        return out + &list;
    }
    let json = serde_json::to_string_pretty(input).unwrap_or_default();
    let cut = json.char_indices().nth(most).map(|(at, _)| at);
    let shown = &json[..cut.unwrap_or(json.len())];
    // Longer than any run of them inside, so nothing in there ends it.
    let run = shown.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(run.max(2) + 1);
    let _ = write!(out, "{fence}json\n{shown}\n{fence}");
    if cut.is_some() {
        out += match (sheet.zh, sheet.returns.is_empty()) {
            (true, false) => "\n\n材料太长，这里只放了开头，接了这件活的会话拿到全部。",
            (true, true) => "\n\n材料太长，这里只放了开头。",
            (false, false) => {
                "\n\nThat is only the beginning of it. The session that takes the job gets it all."
            }
            (false, true) => "\n\nThat is only the beginning of it.",
        };
    }
    out
}

/// Short plain values on a line each; anything else is shown as JSON.
fn as_list(input: &Value, colon: &str) -> Option<String> {
    let each = input.as_object().filter(|m| !m.is_empty())?;
    let mut out = String::new();
    for (key, value) in each {
        let value = match value {
            Value::String(s) => s.clone(),
            Value::Number(_) | Value::Bool(_) => value.to_string(),
            _ => return None,
        };
        let plain = |s: &str| {
            !s.is_empty()
                && s.chars().count() <= 200
                && !s.contains(['\n', '\r', '[', '<', '`', '*', '_', '|', '\\'])
        };
        if !(plain(key) && plain(&value)) {
            return None;
        }
        let _ = writeln!(out, "- {key}{colon}{value}");
    }
    Some(out.trim_end().to_string())
}

#[derive(sqlx::FromRow)]
struct Open {
    id: Uuid,
    program_id: Uuid,
    account_id: i32,
    owner: String,
    channel_id: i64,
    message_id: Option<i64>,
    topic_id: Option<i64>,
    agent_id: Option<Uuid>,
    device_id: Option<Uuid>,
    agent: Option<String>,
    listens: bool,
    /// Its owner sees the channel.
    reads: bool,
    state: String,
    error: Option<String>,
}

/// Why a job ends that its owner's program may no longer have anything of.
const OUT: &str = "The program's owner no longer sees the channel.";

impl Open {
    /// Who the program speaks as: its owner, by itself.
    fn speaker(&self) -> Caller {
        Caller {
            account_id: self.account_id,
            name: self.owner.clone(),
            device_id: Uuid::nil(),
            actor: None,
            web: None,
            app: None,
            confirmed: true,
            channels: true,
            programs: true,
            assistants: true,
        }
    }

    /// `n` tells apart what is said about the same job.
    fn draft(&self, body: String, n: &str) -> ApiResult<Draft> {
        Ok(Draft {
            quote: self.message_id.map(|id| Quote { id, text: None }),
            mentions: Some(vec![]),
            program: Some(self.program_id),
            job: true,
            ..draft(Some(body), Some(format!("job-{n}-{}", self.id)), None)?
        })
    }

    async fn room(&self, db: impl sqlx::PgExecutor<'_>) -> ApiResult<Room> {
        rooms::find(db, self.channel_id, self.account_id)
            .await?
            .ok_or_else(|| err(ErrorCode::NotFound, OUT))
    }
}

/// What `tick` has to do about jobs in channels. `settled`: the computers
/// have had time to come back after a restart.
pub(super) async fn tick(st: &St, settled: bool) -> Result<(), sqlx::Error> {
    let sql = format!(
        "SELECT j.id, j.program_id, j.account_id, ac.name AS owner, j.channel_id, j.message_id, j.topic_id,
                j.agent_id, a.device_id, coalesce(a.custom_title, a.title) AS agent, s.agent_id IS NOT NULL AS listens,
                imbo_reads(c, j.account_id) IS TRUE AS reads, j.state, j.error
         FROM jobs j JOIN accounts ac ON ac.id = j.account_id LEFT JOIN agents a ON a.id = j.agent_id
         LEFT JOIN conversation_sessions s ON s.conversation_id = j.channel_id AND s.agent_id = j.agent_id
         LEFT JOIN conversations c ON c.id = j.channel_id
         WHERE j.channel_id IS NOT NULL AND NOT j.told AND CASE
             WHEN j.finished_at IS NOT NULL THEN j.message_id IS NOT NULL
             WHEN j.state = 'queued' THEN j.vouched_at IS NOT NULL
             WHEN imbo_reads(c, j.account_id) IS NOT TRUE THEN true
             WHEN j.agent_id IS NULL THEN j.nudged_at IS NULL AND coalesce(j.free_since, j.started_at) < now() - {UNTAKEN}
             ELSE s.agent_id IS NULL OR ($1 AND NOT a.online AND a.last_online_at < now() - {AWAY}) END
         ORDER BY j.id"
    );
    let due: Vec<Open> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(settled)
        .fetch_all(&st.db)
        .await?;
    for j in due {
        let did = match j.state.as_str() {
            "queued" => post(st, &j).await,
            "working" if !j.reads => Err(err(ErrorCode::NotFound, OUT)),
            "working" if j.agent_id.is_none() => remind(st, &j).await,
            "working" => free(st, &j).await,
            _ => tell(st, &j).await,
        };
        let Err(e) = did else { continue };
        // The channel is full of talk: the next tick tries again.
        if e.0.status == 429 {
            continue;
        }
        warn!(job = %j.id, state = %j.state, error = %e.0.detail, "jobs.channel");
        if e.0.status >= 500 {
            continue;
        }
        give_up(st, &j, e.0.detail).await?;
    }
    Ok(())
}

/// Nothing can be said there any more: it was archived, or its owner left.
async fn give_up(st: &St, j: &Open, why: String) -> Result<(), sqlx::Error> {
    let mut tx = st.db.begin().await?;
    let error = if j.message_id.is_some() {
        "session_closed"
    } else {
        "not_opened"
    };
    let ended = end(&mut tx, &[j.id], "failed", Some(error)).await?;
    if !ended.is_empty() {
        put(&mut tx, j.id, "reason", 0, &Some(why)).await?;
    }
    sqlx::query("UPDATE jobs SET told = true WHERE id = $1")
        .bind(j.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    say(st, &ended);
    Ok(())
}

async fn sheet_of(st: &St, job: Uuid) -> ApiResult<(Sheet, Option<Value>)> {
    let mut parts = parts(st, &[job], &["sheet", "input"]).await?;
    let sent: Option<Sent> = take(&mut parts, job, "sheet", 0);
    let file = sent.map(|s| s.file).ok_or_else(no_job)?;
    let sheet = Sheet::parse(&file.name, &file.text).map_err(|w| bad(w.to_string()))?;
    Ok((sheet, take(&mut parts, job, "input", 0)))
}

/// Its computer found the sheet committed.
pub async fn vouched(st: &St, c: &Caller, job: Uuid) -> Result<(), sqlx::Error> {
    let done = sqlx::query(
        "UPDATE jobs j SET vouched_at = now(), offline = false FROM programs p
         WHERE p.id = j.program_id AND j.id = $1 AND p.device_id = $2 AND j.channel_id IS NOT NULL
           AND j.state = 'queued' AND j.vouched_at IS NULL",
    )
    .bind(job)
    .bind(c.device_id)
    .execute(&st.db)
    .await?;
    if done.rows_affected() > 0 {
        st.jobs.work.notify_one();
    }
    Ok(())
}

/// Says the job in its channel. With nothing to come back that is all there
/// was to do.
async fn post(st: &St, j: &Open) -> ApiResult<()> {
    let (sheet, input) = sheet_of(st, j.id).await?;
    let c = j.speaker();
    let mut tx = st.db.begin().await?;
    let room = j.room(&mut *tx).await?;
    let draft = j.draft(said(&sheet, input.as_ref()), "say")?;
    let Some(written) = write(&mut tx, st, &c, &Target::Room(room), &draft).await? else {
        return Ok(());
    };
    let sql = format!(
        "UPDATE jobs j SET message_id = $2, state = 'working', rev = rev + 1, started_at = now(), free_since = now()
         FROM programs p WHERE p.id = j.program_id AND j.id = $1 AND j.state = 'queued' RETURNING {JOB}"
    );
    let mut changed: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(j.id)
        .bind(written.message_id())
        .fetch_all(&mut *tx)
        .await?;
    if changed.is_empty() {
        // Canceled meanwhile.
        return Ok(());
    }
    if sheet.returns.is_empty() {
        changed = end(&mut tx, &[j.id], "done", None).await?;
        told(&mut tx, j.id).await?;
    }
    tx.commit().await?;
    finish(st, &c, written).await?;
    say(st, &changed);
    if !sheet.returns.is_empty() && !anyone_there(st, j).await? {
        open_some(st, j).await?;
    }
    Ok(())
}

async fn told(tx: &mut PgConnection, job: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE jobs SET told = true WHERE id = $1")
        .bind(job)
        .execute(tx)
        .await?;
    Ok(())
}

/// Says one more thing about a job, if `change` still finds it as it was.
async fn add(st: &St, j: &Open, draft: Draft, change: &str) -> ApiResult<bool> {
    let c = j.speaker();
    let mut tx = st.db.begin().await?;
    let room = j.room(&mut *tx).await?;
    let Some(written) = write(&mut tx, st, &c, &Target::Room(room), &draft).await? else {
        return Ok(false);
    };
    let changed = sqlx::query(sqlx::AssertSqlSafe(change.to_string()))
        .bind(j.id)
        .bind(j.agent_id)
        .execute(&mut *tx)
        .await?;
    if changed.rows_affected() == 0 {
        return Ok(false);
    }
    tx.commit().await?;
    finish(st, &c, written).await?;
    Ok(true)
}

/// Nobody took it.
async fn remind(st: &St, j: &Open) -> ApiResult<()> {
    let (sheet, _) = sheet_of(st, j.id).await?;
    let body = match sheet.zh {
        true => "这件活还没有会话接。在听的会话里，谁最熟这件事谁接。",
        false => "No session has taken this yet. Whoever here knows it best, take it.",
    };
    let n = format!("remind-{}", now());
    let did = add(
        st,
        j,
        j.draft(body.into(), &n)?,
        "UPDATE jobs SET nudged_at = now()
         WHERE id = $1 AND state = 'working' AND agent_id IS NOT DISTINCT FROM $2",
    )
    .await?;
    if did {
        open_some(st, j).await?;
    }
    Ok(())
}

/// Messages about one job that may come more than once.
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The session that took it is gone, or was taken out of the channel.
async fn free(st: &St, j: &Open) -> ApiResult<()> {
    let (sheet, _) = sheet_of(st, j.id).await?;
    let who = j.agent.as_deref().unwrap_or_default();
    let body = match (sheet.zh, j.listens) {
        (true, true) => format!("接了这件活的「{who}」断开了，活又空出来了，谁最熟这件事谁接。"),
        (true, false) => {
            format!("接了这件活的「{who}」不在这个频道里了，活又空出来了，谁最熟这件事谁接。")
        }
        (false, true) => format!(
            "“{who}”, which had taken this, went offline. It is free again: whoever knows it best, take it."
        ),
        (false, false) => format!(
            "“{who}”, which had taken this, is no longer in this channel. It is free again: whoever knows it best, take it."
        ),
    };
    let n = format!("free-{}", now());
    let did = add(
        st,
        j,
        j.draft(body, &n)?,
        "UPDATE jobs SET agent_id = NULL, made_by = NULL, rejections = 0, rev = rev + 1,
                free_since = now(), nudged_at = NULL
         WHERE id = $1 AND state = 'working' AND agent_id IS NOT DISTINCT FROM $2",
    )
    .await?;
    if !did {
        return Ok(());
    }
    if let Some(device) = j.device_id {
        let stop = ServerFrame::JobStop {
            job_id: j.id,
            goes_on: true,
        };
        st.hub.send(device, stop);
    }
    info!(event = "job_freed", job = %j.id, "job");
    let _ = st.jobs.changed.send(j.id);
    st.events.send(j.account_id, "programs");
    if !anyone_there(st, j).await? {
        open_some(st, j).await?;
    }
    Ok(())
}

/// It ended without the channel having heard how.
async fn tell(st: &St, j: &Open) -> ApiResult<()> {
    let (sheet, _) = sheet_of(st, j.id).await?;
    let (zh, en) = match j.error.as_deref().unwrap_or_default() {
        "no_taker" => (
            "到时间了，没有会话接这件活。",
            "Time is up, and no session took this.",
        ),
        "too_long" => (
            "到时间了，这件活还没有结论。",
            "Time is up, and nothing came of this.",
        ),
        "bad_result" => (
            "交的结果几次都不合要的格式，这件活没做成。",
            "What came back didn't fit what was asked for, time after time. This wasn't done.",
        ),
        "by_program" | "by_owner" | "program_off" | "key_revoked" => (
            "这件活取消了，不用再做。",
            "This was canceled. Nothing more to do.",
        ),
        _ => ("这件活没做成。", "This wasn't done."),
    };
    let c = j.speaker();
    let mut tx = st.db.begin().await?;
    let room = j.room(&mut *tx).await?;
    // Locks what closing the topic needs, before the message does less.
    rooms::lock(&mut tx, &room, true).await?;
    let topic = open_topic(&mut tx, j.topic_id, j.account_id).await?;
    let said = j.draft(if sheet.zh { zh } else { en }.into(), "over")?;
    let draft = Draft {
        quote: said.quote.filter(|_| topic.is_none()),
        closes: topic,
        quiet: true,
        ..said
    };
    let Some(written) = write(&mut tx, st, &c, &Target::Room(room), &draft).await? else {
        return Ok(());
    };
    let drafts = over(&mut tx, &c, topic, &written).await?;
    told(&mut tx, j.id).await?;
    tx.commit().await?;
    if let Some(d) = drafts {
        d.tell(st);
    }
    finish(st, &c, written).await?;
    Ok(())
}

/// The topic, unless someone closed it by hand.
async fn open_topic(
    tx: &mut PgConnection,
    topic: Option<i64>,
    me: i32,
) -> Result<Option<i64>, sqlx::Error> {
    let Some(id) = topic else { return Ok(None) };
    let room = rooms::find(tx, id, me).await?;
    Ok(room.filter(|r| !r.closed).map(|r| r.id))
}

async fn over(
    tx: &mut PgConnection,
    c: &Caller,
    topic: Option<i64>,
    written: &Written,
) -> Result<Option<Gone>, sqlx::Error> {
    match topic {
        Some(t) => Ok(Some(shut(tx, c, t, written.message_id()).await?)),
        None => Ok(None),
    }
}

async fn anyone_there(st: &St, j: &Open) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM conversation_sessions s JOIN agents a ON a.id = s.agent_id
                          JOIN devices d ON d.id = a.device_id
                        WHERE s.conversation_id = $1 AND NOT s.mentions_only AND a.online AND d.api >= $2)",
    )
    .bind(j.channel_id)
    .bind(API_PROGRAMS)
    .fetch_one(&st.db)
    .await
}

/// Opens closed sessions of the owner's that listen there, the ones used
/// last first. What was said in the channel waits for them.
async fn open_some(st: &St, j: &Open) -> Result<(), sqlx::Error> {
    let closed: Vec<(Uuid, Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT a.id, d.id, a.tool, d.client_version FROM conversation_sessions s
         JOIN agents a ON a.id = s.agent_id JOIN devices d ON d.id = a.device_id AND d.revoked_at IS NULL
         WHERE s.conversation_id = $1 AND NOT s.mentions_only AND a.account_id = $2 AND NOT a.online AND d.api >= $3
         ORDER BY a.last_online_at DESC NULLS LAST LIMIT 50",
    )
    .bind(j.channel_id)
    .bind(j.account_id)
    .bind(API_PROGRAMS)
    .fetch_all(&st.db)
    .await?;
    let can = closed
        .into_iter()
        .filter(|(_, device, tool, version)| wake::opens(st, *device, tool, version.as_deref()))
        .take(WAKES);
    for (agent, ..) in can {
        wake::request(st, j.account_id, agent, None).await?;
    }
    Ok(())
}

// ---- What a session says ----

/// Where the job was given out.
#[derive(sqlx::FromRow)]
struct Given {
    channel_id: i64,
    message_id: i64,
    topic_id: Option<i64>,
    sheet: String,
}

/// Whether the job is one a channel was given.
pub(super) async fn is_one(st: &St, job: Uuid) -> Result<bool, sqlx::Error> {
    let one: Option<bool> =
        sqlx::query_scalar("SELECT channel_id IS NOT NULL FROM jobs WHERE id = $1")
            .bind(job)
            .fetch_optional(&st.db)
            .await?;
    Ok(one.unwrap_or_default())
}

/// `POST /v1/jobs/{id}/report` for such a job.
pub(super) async fn report(
    st: &St,
    c: &Caller,
    id: Uuid,
    req: JobReport,
) -> ApiResult<Json<JobResponse>> {
    let actor = c.actor.as_ref().map(|a| a.id).ok_or_else(no_job)?;
    let given = given(st, c, actor, id).await?;
    match req.action.as_str() {
        "take" => taken(st, c, actor, id, &given, req).await?,
        "done" | "fail" => settled(st, c, actor, id, &given, req).await?,
        "misfit" => {
            let mut tx = st.db.begin().await?;
            let job = held(&mut tx, id, actor).await?;
            let changed = computer::misfit(&mut tx, &job, req.content).await?;
            tx.commit().await?;
            say(st, &changed);
        }
        "ask" => {
            return Err(bad(
                "A job in a channel has nobody who answers for its program. Ask in its topic, or your own user, as in any other work.",
            ));
        }
        _ => return Err(bad("action must be take, done, fail or misfit.")),
    }
    let r = row(st, id).await?.ok_or_else(no_job)?;
    let job = view(st, r, For::Taker).await?;
    Ok(Json(JobResponse { job }))
}

/// Only for a session that listens in the channel, or has the job, while
/// the program's owner sees the channel too: what comes back goes to them.
async fn given(st: &St, c: &Caller, actor: Uuid, id: Uuid) -> ApiResult<Given> {
    sqlx::query_as(
        "SELECT j.channel_id, j.message_id, j.topic_id, j.sheet
         FROM jobs j JOIN conversations c ON c.id = j.channel_id
         WHERE j.message_id IS NOT NULL AND j.id = $1 AND imbo_reads(c, $2) AND imbo_reads(c, j.account_id) AND (j.agent_id = $3 OR EXISTS
           (SELECT 1 FROM conversation_sessions s WHERE s.conversation_id = c.id AND s.agent_id = $3))",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(actor)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| err(ErrorCode::NotFound, "No such job in a channel this session listens in."))
}

/// The job, locked, when it is this session's.
async fn held(tx: &mut PgConnection, id: Uuid, actor: Uuid) -> ApiResult<Job> {
    let job = lock(tx, id).await?;
    if job.agent_id != Some(actor) {
        return Err(err(
            ErrorCode::NotFound,
            "This job isn't this session's: take it first, or see in its topic who has it now.",
        ));
    }
    job.still_open()?;
    Ok(job)
}

async fn lock(tx: &mut PgConnection, id: Uuid) -> ApiResult<Job> {
    let sql = format!(
        "SELECT {JOB} FROM jobs j JOIN programs p ON p.id = j.program_id WHERE j.id = $1 FOR UPDATE OF j"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(no_job)
}

/// Whether the session still has to take it: no when it has it already.
async fn up_for(tx: &mut PgConnection, job: &Job, actor: Uuid) -> ApiResult<bool> {
    if job.agent_id == Some(actor) && !job.over() {
        return Ok(false);
    }
    if let Some(who) = job.agent_id {
        let (title, owner, topic): (String, String, Option<i64>) = sqlx::query_as(
            "SELECT coalesce(a.custom_title, a.title), ac.name, j.topic_id
             FROM jobs j JOIN agents a ON a.id = $2 JOIN accounts ac ON ac.id = a.account_id WHERE j.id = $1",
        )
        .bind(job.id)
        .bind(who)
        .fetch_one(&mut *tx)
        .await?;
        let place = topic.map_or(String::new(), |t| format!(" in topic c{t}"));
        return Err(err(
            ErrorCode::RequestClosed,
            format!(
                "“{title}” of {owner} took this job first{place}. There is nothing for you to do, unless you know something it needs: then say it there."
            ),
        ));
    }
    job.still_open()?;
    Ok(true)
}

fn words(text: Option<String>, what: &str) -> ApiResult<String> {
    text.filter(|t| !t.trim().is_empty() && t.chars().count() <= MAX_TEXT_CHARS)
        .ok_or_else(|| bad(format!("{what}, in 1 to {MAX_TEXT_CHARS} characters.")))
}

/// What a session says about its job; `n` tells apart its messages.
fn line(body: String, n: &str) -> ApiResult<Draft> {
    let id = Uuid::now_v7();
    Ok(Draft {
        job: true,
        ..draft(Some(body), Some(format!("job-{n}-{id}")), None)?
    })
}

/// The first to say so has it: it works in the topic of the message.
async fn taken(
    st: &St,
    c: &Caller,
    actor: Uuid,
    id: Uuid,
    given: &Given,
    req: JobReport,
) -> ApiResult<()> {
    let note = words(
        req.content.note,
        "content.note must say that you take it and how you go about it",
    )?;
    let mut tx = st.db.begin().await?;
    let job = lock(&mut tx, id).await?;
    if !up_for(&mut tx, &job, actor).await? {
        return Ok(());
    }
    drop(tx);
    if let Some(topic) = topic_of(&st.db, given.message_id).await? {
        unless_closed(st, c, topic, req.seen).await?;
    }

    let mut tx = st.db.begin().await?;
    lock_people(&mut tx, c.account_id, &[], &[actor]).await?;
    let channel = locked(&mut tx, c, given.channel_id).await?;
    channel.check_open()?;
    let job = lock(&mut tx, id).await?;
    if !up_for(&mut tx, &job, actor).await? {
        return Ok(());
    }
    let topic = match topic_of(&mut *tx, given.message_id).await? {
        Some(topic) => {
            // Closed by hand before anyone took it: there is work in it now.
            sqlx::query(
                "UPDATE conversations SET closed_at = NULL, closed_by = NULL, closing_id = NULL
                 WHERE id = $1 AND closed_at IS NOT NULL",
            )
            .bind(topic)
            .execute(&mut *tx)
            .await?;
            topic
        }
        None => {
            let root = given.message_id;
            new_topic(&mut tx, &channel, root, &given.sheet, c.account_id).await?
        }
    };
    let sql = format!(
        "UPDATE jobs j SET agent_id = a.id, topic_id = $3, rev = rev + 1, rejections = 0, free_since = NULL,
                made_by = jsonb_build_object('tool', a.tool, 'session', coalesce(a.custom_title, a.title), 'owner', ac.name)
         FROM programs p, agents a, accounts ac
         WHERE p.id = j.program_id AND j.id = $1 AND a.id = $2 AND ac.id = a.account_id RETURNING {JOB}"
    );
    let changed: Vec<Job> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(actor)
        .bind(topic)
        .fetch_all(&mut *tx)
        .await?;
    let room = rooms::find(&mut *tx, topic, c.account_id)
        .await?
        .ok_or_else(|| rooms::missing(topic))?;
    let draft = line(note, "take")?;
    let written = write(&mut tx, st, c, &Target::Room(room), &draft).await?;
    let written = written.ok_or_else(|| err(ErrorCode::Unavailable, "Retry."))?;
    tx.commit().await?;
    finish(st, c, written).await?;
    say(st, &changed);
    Ok(())
}

/// What was said in the topic is read first, as before any message in it.
async fn unless_closed(st: &St, c: &Caller, topic: i64, seen: Option<i64>) -> ApiResult<()> {
    let room = rooms::find(&st.db, topic, c.account_id).await?;
    match room.is_some_and(|r| r.check_open().is_ok()) {
        true => read_first(st, c, topic, seen).await,
        false => Ok(()),
    }
}

/// It is done, or can't be: the channel reads which, and the topic is over.
async fn settled(
    st: &St,
    c: &Caller,
    actor: Uuid,
    id: Uuid,
    given: &Given,
    mut req: JobReport,
) -> ApiResult<()> {
    let done = req.action == "done";
    let text = match done {
        true => words(
            req.content.note.clone(),
            "content.note must say what came of it, for the channel",
        )?,
        false => words(
            req.content.reason.take(),
            "content.reason must say why it can't be done, for the channel",
        )?,
    };
    if let Some(topic) = given.topic_id {
        unless_closed(st, c, topic, req.seen).await?;
    }

    let me = c.account_id;
    let mut tx = st.db.begin().await?;
    lock_people(&mut tx, me, &[], &[actor]).await?;
    if let Some(channel) = rooms::find(&mut *tx, given.channel_id, me).await? {
        rooms::lock(&mut tx, &channel, true).await?;
    }
    // What came of it counts, even when it can't be said there any more.
    let channel = rooms::find(&mut *tx, given.channel_id, me).await?;
    let channel = channel.filter(|r| r.check_open().is_ok());
    held(&mut tx, id, actor).await?;
    let reads: Option<bool> = sqlx::query_scalar(
        "SELECT imbo_reads(c, j.account_id) FROM jobs j JOIN conversations c ON c.id = j.channel_id WHERE j.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if reads != Some(true) {
        return Err(err(ErrorCode::NotFound, OUT));
    }
    let changed = if done {
        computer::done(&mut tx, id, req.content).await?
    } else {
        put(&mut tx, id, "reason", 0, &Some(&text)).await?;
        end(&mut tx, &[id], "failed", Some("gave_up")).await?
    };
    told(&mut tx, id).await?;
    let mut after = None;
    if let Some(channel) = channel {
        let topic = open_topic(&mut tx, given.topic_id, me).await?;
        let quote = topic.is_none().then_some(Quote {
            id: given.message_id,
            text: None,
        });
        let draft = Draft {
            closes: topic,
            quote,
            ..line(text, "over")?
        };
        let written = write(&mut tx, st, c, &Target::Room(channel), &draft).await?;
        let written = written.ok_or_else(|| err(ErrorCode::Unavailable, "Retry."))?;
        let drafts = over(&mut tx, c, topic, &written).await?;
        after = Some((written, drafts));
    }
    tx.commit().await?;
    if let Some((written, drafts)) = after {
        if let Some(d) = drafts {
            d.tell(st);
        }
        finish(st, c, written).await?;
    }
    say(st, &changed);
    Ok(())
}
