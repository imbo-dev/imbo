//! API-099 forward what I picked to several conversations at once, API-100
//! all of what a message forwards (FLOW-FORWARD).

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use imbo_proto::api::{ForwardResponse, Forwarded, ForwardedResponse, SendResponse};
use imbo_proto::{
    ErrorCode, MAX_BODY_CHARS, MAX_FORWARD_CHARS, MAX_FORWARD_MESSAGES, MAX_FORWARD_TO,
};
use serde::Deserialize;
use tracing::info;

use super::Body;
use super::messages::{self, Draft, existing_result};
use crate::auth::Caller;
use crate::error::{ApiResult, err};
use crate::forwards::{self, Part};
use crate::state::St;

#[derive(Deserialize)]
pub struct ForwardIn {
    #[serde(default)]
    messages: Vec<i64>,
    /// What I add to it, the only words of the message that are mine.
    body: Option<String>,
    #[serde(default)]
    to: Vec<Place>,
    enc: Option<serde_json::Value>,
}

/// One conversation: as `to` of API-015, or a session of mine as API-043
/// takes it.
#[derive(Deserialize)]
struct Place {
    to: Option<String>,
    session: Option<String>,
    #[serde(default)]
    client_msg_id: String,
}

fn check(req: &ForwardIn) -> ApiResult<()> {
    messages::refuse_encrypted(&req.enc)?;
    let bad = |detail: String| Err(err(ErrorCode::InvalidRequest, detail));
    if req.messages.is_empty() || req.messages.len() > MAX_FORWARD_MESSAGES {
        return bad(format!(
            "messages must be 1 to {MAX_FORWARD_MESSAGES} message numbers."
        ));
    }
    if req.to.is_empty() || req.to.len() > MAX_FORWARD_TO {
        return bad(format!("to must be 1 to {MAX_FORWARD_TO} conversations."));
    }
    if req.to.iter().any(|p| p.to.is_some() == p.session.is_some()) {
        return bad("Each of to has either to or session.".into());
    }
    if req.body.as_ref().map_or(0, |b| b.chars().count()) > MAX_BODY_CHARS {
        return Err(err(
            ErrorCode::BodyInvalid,
            format!("What you add can be at most {MAX_BODY_CHARS} characters."),
        ));
    }
    for (n, p) in req.to.iter().enumerate() {
        messages::check_client_id(&p.client_msg_id)?;
        if req.to[..n]
            .iter()
            .any(|o| o.client_msg_id == p.client_msg_id)
        {
            return bad("Each of to needs a client_msg_id of its own.".into());
        }
    }
    Ok(())
}

pub async fn forward(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(mut req): Body<ForwardIn>,
) -> ApiResult<Json<ForwardedResponse>> {
    c.require_person()?;
    req.messages.sort_unstable();
    req.messages.dedup();
    check(&req)?;
    let mut done: Vec<Option<ApiResult<SendResponse>>> = vec![];
    for p in &req.to {
        done.push(existing_result(&st, &c, &p.client_msg_id).await?.map(Ok));
    }
    if done.iter().any(Option::is_none) {
        crate::billing::require_active(&st, c.account_id, "API-099").await?;
        let mut tx = st.db.begin().await?;
        let card = forwards::copy(&mut tx, c.account_id, c.channels, &req.messages).await?;
        tx.commit().await?;
        for (p, done) in req.to.iter().zip(&mut done) {
            if done.is_some() {
                continue;
            }
            let draft = Draft {
                body: req.body.clone().unwrap_or_default(),
                client_msg_id: p.client_msg_id.clone(),
                files: vec![],
                quote: None,
                mentions: None,
                closes: None,
                program: None,
                bot: None,
                quiet: false,
                job: false,
                forward: Some(card),
            };
            *done = Some(match (&p.to, &p.session) {
                (Some(to), _) => messages::send_to(&st, &c, to, None, &draft).await,
                (_, session) => {
                    let session = session.as_deref().unwrap_or_default();
                    messages::send_to_mine(&st, &c, session, &draft).await
                }
            });
        }
        // Gone at once when it went nowhere.
        forwards::sweep(&st.db, Some(card)).await?;
    }
    let results: Vec<Forwarded> = req
        .to
        .into_iter()
        .zip(done.into_iter().flatten())
        .map(|(p, done)| {
            let (sent, error) = match done {
                Ok(sent) => (Some(sent), None),
                Err(e) => (None, Some(e.0)),
            };
            Forwarded {
                client_msg_id: p.client_msg_id,
                sent,
                error,
            }
        })
        .collect();
    info!(
        event = "forwarded",
        account_id = c.account_id,
        messages = req.messages.len(),
        conversations = results.len(),
        failed = results.iter().filter(|r| r.error.is_some()).count(),
        "forwarded"
    );
    Ok(Json(ForwardedResponse { results }))
}

#[derive(Deserialize)]
pub struct AtQuery {
    /// `3.1`: what the first item of what the third item forwards does.
    at: Option<String>,
}

pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Query(q): Query<AtQuery>,
) -> ApiResult<Json<ForwardResponse>> {
    messages::check_visible(&st, &c, id).await?;
    let at = q.at.unwrap_or_default();
    let at: Vec<i16> = at
        .split('.')
        .filter(|_| !at.is_empty())
        .map(|n| n.parse().ok().filter(|n| *n > 0))
        .collect::<Option<_>>()
        .ok_or_else(|| {
            err(
                ErrorCode::InvalidRequest,
                "at is the items to go into, such as 3 or 3.1.",
            )
        })?;
    let nothing = || {
        err(
            ErrorCode::NotFound,
            "There is no forwarded chat at that place.",
        )
    };
    let card = forwards::inside(&st.db, id, &at)
        .await?
        .ok_or_else(nothing)?;
    let forward = forwards::cards(
        &mut *st.db.acquire().await?,
        &st.cfg,
        &[card],
        c.account_id,
        Part::All(MAX_FORWARD_CHARS),
    )
    .await?
    .remove(&card)
    .ok_or_else(nothing)?;
    Ok(Json(ForwardResponse { forward }))
}
