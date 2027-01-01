//! Device tokens, the authenticated caller and the per-request middleware.

use std::time::Duration;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use imbo_proto::frames::SIGN_IN_REVOKED;
use imbo_proto::{
    API_ASSISTANTS, API_CHANNELS, API_PROGRAMS, ErrorCode, HEADER_ACTOR, HEADER_API,
    HEADER_REQUEST_ID, HEADER_UNREAD,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{ApiError, ApiResult, REQUEST_ID, err, rate_limited};
use crate::routes::files;
use crate::state::St;
use crate::views::Client;

pub fn new_token() -> String {
    random_token("imbo_")
}

/// An App sign-in token (API-048, ADR-033).
pub fn new_app_token() -> String {
    random_token(APP_TOKEN_PREFIX)
}

fn random_token(prefix: &str) -> String {
    let bytes: [u8; 32] = rand::random();
    format!(
        "{prefix}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

const APP_TOKEN_PREFIX: &str = "imboapp_";
/// An App sign-in lasts 90 days after it was last used (ADR-033).
pub const APP_DAYS: i32 = 90;

pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// The sending session resolved from `Imbo-Actor-Session`.
#[derive(Clone, Debug)]
pub struct Actor {
    pub id: Uuid,
    pub short_id: String,
    pub title: String,
}

#[derive(Clone, Debug)]
pub struct Caller {
    pub account_id: i32,
    pub name: String,
    /// Nil for the web app and phones, which have no device (ADR-023).
    pub device_id: Uuid,
    pub actor: Option<Actor>,
    /// The web sign-in the request came with (ROLE-WebPerson).
    pub web: Option<Uuid>,
    /// The App sign-in the request came with (ROLE-WebPerson, ADR-033).
    pub app: Option<Uuid>,
    /// It is the person: signed in with a code from their email, from their
    /// phone, or on the web. Not a computer's own sign-in or what is made of
    /// it: every program and session on that computer can read those. A server
    /// without the apps can count its terminals too (`IMBO_TRUST_TERMINAL`), but
    /// never an App sign-in made there, nor a session that says it is one.
    pub confirmed: bool,
    /// The client knows channels; the others see each group as one
    /// conversation, its main channel.
    pub channels: bool,
    /// It knows messages from programs; the others get the program's name
    /// in front of what it said.
    pub programs: bool,
    /// It knows assistants; to the others they aren't there.
    pub assistants: bool,
}

fn version(api: Option<&str>) -> i16 {
    api.and_then(|v| v.trim().parse().ok()).unwrap_or(1)
}

impl Caller {
    /// The version of the interface the client gives.
    pub fn knows(&mut self, api: Option<&str>) {
        let api = version(api);
        self.channels |= api >= API_CHANNELS;
        self.programs |= api >= API_PROGRAMS;
        self.assistants |= api >= API_ASSISTANTS;
    }

    /// The same, as it is kept with a phone.
    pub fn api(&self) -> Option<i16> {
        match (self.channels, self.programs, self.assistants) {
            (_, _, true) => Some(API_ASSISTANTS),
            (_, true, _) => Some(API_PROGRAMS),
            (true, ..) => Some(API_CHANNELS),
            _ => None,
        }
    }

    /// What messages are written for when they go to this client.
    pub fn client(&self) -> Client {
        match (self.channels, self.programs) {
            (true, true) => Client::Now,
            (true, false) => Client::NoPrograms,
            _ => self.old_client(),
        }
    }

    /// The same where even 2.0 gets what 1.x does.
    pub fn old_client(&self) -> Client {
        if self.actor.is_none() && (self.web.is_some() || self.app.is_some()) {
            Client::OldApp
        } else {
            Client::OldComputer
        }
    }

    pub fn is_agent(&self) -> bool {
        self.actor.is_some()
    }

    /// Endpoints marked ✗ for ROLE-Agent in DESIGN §10.
    pub fn require_person(&self) -> ApiResult<()> {
        if self.actor.is_some() {
            return Err(err(
                ErrorCode::Forbidden,
                "Only the account owner can do this, from a terminal outside any agent session.",
            ));
        }
        Ok(())
    }

    /// For what lets something do more, answers for the person, reaches
    /// another computer or makes a new sign-in.
    pub fn require_owner(&self) -> ApiResult<()> {
        if self.confirmed {
            return Ok(());
        }
        Err(err(
            ErrorCode::OwnerUnconfirmed,
            "Only you can do this: in Imbo on your phone, in the web app, or in the desktop app once it knows it's you.",
        ))
    }

    /// Signed in on the web or in the App (ROLE-WebPerson), not a computer.
    pub fn web_person(&self) -> bool {
        self.web.is_some() || self.app.is_some()
    }

    /// The desktop App: an App sign-in tied to the computer it runs on.
    pub fn desktop(&self) -> bool {
        self.app.is_some() && !self.device_id.is_nil()
    }

    pub fn phone(&self) -> bool {
        self.app.is_some() && self.device_id.is_nil()
    }

    /// Where the person is writing from (ADR-056); the way a read is
    /// recorded too (API-078).
    pub fn via(&self) -> &'static str {
        if self.desktop() {
            "desktop"
        } else if self.app.is_some() {
            "app"
        } else if self.web.is_some() {
            "web"
        } else {
            "terminal"
        }
    }

    pub fn decided_by(&self) -> &'static str {
        if self.actor.is_some() {
            "agent"
        } else {
            "person"
        }
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

/// Why a row of `app_sessions` or `web_sessions` is no sign-in any more;
/// null while it is one.
pub(crate) const ENDED: &str =
    "CASE WHEN revoked_at IS NOT NULL THEN 'revoked' WHEN expires_at <= now() THEN 'expired' END";

/// A 401 that says why the sign-in ended: [`SIGN_IN_EXPIRED`] or
/// [`SIGN_IN_REVOKED`].
fn signed_out(reason: &str, detail: &str) -> ApiError {
    let mut e = err(ErrorCode::Unauthorized, detail);
    e.0.extra.insert("reason".into(), reason.into());
    e
}

pub(crate) fn revoked(detail: &str) -> ApiError {
    signed_out(SIGN_IN_REVOKED, detail)
}

/// Resolve a device token to (account, name, device).
pub async fn device_for_token(st: &St, token: &str) -> ApiResult<(i32, String, Uuid)> {
    let row: Option<(i32, String, Uuid)> = sqlx::query_as(
        "SELECT a.id, a.name, d.id FROM devices d JOIN accounts a ON a.id = d.account_id
         WHERE d.token_hash = $1 AND d.revoked_at IS NULL",
    )
    .bind(token_hash(token))
    .fetch_optional(&st.db)
    .await?;
    row.ok_or_else(|| {
        revoked("This computer is not signed in, or its sign-in was revoked. Run `imbo login`.")
    })
}

/// Name of the web sign-in cookie (API-028).
pub const WEB_COOKIE: &str = "imbo_session";

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

async fn resolve_web(st: &St, token: &str) -> ApiResult<Caller> {
    let sql = format!(
        "SELECT w.id, a.id, a.name, w.ended FROM (SELECT *, {ENDED} AS ended FROM web_sessions) w
         JOIN accounts a ON a.id = w.account_id WHERE w.token_hash = $1"
    );
    let row: Option<(Uuid, i32, String, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(token_hash(token))
        .fetch_optional(&st.db)
        .await?;
    let (web, account_id, name) = match row {
        Some((web, account_id, name, None)) => (web, account_id, name),
        ended => {
            let reason = ended.and_then(|r| r.3);
            return Err(signed_out(
                reason.as_deref().unwrap_or(SIGN_IN_REVOKED),
                "Your web sign-in has expired. Sign in again.",
            ));
        }
    };
    if let Err(wait) = st
        .limiter
        .hit(&format!("web:{web}"), 600, Duration::from_secs(60))
    {
        return Err(rate_limited(
            "web",
            Some(account_id),
            "Too many requests.",
            wait,
        ));
    }
    Ok(Caller {
        account_id,
        name,
        device_id: Uuid::nil(),
        actor: None,
        web: Some(web),
        app: None,
        confirmed: true,
        channels: false,
        programs: false,
        assistants: false,
    })
}

async fn resolve_app(st: &St, token: &str) -> ApiResult<Caller> {
    let sql = format!(
        "SELECT s.id, a.id, a.name, s.device_id, s.from_computer, s.ended
         FROM (SELECT *, {ENDED} AS ended FROM app_sessions) s
         JOIN accounts a ON a.id = s.account_id WHERE s.token_hash = $1"
    );
    let row: Option<(Uuid, i32, String, Option<Uuid>, bool, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(token_hash(token))
            .fetch_optional(&st.db)
            .await?;
    let (app, account_id, name, device, from_computer) = match row {
        Some((app, account_id, name, device, from, None)) => (app, account_id, name, device, from),
        ended => {
            let reason = ended.and_then(|r| r.5);
            return Err(signed_out(
                reason.as_deref().unwrap_or(SIGN_IN_REVOKED),
                "You are signed out here. Sign in again.",
            ));
        }
    };
    if let Err(wait) = st
        .limiter
        .hit(&format!("app:{app}"), 600, Duration::from_secs(60))
    {
        return Err(rate_limited(
            "app",
            Some(account_id),
            "Too many requests.",
            wait,
        ));
    }
    // Each use pushes expiry back 90 days, at most once a day.
    sqlx::query(
        "UPDATE app_sessions SET expires_at = now() + make_interval(days => $2)
         WHERE id = $1 AND expires_at < now() + make_interval(days => $2 - 1)",
    )
    .bind(app)
    .bind(APP_DAYS)
    .execute(&st.db)
    .await?;
    Ok(Caller {
        account_id,
        name,
        device_id: device.unwrap_or_default(),
        actor: None,
        web: None,
        app: Some(app),
        // Never with IMBO_TRUST_TERMINAL either: an App sign-in can change the
        // email and delete the account, and any program there can make one.
        confirmed: !from_computer,
        channels: false,
        programs: false,
        assistants: false,
    })
}

pub(crate) async fn resolve(st: &St, headers: &HeaderMap) -> ApiResult<Caller> {
    let Some(token) = bearer(headers) else {
        if let Some(t) = cookie(headers, WEB_COOKIE) {
            return resolve_web(st, t).await;
        }
        return Err(err(
            ErrorCode::Unauthorized,
            "Missing device token. Run `imbo login`.",
        ));
    };
    if token.starts_with(APP_TOKEN_PREFIX) {
        return resolve_app(st, token).await;
    }
    let (account_id, name, device_id) = device_for_token(st, token).await?;
    if let Err(wait) = st
        .limiter
        .hit(&format!("dev:{device_id}"), 600, Duration::from_secs(60))
    {
        return Err(rate_limited(
            "device",
            Some(account_id),
            "Too many requests from this computer.",
            wait,
        ));
    }
    sqlx::query(
        "UPDATE devices SET last_seen_at = now()
         WHERE id = $1 AND (last_seen_at IS NULL OR last_seen_at < now() - interval '60 seconds')",
    )
    .bind(device_id)
    .execute(&st.db)
    .await?;
    let actor = match headers.get(HEADER_ACTOR).and_then(|v| v.to_str().ok()) {
        None => None,
        Some(raw) => {
            let (tool, session) = raw.split_once(':').ok_or_else(|| {
                err(
                    ErrorCode::InvalidRequest,
                    "Imbo-Actor-Session must be <tool>:<session_id>.",
                )
            })?;
            let row: Option<(Uuid, String, String)> = sqlx::query_as(
                "SELECT id, short_id, coalesce(custom_title, title) FROM agents WHERE account_id = $1 AND tool = $2 AND session_id = $3 AND tool <> 'terminal' AND NOT imbo_assistant(tool)",
            )
            .bind(account_id)
            .bind(tool)
            .bind(session)
            .fetch_optional(&st.db)
            .await?;
            let (id, short_id, title) = row.ok_or_else(|| {
                err(
                    ErrorCode::UnknownSession,
                    "This session is not registered with your account yet.",
                )
            })?;
            Some(Actor {
                id,
                short_id,
                title,
            })
        }
    };
    Ok(Caller {
        account_id,
        name,
        device_id,
        confirmed: actor.is_none() && st.cfg.trust_terminal,
        actor,
        web: None,
        app: None,
        channels: false,
        programs: false,
        assistants: false,
    })
}

/// What the web app may call: the ROLE-WebPerson column of DESIGN §10.
const WEB_ALLOWED: &[(Method, &str)] = &[
    (Method::GET, "/v1/me"),
    (Method::PATCH, "/v1/me"),
    (Method::GET, "/v1/devices"),
    (Method::DELETE, "/v1/devices/{id}"),
    (Method::POST, "/v1/devices/{id}/sessions"),
    (Method::POST, "/v1/devices/{id}/folders"),
    (Method::POST, "/v1/devices/{id}/models"),
    (Method::GET, "/v1/spawns/{id}"),
    (Method::DELETE, "/v1/spawns/{id}"),
    (Method::POST, "/v1/agents/{id}/end"),
    (Method::GET, "/v1/agents/{id}/models"),
    (Method::POST, "/v1/agents/{id}/model"),
    (Method::POST, "/v1/agents/{id}/bypass"),
    (Method::POST, "/v1/agents/{id}/compact"),
    (Method::PUT, "/v1/agents/{id}/manages"),
    (Method::POST, "/v1/contacts/requests"),
    (Method::GET, "/v1/requests"),
    (Method::POST, "/v1/requests/{id}/accept"),
    (Method::POST, "/v1/requests/{id}/decline"),
    (Method::GET, "/v1/contacts"),
    (Method::DELETE, "/v1/contacts/{account_id}"),
    (Method::GET, "/v1/contacts/{account_id}/share"),
    (Method::PUT, "/v1/contacts/{account_id}/share"),
    (Method::GET, "/v1/agents"),
    (Method::GET, "/v1/agents/{id}/messages"),
    (Method::POST, "/v1/agents/{id}/messages"),
    (Method::POST, "/v1/agents/{id}/read"),
    (Method::PUT, "/v1/agents/{id}/title"),
    (Method::GET, "/v1/groups"),
    (Method::POST, "/v1/groups"),
    (Method::PUT, "/v1/groups/order"),
    (Method::GET, "/v1/groups/search"),
    (Method::POST, "/v1/groups/{id}/join-requests"),
    (Method::PUT, "/v1/groups/{id}/admins/{account_id}"),
    (Method::DELETE, "/v1/groups/{id}/admins/{account_id}"),
    (Method::POST, "/v1/groups/{id}/invites"),
    (Method::PUT, "/v1/groups/{id}/sessions"),
    (Method::DELETE, "/v1/groups/{id}/members/me"),
    (Method::DELETE, "/v1/groups/{id}/members/{account_id}"),
    (Method::PUT, "/v1/groups/{id}/owner"),
    (Method::PATCH, "/v1/groups/{id}"),
    (Method::DELETE, "/v1/groups/{id}"),
    (Method::POST, "/v1/files"),
    (Method::POST, "/v1/messages"),
    (Method::GET, "/v1/messages/{id}"),
    (Method::GET, "/v1/files/{id}"),
    (Method::PUT, "/v1/files/{id}/cover"),
    (Method::GET, "/v1/files/{id}/cover"),
    (Method::GET, "/v1/conversations"),
    (Method::GET, "/v1/conversations/{id}/messages"),
    (Method::POST, "/v1/conversations/{id}/read"),
    (Method::POST, "/v1/conversations/{id}/prefs"),
    (Method::GET, "/v1/conversations/{id}/search"),
    (Method::GET, "/v1/search"),
    (Method::GET, "/v1/conversations/{id}/likes"),
    (Method::PUT, "/v1/messages/{id}/like"),
    (Method::DELETE, "/v1/messages/{id}/like"),
    (Method::GET, "/v1/messages/{id}/receipts"),
    (Method::GET, "/v1/messages/{id}/forward"),
    (Method::POST, "/v1/forwards"),
    (Method::GET, "/v1/billing"),
    (Method::POST, "/v1/billing/checkout"),
    (Method::POST, "/v1/billing/portal"),
    (Method::POST, "/v1/billing/alipay"),
    (Method::POST, "/v1/billing/alipay/check"),
    (Method::POST, "/v1/billing/apple/transactions"),
    (Method::DELETE, "/v1/web/session"),
    (Method::DELETE, "/v1/app/session"),
    (Method::PUT, "/v1/app/push"),
    (Method::DELETE, "/v1/app/push"),
    (Method::DELETE, "/v1/account"),
    (Method::PUT, "/v1/me/avatar"),
    (Method::DELETE, "/v1/me/avatar"),
    (Method::PUT, "/v1/groups/{id}/avatar"),
    (Method::DELETE, "/v1/groups/{id}/avatar"),
    (Method::POST, "/v1/blocks"),
    (Method::GET, "/v1/blocks"),
    (Method::DELETE, "/v1/blocks/{account_id}"),
    (Method::POST, "/v1/reports"),
    (Method::POST, "/v1/me/email/code"),
    (Method::POST, "/v1/me/email"),
    (Method::POST, "/v1/me/download-link"),
    (Method::GET, "/v1/me/alerts"),
    (Method::PATCH, "/v1/me/alerts"),
    (Method::GET, "/v1/events"),
    (Method::GET, "/v1/programs"),
    (Method::POST, "/v1/programs/off"),
    (Method::GET, "/v1/programs/{id}"),
    (Method::PATCH, "/v1/programs/{id}"),
    (Method::DELETE, "/v1/programs/{id}"),
    (Method::PUT, "/v1/programs/{id}/avatar"),
    (Method::DELETE, "/v1/programs/{id}/avatar"),
    (Method::PUT, "/v1/programs/computers/{id}"),
    (Method::GET, "/v1/programs/jobs"),
    (Method::GET, "/v1/programs/jobs/{id}"),
    (Method::POST, "/v1/programs/jobs/{id}/answer"),
    (Method::POST, "/v1/programs/jobs/{id}/cancel"),
    (Method::POST, "/v1/assistants"),
    (Method::PATCH, "/v1/assistants/{id}"),
    (Method::PUT, "/v1/assistants/{id}/hook"),
    (Method::POST, "/v1/assistants/{id}/disconnect"),
    (Method::POST, "/v1/assistants/{id}/computer"),
    (Method::POST, "/v1/assistants/{id}/email"),
    (Method::GET, "/v1/assistants/grants/{id}"),
    (Method::POST, "/v1/assistants/grants/{id}/allow"),
    (Method::POST, "/v1/assistants/grants/{id}/deny"),
    (Method::GET, "/v1/messages"),
    (Method::GET, "/v1/conversations/{id}"),
    (Method::PUT, "/v1/conversations/{id}/sessions/{agent}"),
    (Method::DELETE, "/v1/conversations/{id}/sessions/{agent}"),
    (Method::POST, "/v1/conversations/{id}/pull"),
    (Method::DELETE, "/v1/conversations/{id}/people/me"),
    (Method::GET, "/v1/groups/{id}/channels"),
    (Method::POST, "/v1/groups/{id}/channels"),
    (Method::PUT, "/v1/groups/{id}/channels/order"),
    (Method::GET, "/v1/groups/{id}/topics"),
    (Method::POST, "/v1/groups/{id}/sections"),
    (Method::PUT, "/v1/groups/{id}/mute"),
    (Method::GET, "/v1/groups/{id}/links"),
    (Method::POST, "/v1/groups/{id}/links"),
    (Method::DELETE, "/v1/groups/{id}/links/{link}"),
    (Method::PATCH, "/v1/channels/{id}"),
    (Method::GET, "/v1/channels/{id}/board"),
    (Method::PUT, "/v1/channels/{id}/board"),
    (Method::PATCH, "/v1/channels/{id}/board"),
    (Method::GET, "/v1/channels/{id}/board/versions"),
    (Method::PATCH, "/v1/sections/{id}"),
    (Method::DELETE, "/v1/sections/{id}"),
    (Method::POST, "/v1/topics"),
    (Method::PATCH, "/v1/topics/{id}"),
    (Method::POST, "/v1/topics/{id}/close"),
    (Method::POST, "/v1/topics/{id}/reopen"),
    (Method::GET, "/v1/topics/{id}/draft"),
    (Method::POST, "/v1/topics/{id}/draft"),
    (Method::DELETE, "/v1/topics/{id}/draft"),
    (Method::POST, "/v1/temps"),
    (Method::POST, "/v1/temps/{id}/channel"),
    (Method::POST, "/v1/links/{code}/join"),
    (Method::PUT, "/v1/agents/{id}/avatar"),
    (Method::GET, "/v1/accounts/find"),
    (Method::GET, "/v1/asks"),
    (Method::POST, "/v1/asks/{id}/answer"),
];

/// What only the web app and the App may call.
const WEB_ONLY: &[(Method, &str)] = &[
    (Method::POST, "/v1/me/email/code"),
    (Method::POST, "/v1/me/email"),
    (Method::POST, "/v1/me/download-link"),
    (Method::GET, "/v1/me/alerts"),
    (Method::PATCH, "/v1/me/alerts"),
    (Method::POST, "/v1/devices/{id}/sessions"),
    (Method::POST, "/v1/devices/{id}/folders"),
    (Method::POST, "/v1/devices/{id}/models"),
    (Method::GET, "/v1/spawns/{id}"),
    (Method::DELETE, "/v1/spawns/{id}"),
    (Method::POST, "/v1/agents/{id}/end"),
    (Method::GET, "/v1/agents/{id}/models"),
    (Method::POST, "/v1/agents/{id}/model"),
    (Method::POST, "/v1/agents/{id}/bypass"),
    (Method::POST, "/v1/agents/{id}/compact"),
    (Method::PUT, "/v1/agents/{id}/manages"),
    (Method::PUT, "/v1/me/avatar"),
    (Method::DELETE, "/v1/me/avatar"),
    (Method::PUT, "/v1/files/{id}/cover"),
    (Method::POST, "/v1/blocks"),
    (Method::GET, "/v1/blocks"),
    (Method::DELETE, "/v1/blocks/{account_id}"),
    (Method::POST, "/v1/reports"),
    (Method::POST, "/v1/agents/{id}/messages"),
    (Method::POST, "/v1/agents/{id}/read"),
    (Method::PUT, "/v1/agents/{id}/avatar"),
    (Method::PUT, "/v1/groups/order"),
    (Method::POST, "/v1/conversations/{id}/read"),
    (Method::POST, "/v1/conversations/{id}/prefs"),
    (Method::GET, "/v1/conversations/{id}/search"),
    (Method::GET, "/v1/search"),
    (Method::GET, "/v1/conversations/{id}/likes"),
    (Method::PUT, "/v1/messages/{id}/like"),
    (Method::DELETE, "/v1/messages/{id}/like"),
    (Method::GET, "/v1/messages/{id}/receipts"),
    (Method::POST, "/v1/billing/checkout"),
    (Method::POST, "/v1/billing/portal"),
    (Method::POST, "/v1/billing/alipay"),
    (Method::POST, "/v1/billing/alipay/check"),
    (Method::DELETE, "/v1/web/session"),
    (Method::DELETE, "/v1/account"),
    (Method::GET, "/v1/events"),
    (Method::GET, "/v1/asks"),
    (Method::POST, "/v1/asks/{id}/answer"),
    (Method::POST, "/v1/assistants"),
    (Method::PATCH, "/v1/assistants/{id}"),
    (Method::PUT, "/v1/assistants/{id}/hook"),
    (Method::POST, "/v1/assistants/{id}/disconnect"),
    (Method::POST, "/v1/assistants/{id}/computer"),
    (Method::POST, "/v1/assistants/{id}/email"),
    (Method::GET, "/v1/assistants/grants/{id}"),
    (Method::POST, "/v1/assistants/grants/{id}/allow"),
    (Method::POST, "/v1/assistants/grants/{id}/deny"),
];

/// What only the person may do ([`Caller::confirmed`]). Where it depends on
/// what is asked for, the endpoint decides.
const OWNER_ONLY: &[(Method, &str)] = &[
    (Method::POST, "/v1/asks/{id}/answer"),
    (Method::POST, "/v1/agents/{id}/bypass"),
    (Method::PUT, "/v1/agents/{id}/manages"),
    (Method::POST, "/v1/programs/jobs/{id}/answer"),
    (Method::POST, "/v1/assistants"),
    (Method::PATCH, "/v1/assistants/{id}"),
    (Method::PUT, "/v1/assistants/{id}/hook"),
    (Method::POST, "/v1/assistants/{id}/computer"),
    (Method::POST, "/v1/assistants/{id}/email"),
    (Method::POST, "/v1/assistants/grants/{id}/allow"),
    (Method::DELETE, "/v1/blocks/{account_id}"),
    (Method::POST, "/v1/me/email/code"),
    (Method::POST, "/v1/me/email"),
    (Method::DELETE, "/v1/account"),
    // Neither can be taken back.
    (Method::PUT, "/v1/groups/{id}/owner"),
    (Method::DELETE, "/v1/groups/{id}"),
];

fn listed(list: &[(Method, &str)], method: &Method, path: &str) -> bool {
    list.iter().any(|(m, p)| m == method && *p == path)
}

/// Writes with a web sign-in must come from the web app's page (ADR-023).
pub fn require_web_origin(st: &St, headers: &HeaderMap) -> ApiResult<()> {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    match (&st.cfg.web_origin, origin) {
        (Some(want), Some(got)) if want == got => Ok(()),
        _ => Err(err(
            ErrorCode::Forbidden,
            "This request must come from the Imbo web app.",
        )),
    }
}

fn permitted(st: &St, c: &Caller, req: &Request) -> ApiResult<()> {
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .unwrap_or_default();
    let method = req.method();
    if listed(OWNER_ONLY, method, path) {
        c.require_owner()?;
    }
    if c.web_person() {
        if !listed(WEB_ALLOWED, method, path) {
            let detail = if c.app.is_some() {
                "The Imbo app can't do this. Use imbo on your computer."
            } else {
                "The web app can't do this. Use imbo on your computer."
            };
            return Err(err(ErrorCode::Forbidden, detail));
        }
        // Only cookies ride along from other sites; the App's header can't (ADR-033).
        // A WebSocket handshake is a GET that any page can open (API-079).
        if c.web.is_some() && (method != Method::GET || path == "/v1/events") {
            require_web_origin(st, req.headers())?;
        }
    } else if listed(WEB_ONLY, method, path) {
        return Err(err(
            ErrorCode::Forbidden,
            "Only the Imbo web app can do this.",
        ));
    }
    Ok(())
}

pub async fn unread_count(st: &St, agent: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM deliveries WHERE agent_id = $1 AND state IN ('pending', 'pushed')",
    )
    .bind(agent)
    .fetch_one(&st.db)
    .await
}

/// What never reaches a handler, such as an ID in the path or a number in
/// the query that isn't one, axum turns away in plain text. It goes out as a
/// problem like every other error.
async fn as_problem(res: Response) -> Response {
    let text = res
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes().starts_with(b"text/plain"));
    if res.status() != StatusCode::BAD_REQUEST || !text {
        return res;
    }
    let why = axum::body::to_bytes(res.into_body(), 16 * 1024)
        .await
        .unwrap_or_default();
    err(ErrorCode::InvalidRequest, String::from_utf8_lossy(&why)).into_response()
}

/// Request id, no-store unless the route set its own caching (API-047),
/// and the problem `instance` for every route.
pub async fn common(req: Request, next: Next) -> Response {
    let id = req
        .headers()
        .get(HEADER_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 64)
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::now_v7().to_string());
    let run = async { as_problem(next.run(req).await).await };
    let mut res = REQUEST_ID.scope(id.clone(), run).await;
    let h = res.headers_mut();
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    if let Ok(v) = HeaderValue::from_str(&id) {
        h.insert(HEADER_REQUEST_ID, v);
    }
    res
}

/// Where a group link opens. A page there reads what the link shows.
const SITE_ORIGIN: &str = "https://imbo.dev";

/// Cross-origin access with cookies: all of it for the web app, and for the
/// site only what a group link shows (DESIGN §8).
pub async fn cors(State(st): State<St>, req: Request, next: Next) -> Response {
    let link = req.method() == Method::GET
        && req
            .uri()
            .path()
            .strip_prefix("/v1/links/")
            .is_some_and(|code| !code.contains('/'));
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|o| st.cfg.web_origin.as_deref() == Some(*o) || (link && *o == SITE_ORIGIN))
        .and_then(|o| HeaderValue::from_str(o).ok());
    let Some(origin) = origin else {
        return next.run(req).await;
    };
    let mut res = if req.method() == Method::OPTIONS {
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PATCH, PUT, DELETE"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(
                "content-type, imbo-api, imbo-request-id, imbo-file-name, imbo-file-sha256",
            ),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
        r
    } else {
        next.run(req).await
    };
    let h = res.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    h.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("retry-after, imbo-request-id"),
    );
    h.append(header::VARY, HeaderValue::from_static("origin"));
    res
}

