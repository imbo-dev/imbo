//! Signing in to `/mcp/{kind}`: OAuth 2.1 as MCP asks for it. The assistant's
//! host registers itself, sends the person here with a request, gets a code
//! once they allow it on the web app's page, and changes that for tokens.
//! Only public clients, so PKCE with S256 is a must.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::extract::{ConnectInfo, Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Extension, Json};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use imbo_proto::ErrorCode;
use imbo_proto::api::{AgentRef, GrantAnswer, GrantView};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use tracing::info;
use uuid::Uuid;

use super::{Kind, Told, at_host, begun_or_new, hears, one, wake};
use crate::auth::{Actor, Caller, token_hash};
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::routes::auth::client_ip;
use crate::state::St;
use crate::views;

const SCOPE: &str = "messages";
/// How long the person has to allow a request, and its host to fetch the
/// tokens after that.
const GRANT: &str = "interval '30 minutes'";
const CODE: &str = "interval '5 minutes'";
const ACCESS_SECS: i64 = 3600;
/// A refresh token that was used is good for this long still.
const AGAIN: &str = "interval '2 minutes'";
/// Tokens nobody renewed go after this.
const IDLE: &str = "interval '90 days'";
const HOUR: Duration = Duration::from_secs(3600);
/// Redirect addresses one client may register.
const MAX_REDIRECTS: usize = 10;

/// Anyone can ask here, signed in or not: at most `max` an hour from one
/// address, or from one network with IPv6, where everyone has many.
fn limited(
    st: &St,
    headers: &HeaderMap,
    peer: SocketAddr,
    what: &'static str,
    max: usize,
) -> ApiResult<()> {
    let ip = client_ip(headers, peer);
    let from = match ip.parse() {
        Ok(IpAddr::V6(v6)) => format!("{:x?}", &v6.segments()[..4]),
        _ => ip,
    };
    st.limiter
        .hit(&format!("{what}:{from}"), max, HOUR)
        .map_err(|wait| rate_limited(what, None, "Too many requests.", wait))
}

fn random() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

