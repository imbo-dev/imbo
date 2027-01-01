//! API-023 `/v1/ws`: one connection per device, presence in, deliveries out.

use std::collections::HashSet;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use chrono::{DateTime, Utc};
use futures::{SinkExt, Stream, StreamExt};
use imbo_proto::api::{Account, DeviceTool, JobBy, Project};
use imbo_proto::frames::{
    CLOSE_UNAUTHORIZED, ClientFrame, PresenceItem, SIGN_IN_REVOKED, ServerFrame,
};
use imbo_proto::text::{clean_title, short_id, strip_unseen};
use imbo_proto::{ErrorCode, Problem};
use sqlx::PgPool;
use sqlx::types::Json;
use tokio::time::Instant;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::activity;
use crate::asks;
use crate::auth::Caller;
use crate::calls::Answer;
use crate::delivery;
use crate::drafts;
use crate::hub::Outbound;
use crate::jobs;
use crate::state::St;

/// A folder name on macOS and Linux is at most 255 bytes.
const MAX_PROJECT_CHARS: usize = 255;
const PING: Duration = Duration::from_secs(10);
/// Pings go unanswered this long: the computer is gone.
const SILENT: Duration = Duration::from_secs(25);
/// Its first word may take longer: it waits up to 30 s to hear it's connected,
/// and speaks only then.
const FIRST: Duration = Duration::from_secs(45);

pub async fn upgrade(
    State(st): State<St>,
    Extension(caller): Extension<Caller>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| run(st, caller, socket))
}

async fn run(st: St, caller: Caller, socket: WebSocket) {
    let device = caller.device_id;
    let account = caller.account_id;
    let since = Utc::now();
    let (conn_id, mut rx) = st.hub.register(device, account);
    info!(%device, account, "device connected");
    if signed_out(&st, device).await {
        st.hub.close(device, CLOSE_UNAUTHORIZED, SIGN_IN_REVOKED);
    }
    let (mut sink, mut stream) = socket.split();
    let mut until = Instant::now() + FIRST;

    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(PING);
        loop {
            tokio::select! {
                out = rx.recv() => match out {
                    Some(Outbound::Frame(f)) => {
                        let text = serde_json::to_string(&f).unwrap_or_default();
                        if sink.send(Message::Text(text.into())).await.is_err() { break; }
                    }
                    Some(Outbound::Close(code, reason)) => {
                        let _ = sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await;
                        break;
                    }
                    None => break,
                },
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
                }
            }
        }
    });

    loop {
        let Some(msg) = next(&mut stream, &mut until).await else {
            break;
        };
        let text = match msg {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };
        let frame: ClientFrame = match serde_json::from_str(&text) {
            Ok(f) => f,
            Err(e) => {
                warn!(%device, error = %e, "bad frame");
                continue;
            }
        };
        if !st.hub.is_current(device, conn_id) {
            break;
        }
        if let Err(e) = handle(&st, &caller, since, frame).await {
            warn!(%device, error = %e, "frame handling failed");
        }
    }

    writer.abort();
    if st.hub.unregister(device, conn_id) {
        // Connection gone: every session reported by this device is offline.
        let stuck = st.activities.gone(device);
        st.models.gone(device);
        st.controls.gone(device);
        st.calls.gone(device);
        let _ = sqlx::query(
            "UPDATE agents SET online = false, last_online_at = now() WHERE device_id = $1 AND online",
        )
        .bind(device)
        .execute(&st.db)
        .await;
        let _ = seen(&st.db, &[device]).await;
        // Anything in flight comes back immediately for the next connection.
        let back: Vec<(i64, Uuid)> = sqlx::query_as(
            "UPDATE deliveries d SET state = 'pending', next_push_at = now()
             FROM agents a WHERE a.id = d.agent_id AND a.device_id = $1 AND d.state = 'pushed'
             RETURNING d.message_id, d.agent_id",
        )
        .bind(device)
        .fetch_all(&st.db)
        .await
        .unwrap_or_default();
        for (message_id, agent) in back {
            delivery::requeued(message_id, agent, "disconnected");
        }
        st.events.send(account, "agents");
        st.events.send(account, "devices");
        let _ = jobs::session_waits(&st, account, &stuck).await;
    }
    info!(%device, "device disconnected");
}

/// What the computer says next. None when it's gone: one that fell asleep
/// doesn't say goodbye, it only stays silent.
async fn next<E>(
    stream: &mut (impl Stream<Item = Result<Message, E>> + Unpin),
    until: &mut Instant,
) -> Option<Message> {
    let msg = tokio::time::timeout_at(*until, stream.next())
        .await
        .ok()??
        .ok()?;
    *until = Instant::now() + SILENT;
    Some(msg)
}

