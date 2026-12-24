//! FLOW-ASK: one of my sessions wants to run a command or change files, and
//! waits. I answer from the App, the web, the desktop App or its terminal,
//! whichever comes first; until then the tool's own prompt stays.

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::api::{ASKS, AskResponse, AskView, AsksResponse};
use imbo_proto::frames::ServerFrame;
use serde::Deserialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiResult, err};
use crate::jobs::computer::card_settled;
use crate::jobs::session_waits;
use crate::routes::Body;
use crate::state::St;

const AREA: &str = "asks";
/// Someone at the computer answers there within this time, and the phone
/// stays quiet.
const RING_AFTER: Duration = Duration::from_secs(15);
/// Tools ask again within this time after their daemon restarts.
const ASKS_AGAIN: Duration = Duration::from_secs(30);
const MAX_CONTENT_BYTES: usize = 64 * 1024;
/// From one computer in a minute; more stay between it and its tools.
const PER_MINUTE: usize = 120;
/// Settled ones in the list, besides all that are open.
const LIST_MAX: i64 = 100;
/// Days they are kept.
const KEEP_DAYS: i32 = 7;

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    agent_id: Uuid,
    about: String,
    content: String,
    partial: bool,
    can_always: bool,
    asked_at: DateTime<Utc>,
    answered_at: Option<DateTime<Utc>>,
    allow: Option<bool>,
    via: Option<String>,
    ended_at: Option<DateTime<Utc>>,
}

impl From<Row> for AskView {
    fn from(r: Row) -> Self {
        AskView {
            id: r.id,
            agent_id: r.agent_id,
            about: r.about,
            content: serde_json::from_str(&r.content).unwrap_or_default(),
            partial: r.partial,
            can_always: r.can_always,
            asked_at: r.asked_at,
            answered_at: r.answered_at,
            allow: r.allow,
            by: r.via,
            ended_at: r.ended_at,
        }
    }
}

// ---- The computer's side ----

/// What this computer's tools still wait for. Both sides may have missed
/// something while it was away.
pub async fn hello(st: &St, c: &Caller, asks: &[Uuid]) -> Result<(), sqlx::Error> {
    let gone: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE asks SET ended_at = now()
         WHERE device_id = $1 AND answered_at IS NULL AND ended_at IS NULL AND id <> ALL($2)
         RETURNING agent_id",
    )
    .bind(c.device_id)
    .bind(asks)
    .fetch_all(&st.db)
    .await?;
    if !gone.is_empty() {
        st.events.send(c.account_id, AREA);
        session_waits(st, c.account_id, &gone).await?;
    }
    let open: Vec<(Uuid, Option<bool>, bool)> = sqlx::query_as(
        "SELECT id, allow, always FROM asks WHERE device_id = $1 AND heard_at IS NULL AND ended_at IS NULL",
    )
    .bind(c.device_id)
    .fetch_all(&st.db)
    .await?;
    for (ask_id, allow, always) in open {
        match allow {
            Some(allow) if asks.contains(&ask_id) => {
                let frame = ServerFrame::AskAnswer {
                    ask_id,
                    allow,
                    always,
                };
                st.hub.send(c.device_id, frame);
            }
            Some(_) => forget(st, c.account_id, ask_id),
            None => ring(st, ask_id),
        }
    }
    Ok(())
}

/// An answer to something the computer doesn't know: its daemon has just
/// started, and the tool asks again, or it never does.
fn forget(st: &St, account: i32, id: Uuid) {
    let st = st.clone();
    tokio::spawn(async move {
        tokio::time::sleep(ASKS_AGAIN).await;
        let gone: Result<Option<Uuid>, _> = sqlx::query_scalar(
            "UPDATE asks SET ended_at = now(), answered_at = NULL, allow = NULL, always = false, via = NULL
             WHERE id = $1 AND heard_at IS NULL AND ended_at IS NULL RETURNING agent_id",
        )
        .bind(id)
        .fetch_optional(&st.db)
        .await;
        match gone {
            Ok(Some(agent)) => {
                if let Err(e) = settled(&st, account, id, agent).await {
                    warn!(ask = %id, error = %e, "ask");
                }
            }
            Ok(None) => {}
            Err(e) => warn!(ask = %id, error = %e, "ask"),
        }
    });
}

/// This card of `agent` is closed: everyone hears of it, and what else
/// counts or waits for the same.
async fn settled(st: &St, account: i32, card: Uuid, agent: Uuid) -> Result<(), sqlx::Error> {
    st.events.send(account, AREA);
    card_settled(st, card).await?;
    session_waits(st, account, &[agent]).await
}

