//! Personal assistants in someone else's cloud (FLOW-ASSISTANT): what their
//! owner does about them. They come in over MCP ([`mcp`]), sign in by OAuth
//! ([`oauth`]) and are told of new messages by [`wake`].

pub mod files;
pub mod mcp;
pub mod oauth;
pub mod wake;

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::api::{
    AgentResponse, Assistant, AssistantChange, AssistantComputer, AssistantHook,
    AssistantHookRequest, AssistantRequest, ShareProject,
};
use imbo_proto::{ASSISTANTS, ErrorCode, TOOL_DOTS, TOOL_DUET, TOOL_GROK_BOT};
use sqlx::PgConnection;
use tracing::{info, warn};
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::mail::Lang;
use crate::routes::{Body, me};
use crate::state::St;

pub use wake::spawn_worker;

/// An account can have several of a kind: someone has two ChatGPT accounts,
/// or several bots.
const MAX_ASSISTANTS: i64 = 20;
const MAX_HOOK_CHARS: usize = 2000;

/// SQL on `messages m`, that a client is given it. One from before assistants
/// (`knows` false) has nowhere to show what the account `me` and one of
/// theirs said to each other, and isn't. What an assistant and a session said
/// is in the session's own chat, for all of them.
pub fn given(me: &str, knows: &str) -> String {
    format!(
        "({knows} OR (coalesce(m.from_agent_id, m.to_agent_id) = ANY (ARRAY(SELECT id FROM assistants WHERE account_id = {me}))
           AND (m.from_agent_id IS NULL OR m.to_agent_id =
                (SELECT id FROM agents WHERE account_id = {me} AND tool = 'terminal'))) IS NOT TRUE)"
    )
}

/// What tells the kinds apart.
pub struct Kind {
    /// The last part of its address.
    pub path: &'static str,
    pub tool: &'static str,
    /// What one is called until its owner names it.
    pub name: &'static str,
    /// Hosts its sign-in may go back to, and those below them.
    back: &'static [&'static str],
    /// Where else, to the letter: its app on the person's own computer.
    here: &'static [&'static str],
    pub told: Told,
    /// All bots of its owner's come through one connection, and nothing in
    /// what they send tells them apart: each has to say which it is.
    shared: bool,
    /// Hosts it keeps its files at, when its tools can say where a file is
    /// for us to get it. Any kind can put one up as well.
    keeps: &'static [&'static str],
}

/// How it learns that something waits for it. Each names the hosts it may be
/// told at.
#[derive(Clone, Copy, PartialEq)]
pub enum Told {
    /// It subscribes to MCP Events.
    Events(&'static [&'static str]),
    /// Its owner gives a webhook and the key to it.
    Hook(&'static [&'static str]),
    /// It can't be told and looks by itself, once an hour at most.
    Never,
}

pub static KINDS: [Kind; 3] = [
    Kind {
        path: "dot",
        tool: TOOL_DOTS,
        name: "Dot",
        back: &["chatgpt.com", "openai.com"],
        here: &[],
        told: Told::Events(&["openai.com", "chatgpt.com", "oaiusercontent.com"]),
        shared: false,
        keeps: &["oaiusercontent.com", "openai.com", "chatgpt.com"],
    },
    Kind {
        path: "grok",
        tool: TOOL_GROK_BOT,
        name: "Grok Bot",
        back: &["cursor.com", "cursor.sh", "grok.com", "x.ai"],
        // As https://cursor.com/oauth/mcp-client.json lists them.
        here: &[
            "http://localhost:8787/callback",
            "http://127.0.0.1:8787/callback",
        ],
        told: Told::Hook(&["cursor.sh", "cursor.com", "grok.com", "x.ai"]),
        shared: true,
        keeps: &[],
    },
    Kind {
        path: "duet",
        tool: TOOL_DUET,
        name: "Duet",
        back: &["claude.ai", "claude.com"],
        here: &[],
        told: Told::Never,
        shared: false,
        keeps: &[],
    },
];