/// Whether its sign-in was revoked while it was connecting, after the check
/// and before it was there to be told.
async fn signed_out(st: &St, device: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM devices WHERE id = $1 AND revoked_at IS NULL)",
    )
    .bind(device)
    .fetch_one(&st.db)
    .await
    // Can't tell: it goes on.
    .unwrap_or(false)
}

/// These computers were there until now.
pub async fn seen(db: &PgPool, devices: &[Uuid]) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE devices SET last_seen_at = now() WHERE id = ANY($1)")
        .bind(devices)
        .execute(db)
        .await?;
    Ok(())
}

/// A computer's tools as stored: no more than 64, several times what Imbo works with.
fn kept(mut tools: Vec<DeviceTool>) -> Json<Vec<DeviceTool>> {
    tools.retain(|t| !t.tool.is_empty() && t.tool.len() <= 32);
    tools.truncate(64);
    Json(tools)
}

/// `since` is when this connection began.
async fn handle(
    st: &St,
    caller: &Caller,
    since: DateTime<Utc>,
    frame: ClientFrame,
) -> anyhow::Result<()> {
    match frame {
        ClientFrame::Hello {
            client_version,
            api,
            sessions,
            spawn,
            wakes,
            tools,
            programs,
            jobs,
            asks,
            spawning,
            drafts,
            drafting,
        } => {
            st.hub.set_spawn(caller.device_id, spawn, wakes);
            let stuck = st.activities.gone(caller.device_id);
            st.models.gone(caller.device_id);
            st.controls.gone(caller.device_id);
            jobs::session_waits(st, caller.account_id, &stuck).await?;
            crate::spawn::hello(st, caller, since, &spawning);
            sqlx::query(
                "UPDATE devices SET client_version = $2, api = $3, tools = $4, last_seen_at = now()
                 WHERE id = $1",
            )
            .bind(caller.device_id)
            .bind(&client_version)
            .bind(api)
            .bind(tools.map(kept))
            .execute(&st.db)
            .await?;
            let email: String = sqlx::query_scalar("SELECT email FROM accounts WHERE id = $1")
                .bind(caller.account_id)
                .fetch_one(&st.db)
                .await?;
            st.hub.send(
                caller.device_id,
                ServerFrame::Welcome {
                    account: Account {
                        id: caller.account_id,
                        name: caller.name.clone(),
                        email: Some(email),
                        avatar_url: None,
                        admin: false,
                    },
                    device_id: caller.device_id,
                    min_client_version: st.cfg.min_client_version.clone(),
                },
            );
            let (online, _) = apply_presence(st, caller, &sessions).await?;
            // Sessions this device no longer reports are offline.
            let keep: Vec<Uuid> = online.clone();
            sqlx::query(
                "UPDATE agents SET online = false, last_online_at = now()
                 WHERE device_id = $1 AND online AND NOT (id = ANY($2))",
            )
            .bind(caller.device_id)
            .bind(&keep)
            .execute(&st.db)
            .await?;
            st.wakes.online(&online);
            delivery::kick(st, online);
            crate::wake::again(st, caller.account_id, caller.device_id).await?;
            jobs::computer::hello(st, caller, &programs, &jobs).await?;
            asks::hello(st, caller, &asks).await?;
            drafts::hello(st, caller, drafts, &drafting).await?;
            // A computer without open sessions is news too.
            st.events.send(caller.account_id, "agents");
            st.events.send(caller.account_id, "devices");
        }
        ClientFrame::Tools {
            tools,
            spawn,
            wakes,
            drafts,
        } => {
            sqlx::query("UPDATE devices SET tools = $2 WHERE id = $1")
                .bind(caller.device_id)
                .bind(kept(tools))
                .execute(&st.db)
                .await?;
            if drafts.is_some() {
                st.hub.set_drafts(caller.device_id, drafts);
            }
            if let Some(spawn) = spawn
                && st.hub.set_spawn(caller.device_id, spawn, wakes)
            {
                st.events.send(caller.account_id, "devices");
            }
        }
        ClientFrame::Presence { sessions } => {
            let (online, opened) = apply_presence(st, caller, &sessions).await?;
            st.wakes.online(&online);
            delivery::due_now(st, &opened).await?;
            delivery::kick(st, online);
            if sessions.iter().any(|s| !s.online) {
                crate::wake::just_missed(st, caller.device_id).await?;
            }
        }
        ClientFrame::Activity { sessions, now } => {
            activity::told(st, caller, sessions, now).await?
        }
        ClientFrame::Models { sessions } => crate::models::told(st, caller, sessions).await?,
        ClientFrame::Controls { sessions } => crate::controls::told(st, caller, sessions).await?,
        ClientFrame::Ack {
            message_id,
            agent_id,
            via,
        } => {
            let changed = delivery::ack(st, caller.account_id, message_id, agent_id, &via).await?;
            debug!(message_id, %agent_id, changed, "ack");
        }
        ClientFrame::Nack {
            message_id,
            agent_id,
            reason,
        } => {
            info!(message_id, %agent_id, reason, "nack");
            delivery::nack(st, caller.account_id, message_id, agent_id, &reason).await?;
        }
        ClientFrame::Woken { agent_id, error } => {
            info!(%agent_id, error = error.as_deref().unwrap_or(""), "woken");
            st.wakes.answer(caller.account_id, agent_id, error);
            st.events.send(caller.account_id, "agents");
        }
        ClientFrame::Spawned {
            spawn_id,
            session_id,
            attach,
            reason,
            error,
        } => {
            info!(%spawn_id, reason = reason.as_deref().unwrap_or(""), "spawned");
            let how = crate::spawn::Spawned {
                session_id,
                attach,
                reason,
                error,
            };
            crate::spawn::answer(st, caller, spawn_id, how).await;
        }
        ClientFrame::Spawning { spawn_id, asking } => {
            info!(%spawn_id, asking, "spawning");
            crate::spawn::asking(st, caller, spawn_id, asking);
        }
        ClientFrame::Folders {
            call_id,
            found,
            error,
        } => {
            let no = || Problem::new(ErrorCode::Unavailable, "The computer gave no answer.");
            let how = found.ok_or_else(|| error.unwrap_or_else(no));
            st.calls
                .answer(caller.device_id, call_id, Answer::Folders(how));
        }
        ClientFrame::Ended { call_id, how } => {
            st.calls
                .answer(caller.device_id, call_id, Answer::Ended(how));
        }
        ClientFrame::Offers {
            call_id,
            found,
            error,
        } => {
            let no = || Problem::new(ErrorCode::Unavailable, "The computer gave no answer.");
            let how = found.ok_or_else(|| error.unwrap_or_else(no));
            st.calls
                .answer(caller.device_id, call_id, Answer::Offers(how));
        }
        ClientFrame::Did { call_id, how } => {
            st.calls.answer(caller.device_id, call_id, Answer::Did(how));
        }
        ClientFrame::ModelSet { call_id, how } => {
            st.calls
                .answer(caller.device_id, call_id, Answer::ModelSet(how));
        }
        ClientFrame::JobOpened {
            job_id,
            tool,
            session_id,
            model,
            effort,
        } => {
            let by = JobBy {
                tool,
                model,
                effort,
                ..Default::default()
            };
            jobs::computer::opened(st, caller, job_id, &session_id, by).await?;
        }
        ClientFrame::JobVouched { job_id } => {
            jobs::channel::vouched(st, caller, job_id).await?;
        }
        ClientFrame::JobEnded {
            job_id,
            error,
            content,
        } => jobs::computer::ended(st, caller, job_id, &error, content).await?,
        ClientFrame::JobHeard { job_id, n } => {
            jobs::computer::heard(st, caller, job_id, n).await?;
        }
        ClientFrame::JobStuck {
            job_id,
            content,
            ask_id,
        } => {
            jobs::computer::stuck(st, caller, job_id, content.question, ask_id)
                .await
                .map_err(|e| anyhow::anyhow!(e.0.detail))?;
        }
        ClientFrame::Ask {
            ask_id,
            tool,
            session_id,
            about,
            content,
            partial,
            can_always,
        } => {
            let from = (tool.as_str(), session_id.as_str());
            let what = asks::What {
                about,
                content,
                partial,
                can_always,
            };
            asks::asked(st, caller, ask_id, from, what).await?;
        }
        ClientFrame::AskHeard { ask_id } => asks::heard(st, caller, ask_id).await?,
        ClientFrame::AskOver { ask_id, allow } => {
            asks::over(st, caller, ask_id, allow).await?;
        }
        ClientFrame::Drafted(d) => drafts::drafted(st, caller, d).await?,
    }
    Ok(())
}

