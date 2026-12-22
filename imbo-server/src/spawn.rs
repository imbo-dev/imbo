//! FLOW-SPAWN: I open a new session on one of my computers from the App or
//! the web, and my first message goes to it once it is online. Tries are
//! kept in memory only, as with FLOW-WAKE.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::api::{SpawnResponse, SpawnView};
use imbo_proto::frames::ServerFrame;
use imbo_proto::{ErrorCode, MAX_BODY_CHARS};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiResult, err, rate_limited};
use crate::routes::{Body, messages};
use crate::state::St;

/// A try with no answer after this long counts as failed; the computer
/// itself gives up after 45 s.
const ANSWER_SECS: i64 = 60;
const NO_ANSWER: &str = "The computer didn't answer.";
/// Tries can be looked up this long.
const KEEP_SECS: i64 = 3600;
/// New sessions per account in 10 minutes.
const MAX_OPENS: usize = 10;

struct Try {
    /// Who asked: the first message is stored as theirs.
    caller: Caller,
    device: Uuid,
    tool: String,
    body: String,
    client_msg_id: String,
    at: DateTime<Utc>,
    view: SpawnView,
}

#[derive(Default)]
pub struct Spawns(Mutex<HashMap<Uuid, Try>>);

impl Spawns {
    fn view(&self, account_id: i32, id: Uuid) -> Option<SpawnView> {
        let map = self.0.lock().unwrap();
        let t = map.get(&id).filter(|t| t.caller.account_id == account_id)?;
        let mut v = t.view.clone();
        if v.state == "starting" && (Utc::now() - t.at).num_seconds() > ANSWER_SECS {
            v.state = "failed".into();
            v.detail = Some(NO_ANSWER.into());
        }
        Some(v)
    }

    /// The try an earlier request with the same `client_msg_id` began.
    fn same(&self, account_id: i32, client_msg_id: &str) -> Option<Uuid> {
        let map = self.0.lock().unwrap();
        map.values()
            .find(|t| t.caller.account_id == account_id && t.client_msg_id == client_msg_id)
            .map(|t| t.view.id)
    }

    fn update(&self, id: Uuid, change: impl FnOnce(&mut SpawnView)) {
        if let Some(t) = self.0.lock().unwrap().get_mut(&id) {
            change(&mut t.view);
        }
    }
}

#[derive(Deserialize)]
pub struct SpawnIn {
    tool: Option<String>,
    folder: Option<String>,
    body: Option<String>,
    client_msg_id: Option<String>,
}