impl Kind {
    fn of(tool: &str) -> Option<&'static Kind> {
        KINDS.iter().find(|k| k.tool == tool)
    }

    fn at(path: &str) -> ApiResult<&'static Kind> {
        KINDS
            .iter()
            .find(|k| k.path == path)
            .ok_or_else(|| err(ErrorCode::NotFound, "No such endpoint."))
    }

    fn address(&self, st: &St) -> String {
        format!("{}/mcp/{}", st.cfg.public_url, self.path)
    }
}

/// Whether `url` is HTTPS at one of `hosts` or below it. A test server takes
/// any.
fn at_host(st: &St, url: &str, hosts: &[&str]) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| below(&u, hosts, st.cfg.callback_private))
}

fn below(u: &reqwest::Url, hosts: &[&str], any: bool) -> bool {
    let host = u.host_str().unwrap_or_default();
    let theirs = |h: &&str| {
        host == *h
            || host
                .strip_suffix(*h)
                .is_some_and(|rest| rest.ends_with('.'))
    };
    any || (u.scheme() == "https" && u.port().is_none() && hosts.iter().any(theirs))
}

fn no_assistant() -> ApiError {
    err(ErrorCode::NotFound, "No such assistant.")
}

/// `raw` when it is an assistant of mine, and its kind.
async fn mine(st: &St, c: &Caller, raw: &str) -> ApiResult<(Uuid, &'static Kind)> {
    c.require_person()?;
    let id = Uuid::parse_str(raw).map_err(|_| no_assistant())?;
    let tool: Option<String> = sqlx::query_scalar(
        "SELECT a.tool FROM assistants x JOIN agents a ON a.id = x.id WHERE x.id = $1 AND x.account_id = $2",
    )
    .bind(id)
    .bind(c.account_id)
    .fetch_optional(&st.db)
    .await?;
    let kind = tool
        .as_deref()
        .and_then(Kind::of)
        .ok_or_else(no_assistant)?;
    Ok((id, kind))
}

/// The assistant as its owner's clients list it, and tells the others.
async fn answer(st: &St, c: &Caller, id: Uuid) -> ApiResult<Json<AgentResponse>> {
    st.events.send(c.account_id, "agents");
    let agent = one(st, c, id).await?;
    Ok(Json(AgentResponse { agent }))
}

async fn one(st: &St, c: &Caller, id: Uuid) -> ApiResult<imbo_proto::api::Agent> {
    let c = Caller {
        assistants: true,
        ..c.clone()
    };
    me::agents_of(st, &c, Some(id))
        .await?
        .pop()
        .ok_or_else(no_assistant)
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    added_at: Option<DateTime<Utc>>,
    denied_at: Option<DateTime<Utc>>,
    lost_at: Option<DateTime<Utc>>,
    allowed_at: Option<DateTime<Utc>>,
    ready_at: Option<DateTime<Utc>>,
    gone: Option<String>,
    gone_at: Option<DateTime<Utc>>,
    heard_at: Option<DateTime<Utc>>,
    asks: String,
    open_to_sessions: bool,
    hide_sessions: bool,
    hook_url: Option<String>,
    wake_error: Option<String>,
    bots: Vec<String>,
    taken_by: Option<String>,
    sessions: Vec<Uuid>,
    project_devices: Vec<Uuid>,
    project_keys: Vec<String>,
}

