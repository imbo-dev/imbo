//! FLOW-MODEL: which model each open session runs on and how hard it
//! thinks, as its computer last said, and changing that from the App, the
//! web or the desktop App. Never stored: a computer tells it all again when
//! it connects.

use std::collections::HashMap;
use std::sync::Mutex;

use axum::extract::{Path, State};
use axum::{Extension, Json};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    MAX_EFFORT_CHARS, MAX_MODEL_CHARS, MODEL_FIXED, Model, ModelPick, ModelResponse, ModelsResponse,
};
use imbo_proto::frames::{ModelItem, ServerFrame};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::Caller;
use crate::calls::{self, Answer, Session};
use crate::error::{ApiError, ApiResult, err};
use crate::routes::Body;
use crate::state::St;

/// By session, with the computer that said so.
#[derive(Default)]
pub struct Models(Mutex<HashMap<Uuid, (Uuid, Model)>>);

impl Models {
    pub fn view(&self, agent: Uuid) -> Option<Model> {
        let map = self.0.lock().unwrap();
        map.get(&agent).map(|(_, m)| m.clone())
    }

    pub fn closed(&self, agent: Uuid) {
        self.0.lock().unwrap().remove(&agent);
    }

    /// The computer went away, or begins to tell again.
    pub fn gone(&self, device: Uuid) {
        self.0.lock().unwrap().retain(|_, (d, _)| *d != device);
    }
}

pub async fn told(st: &St, caller: &Caller, items: Vec<ModelItem>) -> sqlx::Result<()> {
    let tools: Vec<&str> = items.iter().map(|i| i.tool.as_str()).collect();
    let sessions: Vec<&str> = items.iter().map(|i| i.session_id.as_str()).collect();
    let known: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, tool, session_id FROM agents
         WHERE account_id = $1 AND device_id = $2 AND online
           AND (tool, session_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))",
    )
    .bind(caller.account_id)
    .bind(caller.device_id)
    .bind(&tools)
    .bind(&sessions)
    .fetch_all(&st.db)
    .await?;
    for i in items {
        let is = |(_, tool, session): &&(Uuid, String, String)| {
            *tool == i.tool && *session == i.session_id
        };
        let Some((agent, ..)) = known.iter().find(is) else {
            continue;
        };
        let model = i.model.and_then(clean);
        {
            let mut map = st.models.0.lock().unwrap();
            match &model {
                Some(m) => map.insert(*agent, (caller.device_id, m.clone())),
                None => map.remove(agent),
            };
        }
        st.events.model(caller.account_id, *agent, model.as_ref());
    }
    Ok(())
}

/// Only what a client can show.
fn clean(m: Model) -> Option<Model> {
    let short = |s: Option<String>, max| s.filter(|s| (1..=max).contains(&s.chars().count()));
    let m = Model {
        id: short(m.id, MAX_MODEL_CHARS),
        name: short(m.name, MAX_MODEL_CHARS),
        effort: short(m.effort, MAX_EFFORT_CHARS),
        fixed: m.fixed.map(|f| {
            let known = MODEL_FIXED.contains(&f.as_str());
            if known { f } else { "by_hand".into() }
        }),
    };
    (m != Model::default()).then_some(m)
}

