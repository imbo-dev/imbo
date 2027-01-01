//! What a computer is asked while its owner waits: which folders it has
//! (FLOW-FOLDERS), to end a session (FLOW-END), what one runs on
//! (FLOW-MODEL), and the rest in `controls`. Answers go straight through and are kept nowhere.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::{Extension, Json};
use imbo_proto::api::{
    DoneResponse, EndResponse, FolderLook, FoldersResponse, ModelResponse, ModelsResponse,
};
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
    Offers(Result<ModelsResponse, Problem>),
    ModelSet(ModelResponse),
    Did(DoneResponse),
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
pub async fn ask(st: &St, device: Uuid, frame: impl FnOnce(Uuid) -> ServerFrame) -> Option<Answer> {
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

/// Which of `keys`, a tool and a session ID each, are open on the caller's
/// computer.
pub async fn open_there<'a>(
    st: &St,
    caller: &Caller,
    keys: impl Iterator<Item = (&'a str, &'a str)>,
) -> sqlx::Result<HashMap<(String, String), Uuid>> {
    let (tools, sessions): (Vec<&str>, Vec<&str>) = keys.unzip();
    let open: Vec<(String, String, Uuid)> = sqlx::query_as(
        "SELECT tool, session_id, id FROM agents
         WHERE account_id = $1 AND device_id = $2 AND online
           AND (tool, session_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))",
    )
    .bind(caller.account_id)
    .bind(caller.device_id)
    .bind(&tools)
    .bind(&sessions)
    .fetch_all(&st.db)
    .await?;
    Ok(open.into_iter().map(|(t, s, id)| ((t, s), id)).collect())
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
        let away = err(ErrorCode::Unavailable, format!("{name} is offline."));
        return Err(away.with("reason", "offline"));
    }
    Ok((device, name))
}

/// One of my sessions, by the ID in the address. From another computer only
/// the person themselves reaches it.
#[derive(sqlx::FromRow)]
pub struct Session {
    pub id: Uuid,
    device_id: Option<Uuid>,
    pub tool: String,
    pub session_id: String,
    pub online: bool,
}

impl Session {
    pub async fn of(st: &St, c: &Caller, raw: &str) -> ApiResult<Self> {
        let not_found = || err(ErrorCode::NotFound, "No such session.");
        let s: Session = sqlx::query_as(
            "SELECT id, device_id, tool, session_id, online FROM agents
             WHERE id = $1 AND account_id = $2 AND tool <> 'terminal' AND NOT imbo_assistant(tool)",
        )
        .bind(Uuid::parse_str(raw).map_err(|_| not_found())?)
        .bind(c.account_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(not_found)?;
        if s.device_id != Some(c.device_id) {
            c.require_owner()?;
        }
        Ok(s)
    }

    /// Its computer, while that is there.
    pub fn computer(&self, st: &St) -> Option<Uuid> {
        self.device_id.filter(|d| st.hub.connected(*d))
    }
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
    let s = Session::of(&st, &c, &id).await?;
    let no = |reason: &str| EndResponse {
        reason: Some(reason.into()),
        ..Default::default()
    };
    let how = match s.computer(&st) {
        None => no("offline"),
        Some(_) if !s.online => EndResponse {
            ended: true,
            ..Default::default()
        },
        Some(device) => {
            let frame = |call_id| ServerFrame::End {
                call_id,
                tool: s.tool,
                session_id: s.session_id,
            };
            match ask(&st, device, frame).await {
                Some(Answer::Ended(how)) => how,
                _ => no("silent"),
            }
        }
    };
    tracing::info!(agent = %s.id, ended = how.ended, reason = how.reason.as_deref(), "end");
    Ok(Json(how))
}