/// What API-014 adds to those of `agents` that are assistants.
pub async fn views(
    st: &St,
    account: i32,
    agents: impl Iterator<Item = (Uuid, &str)>,
) -> Result<HashMap<Uuid, Assistant>, sqlx::Error> {
    let kinds: HashMap<Uuid, &Kind> = agents
        .filter_map(|(id, tool)| Some((id, Kind::of(tool)?)))
        .collect();
    if kinds.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT x.*, array(SELECT s.agent_id FROM assistant_sessions s WHERE s.assistant_id = x.id) AS sessions,
                array(SELECT p.device_id FROM assistant_projects p WHERE p.assistant_id = x.id
                      ORDER BY p.device_id, p.project_key) AS project_devices,
                array(SELECT p.project_key FROM assistant_projects p WHERE p.assistant_id = x.id
                      ORDER BY p.device_id, p.project_key) AS project_keys
         FROM assistants x WHERE x.account_id = $1",
    )
    .bind(account)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let view = Assistant {
                address: kinds.get(&r.id)?.address(st),
                added: r.added_at.is_some(),
                allowed: r.allowed_at.is_some(),
                ready: r.ready_at.is_some(),
                ready_at: r.ready_at,
                denied: r.denied_at.is_some(),
                lost: r.lost_at.is_some(),
                gone: r.gone,
                gone_at: r.gone_at,
                heard_at: r.heard_at,
                asks: r.asks,
                sessions: r.sessions,
                projects: (r.project_devices.into_iter().zip(r.project_keys))
                    .map(|(device, key)| ShareProject {
                        device,
                        key,
                        name: None,
                    })
                    .collect(),
                open_to_sessions: r.open_to_sessions,
                hide_sessions: Some(r.hide_sessions),
                hook: r.hook_url.map(|url| AssistantHook {
                    url,
                    error: r.wake_error,
                }),
                bots: r.bots,
                taken_by: r.taken_by,
                files: true,
            };
            Some((r.id, view))
        })
        .collect())
}

/// `POST /v1/assistants`: the person sets out to connect one. The next
/// request to be let in that they allow is taken to be this one's.
pub async fn connect(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(req): Body<AssistantRequest>,
) -> ApiResult<Json<AgentResponse>> {
    let id = match (req.id, req.tool.as_deref()) {
        (Some(id), _) => mine(&st, &c, &id.to_string()).await?.0,
        (None, Some(tool)) => {
            c.require_person()?;
            let kind = Kind::of(tool).ok_or_else(|| {
                err(
                    ErrorCode::InvalidRequest,
                    format!("tool must be one of {}.", ASSISTANTS.join(", ")),
                )
            })?;
            let mut tx = st.db.begin().await?;
            let id = begun_or_new(&mut tx, c.account_id, kind).await?;
            tx.commit().await?;
            id
        }
        (None, None) => {
            return Err(err(ErrorCode::InvalidRequest, "tool or id is required."));
        }
    };
    sqlx::query(
        "UPDATE assistants SET asked_at = now(), denied_at = NULL, lost_at = NULL WHERE id = $1",
    )
    .bind(id)
    .execute(&st.db)
    .await?;
    info!(event = "assistant_asked", account_id = c.account_id, assistant = %id, "assistant");
    answer(&st, &c, id).await
}

/// One of `kind` that never got as far as being let in, or else a new one.
async fn begun_or_new(tx: &mut PgConnection, account: i32, kind: &Kind) -> ApiResult<Uuid> {
    sqlx::query("SELECT 1 FROM accounts WHERE id = $1 FOR UPDATE")
        .bind(account)
        .execute(&mut *tx)
        .await?;
    let begun: Option<Uuid> = sqlx::query_scalar(
        "SELECT x.id FROM assistants x JOIN agents a ON a.id = x.id
         WHERE x.account_id = $1 AND a.tool = $2 AND x.allowed_at IS NULL AND x.gone IS NULL
         ORDER BY x.created_at LIMIT 1",
    )
    .bind(account)
    .bind(kind.tool)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = begun {
        return Ok(id);
    }
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM assistants WHERE account_id = $1")
        .bind(account)
        .fetch_one(&mut *tx)
        .await?;
    if all >= MAX_ASSISTANTS {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("You can have at most {MAX_ASSISTANTS} assistants."),
        ));
    }
    // They look the same, so a second one goes by a number until it is named.
    let taken: Vec<String> = sqlx::query_scalar(
        "SELECT coalesce(a.custom_title, a.title) FROM assistants x JOIN agents a ON a.id = x.id WHERE x.account_id = $1",
    )
    .bind(account)
    .fetch_all(&mut *tx)
    .await?;
    let name = (1..)
        .map(|n| match n {
            1 => kind.name.to_string(),
            n => format!("{} {n}", kind.name),
        })
        .find(|name| !taken.contains(name))
        .unwrap_or_default();
    // Random to the end, where the short ID is taken from.
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agents (id, account_id, tool, session_id, short_id, title) VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(account)
    .bind(kind.tool)
    .bind(id.to_string())
    .bind(imbo_proto::text::short_id(&id.to_string()))
    .bind(name)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO assistants (id, account_id) VALUES ($1, $2)")
        .bind(id)
        .bind(account)
        .execute(&mut *tx)
        .await?;
    Ok(id)
}