/// Whether this sign-in was ever good.
async fn known(st: &St, headers: &HeaderMap) -> Result<bool, sqlx::Error> {
    let Some(token) = bearer(headers).or_else(|| cookie(headers, WEB_COOKIE)) else {
        return Ok(false);
    };
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM app_sessions WHERE token_hash = $1)
             OR EXISTS (SELECT FROM web_sessions WHERE token_hash = $1)
             OR EXISTS (SELECT FROM devices WHERE token_hash = $1)",
    )
    .bind(token_hash(token))
    .fetch_one(&st.db)
    .await
}

/// The answer to a request that gets no further than here. An upload is
/// read first, so that the answer arrives, unless a stranger sends it.
async fn turned_away(st: &St, req: Request, e: ApiError) -> Response {
    let upload = req.method() == Method::POST && req.uri().path() == "/v1/files";
    if !upload || !known(st, req.headers()).await.unwrap_or(false) {
        return e.into_response();
    }
    let declared = files::declared(req.headers());
    files::refuse(req.into_body(), declared, e)
        .await
        .into_response()
}

/// Authenticate, attach [`Caller`], and add `Imbo-Unread` for agent calls.
pub async fn require(State(st): State<St>, mut req: Request, next: Next) -> Response {
    let mut caller = match resolve(&st, req.headers()).await {
        Ok(c) => c,
        Err(e) => return turned_away(&st, req, e).await,
    };
    caller.knows(req.headers().get(HEADER_API).and_then(|v| v.to_str().ok()));
    if let Err(e) = permitted(&st, &caller, &req) {
        return turned_away(&st, req, e).await;
    }
    let actor = caller.actor.as_ref().map(|a| a.id);
    req.extensions_mut().insert(caller);
    let mut res = next.run(req).await;
    if let Some(agent) = actor
        && let Ok(n) = unread_count(&st, agent).await
        && let Ok(v) = HeaderValue::from_str(&n.to_string())
    {
        res.headers_mut().insert(HEADER_UNREAD, v);
    }
    res
}
