//! FLOW-DRAFT: I close a topic, and one of my computers drafts what came of it
//! with the tool and the sign-in of a session of mine there. Nothing is
//! posted until I do that myself.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::api::{
    AgentRef, DRAFT_LOST, DRAFT_OTHER, DRAFT_PLAN, DRAFT_QUOTA, DRAFT_SIGNED_OUT, DRAFT_SLOW,
    DraftResponse, DraftSession, TopicDraft,
};
use imbo_proto::frames::{Drafted, ServerFrame};
use imbo_proto::text::{strip_control, truncate_chars};
use imbo_proto::{ErrorCode, MAX_DRAFT_CHARS};
use serde::Deserialize;
use sqlx::PgConnection;
use tracing::info;
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiResult, err, rate_limited};
use crate::rooms;
use crate::routes::Body;
use crate::routes::channels::my_topic;
use crate::routes::messages::check_client_id;
use crate::state::St;
use crate::views::picture;

const AREA: &str = "drafts";
/// The computer gives up after 120 s.
const LOST_SECS: f64 = 150.0;
/// Days one is kept that was never posted.
const KEEP_DAYS: i32 = 7;
/// From one account in 10 minutes.
const MAX_ASKS: usize = 10;
const MAX_DETAIL_CHARS: usize = 500;
const REASONS: [&str; 6] = [
    DRAFT_LOST,
    DRAFT_SLOW,
    DRAFT_QUOTA,
    DRAFT_SIGNED_OUT,
    DRAFT_PLAN,
    DRAFT_OTHER,
];

// ---- The computer's side ----

/// What this computer can draft with and is still at. What it doesn't know
/// of got lost on the way, or with its daemon. It gets new ones only after
/// that, or they would count as lost too.
pub async fn hello(
    st: &St,
    c: &Caller,
    tools: Option<Vec<String>>,
    drafting: &[Uuid],
) -> Result<(), sqlx::Error> {
    let known: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM topic_drafts WHERE device_id = $1 AND ended_at IS NULL")
            .bind(c.device_id)
            .fetch_all(&st.db)
            .await?;
    for id in drafting.iter().filter(|id| !known.contains(id)) {
        stop(st, c.device_id, *id);
    }
    let lost: Vec<(i32, i64)> = sqlx::query_as(
        "UPDATE topic_drafts SET ended_at = now(), reason = $3
         WHERE device_id = $1 AND ended_at IS NULL AND id <> ALL($2)
         RETURNING account_id, conversation_id",
    )
    .bind(c.device_id)
    .bind(drafting)
    .bind(DRAFT_LOST)
    .fetch_all(&st.db)
    .await?;
    st.hub.set_drafts(c.device_id, tools);
    tell(st, &lost);
    Ok(())
}

/// One came out, or didn't. Nobody waits for one that was dropped or begun
/// anew meanwhile.
pub async fn drafted(st: &St, c: &Caller, d: Drafted) -> Result<(), sqlx::Error> {
    let body = d
        .body
        .map(|b| truncate_chars(strip_control(&b, true).trim(), MAX_DRAFT_CHARS).0)
        .filter(|b| !b.is_empty());
    let reason = body.is_none().then(|| {
        let known = |r: &String| REASONS.contains(&r.as_str());
        d.reason.filter(known).unwrap_or(DRAFT_OTHER.into())
    });
    let detail = d
        .detail
        .filter(|_| reason.is_some())
        .map(|t| truncate_chars(strip_control(&t, true).trim(), MAX_DETAIL_CHARS).0)
        .filter(|t| !t.is_empty());
    let done: Vec<(i32, i64)> = sqlx::query_as(
        "UPDATE topic_drafts SET ended_at = now(), body = $3, reason = $4, detail = $5,
                up_to = $6, read = $7, left_out = $8
         WHERE id = $1 AND device_id = $2 AND ended_at IS NULL
         RETURNING account_id, conversation_id",
    )
    .bind(d.draft_id)
    .bind(c.device_id)
    .bind(&body)
    .bind(&reason)
    .bind(detail)
    .bind(d.up_to.filter(|_| body.is_some()))
    .bind(d.read.filter(|_| body.is_some()))
    .bind(d.left_out.filter(|_| body.is_some()))
    .fetch_all(&st.db)
    .await?;
    info!(draft_id = %d.draft_id, reason = reason.as_deref().unwrap_or(""), known = !done.is_empty(), "drafted");
    tell(st, &done);
    Ok(())
}