/// `PATCH /v1/assistants/{id}`: whom it may write to, who may write to it,
/// and whether its chat shows that.
pub async fn update(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<AssistantChange>,
) -> ApiResult<Json<AgentResponse>> {
    let (id, _) = mine(&st, &c, &id).await?;
    if req
        .asks
        .as_deref()
        .is_some_and(|a| !["all", "some", "none"].contains(&a))
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "asks must be all, some or none.",
        ));
    }
    let mut tx = st.db.begin().await?;
    sqlx::query(
        "UPDATE assistants SET asks = coalesce($2, asks), open_to_sessions = coalesce($3, open_to_sessions),
                hide_sessions = coalesce($4, hide_sessions)
         WHERE id = $1",
    )
    .bind(id)
    .bind(&req.asks)
    .bind(req.open_to_sessions)
    .bind(req.hide_sessions)
    .execute(&mut *tx)
    .await?;
    if let Some(mut wanted) = req.sessions {
        wanted.sort_unstable();
        wanted.dedup();
        sqlx::query("DELETE FROM assistant_sessions WHERE assistant_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let added = sqlx::query(
            "INSERT INTO assistant_sessions (assistant_id, agent_id)
             SELECT $1, id FROM agents
             WHERE account_id = $2 AND id = ANY($3) AND tool <> 'terminal' AND NOT imbo_assistant(tool)",
        )
        .bind(id)
        .bind(c.account_id)
        .bind(&wanted)
        .execute(&mut *tx)
        .await?;
        if added.rows_affected() as usize != wanted.len() {
            return Err(err(
                ErrorCode::SessionNotFound,
                "Some of those sessions are not yours.",
            ));
        }
    }
    if let Some(wanted) = req.projects {
        let mut wanted: Vec<(Uuid, String)> =
            wanted.into_iter().map(|p| (p.device, p.key)).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let n = wanted.len();
        let (devices, keys): (Vec<Uuid>, Vec<String>) = wanted.into_iter().unzip();
        // One it has already may have no session left to know it by.
        let added = sqlx::query(
            "WITH old AS (DELETE FROM assistant_projects WHERE assistant_id = $1 RETURNING device_id, project_key),
                  new AS (SELECT * FROM unnest($3::uuid[], $4::text[]) AS p (device, key)
                          WHERE EXISTS (SELECT 1 FROM agents a JOIN devices d ON d.id = a.device_id AND d.revoked_at IS NULL
                                        WHERE a.account_id = $2 AND a.device_id = p.device AND a.project_key = p.key)
                             OR EXISTS (SELECT 1 FROM old WHERE old.device_id = p.device AND old.project_key = p.key))
             SELECT device, key FROM new",
        )
        .bind(id)
        .bind(c.account_id)
        .bind(&devices)
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await?;
        if added.len() != n {
            return Err(err(
                ErrorCode::InvalidRequest,
                "Some of those folders aren't on a computer of yours.",
            ));
        }
        sqlx::query(
            "INSERT INTO assistant_projects (assistant_id, device_id, project_key)
             SELECT $1, * FROM unnest($2::uuid[], $3::text[])",
        )
        .bind(id)
        .bind(&devices)
        .bind(&keys)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    answer(&st, &c, id).await
}

