//! FLOW-SPAWN: I open a new session on one of my computers from the App, the
//! web or the desktop App, and my first message goes to it once it is
//! online. Tries are kept in memory only, as with FLOW-WAKE.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::api::{ModelPick, SPAWN_FAILS, SpawnResponse, SpawnView};
use imbo_proto::frames::{ServerFrame, SpawnOrder};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::Caller;
use crate::calls;
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::routes::Body;
use crate::routes::messages::{self, Draft};
use crate::state::St;

/// A try with no answer after this long counts as failed; the computer
/// itself gives up sooner.
const ANSWER_SECS: i64 = 75;
/// Someone has this long to allow the folder at the computer.
const ALLOW_SECS: i64 = 3600 + ANSWER_SECS;
/// Tries can be looked up this long after they last changed.
const KEEP_SECS: i64 = 2 * 3600;
/// New sessions per account in 10 minutes.
const MAX_OPENS: usize = 10;

struct Try {
    /// Who asked: the first message is stored as theirs.
    caller: Caller,
    device: Uuid,
    tool: String,
    draft: Draft,
    /// When `view` last changed.
    at: DateTime<Utc>,
    view: SpawnView,
}

impl Try {
    /// Neither `started` nor `failed`.
    fn goes_on(&self) -> bool {
        ["asking", "starting"].contains(&self.view.state.as_str())
    }

    fn older_than(&self, secs: i64) -> bool {
        (Utc::now() - self.at).num_seconds() > secs
    }

    /// Whoever asked was told it is lost, and the computer, which slept
    /// through the hour, still asks to allow the folder.
    fn overslept(&self) -> bool {
        self.view.state == "asking" && self.older_than(ALLOW_SECS)
    }

    fn now(&self) -> SpawnView {
        let lost = match self.view.state.as_str() {
            "starting" => self.older_than(ANSWER_SECS),
            _ => self.overslept(),
        };
        if lost {
            return failed(self.view.id, "lost", None);
        }
        self.view.clone()
    }
}

fn failed(id: Uuid, reason: &str, detail: Option<String>) -> SpawnView {
    SpawnView {
        id,
        state: "failed".into(),
        reason: Some(reason.into()),
        detail,
        message_id: None,
        attach: None,
    }
}

#[derive(Default)]
pub struct Spawns(Mutex<HashMap<Uuid, Try>>);

impl Spawns {
    fn view(&self, account_id: i32, id: Uuid) -> Option<SpawnView> {
        let map = self.0.lock().unwrap();
        let t = map.get(&id).filter(|t| t.caller.account_id == account_id)?;
        Some(t.now())
    }

    /// The try an earlier request with the same `client_msg_id` began.
    fn same(&self, account_id: i32, client_msg_id: &str) -> Option<SpawnView> {
        let map = self.0.lock().unwrap();
        map.values()
            .find(|t| t.caller.account_id == account_id && t.draft.client_msg_id == client_msg_id)
            .map(Try::now)
    }

    /// Whether `device` opens a session for this try.
    pub fn is_for(&self, device: Uuid, id: Uuid) -> bool {
        let map = self.0.lock().unwrap();
        map.get(&id).is_some_and(|t| t.device == device)
    }

    fn change(&self, id: Uuid, f: impl FnOnce(&mut SpawnView)) {
        if let Some(t) = self.0.lock().unwrap().get_mut(&id) {
            f(&mut t.view);
            t.at = Utc::now();
        }
    }
}

/// The computer doesn't let its owner open sessions from elsewhere.
pub fn off(name: &str) -> ApiError {
    err(
        ErrorCode::Forbidden,
        format!("{name} doesn't let Imbo open sessions. Turn it on there, or run `imbo spawn on`."),
    )
}

#[derive(Deserialize)]
pub struct SpawnIn {
    tool: Option<String>,
    folder: Option<String>,
    project: Option<String>,
    #[serde(flatten)]
    pick: ModelPick,
    #[serde(default)]
    bypass: bool,
    body: Option<String>,
    files: Option<Vec<Uuid>>,
    client_msg_id: Option<String>,
}