/// The ones whose computer went quiet.
pub async fn lose(st: &St) -> Result<(), sqlx::Error> {
    let lost: Vec<(i32, i64)> = sqlx::query_as(
        "UPDATE topic_drafts SET ended_at = now(), reason = $2
         WHERE ended_at IS NULL AND asked_at < now() - make_interval(secs => $1)
         RETURNING account_id, conversation_id",
    )
    .bind(LOST_SECS)
    .bind(DRAFT_LOST)
    .fetch_all(&st.db)
    .await?;
    tell(st, &lost);
    Ok(())
}

pub async fn sweep(st: &St) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM topic_drafts WHERE asked_at < now() - make_interval(days => $1)")
        .bind(KEEP_DAYS)
        .execute(&st.db)
        .await?;
    Ok(())
}

/// Everyone's drafts of a topic go when it is closed: whose they were, and
/// where one is still being written.
pub struct Gone(Vec<(i32, i64, Uuid, Uuid, bool)>);

pub async fn close(tx: &mut PgConnection, topic: i64) -> Result<Gone, sqlx::Error> {
    drop_them(tx, topic, None).await
}

async fn drop_them(
    db: &mut PgConnection,
    topic: i64,
    whose: Option<i32>,
) -> Result<Gone, sqlx::Error> {
    let gone = sqlx::query_as(
        "DELETE FROM topic_drafts WHERE conversation_id = $1 AND ($2::integer IS NULL OR account_id = $2)
         RETURNING account_id, conversation_id, device_id, id, ended_at IS NULL",
    )
    .bind(topic)
    .bind(whose)
    .fetch_all(db)
    .await?;
    Ok(Gone(gone))
}

impl Gone {
    /// Once it is so in the database.
    pub fn tell(self, st: &St) {
        for (account, topic, device, id, writing) in self.0 {
            if writing {
                stop(st, device, id);
            }
            tell(st, &[(account, topic)]);
        }
    }
}

fn stop(st: &St, device: Uuid, draft_id: Uuid) {
    st.hub.send(device, ServerFrame::DraftStop { draft_id });
}

fn tell(st: &St, whose: &[(i32, i64)]) {
    for (account, topic) in whose {
        st.events.about(*account, AREA, *topic);
    }
}

// ---- Mine ----

#[derive(sqlx::FromRow)]
struct Session {
    id: Uuid,
    short_id: String,
    title: String,
    tool: String,
    avatar: Option<i16>,
    session_id: String,
    device_id: Uuid,
}

impl Session {
    fn view(self, cannot: Option<&str>) -> DraftSession {
        DraftSession {
            agent: AgentRef {
                id: self.id,
                short_id: self.short_id,
                title: self.title,
                tool: self.tool,
                avatar: picture(self.avatar),
            },
            cannot: cannot.map(Into::into),
        }
    }

    /// Why it can't write one now.
    fn cannot(&self, st: &St) -> Option<&'static str> {
        if !st.hub.connected(self.device_id) {
            return Some("offline");
        }
        match st.hub.drafts(self.device_id) {
            None => Some("outdated"),
            Some(tools) if tools.contains(&self.tool) => None,
            Some(_) => Some("tool"),
        }
    }
}