/// `GET /v1/agents/{id}/models`: what one of my open sessions could run on.
pub async fn of_session(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<ModelsResponse>> {
    let s = Session::of(&st, &c, &id).await?;
    let no = |reason, text: &str| err(ErrorCode::Unavailable, text).with("reason", reason);
    let away = || no("offline", "The session's computer is offline.");
    let device = s.computer(&st).ok_or_else(away)?;
    if !s.online {
        return Err(no("closed", "The session is closed."));
    }
    let frame = |call_id| ServerFrame::Models {
        call_id,
        tool: s.tool,
        session_id: Some(s.session_id),
        folder: None,
        project: None,
    };
    offers(calls::ask(&st, device, frame).await)
}

#[derive(Deserialize)]
pub struct NewIn {
    tool: String,
    folder: Option<String>,
    project: Option<String>,
}

/// `POST /v1/devices/{id}/models`: what a new session could be opened with
/// there. A folder never goes into an address, as with the folders.
pub async fn of_new(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<NewIn>,
) -> ApiResult<Json<ModelsResponse>> {
    let (device, name) = calls::computer(&st, &c, &id).await?;
    let offered = st.hub.spawn(device);
    if offered.is_empty() {
        return Err(crate::spawn::off(&name));
    }
    if !offered.iter().any(|t| t.tool == req.tool && t.models) {
        return Err(not_offered(&name));
    }
    let frame = |call_id| ServerFrame::Models {
        call_id,
        tool: req.tool,
        session_id: None,
        folder: req.folder,
        project: req.project,
    };
    offers(calls::ask(&st, device, frame).await)
}

/// The computer can't choose a model for that tool.
pub fn not_offered(name: &str) -> ApiError {
    err(
        ErrorCode::InvalidRequest,
        format!("Imbo can't choose that tool's model on {name}."),
    )
}

fn offers(answer: Option<Answer>) -> ApiResult<Json<ModelsResponse>> {
    match answer {
        Some(Answer::Offers(Ok(found))) => Ok(Json(found)),
        Some(Answer::Offers(Err(p))) => {
            let code = p.code().unwrap_or(ErrorCode::Unavailable);
            Err(err(code, p.detail).with("reason", p.extra.get("reason")))
        }
        _ => {
            let silent = err(ErrorCode::Unavailable, "The computer didn't answer.");
            Err(silent.with("reason", "silent"))
        }
    }
}

/// `POST /v1/agents/{id}/model`.
pub async fn set(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(pick): Body<ModelPick>,
) -> ApiResult<Json<ModelResponse>> {
    let s = Session::of(&st, &c, &id).await?;
    if pick.is_empty() || !pick.is_sound() {
        return Err(not_sound());
    }
    let no = |reason: &str| ModelResponse {
        reason: Some(reason.into()),
        ..Default::default()
    };
    let agent = s.id;
    let how = match s.computer(&st) {
        None => no("offline"),
        Some(_) if !s.online => no("closed"),
        Some(device) => {
            let frame = |call_id| ServerFrame::SetModel {
                call_id,
                tool: s.tool,
                session_id: s.session_id,
                pick,
            };
            match calls::ask(&st, device, frame).await {
                Some(Answer::ModelSet(how)) => how,
                _ => no("silent"),
            }
        }
    };
    tracing::info!(%agent, done = how.done, later = how.later, reason = how.reason.as_deref(), "model");
    Ok(Json(how))
}

pub fn not_sound() -> ApiError {
    err(
        ErrorCode::InvalidRequest,
        "Give a model, an effort or both, as `models` has them.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_client_can_show_is_kept() {
        let s = |t: &str| Some(t.to_string());
        let m = Model {
            id: s("claude-opus-5-6"),
            name: s("Opus 5.6"),
            effort: s("high"),
            fixed: None,
        };
        assert_eq!(clean(m.clone()), Some(m.clone()));
        let long = Model {
            id: s(&"x".repeat(MAX_MODEL_CHARS + 1)),
            fixed: s("?"),
            ..m
        };
        let kept = clean(long).unwrap();
        assert_eq!((kept.id, kept.fixed), (None, s("by_hand")));
        assert_eq!(clean(Model::default()), None);
        let empty = Model {
            name: s(""),
            ..Default::default()
        };
        assert_eq!(clean(empty), None);
    }

    #[test]
    fn a_computer_that_left_says_nothing_any_more() {
        let (a, b, here, there) = (
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        );
        let m = Models::default();
        let on = |id: &str| Model {
            id: Some(id.into()),
            ..Default::default()
        };
        m.0.lock().unwrap().insert(a, (here, on("x")));
        m.0.lock().unwrap().insert(b, (there, on("y")));
        m.gone(here);
        assert_eq!((m.view(a), m.view(b)), (None, Some(on("y"))));
        m.closed(b);
        assert_eq!(m.view(b), None);
    }
}