/// What a session wants to do, as in [`AskView`].
pub struct What {
    pub about: String,
    pub content: serde_json::Value,
    pub partial: bool,
    pub can_always: bool,
}

pub async fn asked(
    st: &St,
    c: &Caller,
    id: Uuid,
    (tool, session): (&str, &str),
    what: What,
) -> Result<(), sqlx::Error> {
    let (about, content) = (what.about.as_str(), what.content.to_string());
    if !ASKS.contains(&about) || content.len() > MAX_CONTENT_BYTES {
        warn!(ask = %id, about, bytes = content.len(), "ask left at the computer");
        st.hub
            .send(c.device_id, ServerFrame::AskLeft { ask_id: id });
        return Ok(());
    }
    let minute = Duration::from_secs(60);
    if st
        .limiter
        .hit(&format!("ask:{}", c.device_id), PER_MINUTE, minute)
        .is_err()
    {
        warn!(ask = %id, "too many asks; left at the computer");
        st.hub
            .send(c.device_id, ServerFrame::AskLeft { ask_id: id });
        return Ok(());
    }
    // One the computer lost sight of for a moment, as when its daemon
    // restarts, is open again.
    let new: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO asks (id, account_id, device_id, agent_id, about, content, partial, can_always)
         SELECT $1, $2, $3, a.id, $6, $7, $8, $9 FROM agents a
         WHERE a.account_id = $2 AND a.tool = $4 AND a.session_id = $5
         ON CONFLICT (id) DO UPDATE SET ended_at = NULL
           WHERE asks.device_id = EXCLUDED.device_id AND asks.ended_at IS NOT NULL
         RETURNING agent_id",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.device_id)
    .bind(tool)
    .bind(session)
    .bind(about)
    .bind(&content)
    .bind(what.partial)
    .bind(what.can_always)
    .fetch_optional(&st.db)
    .await?;
    if let Some(agent) = new {
        st.events.send(c.account_id, AREA);
        session_waits(st, c.account_id, &[agent]).await?;
        ring(st, id);
        return Ok(());
    }
    let answer: Option<(bool, bool)> = sqlx::query_as(
        "SELECT allow, always FROM asks
         WHERE id = $1 AND device_id = $2 AND answered_at IS NOT NULL AND heard_at IS NULL AND ended_at IS NULL",
    )
    .bind(id)
    .bind(c.device_id)
    .fetch_optional(&st.db)
    .await?;
    if let Some((allow, always)) = answer {
        let frame = ServerFrame::AskAnswer {
            ask_id: id,
            allow,
            always,
        };
        st.hub.send(c.device_id, frame);
    }
    Ok(())
}

pub async fn heard(st: &St, c: &Caller, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE asks SET heard_at = now()
         WHERE id = $1 AND device_id = $2 AND answered_at IS NOT NULL AND ended_at IS NULL",
    )
    .bind(id)
    .bind(c.device_id)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// It was settled in the session's terminal. An answer from elsewhere that
/// hadn't reached the tool yet didn't count.
pub async fn over(st: &St, c: &Caller, id: Uuid, allow: Option<bool>) -> Result<(), sqlx::Error> {
    let done: Option<Uuid> = sqlx::query_scalar(
        "UPDATE asks SET allow = $3, always = false,
                via = CASE WHEN $3 IS NULL THEN NULL ELSE 'terminal' END,
                answered_at = CASE WHEN $3 IS NULL THEN NULL ELSE now() END,
                heard_at = CASE WHEN $3 IS NULL THEN NULL ELSE now() END,
                ended_at = CASE WHEN $3 IS NULL THEN now() ELSE NULL END
         WHERE id = $1 AND device_id = $2 AND heard_at IS NULL AND ended_at IS NULL RETURNING agent_id",
    )
    .bind(id)
    .bind(c.device_id)
    .bind(allow)
    .fetch_optional(&st.db)
    .await?;
    if let Some(agent) = done {
        info!(event = "ask_over", ask = %id, allow, "ask");
        settled(st, c.account_id, id, agent).await?;
    }
    Ok(())
}

/// Tell the phones, once, if it is still open by then.
fn ring(st: &St, id: Uuid) {
    let st = st.clone();
    tokio::spawn(async move {
        tokio::time::sleep(RING_AFTER).await;
        let due = sqlx::query(
            "UPDATE asks SET rung = true
             WHERE id = $1 AND NOT rung AND answered_at IS NULL AND ended_at IS NULL",
        )
        .bind(id)
        .execute(&st.db)
        .await;
        match due {
            Ok(r) if r.rows_affected() > 0 => crate::push::session_asks(&st, id),
            Ok(_) => {}
            Err(e) => warn!(ask = %id, error = %e, "ask"),
        }
    });
}