/// A project as reported, unless something other than this Imbo made it up.
fn clean_project(p: &Project) -> Option<Project> {
    let name: String = strip_unseen(&p.name)
        .trim()
        .chars()
        .take(MAX_PROJECT_CHARS)
        .collect();
    (!name.is_empty() && !p.key.is_empty() && p.key.len() <= 64).then(|| Project {
        key: p.key.clone(),
        name,
    })
}

/// Upsert reported sessions; returns the ids of sessions now online, and of
/// those that weren't before.
async fn apply_presence(
    st: &St,
    caller: &Caller,
    items: &[PresenceItem],
) -> anyhow::Result<(Vec<Uuid>, Vec<Uuid>)> {
    let mut online = vec![];
    let mut opened = vec![];
    let mut stuck = vec![];
    let mut seen = HashSet::new();
    for item in items {
        if item.session_id.is_empty()
            || item.session_id.len() > 128
            || item.tool.is_empty()
            || item.tool.len() > 32
            || item.tool == imbo_proto::TOOL_TERMINAL
            || imbo_proto::ASSISTANTS.contains(&item.tool.as_str())
        {
            continue;
        }
        if !seen.insert((item.tool.clone(), item.session_id.clone())) {
            continue;
        }
        let title = clean_title(&item.title, &item.session_id);
        let project = item.project.as_ref().and_then(clean_project);
        let opened_for = item
            .spawn_id
            .filter(|id| st.spawns.is_for(caller.device_id, *id));
        let id = opened_for.unwrap_or_else(Uuid::now_v7);
        let (id, before): (Uuid, bool) = sqlx::query_as(
            "WITH a AS (
             INSERT INTO agents (id, account_id, device_id, tool, session_id, short_id, title, online, last_online_at, project_key, project_name)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now(), $9, $10)
             ON CONFLICT (account_id, tool, session_id) DO UPDATE SET
               device_id = CASE WHEN EXCLUDED.online OR agents.device_id = EXCLUDED.device_id
                                THEN EXCLUDED.device_id ELSE agents.device_id END,
               title = EXCLUDED.title,
               online = CASE WHEN EXCLUDED.online THEN true
                             WHEN agents.device_id = EXCLUDED.device_id THEN false
                             ELSE agents.online END,
               project_key = coalesce(EXCLUDED.project_key, agents.project_key),
               project_name = coalesce(EXCLUDED.project_name, agents.project_name),
               last_online_at = now()
             RETURNING id),
             j AS (INSERT INTO job_sessions (agent_id) SELECT id FROM a WHERE $11 ON CONFLICT DO NOTHING)
             SELECT id, coalesce((SELECT b.online FROM agents b WHERE b.id = a.id), false) FROM a",
        )
        .bind(id)
        .bind(caller.account_id)
        .bind(caller.device_id)
        .bind(&item.tool)
        .bind(&item.session_id)
        .bind(short_id(&item.session_id))
        .bind(&title)
        .bind(item.online)
        .bind(project.as_ref().map(|p| &p.key))
        .bind(project.as_ref().map(|p| &p.name))
        .bind(item.for_job)
        .fetch_one(&st.db)
        .await?;
        if item.online {
            online.push(id);
            if !before {
                opened.push(id);
            }
        } else {
            st.models.closed(id);
            st.controls.closed(id);
            if st.activities.closed(id) {
                stuck.push(id);
            }
        }
    }
    jobs::session_waits(st, caller.account_id, &stuck).await?;
    Ok((online, opened))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer that says something at each of these seconds, then nothing.
    fn says(at: &[u64]) -> impl Stream<Item = Result<Message, ()>> + Unpin + use<> {
        let start = Instant::now();
        let at: Vec<_> = at.iter().map(|s| start + Duration::from_secs(*s)).collect();
        Box::pin(
            futures::stream::iter(at)
                .then(|t| async move {
                    tokio::time::sleep_until(t).await;
                    Ok(Message::Pong(Vec::new().into()))
                })
                .chain(futures::stream::pending()),
        )
    }

    /// How many words were heard, and the second it was given up on.
    async fn heard(at: &[u64]) -> (usize, u64) {
        let start = Instant::now();
        let (mut stream, mut until, mut n) = (says(at), start + FIRST, 0);
        while next(&mut stream, &mut until).await.is_some() {
            n += 1;
        }
        (n, start.elapsed().as_secs())
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_line_gets_to_say_its_first_word() {
        // It hears it's connected after 29 s, and answers the pings from then on.
        assert_eq!(heard(&[29, 39, 49, 59]).await, (4, 84));
    }

    #[tokio::test(start_paused = true)]
    async fn one_that_fell_silent_is_gone_in_25_seconds() {
        assert_eq!(heard(&[0, 10, 20]).await, (3, 45));
        assert_eq!(heard(&[]).await, (0, 45));
    }
}