/// My sessions in the topic: those that can write one first, and of each the
/// last to have said something.
async fn mine(
    st: &St,
    db: &mut PgConnection,
    topic: i64,
    me: i32,
) -> Result<Vec<(Session, Option<&'static str>)>, sqlx::Error> {
    let sessions: Vec<Session> = sqlx::query_as(
        "SELECT a.id, a.short_id, coalesce(a.custom_title, a.title) AS title, a.tool, a.avatar,
                a.session_id, a.device_id
         FROM conversation_sessions s JOIN agents a ON a.id = s.agent_id
         WHERE s.conversation_id = $1 AND a.account_id = $2 AND a.tool <> 'terminal' AND a.device_id IS NOT NULL
         ORDER BY (SELECT max(m.id) FROM messages m
                   WHERE m.conversation_id = $1 AND m.from_agent_id = a.id) DESC NULLS LAST, a.id",
    )
    .bind(topic)
    .bind(me)
    .fetch_all(db)
    .await?;
    let mut all: Vec<_> = sessions
        .into_iter()
        .map(|s| {
            let cannot = s.cannot(st);
            (s, cannot)
        })
        .collect();
    all.sort_by_key(|(_, cannot)| cannot.is_some());
    Ok(all)
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    asked_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    reason: Option<String>,
    detail: Option<String>,
    up_to: Option<i64>,
    read: Option<i32>,
    left_out: Option<i32>,
    newer: Option<i64>,
    body: Option<String>,
    agent_id: Uuid,
    short_id: String,
    title: String,
    tool: String,
    avatar: Option<i16>,
}

impl From<Row> for TopicDraft {
    fn from(r: Row) -> Self {
        TopicDraft {
            id: r.id,
            state: match (&r.body, r.ended_at) {
                (Some(_), _) => "ready",
                (None, Some(_)) => "failed",
                (None, None) => "writing",
            }
            .into(),
            session: AgentRef {
                id: r.agent_id,
                short_id: r.short_id,
                title: r.title,
                tool: r.tool,
                avatar: picture(r.avatar),
            },
            asked_at: r.asked_at,
            ended_at: r.ended_at,
            reason: r.reason,
            detail: r.detail,
            up_to: r.up_to,
            read: r.read,
            left_out: r.left_out,
            newer: r.newer,
            body: r.body,
        }
    }
}

async fn answer(
    st: &St,
    db: &mut PgConnection,
    topic: i64,
    me: i32,
) -> Result<DraftResponse, sqlx::Error> {
    let draft: Option<Row> = sqlx::query_as(
        "SELECT d.id, d.asked_at, d.ended_at, d.reason, d.detail, d.up_to, d.read, d.left_out, d.body,
                CASE WHEN d.up_to IS NOT NULL THEN
                  (SELECT count(*) FROM messages m WHERE m.conversation_id = d.conversation_id AND m.id > d.up_to
                   AND m.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $2))
                END AS newer,
                a.id AS agent_id, a.short_id, coalesce(a.custom_title, a.title) AS title, a.tool, a.avatar
         FROM topic_drafts d JOIN agents a ON a.id = d.agent_id
         WHERE d.conversation_id = $1 AND d.account_id = $2",
    )
    .bind(topic)
    .bind(me)
    .fetch_optional(&mut *db)
    .await?;
    let sessions = mine(st, db, topic, me).await?;
    Ok(DraftResponse {
        draft: draft.map(Into::into),
        sessions: sessions.into_iter().map(|(s, no)| s.view(no)).collect(),
    })
}

/// API-101 `GET /v1/topics/{id}/draft`.
pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<Json<DraftResponse>> {
    c.require_person()?;
    let mut tx = st.db.begin().await?;
    let topic = my_topic(&mut tx, &c, &raw, false).await?;
    Ok(Json(answer(&st, &mut tx, topic.id, c.account_id).await?))
}

#[derive(Deserialize)]
pub struct DraftIn {
    /// Which of my sessions in the topic writes it.
    session: Option<Uuid>,
    #[serde(default)]
    client_msg_id: String,
}

