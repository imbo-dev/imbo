//! API-003 logout, API-004/005 me, API-006/007 devices, API-014 agents.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::MAX_TITLE_CHARS;
use imbo_proto::api::{
    Account, AccountResponse, Activity, Agent, AgentResponse, AgentsResponse, AvatarBody, Device,
    DeviceRef, DeviceTool, DevicesResponse, JobRef, MeResponse, OPENING, RenameRequest, WakeView,
};
use imbo_proto::frames::CLOSE_UNAUTHORIZED;
use imbo_proto::text::{strip_unseen, validate_name};
use tracing::warn;
use uuid::Uuid;

use super::Body;
use crate::assistants;
use crate::auth::Caller;
use crate::error::{ApiResult, err, rate_limited};
use crate::mail::Lang;
use crate::state::St;
use crate::views;

const DOWNLOAD_LINKS_PER_DAY: usize = 10;

pub(super) async fn revoke(st: &St, account_id: i32, device: Uuid) -> ApiResult<bool> {
    let r = sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL")
        .bind(device)
        .bind(account_id)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE agents SET online = false, last_online_at = now() WHERE device_id = $1 AND online",
    )
    .bind(device)
    .execute(&st.db)
    .await?;
    // The desktop App there was signed in with it.
    sqlx::query(
        "UPDATE app_sessions SET revoked_at = now() WHERE device_id = $1 AND revoked_at IS NULL",
    )
    .bind(device)
    .execute(&st.db)
    .await?;
    st.hub.close(device, CLOSE_UNAUTHORIZED, "revoked");
    st.events.send(account_id, "agents");
    Ok(true)
}