/// `PUT /v1/assistants/{id}/hook`: where it is told of new messages. It is
/// tried at once, and kept only when it works; `reason` says what is wrong
/// with it: `url`, `key` or `unreachable`.
pub async fn set_hook(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
    Body(req): Body<AssistantHookRequest>,
) -> ApiResult<Json<AgentResponse>> {
    let (id, kind) = mine(&st, &c, &id).await?;
    let Told::Hook(hosts) = kind.told else {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("{} doesn't take a webhook.", kind.name),
        ));
    };
    let url = req.url.trim().to_string();
    // It is copied with or without the word in front of it.
    let key = req.key.trim();
    let key = key.strip_prefix("Authorization:").unwrap_or(key).trim();
    let key = key.strip_prefix("Bearer ").unwrap_or(key).trim();
    let wrong = |reason: &str, detail: &str| {
        Err(err(ErrorCode::InvalidRequest, detail).with("reason", reason))
    };
    if url.len() > MAX_HOOK_CHARS || !at_host(&st, &url, hosts) {
        return wrong("url", "That isn't a webhook address of this assistant.");
    }
    if key.is_empty() || key.len() > MAX_HOOK_CHARS || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return wrong("key", "That isn't a webhook key.");
    }
    let allowed: bool =
        sqlx::query_scalar("SELECT allowed_at IS NOT NULL FROM assistants WHERE id = $1")
            .bind(id)
            .fetch_one(&st.db)
            .await?;
    if !allowed {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Let the assistant in first.",
        ));
    }
    if let Err(w) = wake::try_hook(&st, &url, key).await {
        return match w {
            wake::Failed::Url => wrong("url", "There is no webhook at that address."),
            wake::Failed::Key => wrong("key", "The webhook didn't accept that key."),
            wake::Failed::Other(_) => wrong(
                "unreachable",
                "The webhook didn't answer. Try again shortly.",
            ),
        };
    }
    sqlx::query("UPDATE assistants SET hook_url = $2, hook_key = $3 WHERE id = $1")
        .bind(id)
        .bind(&url)
        .bind(key)
        .execute(&st.db)
        .await?;
    hears(&st, c.account_id, id).await?;
    answer(&st, &c, id).await
}

/// The page that connects it, for a computer.
fn page(st: &St, id: Uuid) -> String {
    let web = st
        .cfg
        .web_origin
        .as_deref()
        .unwrap_or("https://app.imbo.dev");
    format!("{web}/connect/{id}")
}