/// An error the way OAuth writes them.
fn refused(error: &str, why: impl Into<String>) -> Response {
    let why: String = why.into().chars().take(200).collect();
    info!(event = "oauth_refused", error, why, "assistant");
    let body = json!({ "error": error, "error_description": why });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

/// `/.well-known/oauth-protected-resource/mcp/{kind}` (RFC 9728).
pub async fn resource(State(st): State<St>, Path(kind): Path<String>) -> ApiResult<Json<Value>> {
    let address = Kind::at(&kind)?.address(&st);
    Ok(Json(json!({
        "resource": address,
        "authorization_servers": [address],
        "scopes_supported": [SCOPE],
        "bearer_methods_supported": ["header"],
        "resource_name": "Imbo",
    })))
}

/// `/.well-known/oauth-authorization-server/mcp/{kind}` (RFC 8414).
pub async fn server(State(st): State<St>, Path(kind): Path<String>) -> ApiResult<Json<Value>> {
    let address = Kind::at(&kind)?.address(&st);
    Ok(Json(json!({
        "issuer": address,
        "authorization_endpoint": format!("{address}/authorize"),
        "token_endpoint": format!("{address}/token"),
        "registration_endpoint": format!("{address}/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [SCOPE],
    })))
}

#[derive(Deserialize)]
pub struct RegisterIn {
    #[serde(default)]
    redirect_uris: Vec<String>,
    client_name: Option<String>,
}

/// `POST /mcp/{kind}/register` (RFC 7591).
pub async fn register(
    State(st): State<St>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Json(req): Json<RegisterIn>,
) -> ApiResult<Response> {
    let kind = Kind::at(&kind)?;
    // A host may register once for each of its people, all from its own few
    // addresses.
    limited(&st, &headers, peer, "oauth-register", 600)?;
    let uris = req.redirect_uris;
    let wrong: Vec<&String> = uris
        .iter()
        .filter(|u| {
            u.len() > 300 || !(at_host(&st, u, kind.back) || kind.here.contains(&u.as_str()))
        })
        .collect();
    if uris.is_empty() || uris.len() > MAX_REDIRECTS || !wrong.is_empty() {
        let why = format!(
            "{} redirect addresses, not of {}: {wrong:?}",
            uris.len(),
            kind.name
        );
        return Ok(refused("invalid_redirect_uri", why));
    }
    let id = random();
    let name: String = req
        .client_name
        .unwrap_or_default()
        .chars()
        .take(100)
        .collect();
    sqlx::query(
        "INSERT INTO oauth_clients (id, tool, name, redirect_uris) VALUES ($1, $2, $3, $4)",
    )
    .bind(&id)
    .bind(kind.tool)
    .bind(&name)
    .bind(&uris)
    .execute(&st.db)
    .await?;
    info!(
        event = "oauth_registered",
        tool = kind.tool,
        name,
        ?uris,
        "assistant"
    );
    let body = json!({
        "client_id": id,
        "client_name": name,
        "redirect_uris": uris,
        "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
    });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

#[derive(Deserialize)]
pub struct AuthorizeIn {
    client_id: Option<String>,
    redirect_uri: Option<String>,
    response_type: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    resource: Option<String>,
    state: Option<String>,
}

/// `GET /mcp/{kind}/authorize`: keeps the request and sends the person to the
/// web app, which asks them.
pub async fn authorize(
    State(st): State<St>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Query(q): Query<AuthorizeIn>,
) -> ApiResult<Response> {
    let kind = Kind::at(&kind)?;
    limited(&st, &headers, peer, "oauth-authorize", 120)?;
    let redirects: Option<Vec<String>> =
        sqlx::query_scalar("SELECT redirect_uris FROM oauth_clients WHERE id = $1 AND tool = $2")
            .bind(&q.client_id)
            .bind(kind.tool)
            .fetch_optional(&st.db)
            .await?;
    let challenge = q.code_challenge.unwrap_or_default();
    let back = q.redirect_uri.unwrap_or_default();
    let address = kind.address(&st);
    let wrong = match &redirects {
        None => Some("client_id"),
        Some(r) if !r.contains(&back) => Some("redirect_uri"),
        _ if q.response_type.as_deref() != Some("code") => Some("response_type"),
        _ if q.code_challenge_method.as_deref() != Some("S256") || challenge.len() != 43 => {
            Some("code_challenge")
        }
        _ if q
            .resource
            .is_some_and(|r| r.trim_end_matches('/') != address) =>
        {
            Some("resource")
        }
        _ if q.state.as_ref().is_some_and(|s| s.len() > 2000) => Some("state"),
        _ => None,
    };
    let page = match &st.cfg.web_origin {
        Some(web) if wrong.is_none() => web,
        _ => {
            let wrong = wrong.unwrap_or("server");
            let back: String = back.chars().take(200).collect();
            info!(
                event = "oauth_refused",
                error = "authorize",
                why = wrong,
                back,
                "assistant"
            );
            let page = format!(
                "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Imbo</title>\
                 <body style=\"font:17px/1.6 system-ui;max-width:26em;margin:18vh auto;padding:0 24px;color-scheme:light dark\">\
                 <p>{} couldn't be connected. Remove Imbo there, add it again and try once more.</p><p style=\"opacity:.6\">{wrong}</p>",
                kind.name
            );
            return Ok((StatusCode::BAD_REQUEST, Html(page)).into_response());
        }
    };
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO oauth_grants (id, client_id, redirect_uri, state, challenge) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(&q.client_id)
    .bind(&back)
    .bind(&q.state)
    .bind(&challenge)
    .execute(&st.db)
    .await?;
    Ok(Redirect::to(&format!("{page}/allow/{id}")).into_response())
}

struct Asked {
    id: Uuid,
    kind: &'static Kind,
    client: String,
    redirect: String,
    state: Option<String>,
}

fn over() -> ApiError {
    err(
        ErrorCode::NotFound,
        "This request is over. Start again from the assistant.",
    )
}

/// A request that nobody answered yet.
async fn asked(st: &St, raw: &str) -> ApiResult<Asked> {
    let id = Uuid::parse_str(raw).map_err(|_| over())?;
    let sql = format!(
        "SELECT c.tool, g.client_id, g.redirect_uri, g.state FROM oauth_grants g JOIN oauth_clients c ON c.id = g.client_id
         WHERE g.id = $1 AND g.assistant_id IS NULL AND g.created_at > now() - {GRANT}"
    );
    let row: Option<(String, String, String, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
    let (tool, client, redirect, state) = row.ok_or_else(over)?;
    Ok(Asked {
        id,
        kind: Kind::of(&tool).ok_or_else(over)?,
        client,
        redirect,
        state,
    })
}

impl Asked {
    /// Back to the assistant's host with `add`.
    fn back(&self, add: &[(&str, &str)]) -> String {
        let Ok(mut u) = reqwest::Url::parse(&self.redirect) else {
            return self.redirect.clone();
        };
        for (k, v) in add {
            u.query_pairs_mut().append_pair(k, v);
        }
        if let Some(s) = &self.state {
            u.query_pairs_mut().append_pair("state", s);
        }
        u.into()
    }
}

/// Which of my assistants of this kind a request is for, and whether I set
/// out to connect it: the one I am connecting; else the one this very client
/// signed in to before; else one that isn't connected; else the newest, whose
/// host lost its sign-in. None for a new one.
async fn whose(
    db: impl sqlx::PgExecutor<'_>,
    account: i32,
    a: &Asked,
) -> Result<Option<(Uuid, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT x.id, coalesce(x.asked_at > now() - interval '1 hour', false) AS expected
         FROM assistants x JOIN agents g ON g.id = x.id
         WHERE x.account_id = $1 AND g.tool = $2
         ORDER BY 2 DESC, x.asked_at DESC NULLS LAST,
                  EXISTS (SELECT 1 FROM oauth_tokens t WHERE t.assistant_id = x.id AND t.client_id = $3) DESC,
                  x.ready_at IS NULL DESC, x.created_at DESC LIMIT 1",
    )
    .bind(account)
    .bind(a.kind.tool)
    .bind(&a.client)
    .fetch_optional(db)
    .await
}

/// `GET /v1/assistants/grants/{id}`: what the web app's page asks about.
pub async fn grant(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<GrantView>> {
    let a = asked(&st, &id).await?;
    let whose = whose(&st.db, c.account_id, &a).await?;
    let mut assistant: Option<AgentRef> = None;
    if let Some((id, _)) = whose {
        assistant = views::agent_refs(&st.db, &[id]).await?.pop();
        let r = sqlx::query(
            "UPDATE assistants SET added_at = now() WHERE id = $1 AND added_at IS NULL",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
        if r.rows_affected() > 0 {
            st.events.send(c.account_id, "agents");
        }
    }
    Ok(Json(GrantView {
        tool: a.kind.tool.into(),
        back: reqwest::Url::parse(&a.redirect)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default(),
        expected: whose.is_some_and(|(_, expected)| expected),
        assistant,
    }))
}

/// `POST /v1/assistants/grants/{id}/allow`.
pub async fn allow(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<GrantAnswer>> {
    let a = asked(&st, &id).await?;
    let code = random();
    let mut tx = st.db.begin().await?;
    let assistant = match whose(&mut *tx, c.account_id, &a).await? {
        Some((id, _)) => id,
        None => begun_or_new(&mut tx, c.account_id, a.kind).await?,
    };
    // Its row first: `token` holds on to it while it writes a new token.
    // Grok Bot's webhook is its owner's, and stays when the same client signs
    // in again; anyone else has to show that they hear of new messages.
    sqlx::query(
        "WITH same AS (SELECT EXISTS (SELECT 1 FROM oauth_tokens WHERE assistant_id = $1 AND client_id = $2)
                              AND EXISTS (SELECT 1 FROM assistants WHERE id = $1 AND hook_url IS NOT NULL) AS yes)
         UPDATE assistants SET allowed_at = now(), added_at = coalesce(added_at, now()), denied_at = NULL, lost_at = NULL,
                gone = NULL, gone_at = NULL, told_rev = told_rev + 1,
                ready_at = CASE WHEN same.yes THEN ready_at END,
                hook_url = CASE WHEN same.yes THEN hook_url END,
                hook_key = CASE WHEN same.yes THEN hook_key END,
                woken_at = NULL, wakes = 0, wake_next = NULL, wake_error = NULL
         FROM same WHERE id = $1",
    )
    .bind(assistant)
    .bind(&a.client)
    .execute(&mut *tx)
    .await?;
    // Whoever was signed in as it before is out, and so is whoever was let in
    // and didn't come for their tokens yet.
    for table in ["oauth_tokens", "oauth_grants", "assistant_subscriptions"] {
        let sql = format!("DELETE FROM {table} WHERE assistant_id = $1");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(assistant)
            .execute(&mut *tx)
            .await?;
    }
    undelivered(&mut tx, assistant).await?;
    let sql = format!(
        "UPDATE oauth_grants SET assistant_id = $2, code_hash = $3, code_until = now() + {CODE}
         WHERE id = $1 AND assistant_id IS NULL"
    );
    let r = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(a.id)
        .bind(assistant)
        .bind(token_hash(&code))
        .execute(&mut *tx)
        .await?;
    if r.rows_affected() == 0 {
        return Err(over());
    }
    sqlx::query("UPDATE oauth_clients SET allowed_at = now() WHERE id = $1")
        .bind(&a.client)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    info!(event = "assistant_allowed", account_id = c.account_id, assistant = %assistant, tool = a.kind.tool, "assistant");
    st.events.send(c.account_id, "agents");
    Ok(Json(GrantAnswer {
        redirect: a.back(&[("code", &code)]),
        agent: Some(one(&st, &c, assistant).await?),
    }))
}

/// `POST /v1/assistants/grants/{id}/deny`.
pub async fn deny(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<GrantAnswer>> {
    let a = asked(&st, &id).await?;
    if let Some((id, true)) = whose(&st.db, c.account_id, &a).await? {
        sqlx::query("UPDATE assistants SET denied_at = now(), lost_at = NULL WHERE id = $1")
            .bind(id)
            .execute(&st.db)
            .await?;
        st.events.send(c.account_id, "agents");
    }
    sqlx::query("DELETE FROM oauth_grants WHERE id = $1 AND assistant_id IS NULL")
        .bind(a.id)
        .execute(&st.db)
        .await?;
    info!(
        event = "assistant_denied",
        account_id = c.account_id,
        tool = a.kind.tool,
        "assistant"
    );
    Ok(Json(GrantAnswer {
        redirect: a.back(&[("error", "access_denied")]),
        agent: None,
    }))
}

#[derive(Deserialize)]
pub struct TokenIn {
    grant_type: Option<String>,
    client_id: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
}

/// `POST /mcp/{kind}/token`: a code or a refresh token for new tokens.
pub async fn token(
    State(st): State<St>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Form(f): Form<TokenIn>,
) -> ApiResult<Response> {
    let kind = Kind::at(&kind)?;
    // All the people of a host renew from its own few addresses.
    limited(&st, &headers, peer, "oauth-token", 6000)?;
    let client = f.client_id.unwrap_or_default();
    let (table, secret) = match f.grant_type.as_deref() {
        Some("authorization_code") => ("oauth_grants WHERE code_hash", f.code),
        Some("refresh_token") => ("oauth_tokens WHERE refresh_hash", f.refresh_token),
        _ => {
            return Ok(refused(
                "unsupported_grant_type",
                "Only authorization_code and refresh_token.",
            ));
        }
    };
    let first = table.starts_with("oauth_grants");
    let secret = token_hash(&secret.unwrap_or_default());
    let mut tx = st.db.begin().await?;
    // The assistant's row is held first, as when it is disconnected or let in
    // anew: a token written meanwhile would outlive that.
    let sql = format!(
        "SELECT id FROM assistants WHERE allowed_at IS NOT NULL
           AND id = (SELECT assistant_id FROM {table} = $1) FOR SHARE"
    );
    let held: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(&secret)
        .fetch_optional(&mut *tx)
        .await?;
    let good = if held.is_none() {
        false
    } else if first {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(f.code_verifier.unwrap_or_default()));
        // Gone with the first try, right or wrong.
        sqlx::query_scalar(
            "DELETE FROM oauth_grants WHERE code_hash = $1
             RETURNING coalesce(code_until > now() AND client_id = $2 AND redirect_uri = $3 AND challenge = $4, false)",
        )
        .bind(&secret)
        .bind(&client)
        .bind(f.redirect_uri.unwrap_or_default())
        .bind(&challenge)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(false)
    } else {
        let sql = format!(
            "UPDATE oauth_tokens t SET renewed_at = coalesce(t.renewed_at, now())
             FROM oauth_clients c
             WHERE t.refresh_hash = $1 AND t.client_id = $2 AND c.id = t.client_id AND c.tool = $3
               AND (t.renewed_at IS NULL OR t.renewed_at > now() - {AGAIN})"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&secret)
            .bind(&client)
            .bind(kind.tool)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0
    };
    let Some(assistant) = held.filter(|_| good) else {
        // A code that was tried is used up all the same.
        tx.commit().await?;
        return Ok(refused("invalid_grant", "It isn't good, or not any more."));
    };
    let (access, refresh) = (random(), random());
    sqlx::query(
        "INSERT INTO oauth_tokens (id, assistant_id, client_id, access_hash, access_until, refresh_hash)
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5), $6)",
    )
    .bind(Uuid::now_v7())
    .bind(assistant)
    .bind(&client)
    .bind(token_hash(&access))
    .bind(ACCESS_SECS as f64)
    .bind(token_hash(&refresh))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let body = json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": ACCESS_SECS,
        "refresh_token": refresh,
        "scope": SCOPE,
    });
    Ok(Json(body).into_response())
}

/// Who a call to `/mcp/{kind}` comes from; or a 401 that tells where to sign
/// in.
pub(super) async fn caller(
    st: &St,
    headers: &HeaderMap,
    kind: &'static Kind,
) -> ApiResult<Result<Caller, Response>> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(how, _)| how.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim());
    let row: Option<(i32, String, Uuid, String, String)> = match token {
        None => None,
        Some(t) => {
            sqlx::query_as(
                "SELECT ac.id, ac.name, a.id, a.short_id, coalesce(a.custom_title, a.title)
                 FROM oauth_tokens t JOIN assistants x ON x.id = t.assistant_id AND x.allowed_at IS NOT NULL
                 JOIN agents a ON a.id = x.id AND a.tool = $2
                 JOIN accounts ac ON ac.id = x.account_id AND ac.banned_at IS NULL
                 WHERE t.access_hash = $1 AND t.access_until > now()",
            )
            .bind(token_hash(t))
            .bind(kind.tool)
            .fetch_optional(&st.db)
            .await?
        }
    };
    let Some((account_id, name, id, short_id, title)) = row else {
        let meta = format!(
            "Bearer {}resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp/{}\", scope=\"{SCOPE}\"",
            token.map_or("", |_| "error=\"invalid_token\", "),
            st.cfg.public_url,
            kind.path
        );
        let mut res = (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_token" })),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&meta) {
            res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        return Ok(Err(res));
    };
    st.limiter
        .hit(&format!("assistant:{id}"), 120, Duration::from_secs(60))
        .map_err(|wait| rate_limited("assistant", Some(account_id), "Too many requests.", wait))?;
    Ok(Ok(Caller {
        account_id,
        name,
        device_id: Uuid::nil(),
        actor: Some(Actor {
            id,
            short_id,
            title,
        }),
        web: None,
        app: None,
        confirmed: false,
        channels: true,
        programs: true,
        assistants: true,
    }))
}

/// What it was told of and didn't come for isn't delivered to whoever comes
/// next.
pub(super) async fn undelivered(tx: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE deliveries SET state = 'pending' WHERE agent_id = $1 AND state = 'pushed'")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

/// It came for its messages up to `seen`. What it left there it is told of
/// again after a while, and what arrived meanwhile right away. One that looks
/// by itself is connected once it looked.
pub(super) async fn came(
    st: &St,
    c: &Caller,
    kind: &Kind,
    id: Uuid,
    seen: i64,
) -> Result<(), sqlx::Error> {
    let now: Option<(bool, bool)> = sqlx::query_as(
        "UPDATE assistants SET heard_at = now(), wakes = 0, wake_error = NULL,
                wake_next = CASE WHEN EXISTS (SELECT 1 FROM deliveries d WHERE d.agent_id = $1 AND d.state IN ('pending', 'pushed'))
                                 THEN now() + make_interval(secs => $3) END
         WHERE id = $1
         RETURNING ready_at IS NOT NULL,
                   EXISTS (SELECT 1 FROM deliveries d WHERE d.agent_id = $1 AND d.state IN ('pending', 'pushed') AND d.message_id > $2)",
    )
    .bind(id)
    .bind(seen)
    .bind(wake::again(0, true).as_secs_f64())
    .fetch_optional(&st.db)
    .await?;
    let Some((ready, newer)) = now else {
        return Ok(());
    };
    if kind.told != Told::Never {
        if newer {
            wake::kick(st, id);
        }
    } else if ready {
        // When it last looked is all its owner has to go by.
        st.events.send(c.account_id, "agents");
    } else {
        hears(st, c.account_id, id).await?;
    }
    Ok(())
}

/// Those let in that never came for their tokens: the code they got is no
/// good any more, so they have to be let in again.
pub(super) async fn lost(st: &St) -> Result<(), sqlx::Error> {
    // A little later, as one that came at the last moment may still be let in.
    let sql = format!(
        "UPDATE assistants x SET lost_at = now(), allowed_at = NULL, ready_at = NULL
         WHERE x.allowed_at < now() - {CODE} - interval '10 seconds' AND x.gone IS NULL
           AND (x.ready_at IS NULL OR x.ready_at < x.allowed_at)
           AND NOT EXISTS (SELECT 1 FROM oauth_tokens t WHERE t.assistant_id = x.id)
         RETURNING x.id, x.account_id"
    );
    let lost: Vec<(Uuid, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&st.db)
        .await?;
    for (id, account) in lost {
        info!(event = "assistant_lost", account_id = account, assistant = %id, "assistant");
        st.events.send(account, "agents");
    }
    Ok(())
}

/// What nobody will use any more.
pub(super) async fn sweep(st: &St) -> Result<(), sqlx::Error> {
    for sql in [
        format!(
            "DELETE FROM oauth_grants WHERE created_at < now() - interval '1 day'
               OR (assistant_id IS NULL AND created_at < now() - {GRANT})"
        ),
        format!(
            "DELETE FROM oauth_tokens WHERE created_at < now() - {IDLE} OR (renewed_at < now() - {AGAIN} AND access_until < now())"
        ),
        // Its host signs in with the same one again after a disconnection.
        "DELETE FROM oauth_clients c
           WHERE coalesce(allowed_at + interval '1 year', created_at + interval '3 days') < now()
           AND NOT EXISTS (SELECT 1 FROM oauth_tokens t WHERE t.client_id = c.id)
           AND NOT EXISTS (SELECT 1 FROM oauth_grants g WHERE g.client_id = c.id)"
            .to_string(),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&st.db)
            .await?;
    }
    Ok(())
}
