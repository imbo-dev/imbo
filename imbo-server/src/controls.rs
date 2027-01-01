//! What I do to one of my open sessions from the App, the web or the desktop
//! App, besides picking its model: have it stop asking first (FLOW-BYPASS)
//! and compact its context (FLOW-COMPACT). What can be done is never stored:
//! a computer tells it all again when it connects.

use std::collections::HashMap;
use std::sync::Mutex;

use axum::extract::{Path, State};
use axum::{Extension, Json};
use imbo_proto::api::{Controls, DoneResponse, OnRequest};
use imbo_proto::frames::{ControlsItem, ServerFrame};
use uuid::Uuid;

use crate::auth::Caller;
use crate::calls::{self, Answer, Session};
use crate::error::ApiResult;
use crate::routes::Body;
use crate::state::St;

/// By session, with the computer that said so.
#[derive(Default)]
pub struct AllControls(Mutex<HashMap<Uuid, (Uuid, Controls)>>);

impl AllControls {
    pub fn view(&self, agent: Uuid) -> Controls {
        let map = self.0.lock().unwrap();
        map.get(&agent).map(|(_, c)| c.clone()).unwrap_or_default()
    }

    pub fn closed(&self, agent: Uuid) {
        self.0.lock().unwrap().remove(&agent);
    }

    /// The computer went away, or begins to tell again.
    pub fn gone(&self, device: Uuid) {
        self.0.lock().unwrap().retain(|_, (d, _)| *d != device);
    }
}

pub async fn told(st: &St, caller: &Caller, items: Vec<ControlsItem>) -> sqlx::Result<()> {
    let keys = items.iter().map(|i| (&*i.tool, &*i.session_id));
    let known = calls::open_there(st, caller, keys).await?;
    for i in items {
        let Some(agent) = known.get(&(i.tool, i.session_id)) else {
            continue;
        };
        let told = (caller.device_id, i.controls.clone());
        st.controls.0.lock().unwrap().insert(*agent, told);
        st.events.controls(caller.account_id, *agent, &i.controls);
    }
    Ok(())
}

/// `POST /v1/agents/{id}/bypass`. It lets a session do more, so only the
/// person themselves may, on the session's own computer too (auth::OWNER_ONLY).
pub async fn bypass(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<OnRequest>,
) -> ApiResult<Json<DoneResponse>> {
    let s = Session::of(&st, &c, &id).await?;
    let (agent, on) = (s.id, req.on);
    let can = st.controls.view(agent).bypass.is_some();
    let how = ask(&st, s, can, |call_id, tool, session_id| {
        ServerFrame::SetBypass {
            call_id,
            tool,
            session_id,
            on,
        }
    });
    let how = how.await;
    tracing::info!(%agent, on, done = how.done, reason = how.reason.as_deref(), "bypass");
    Ok(Json(how))
}

/// `POST /v1/agents/{id}/compact`.
pub async fn compact(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<DoneResponse>> {
    let s = Session::of(&st, &c, &id).await?;
    let agent = s.id;
    let can = st.controls.view(agent).compacts;
    let how = ask(&st, s, can, |call_id, tool, session_id| {
        ServerFrame::Compact {
            call_id,
            tool,
            session_id,
        }
    });
    let how = how.await;
    tracing::info!(%agent, done = how.done, reason = how.reason.as_deref(), "compact");
    Ok(Json(how))
}

/// A computer that never said it `can` may be too old to know the frame.
async fn ask(
    st: &St,
    s: Session,
    can: bool,
    frame: impl FnOnce(Uuid, String, String) -> ServerFrame,
) -> DoneResponse {
    let device = match s.computer(st) {
        None => return DoneResponse::no("offline", None),
        Some(_) if !s.online => return DoneResponse::no("closed", None),
        Some(_) if !can => return DoneResponse::no("by_hand", None),
        Some(device) => device,
    };
    let frame = |call_id| frame(call_id, s.tool, s.session_id);
    match calls::ask(st, device, frame).await {
        Some(Answer::Did(how)) => how,
        _ => DoneResponse::no("silent", None),
    }
}