/// `POST /v1/assistants/{id}/computer`: I am at my phone, and one of my
/// computers goes on with connecting it.
pub async fn at_computer(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<AssistantComputer>> {
    let (id, _) = mine(&st, &c, &id).await?;
    sqlx::query("UPDATE assistants SET asked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&st.db)
        .await?;
    let first = st.quiet.computer(c.account_id);
    let computer = match st.events.connect_at(c.account_id, first, id) {
        Some(device) => {
            sqlx::query_scalar("SELECT name FROM devices WHERE id = $1")
                .bind(device)
                .fetch_optional(&st.db)
                .await?
        }
        None => None,
    };
    info!(event = "assistant_at_computer", account_id = c.account_id, assistant = %id, found = computer.is_some(), "assistant");
    Ok(Json(AssistantComputer { computer }))
}

const LINKS_PER_DAY: usize = 10;

/// `POST /v1/assistants/{id}/email`: the link to connect it, to myself.
pub async fn email(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let (id, kind) = mine(&st, &c, &id).await?;
    let limit = |key: &str, max, window, detail: &str| {
        let key = format!("connect-{key}:{}", c.account_id);
        st.limiter
            .hit(&key, max, Duration::from_secs(window))
            .map_err(|wait| rate_limited("connect-link", Some(c.account_id), detail, wait))
    };
    if !st.cfg.skip_code_wait {
        limit(
            "minute",
            1,
            60,
            "The link was just sent. Wait a minute before asking again.",
        )?;
    }
    limit(
        "day",
        LINKS_PER_DAY,
        24 * 3600,
        "The link was sent several times today. Look for it in your mailbox, or try again tomorrow.",
    )?;
    let email: String = sqlx::query_scalar(
        "UPDATE assistants x SET asked_at = now() FROM accounts a WHERE x.id = $1 AND a.id = x.account_id RETURNING a.email",
    )
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    // The store reviewers' address gets no mail.
    if st.cfg.review_code(&email).is_none() {
        st.mailer
            .send_connect(&email, kind.name, &page(&st, id), Lang::of(&headers))
            .await
            .map_err(|e| {
                warn!(error = %e, "send connect link failed");
                err(
                    ErrorCode::EmailSendFailed,
                    "The link could not be emailed. Try again in a minute.",
                )
            })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// It showed that it hears of new messages: it is connected, and what waited
/// for that is told now.
async fn hears(st: &St, account: i32, id: Uuid) -> Result<(), sqlx::Error> {
    let first: Option<bool> = sqlx::query_scalar(
        "WITH was AS (SELECT id, ready_at FROM assistants WHERE id = $1 FOR UPDATE)
         UPDATE assistants x SET ready_at = coalesce(x.ready_at, now()), asked_at = NULL, gone = NULL, gone_at = NULL,
                woken_at = NULL, wakes = 0, wake_next = NULL, wake_error = NULL, told_rev = told_rev + 1
         FROM was WHERE x.id = was.id AND x.allowed_at IS NOT NULL RETURNING was.ready_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?;
    if first == Some(true) {
        info!(event = "assistant_ready", account_id = account, assistant = %id, "assistant");
        st.events.send(account, "agents");
    }
    wake::kick(st, id);
    Ok(())
}

/// It stopped taking what it is told. What it was allowed stays, so that it
/// only has to be asked to listen again. `rev` when that was learnt from
/// telling it: by now it may be told somewhere else.
async fn silent(
    st: &St,
    account: i32,
    id: Uuid,
    why: &str,
    rev: Option<i32>,
) -> Result<(), sqlx::Error> {
    let r = sqlx::query(
        "UPDATE assistants SET ready_at = NULL, gone = 'silent', gone_at = now(), wake_next = NULL, wake_error = $2
         WHERE id = $1 AND ready_at IS NOT NULL AND ($3::integer IS NULL OR told_rev = $3)",
    )
    .bind(id)
    .bind(why)
    .bind(rev)
    .execute(&st.db)
    .await?;
    if r.rows_affected() > 0 {
        info!(event = "assistant_silent", account_id = account, assistant = %id, why, "assistant");
        st.events.send(account, "agents");
    }
    Ok(())
}

/// `POST /v1/assistants/{id}/disconnect`: what it was allowed is taken back.
/// The chat stays, and what I write to it waits until it is connected again.
pub async fn disconnect(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<AgentResponse>> {
    let (id, _) = mine(&st, &c, &id).await?;
    let mut tx = st.db.begin().await?;
    sqlx::query(
        "UPDATE assistants SET allowed_at = NULL, ready_at = NULL, asked_at = NULL, gone = 'person', gone_at = now(),
                hook_url = NULL, hook_key = NULL, wake_next = NULL, wake_error = NULL, told_rev = told_rev + 1
         WHERE id = $1 AND allowed_at IS NOT NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    for table in ["oauth_tokens", "oauth_grants", "assistant_subscriptions"] {
        let sql = format!("DELETE FROM {table} WHERE assistant_id = $1");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    oauth::undelivered(&mut tx, id).await?;
    tx.commit().await?;
    info!(event = "assistant_disconnected", account_id = c.account_id, assistant = %id, "assistant");
    answer(&st, &c, id).await
}