/// Hourly.
pub async fn sweep(st: &St) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM asks WHERE asked_at < now() - make_interval(days => $1)")
        .bind(KEEP_DAYS)
        .execute(&st.db)
        .await?;
    Ok(())
}

// ---- The owner's side ----

const SELECT: &str =
    "SELECT q.id, q.agent_id, q.about, q.content, q.partial, q.can_always, q.asked_at, q.answered_at, q.allow, q.via,
            coalesce(q.ended_at, CASE WHEN q.heard_at IS NULL THEN d.revoked_at END) AS ended_at
     FROM asks q JOIN devices d ON d.id = q.device_id";

#[derive(Deserialize)]
pub struct ListQuery {
    agent: Option<Uuid>,
}

/// `GET /v1/asks`: all that are open and the latest settled, newest first.
pub async fn list(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<AsksResponse>> {
    let sql = format!(
        "SELECT * FROM (
           (SELECT * FROM ({SELECT} WHERE q.account_id = $1 AND ($2::uuid IS NULL OR q.agent_id = $2)) o
            WHERE answered_at IS NULL AND ended_at IS NULL)
           UNION ALL
           (SELECT * FROM ({SELECT} WHERE q.account_id = $1 AND ($2::uuid IS NULL OR q.agent_id = $2)) s
            WHERE answered_at IS NOT NULL OR ended_at IS NOT NULL ORDER BY asked_at DESC LIMIT $3)) l
         ORDER BY asked_at DESC, id DESC"
    );
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(c.account_id)
        .bind(q.agent)
        .bind(LIST_MAX)
        .fetch_all(&st.db)
        .await?;
    Ok(Json(AsksResponse {
        asks: rows.into_iter().map(AskView::from).collect(),
    }))
}

#[derive(Deserialize)]
pub struct AnswerIn {
    allow: bool,
    /// Sessions in its folder needn't ask first any more.
    #[serde(default)]
    always: bool,
}

/// `POST /v1/asks/{id}/answer`, once, by the person themselves: a session
/// can't say yes to itself with its computer's sign-in. Nor can anyone say
/// yes here to what the card shows only the start of, or `always` from
/// anywhere but the desktop App on that computer.
pub async fn answer(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<Uuid>,
    Body(req): Body<AnswerIn>,
) -> ApiResult<Json<AskResponse>> {
    let device: Option<Uuid> = sqlx::query_scalar(
        "UPDATE asks q SET answered_at = now(), allow = $3, via = $4, always = $5 FROM devices d
         WHERE q.id = $1 AND q.account_id = $2 AND d.id = q.device_id AND d.revoked_at IS NULL
           AND q.answered_at IS NULL AND q.ended_at IS NULL AND NOT (q.partial AND $3)
           AND (NOT $5 OR ($3 AND q.can_always AND q.device_id = $6))
         RETURNING q.device_id",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(req.allow)
    .bind(c.via())
    .bind(req.always)
    .bind(c.device_id)
    .fetch_optional(&st.db)
    .await?;
    let sql = format!("{SELECT} WHERE q.id = $1 AND q.account_id = $2");
    let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(c.account_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| err(ErrorCode::NotFound, "No such question."))?;
    let Some(device) = device else {
        // The reply was lost and it asks again.
        if row.allow == Some(req.allow) && row.via.as_deref() == Some(c.via()) {
            return Ok(Json(AskResponse { ask: row.into() }));
        }
        if row.answered_at.is_none() && row.ended_at.is_none() {
            let why = if req.allow && row.partial {
                imbo_proto::api::READ_IT_THERE
            } else {
                "Only in the desktop app on its computer can a yes be for the whole folder, and not for this one."
            };
            return Err(err(ErrorCode::InvalidRequest, why));
        }
        return Err(err(
            ErrorCode::RequestClosed,
            "This was already answered, or the session no longer waits for it.",
        ));
    };
    info!(event = "ask_answer", ask = %id, allow = req.allow, via = c.via(), "ask");
    // Sent again on the computer's next `hello` until it is heard.
    let ask_id = id;
    st.hub.send(
        device,
        ServerFrame::AskAnswer {
            ask_id,
            allow: req.allow,
            always: req.always,
        },
    );
    settled(&st, c.account_id, id, row.agent_id).await?;
    Ok(Json(AskResponse { ask: row.into() }))
}