/// `POST /v1/devices/{id}/sessions`: only the App and the web may call it,
/// so neither a contact nor an agent session can open anything.
pub async fn open(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<SpawnIn>,
) -> ApiResult<(StatusCode, Json<SpawnResponse>)> {
    let not_found = || err(ErrorCode::NotFound, "No such computer.");
    let device = Uuid::parse_str(&id).map_err(|_| not_found())?;
    let tool = req.tool.unwrap_or_default();
    let folder = req.folder.unwrap_or_default();
    let body = req.body.unwrap_or_default();
    let client_msg_id = req.client_msg_id.unwrap_or_default();
    if body.trim().is_empty() || body.chars().count() > MAX_BODY_CHARS {
        return Err(err(
            ErrorCode::BodyInvalid,
            "The message must be 1 to 32000 characters.",
        ));
    }
    if client_msg_id.is_empty() || client_msg_id.len() > 64 {
        return Err(err(
            ErrorCode::InvalidRequest,
            "client_msg_id must be 1 to 64 characters.",
        ));
    }
    let reply = |spawn| (StatusCode::ACCEPTED, Json(SpawnResponse { spawn }));
    if let Some(v) = st
        .spawns
        .same(c.account_id, &client_msg_id)
        .and_then(|id| st.spawns.view(c.account_id, id))
    {
        return Ok(reply(v));
    }
    let name: String = sqlx::query_scalar(
        "SELECT name FROM devices WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL",
    )
    .bind(device)
    .bind(c.account_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(not_found)?;
    if !st.hub.connected(device) {
        return Err(err(ErrorCode::NotFound, format!("{name} is offline.")));
    }
    let offered = st.hub.spawn(device);
    if offered.is_empty() {
        return Err(err(
            ErrorCode::Forbidden,
            format!(
                "{name} doesn't let Imbo open sessions. Run `imbo spawn on` in a terminal there."
            ),
        ));
    }
    if !offered
        .iter()
        .any(|t| t.tool == tool && t.folders.contains(&folder))
    {
        return Err(err(
            ErrorCode::Forbidden,
            format!("{name} doesn't let Imbo open that tool in that folder."),
        ));
    }
    crate::billing::require_active(&st, c.account_id, "API-SPAWN").await?;
    if let Err(wait) = st.limiter.hit(
        &format!("spawn:{}", c.account_id),
        MAX_OPENS,
        Duration::from_secs(600),
    ) {
        return Err(rate_limited(
            "spawn",
            Some(c.account_id),
            "Too many new sessions in the last 10 minutes. Try again later.",
            wait,
        ));
    }
    let spawn_id = Uuid::now_v7();
    let view = SpawnView {
        id: spawn_id,
        state: "starting".into(),
        detail: None,
        agent_id: None,
        message_id: None,
        attach: None,
    };
    let by = c.via().to_string();
    let account_id = c.account_id;
    {
        let mut map = st.spawns.0.lock().unwrap();
        map.retain(|_, t| (Utc::now() - t.at).num_seconds() < KEEP_SECS);
        map.insert(
            spawn_id,
            Try {
                caller: c,
                device,
                tool: tool.clone(),
                body,
                client_msg_id,
                at: Utc::now(),
                view,
            },
        );
    }
    tracing::info!(%spawn_id, %device, %tool, by, "spawn");
    let frame = ServerFrame::Spawn {
        spawn_id,
        tool,
        folder,
        by,
    };
    if !st.hub.send(device, frame) {
        st.spawns.update(spawn_id, |v| {
            v.state = "failed".into();
            v.detail = Some(format!("{name} is offline."));
        });
    }
    let v = st
        .spawns
        .view(account_id, spawn_id)
        .ok_or_else(|| err(ErrorCode::Unavailable, "Retry."))?;
    Ok(reply(v))
}

/// `GET /v1/spawns/{id}`.
pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<SpawnResponse>> {
    let spawn = Uuid::parse_str(&id)
        .ok()
        .and_then(|id| st.spawns.view(c.account_id, id))
        .ok_or_else(|| err(ErrorCode::NotFound, "No such try."))?;
    Ok(Json(SpawnResponse { spawn }))
}

/// The computer's `spawned`. Its presence came first, so the session is
/// known; my first message goes to it now.
pub async fn answer(
    st: &St,
    computer: &Caller,
    spawn_id: Uuid,
    session_id: Option<String>,
    attach: Option<String>,
    error: Option<String>,
) {
    let found = {
        let map = st.spawns.0.lock().unwrap();
        map.get(&spawn_id)
            .filter(|t| t.device == computer.device_id && t.view.state == "starting")
            .map(|t| {
                (
                    t.caller.clone(),
                    t.tool.clone(),
                    t.body.clone(),
                    t.client_msg_id.clone(),
                )
            })
    };
    let Some((c, tool, body, client_msg_id)) = found else {
        return;
    };
    let done = match (session_id, error) {
        (Some(session), None) => first(st, &c, &tool, &session, &body, &client_msg_id).await,
        (_, e) => Err(e.unwrap_or_else(|| "It couldn't be opened.".into())),
    };
    st.spawns.update(spawn_id, |v| match done {
        Ok((agent, message)) => {
            v.state = "started".into();
            v.agent_id = Some(agent);
            v.message_id = Some(message);
            v.attach = attach;
        }
        Err(e) => {
            v.state = "failed".into();
            v.detail = Some(e);
        }
    });
    st.events.send(c.account_id, "agents");
}

async fn first(
    st: &St,
    c: &Caller,
    tool: &str,
    session: &str,
    body: &str,
    client_msg_id: &str,
) -> Result<(Uuid, i64), String> {
    let agent: Uuid = sqlx::query_scalar(
        "SELECT id FROM agents WHERE account_id = $1 AND tool = $2 AND session_id = $3",
    )
    .bind(c.account_id)
    .bind(tool)
    .bind(session)
    .fetch_one(&st.db)
    .await
    .map_err(|e| format!("The session opened, but Imbo couldn't find it: {e}"))?;
    let message = messages::send_first(st, c, agent, body, client_msg_id)
        .await
        .map_err(|e| {
            format!(
                "The session opened, but your message wasn't sent: {}",
                e.0.detail
            )
        })?;
    Ok((agent, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_try_is_its_owners_and_fails_without_an_answer() {
        let begun = |at| Try {
            caller: Caller {
                account_id: 1,
                name: "alice".into(),
                device_id: Uuid::nil(),
                actor: None,
                web: None,
                app: Some(Uuid::nil()),
                channels: false,
            },
            device: Uuid::nil(),
            tool: imbo_proto::TOOL_CLAUDE.into(),
            body: "hi".into(),
            client_msg_id: "c1".into(),
            at,
            view: SpawnView {
                id: Uuid::nil(),
                state: "starting".into(),
                detail: None,
                agent_id: None,
                message_id: None,
                attach: None,
            },
        };
        let s = Spawns::default();
        let id = Uuid::nil();
        s.0.lock().unwrap().insert(id, begun(Utc::now()));
        assert_eq!(s.view(1, id).unwrap().state, "starting");
        assert!(s.view(2, id).is_none());
        assert_eq!(s.same(1, "c1"), Some(id));
        assert_eq!(s.same(2, "c1"), None);

        let old = Utc::now() - chrono::Duration::seconds(ANSWER_SECS + 1);
        s.0.lock().unwrap().insert(id, begun(old));
        let v = s.view(1, id).unwrap();
        assert_eq!(
            (v.state.as_str(), v.detail.as_deref()),
            ("failed", Some(NO_ANSWER))
        );
    }
}