/// `POST /v1/devices/{id}/sessions`: only the App, the web and the desktop
/// App may call it, so neither a contact nor an agent session can open
/// anything.
pub async fn open(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<SpawnIn>,
) -> ApiResult<(StatusCode, Json<SpawnResponse>)> {
    let tool = req.tool.unwrap_or_default();
    let draft = messages::draft(req.body, req.client_msg_id, req.files)?;
    if req.folder.is_some() && req.project.is_some() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Give a folder or a project, not both.",
        ));
    }
    let reply = |spawn| (StatusCode::ACCEPTED, Json(SpawnResponse { spawn }));
    if let Some(v) = st.spawns.same(c.account_id, &draft.client_msg_id) {
        return Ok(reply(v));
    }
    let (device, name) = calls::computer(&st, &c, &id).await?;
    // The computer knows its own App's requests, and says no by itself to
    // one that only claims to be.
    let here = c.desktop() && c.device_id == device;
    let offered = st.hub.spawn(device);
    if offered.is_empty() && !here {
        return Err(off(&name));
    }
    if !here && !offered.iter().any(|t| t.tool == tool) {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("Imbo can't open that tool on {name}."),
        ));
    }
    // With no session yet, an effort alone is one of no model's.
    if !req.pick.is_sound() || (req.pick.model.is_none() && !req.pick.is_empty()) {
        return Err(crate::models::not_sound());
    }
    if !req.pick.is_empty() && !here && !offered.iter().any(|t| t.tool == tool && t.models) {
        return Err(crate::models::not_offered(&name));
    }
    if req.bypass {
        // As with a session that is open: also on its own computer.
        c.require_owner()?;
        if !here && !offered.iter().any(|t| t.tool == tool && t.bypass) {
            return Err(err(
                ErrorCode::InvalidRequest,
                format!("Imbo can't have that tool ask nothing on {name}."),
            ));
        }
    }
    crate::billing::require_active(&st, c.account_id, "API-SPAWN").await?;
    if !draft.files.is_empty() {
        // Looked at again once the session is open and they are sent.
        let mut tx = st.db.begin().await?;
        messages::check_files(&mut tx, c.account_id, &draft.files).await?;
    }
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
    let from: Option<String> = if c.desktop() {
        sqlx::query_scalar("SELECT name FROM devices WHERE id = $1")
            .bind(c.device_id)
            .fetch_optional(&st.db)
            .await?
    } else {
        None
    };
    let order = SpawnOrder {
        spawn_id: Uuid::now_v7(),
        tool,
        folder: req.folder,
        project: req.project,
        pick: req.pick,
        bypass: req.bypass,
        by: c.via().into(),
        from,
        body: draft.body.clone(),
        files: !draft.files.is_empty(),
        client_msg_id: draft.client_msg_id.clone(),
    };
    let id = order.spawn_id;
    tracing::info!(spawn_id = %id, %device, tool = order.tool, by = order.by, "spawn");
    let account_id = c.account_id;
    {
        let mut map = st.spawns.0.lock().unwrap();
        map.retain(|_, t| (Utc::now() - t.at).num_seconds() < KEEP_SECS);
        map.insert(
            id,
            Try {
                caller: c,
                device,
                tool: order.tool.clone(),
                draft,
                at: Utc::now(),
                view: SpawnView {
                    id,
                    state: "starting".into(),
                    reason: None,
                    detail: None,
                    message_id: None,
                    attach: None,
                },
            },
        );
    }
    if !st.hub.send(device, ServerFrame::Spawn(order)) {
        st.spawns.change(id, |v| *v = failed(id, "lost", None));
    }
    let v = st.spawns.view(account_id, id);
    Ok(reply(
        v.ok_or_else(|| err(ErrorCode::Unavailable, "Retry."))?,
    ))
}

/// `GET /v1/spawns/{id}`.
pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<SpawnResponse>> {
    let spawn = mine(&st, &c, &id)?;
    Ok(Json(SpawnResponse { spawn }))
}

