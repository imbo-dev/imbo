//! What a computer is asked while its owner waits: which folders it has
//! (FLOW-FOLDERS), and to end a session (FLOW-END). Answers go straight
//! through and are kept nowhere.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::{Extension, Json};
use imbo_proto::api::{EndResponse, FolderLook, FoldersResponse};
use imbo_proto::frames::ServerFrame;
use imbo_proto::{ErrorCode, Problem};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiResult, err};
use crate::routes::Body;
use crate::state::St;

/// Looking through folders takes a few seconds; closing a session up to 15.
const ANSWER: Duration = Duration::from_secs(20);

pub enum Answer {
    Folders(Result<FoldersResponse, Problem>),
    Ended(EndResponse),
}

struct Call {
    device: Uuid,
    tx: oneshot::Sender<Answer>,
}

#[derive(Default)]
pub struct Calls(Mutex<HashMap<Uuid, Call>>);

impl Calls {
    pub fn answer(&self, device: Uuid, id: Uuid, answer: Answer) {
        let mut map = self.0.lock().unwrap();
        if map.get(&id).is_some_and(|c| c.device == device)
            && let Some(c) = map.remove(&id)
        {
            let _ = c.tx.send(answer);
        }
    }

    /// The computer's connection is gone, and its answers with it.
    pub fn gone(&self, device: Uuid) {
        self.0.lock().unwrap().retain(|_, c| c.device != device);
    }
}

/// `None` when the computer is away or says nothing.
async fn ask(st: &St, device: Uuid, frame: impl FnOnce(Uuid) -> ServerFrame) -> Option<Answer> {
    let (id, (tx, rx)) = (Uuid::now_v7(), oneshot::channel());
    {
        let mut map = st.calls.0.lock().unwrap();
        // Those whose owner stopped waiting.
        map.retain(|_, c| !c.tx.is_closed());
        map.insert(id, Call { device, tx });
    }
    if !st.hub.send(device, frame(id)) {
        return None;
    }
    tokio::time::timeout(ANSWER, rx).await.ok()?.ok()
}

/// One of my computers, by the ID in the address. From another computer only
/// the person themselves reaches it.
pub async fn computer(st: &St, c: &Caller, raw: &str) -> ApiResult<(Uuid, String)> {
    let not_found = || err(ErrorCode::NotFound, "No such computer.");
    let device = Uuid::parse_str(raw).map_err(|_| not_found())?;
    let name: String = sqlx::query_scalar(
        "SELECT name FROM devices WHERE id = $1 AND account_id = $2 AND revoked_at IS NULL",
    )
    .bind(device)
    .bind(c.account_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(not_found)?;
    if device != c.device_id {
        c.require_owner()?;
    }
    if !st.hub.connected(device) {
        return Err(err(ErrorCode::Unavailable, format!("{name} is offline.")));
    }
    Ok((device, name))
}

/// `POST /v1/devices/{id}/folders`. A path never goes into an address,
/// which ends up in logs.
pub async fn folders(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(look): Body<FolderLook>,
) -> ApiResult<Json<FoldersResponse>> {
    let (device, name) = computer(&st, &c, &id).await?;
    if st.hub.spawn(device).is_empty() {
        return Err(crate::spawn::off(&name));
    }
    match ask(&st, device, |call_id| ServerFrame::Folders {
        call_id,
        look,
    })
    .await
    {
        Some(Answer::Folders(Ok(found))) => Ok(Json(found)),
        Some(Answer::Folders(Err(p))) => {
            let code = p.code().unwrap_or(ErrorCode::Unavailable);
            Err(err(code, p.detail).with("reason", p.extra.get("reason")))
        }
        _ => Err(err(
            ErrorCode::Unavailable,
            format!("{name} didn't answer."),
        )),
    }
}

/// `POST /v1/agents/{id}/end`. A session that is closed already counts as
/// ended, if its computer is there to say so.
pub async fn end(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<EndResponse>> {
    let not_found = || err(ErrorCode::NotFound, "No such session.");
    let agent = Uuid::parse_str(&id).map_err(|_| not_found())?;
    let row: Option<(Option<Uuid>, String, String, bool)> = sqlx::query_as(
        "SELECT device_id, tool, session_id, online FROM agents
         WHERE id = $1 AND account_id = $2 AND tool <> 'terminal'",
    )
    .bind(agent)
    .bind(c.account_id)
    .fetch_optional(&st.db)
    .await?;
    let (device, tool, session_id, online) = row.ok_or_else(not_found)?;
    if device != Some(c.device_id) {
        c.require_owner()?;
    }
    let no = |reason: &str| EndResponse {
        reason: Some(reason.into()),
        ..Default::default()
    };
    let how = match device.filter(|d| st.hub.connected(*d)) {
        None => no("offline"),
        Some(_) if !online => EndResponse {
            ended: true,
            ..Default::default()
        },
        Some(device) => {
            let frame = |call_id| ServerFrame::End {
                call_id,
                tool,
                session_id,
            };
            match ask(&st, device, frame).await {
                Some(Answer::Ended(how)) => how,
                _ => no("silent"),
            }
        }
    };
    tracing::info!(%agent, ended = how.ended, reason = how.reason.as_deref(), "end");
    Ok(Json(how))
}