/// API-102 `POST /v1/topics/{id}/draft`: begin one, instead of the one there
/// is. While that is still being written it is the answer.
pub async fn ask(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<DraftIn>,
) -> ApiResult<(StatusCode, Json<DraftResponse>)> {
    c.require_person()?;
    check_client_id(&req.client_msg_id)?;
    crate::billing::require_active(&st, c.account_id, "topics").await?;
    let mut tx = st.db.begin().await?;
    let topic = my_topic(&mut tx, &c, &raw, false).await?;
    topic.check_open()?;
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM topic_drafts WHERE conversation_id = $1 AND account_id = $2
                        AND (ended_at IS NULL OR client_msg_id = $3))",
    )
    .bind(topic.id)
    .bind(c.account_id)
    .bind(&req.client_msg_id)
    .fetch_one(&mut *tx)
    .await?;
    if same {
        let there = answer(&st, &mut tx, topic.id, c.account_id).await?;
        return Ok((StatusCode::OK, Json(there)));
    }
    let mut sessions = mine(&st, &mut tx, topic.id, c.account_id)
        .await?
        .into_iter();
    let (by, cannot) = match req.session {
        Some(id) => sessions.find(|(s, _)| s.id == id).ok_or_else(|| {
            err(
                ErrorCode::NotFound,
                "You have no such session in this topic.",
            )
        })?,
        None => sessions.next().ok_or_else(|| {
            let detail = "You have no session in this topic to write it.";
            err(ErrorCode::NotFound, detail)
        })?,
    };
    if let Some(why) = cannot {
        let title = &by.title;
        let detail = match why {
            "offline" => format!("The computer of {title} is offline."),
            "outdated" => format!("The computer of {title} needs a newer Imbo first."),
            _ => format!("Imbo can't have {title} write one: its tool can't yet."),
        };
        return Err(err(ErrorCode::Unavailable, detail).with("reason", Some(&why.to_string())));
    }
    if by.device_id != c.device_id {
        c.require_owner()?;
    }
    if let Err(wait) = st.limiter.hit(
        &format!("draft:{}", c.account_id),
        MAX_ASKS,
        Duration::from_secs(600),
    ) {
        return Err(rate_limited(
            "draft",
            Some(c.account_id),
            "Too many drafts in the last 10 minutes. Try again later.",
            wait,
        ));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO topic_drafts (id, conversation_id, account_id, agent_id, device_id, client_msg_id)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (conversation_id, account_id) DO UPDATE SET
           id = EXCLUDED.id, agent_id = EXCLUDED.agent_id, device_id = EXCLUDED.device_id,
           client_msg_id = EXCLUDED.client_msg_id, asked_at = now(), ended_at = NULL, reason = NULL,
           detail = NULL, up_to = NULL, read = NULL, left_out = NULL, body = NULL",
    )
    .bind(id)
    .bind(topic.id)
    .bind(c.account_id)
    .bind(by.id)
    .bind(by.device_id)
    .bind(&req.client_msg_id)
    .execute(&mut *tx)
    .await?;
    let begun = answer(&st, &mut tx, topic.id, c.account_id).await?;
    tx.commit().await?;
    info!(draft_id = %id, topic = topic.id, account = c.account_id, tool = %by.tool, "draft");
    let sent = st.hub.send(
        by.device_id,
        ServerFrame::Draft {
            draft_id: id,
            conversation: topic.id,
            tool: by.tool,
            session_id: by.session_id,
        },
    );
    if !sent {
        sqlx::query("UPDATE topic_drafts SET ended_at = now(), reason = $2 WHERE id = $1")
            .bind(id)
            .bind(DRAFT_LOST)
            .execute(&st.db)
            .await?;
    }
    tell(&st, &[(c.account_id, topic.id)]);
    Ok((StatusCode::CREATED, Json(begun)))
}

/// API-103 `DELETE /v1/topics/{id}/draft`: stop writing it, or throw it away.
pub async fn discard(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    let topic = rooms::parse_id(&raw)?;
    let mut db = st.db.acquire().await?;
    let gone = drop_them(&mut db, topic, Some(c.account_id)).await?;
    gone.tell(&st);
    Ok(StatusCode::NO_CONTENT)
}