/// `DELETE /v1/spawns/{id}`: while someone has to allow the folder, I can
/// still take it back.
pub async fn cancel(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<SpawnResponse>> {
    let mut spawn = mine(&st, &c, &id)?;
    if spawn.state == "asking" {
        let device = st.spawns.0.lock().unwrap().get(&spawn.id).map(|t| t.device);
        st.spawns
            .change(spawn.id, |v| *v = failed(v.id, "canceled", None));
        if let Some(d) = device {
            st.hub
                .send(d, ServerFrame::SpawnStop { spawn_id: spawn.id });
        }
        spawn = mine(&st, &c, &id)?;
        st.events.send(c.account_id, "agents");
    }
    Ok(Json(SpawnResponse { spawn }))
}

fn mine(st: &St, c: &Caller, id: &str) -> ApiResult<SpawnView> {
    Uuid::parse_str(id)
        .ok()
        .and_then(|id| st.spawns.view(c.account_id, id))
        .ok_or_else(|| err(ErrorCode::NotFound, "No such try."))
}

/// The computer connected, still at `going`: it knows nothing of the other
/// tries, and those begun before this server started have nobody left to
/// hear of them. An order may have gone out on this connection already, as
/// orders do from its start, `since`: those aren't lost.
pub fn hello(st: &St, computer: &Caller, since: DateTime<Utc>, going: &[Uuid]) {
    let (lost, orphans): (Vec<Uuid>, Vec<Uuid>) = {
        let map = st.spawns.0.lock().unwrap();
        let mine = map.iter().filter(|(_, t)| t.device == computer.device_id);
        let lost = mine
            .filter(|(id, t)| t.goes_on() && t.at < since && !going.contains(id))
            .map(|(id, _)| *id);
        let orphans = going
            .iter()
            .filter(|id| map.get(id).is_none_or(Try::overslept))
            .copied();
        (lost.collect(), orphans.collect())
    };
    for id in lost {
        st.spawns.change(id, |v| *v = failed(id, "lost", None));
    }
    for spawn_id in orphans {
        st.hub
            .send(computer.device_id, ServerFrame::SpawnStop { spawn_id });
    }
}

/// The computer's `spawning`.
pub fn asking(st: &St, computer: &Caller, id: Uuid, asking: bool) {
    let goes_on = {
        let map = st.spawns.0.lock().unwrap();
        map.get(&id)
            .is_some_and(|t| t.device == computer.device_id && t.goes_on() && !t.overslept())
    };
    if goes_on {
        let state = if asking { "asking" } else { "starting" };
        st.spawns.change(id, |v| v.state = state.into());
        st.events.send(computer.account_id, "agents");
    }
}

/// How it went, from the computer's `spawned`.
pub struct Spawned {
    pub session_id: Option<String>,
    pub attach: Option<String>,
    pub reason: Option<String>,
    pub error: Option<String>,
}

/// The computer's `spawned`. Its presence came first, so the session is
/// known; my first message goes to it now.
pub async fn answer(st: &St, computer: &Caller, id: Uuid, how: Spawned) {
    let found = {
        let map = st.spawns.0.lock().unwrap();
        map.get(&id)
            .filter(|t| t.device == computer.device_id && t.goes_on())
            .map(|t| (t.caller.clone(), t.tool.clone(), t.draft.clone()))
    };
    let Some((c, tool, draft)) = found else {
        return;
    };
    let done = match how.session_id {
        Some(session) => first(st, &c, &tool, &session, &draft)
            .await
            .map_err(|e| ("unsent".to_string(), Some(e))),
        None => {
            let reason = how
                .reason
                .filter(|r| SPAWN_FAILS.contains(&r.as_str()))
                .unwrap_or_else(|| "other".into());
            Err((reason, how.error))
        }
    };
    st.spawns.change(id, |v| match done {
        Ok(message) => {
            v.state = "started".into();
            v.message_id = Some(message);
            v.attach = how.attach;
        }
        Err((reason, detail)) => *v = failed(id, &reason, detail),
    });
    st.events.send(c.account_id, "agents");
}

async fn first(
    st: &St,
    c: &Caller,
    tool: &str,
    session: &str,
    draft: &Draft,
) -> Result<i64, String> {
    let agent: Uuid = sqlx::query_scalar(
        "SELECT id FROM agents WHERE account_id = $1 AND tool = $2 AND session_id = $3",
    )
    .bind(c.account_id)
    .bind(tool)
    .bind(session)
    .fetch_one(&st.db)
    .await
    .map_err(|e| e.to_string())?;
    let sent = messages::send_first(st, c, agent, draft).await;
    sent.map_err(|e| e.0.detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_try_is_its_owners_and_fails_without_an_answer() {
        let id = Uuid::nil();
        let begun = |state: &str, ago| Try {
            caller: Caller {
                account_id: 1,
                name: "alice".into(),
                device_id: id,
                actor: None,
                web: None,
                app: Some(id),
                confirmed: true,
                channels: false,
                programs: false,
                assistants: false,
            },
            device: id,
            tool: imbo_proto::TOOL_CLAUDE.into(),
            draft: messages::draft(Some("hi".into()), Some("c1".into()), None).unwrap(),
            at: Utc::now() - chrono::Duration::seconds(ago),
            view: SpawnView {
                state: state.into(),
                ..failed(id, "", None)
            },
        };
        let s = Spawns::default();
        let put = |t| s.0.lock().unwrap().insert(id, t);
        put(begun("starting", 0));
        assert_eq!(s.view(1, id).unwrap().state, "starting");
        assert!(s.view(2, id).is_none());
        assert_eq!(s.same(1, "c1").map(|v| v.id), Some(id));
        assert!(s.same(2, "c1").is_none());

        put(begun("starting", ANSWER_SECS + 1));
        let v = s.view(1, id).unwrap();
        assert_eq!(
            (v.state.as_str(), v.reason.as_deref()),
            ("failed", Some("lost"))
        );
        // Someone at the computer has longer.
        put(begun("asking", ANSWER_SECS + 1));
        assert_eq!(s.view(1, id).unwrap().state, "asking");
        assert!(!begun("asking", ANSWER_SECS + 1).overslept());
        put(begun("asking", ALLOW_SECS + 1));
        assert_eq!(s.view(1, id).unwrap().state, "failed");
        assert!(begun("asking", ALLOW_SECS + 1).overslept());
    }
}