pub async fn logout(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    revoke(&st, c.account_id, c.device_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_me(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<Json<MeResponse>> {
    let (name, email, avatar): (String, String, Option<Uuid>) =
        sqlx::query_as("SELECT name, email, avatar_id FROM accounts WHERE id = $1")
            .bind(c.account_id)
            .fetch_one(&st.db)
            .await?;
    // ROLE-Admin is a web sign-in with a listed email (ADR-040).
    let admin = c.web.is_some() && super::admin::is_admin(&st, c.account_id).await?;
    let device = if c.web_person() {
        None
    } else {
        let name: String = sqlx::query_scalar("SELECT name FROM devices WHERE id = $1")
            .bind(c.device_id)
            .fetch_one(&st.db)
            .await?;
        Some(DeviceRef {
            id: c.device_id,
            name,
        })
    };
    let access = crate::billing::access(&st.db, &st.cfg, c.account_id).await?;
    Ok(Json(MeResponse {
        account: Account {
            id: c.account_id,
            name,
            email: Some(email),
            avatar_url: crate::avatar::url_of(&st.cfg, avatar),
            admin,
        },
        trusted: device.is_some() && st.cfg.trust_terminal,
        device,
        access: Some(access.view()),
    }))
}

pub async fn rename(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(req): Body<RenameRequest>,
) -> ApiResult<Json<AccountResponse>> {
    c.require_person()?;
    let name = validate_name(&req.name).map_err(|m| err(ErrorCode::InvalidName, m))?;
    let (email, avatar): (String, Option<Uuid>) =
        sqlx::query_as("UPDATE accounts SET name = $2 WHERE id = $1 RETURNING email, avatar_id")
            .bind(c.account_id)
            .bind(&name)
            .fetch_one(&st.db)
            .await?;
    let admin = c.web.is_some() && super::admin::is_admin(&st, c.account_id).await?;
    Ok(Json(AccountResponse {
        account: Account {
            id: c.account_id,
            name,
            email: Some(email),
            avatar_url: crate::avatar::url_of(&st.cfg, avatar),
            admin,
        },
    }))
}

/// Mails the caller the link to Imbo for their computer, at their own address.
pub async fn send_download_link(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let limit = |key: &str, max, window, detail: &str| {
        let key = format!("download-{key}:{}", c.account_id);
        st.limiter
            .hit(&key, max, Duration::from_secs(window))
            .map_err(|wait| rate_limited("download-link", Some(c.account_id), detail, wait))
    };
    if !st.cfg.skip_code_wait {
        limit(
            "minute",
            1,
            60,
            "The link was just sent. Wait a minute before asking again.",
        )?;
    }
    limit(
        "day",
        DOWNLOAD_LINKS_PER_DAY,
        24 * 3600,
        "The link was sent several times today. Look for it in your mailbox, or try again tomorrow.",
    )?;
    let email: String = sqlx::query_scalar("SELECT email FROM accounts WHERE id = $1")
        .bind(c.account_id)
        .fetch_one(&st.db)
        .await?;
    // The store reviewers' address gets no mail.
    if st.cfg.review_code(&email).is_none() {
        st.mailer
            .send_download(&email, st.cfg.download_url.as_deref(), Lang::of(&headers))
            .await
            .map_err(|e| {
                warn!(error = %e, "send download link failed");
                err(
                    ErrorCode::EmailSendFailed,
                    "The link could not be emailed. Try again in a minute.",
                )
            })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_devices(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<Json<DevicesResponse>> {
    c.require_person()?;
    type Row = (
        Uuid,
        String,
        String,
        DateTime<Utc>,
        Option<DateTime<Utc>>,
        Option<String>,
        Option<sqlx::types::Json<Vec<DeviceTool>>>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, name, platform, created_at, last_seen_at, os, tools FROM devices
         WHERE account_id = $1 AND revoked_at IS NULL ORDER BY created_at",
    )
    .bind(c.account_id)
    .fetch_all(&st.db)
    .await?;
    let devices = rows
        .into_iter()
        .map(
            |(id, name, platform, created_at, last_seen_at, os, tools)| Device {
                current: id == c.device_id,
                online: c.channels.then(|| st.hub.connected(id)),
                os: os.filter(|_| c.channels),
                spawn: if c.web_person() {
                    st.hub.spawn(id)
                } else {
                    vec![]
                },
                tools: tools.filter(|_| c.channels).map(|t| t.0),
                id,
                name,
                platform,
                created_at,
                last_seen_at,
            },
        )
        .collect();
    Ok(Json(DevicesResponse {
        devices,
        takes_models: true,
    }))
}

pub async fn revoke_device(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    let id = Uuid::parse_str(&id).map_err(|_| err(ErrorCode::NotFound, "No such computer."))?;
    if id != c.device_id {
        c.require_owner()?;
    }
    if !revoke(&st, c.account_id, id).await? {
        return Err(err(ErrorCode::NotFound, "No such computer."));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_agents(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<Json<AgentsResponse>> {
    let mut agents = agents_of(&st, &c, None).await?;
    if c.channels && c.actor.is_none() {
        with_last(&st, c.account_id, &mut agents).await?;
    }
    Ok(Json(AgentsResponse { agents }))
}

/// The newest message each of them has with me or another session of mine;
/// an assistant whose chat leaves out my sessions, with me.
async fn with_last(st: &St, me: i32, agents: &mut [Agent]) -> ApiResult<()> {
    let ids: Vec<Uuid> = agents.iter().map(|a| a.id).collect();
    let last: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT a.id, greatest(
             (SELECT m.id FROM messages m WHERE m.from_agent_id = a.id AND m.conversation_id = own.id
                AND (x.id IS NULL OR m.to_agent_id IS NULL OR m.to_agent_id = ANY(x.me))
              ORDER BY m.id DESC LIMIT 1),
             (SELECT m.id FROM messages m WHERE m.to_agent_id = a.id AND m.conversation_id = own.id
                AND (x.id IS NULL OR m.from_program IS NULL AND (m.from_agent_id IS NULL OR m.from_agent_id = ANY(x.me)))
              ORDER BY m.id DESC LIMIT 1)) AS last
         FROM unnest($2::uuid[]) AS a (id)
         LEFT JOIN (SELECT id, array(SELECT t.id FROM agents t WHERE t.account_id = $1 AND t.tool = 'terminal') AS me
                    FROM assistants WHERE account_id = $1 AND hide_sessions) x ON x.id = a.id
         JOIN conversations own ON own.account_lo = $1 AND own.account_hi = $1",
    )
    .bind(me)
    .bind(&ids)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .filter_map(|(a, m): (Uuid, Option<i64>)| Some((a, m?)))
    .collect();
    let mut wanted: Vec<i64> = last.iter().map(|(_, m)| *m).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let views = views::messages(st, &wanted, me, views::Client::Now).await?;
    for a in agents {
        a.last = last
            .iter()
            .find(|(id, _)| *id == a.id)
            .and_then(|(_, m)| views.iter().find(|v| v.id == *m))
            .map(|v| Box::new(v.clone()));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct AgentRow {
    id: Uuid,
    short_id: String,
    session_id: String,
    title: String,
    tool_title: String,
    tool: String,
    avatar: Option<i16>,
    manages: bool,
    project_key: Option<String>,
    project_name: Option<String>,
    online: bool,
    device_id: Option<Uuid>,
    device_name: Option<String>,
    last_online_at: Option<DateTime<Utc>>,
    unread: i64,
    client_version: Option<String>,
    last_message_at: Option<DateTime<Utc>>,
    job: Option<Uuid>,
    program: Option<String>,
}

/// API-014's rows: my 200 most recent sessions seen in the last 7 days, online ones first, or just `only`. One account
/// had 4,240, and the App froze drawing them. Each comes with when it last sent or got a message, within 7 days: the
/// web app and the App put the session talked to last on top.
/// My assistants come first, the oldest on top, to clients that know them: to a session only those it may write to
/// without being asked (RULE-ASSISTANT-003), and a week after I disconnected one it goes as sessions do.
pub(crate) async fn agents_of(st: &St, c: &Caller, only: Option<Uuid>) -> ApiResult<Vec<Agent>> {
    let me = c.account_id;
    let rows: Vec<AgentRow> = sqlx::query_as(
        "SELECT ag.id, ag.short_id, ag.session_id, coalesce(ag.custom_title, ag.title) AS title, ag.title AS tool_title,
                ag.tool, ag.avatar, ag.manages, ag.project_key, ag.project_name, ag.online, ag.device_id, d.name AS device_name, ag.last_online_at,
                (SELECT count(*) FROM deliveries dl JOIN messages m ON m.id = dl.message_id
                 JOIN agents t ON t.id = dl.agent_id
                 WHERE m.from_agent_id = ag.id AND t.account_id = $1 AND t.tool = 'terminal'
                   AND dl.state IN ('pending', 'pushed')) AS unread,
                d.client_version,
                greatest(sent.at, (SELECT m.created_at FROM messages m
                                   WHERE m.id = got.id AND m.created_at > now() - interval '7 days')) AS last_message_at,
                job.id AS job, job.program
         FROM (SELECT * FROM agents
               WHERE account_id = $1 AND tool <> 'terminal' AND (online OR last_online_at > now() - interval '7 days'
                   OR ($3 AND id IN (SELECT x.id FROM assistants x WHERE x.account_id = $1
                         AND ($4 OR (x.open_to_sessions AND x.ready_at IS NOT NULL))
                         AND (x.gone IS DISTINCT FROM 'person' OR x.gone_at > now() - interval '7 days'
                              OR x.asked_at > x.gone_at OR $2 IS NOT NULL))))
                 AND ($2::uuid IS NULL OR id = $2)
               ORDER BY imbo_assistant(tool) DESC, online DESC, last_online_at DESC NULLS LAST
               LIMIT 200) ag
         LEFT JOIN devices d ON d.id = ag.device_id
         LEFT JOIN (SELECT from_agent_id, max(created_at) AS at FROM messages
                    WHERE from_account = $1 AND created_at > now() - interval '7 days'
                    GROUP BY from_agent_id) sent ON sent.from_agent_id = ag.id
         -- The newest message handed to the session: one index probe per delivery state.
         LEFT JOIN LATERAL (SELECT max(newest.id) AS id
                            FROM unnest(ARRAY['pending', 'pushed', 'delivered', 'canceled']) AS st (state)
                            CROSS JOIN LATERAL (SELECT dl.message_id AS id FROM deliveries dl
                                                WHERE dl.agent_id = ag.id AND dl.state = st.state
                                                ORDER BY dl.message_id DESC LIMIT 1) newest) got ON true
         LEFT JOIN LATERAL (SELECT j.id, p.name AS program FROM jobs j JOIN programs p ON p.id = j.program_id
                            WHERE j.agent_id = ag.id AND j.channel_id IS NULL LIMIT 1) job ON true
         ORDER BY imbo_assistant(ag.tool) DESC, (SELECT x.created_at FROM assistants x WHERE x.id = ag.id),
                  ag.online DESC, ag.last_online_at DESC NULLS LAST",
    )
    .bind(me)
    .bind(only)
    .bind(c.assistants)
    .bind(c.actor.is_none() && (c.confirmed || c.web_person()))
    .fetch_all(&st.db)
    .await?;
    let mut assistants =
        assistants::views(st, me, rows.iter().map(|r| (r.id, r.tool.as_str()))).await?;
    Ok(rows
        .into_iter()
        .map(|r| Agent {
            wakeable: !r.online
                && r.device_id.is_some_and(|d| {
                    crate::wake::opens(st, d, &r.tool, r.client_version.as_deref())
                }),
            activity: activity(st, &r),
            model: st.models.view(r.id).filter(|_| r.online),
            controls: match r.online {
                true => st.controls.view(r.id),
                false => Default::default(),
            },
            wake: wake(st, &r),
            id: r.id,
            short_id: r.short_id,
            session_id: r.session_id,
            title: r.title,
            tool_title: Some(r.tool_title),
            tool: r.tool,
            avatar: views::picture(r.avatar),
            manages: (r.job.is_none() && !assistants.contains_key(&r.id)).then_some(r.manages),
            project: views::project(r.project_key, r.project_name),
            online: r.online,
            device_id: r.device_id,
            device_name: r.device_name,
            last_online_at: r.last_online_at,
            unread: r.unread,
            last_message_at: r.last_message_at,
            job: r
                .job
                .zip(r.program)
                .map(|(id, program)| JobRef { id, program }),
            last: None,
            assistant: assistants.remove(&r.id),
        })
        .collect())
}

fn wake(st: &St, r: &AgentRow) -> Option<WakeView> {
    (!r.online).then(|| st.wakes.view(r.id))?
}

fn activity(st: &St, r: &AgentRow) -> Activity {
    if r.online {
        return st.activities.view(r.id);
    }
    let opening = wake(st, r).filter(|w| w.state == "waking");
    opening.map_or_else(Activity::default, |w| Activity {
        state: Some(OPENING.into()),
        state_at: Some(w.at),
        ..Default::default()
    })
}

#[derive(serde::Deserialize)]
pub struct TitleIn {
    title: Option<String>,
}

/// API-073: the name I give one of my sessions shows everywhere in place of
/// the tool's title; an empty one brings the tool's title back (ADR-045).
pub async fn rename_agent(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<TitleIn>,
) -> ApiResult<Json<AgentResponse>> {
    let not_found = || err(ErrorCode::NotFound, "No such session.");
    let id = Uuid::parse_str(&id).map_err(|_| not_found())?;
    let title = strip_unseen(req.title.as_deref().unwrap_or_default())
        .trim()
        .to_string();
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(err(
            ErrorCode::InvalidRequest,
            "A session name can be at most 200 characters.",
        ));
    }
    if agents_of(&st, &c, Some(id)).await?.is_empty() {
        return Err(not_found());
    }
    sqlx::query("UPDATE agents SET custom_title = $3 WHERE id = $1 AND account_id = $2")
        .bind(id)
        .bind(c.account_id)
        .bind((!title.is_empty()).then_some(title))
        .execute(&st.db)
        .await?;
    let agent = agents_of(&st, &c, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;
    Ok(Json(AgentResponse { agent }))
}

#[derive(serde::Deserialize)]
pub struct ManagesIn {
    on: bool,
}

/// `PUT /v1/agents/{id}/manages`: whether one of my sessions may make and
/// change channels in my name (RULE-CHANNEL-014). Only I say so, on a
/// device that knows it's me (auth::OWNER_ONLY).
pub async fn set_manages(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<ManagesIn>,
) -> ApiResult<Json<AgentResponse>> {
    let not_found = || err(ErrorCode::NotFound, "No such session.");
    let id = Uuid::parse_str(&id).map_err(|_| not_found())?;
    let agents = agents_of(&st, &c, Some(id)).await?;
    if agents.first().ok_or_else(not_found)?.manages.is_none() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "An assistant, or a session opened for a program's job, can't manage channels.",
        ));
    }
    sqlx::query("UPDATE agents SET manages = $3 WHERE id = $1 AND account_id = $2")
        .bind(id)
        .bind(c.account_id)
        .bind(req.on)
        .execute(&st.db)
        .await?;
    st.events.send(c.account_id, "agents");
    tracing::info!(agent = %id, on = req.on, "manages");
    let agent = agents_of(&st, &c, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;
    Ok(Json(AgentResponse { agent }))
}

/// The picture one of my sessions goes by, one of those that come with the
/// apps. An assistant without one goes by its host's mark.
pub async fn set_avatar(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<AvatarBody>,
) -> ApiResult<Json<AgentResponse>> {
    let not_found = || err(ErrorCode::NotFound, "No such session.");
    let id = Uuid::parse_str(&id).map_err(|_| not_found())?;
    let picture = views::parse_picture(&req.avatar);
    let agents = agents_of(&st, &c, Some(id)).await?;
    let agent = agents.first().ok_or_else(not_found)?;
    if picture.is_none() && !(req.avatar.is_empty() && agent.assistant.is_some()) {
        return Err(err(
            ErrorCode::InvalidRequest,
            "avatar must be one of a001 to a160.",
        ));
    }
    sqlx::query("UPDATE agents SET avatar = $3 WHERE id = $1 AND account_id = $2")
        .bind(id)
        .bind(c.account_id)
        .bind(picture)
        .execute(&st.db)
        .await?;
    let agent = agents_of(&st, &c, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or_else(not_found)?;
    Ok(Json(AgentResponse { agent }))
}
