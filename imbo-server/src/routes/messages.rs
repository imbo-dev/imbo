//! API-015 send, API-016 inbox, API-017 pull, API-024 message,
//! API-043 send to my session, API-044 mark my session's replies read,
//! API-091 and API-092 my 👍 on a message.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::api::{
    AccountRef, AgentRef, ConversationRef, GroupRef, InboxItem, InboxResponse, LikesResponse,
    Mention, MessageResponse, PullResponse, ReadResponse, ReceiptsResponse, ReceivedRequest,
    SendResponse,
};
use imbo_proto::text::{Address, mentioned, parse_address};
use imbo_proto::{
    ASSISTANTS, Candidate, ErrorCode, MAX_BODY_CHARS, MAX_FILES, MAX_MESSAGE_FILE_BYTES,
    MAX_QUOTE_TEXT_CHARS, TOOL_TERMINAL,
};
use serde::Deserialize;
use sqlx::PgPool;
use tracing::info;
use uuid::Uuid;

use super::Body;
use crate::assistants::{self, wake};
use crate::auth::{Caller, revoked};
use crate::billing;
use crate::delivery;
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::forwards::{self, Part};
use crate::rooms::{self, Room, lock_accounts};
use crate::safety;
use crate::share;
use crate::state::St;
use crate::views;

/// Only `to`, `body`, `client_msg_id`, `files` are read; any sender fields a
/// client adds are ignored (RULE-004).
#[derive(Deserialize)]
pub struct SendIn {
    to: Option<String>,
    body: Option<String>,
    client_msg_id: Option<String>,
    files: Option<Vec<Uuid>>,
    quote: Option<i64>,
    quote_text: Option<String>,
    /// The newest message in this chat the sending session has read.
    seen: Option<i64>,
    /// Who it names; without it, whoever an `@` in the body does.
    mentions: Option<Vec<Mention>>,
    /// Kept for encrypted bodies, which nothing reads yet.
    enc: Option<serde_json::Value>,
}

/// Better than keeping what nobody could read as if it were text.
pub fn refuse_encrypted(enc: &Option<serde_json::Value>) -> ApiResult<()> {
    match enc {
        None => Ok(()),
        Some(_) => Err(err(
            ErrorCode::BodyInvalid,
            "Encrypted messages can't be sent yet.",
        )),
    }
}

/// A message about to be stored.
#[derive(Clone)]
pub struct Draft {
    pub body: String,
    pub client_msg_id: String,
    pub files: Vec<Uuid>,
    pub quote: Option<Quote>,
    pub mentions: Option<Vec<Mention>>,
    /// The topic it is the outcome of.
    pub closes: Option<i64>,
    /// The card it carries; the body is what the sender added.
    pub forward: Option<i64>,
    /// The program that says it, not its owner.
    pub program: Option<Uuid>,
    /// Which of the bots behind the assistant says it.
    pub bot: Option<String>,
    /// For people to know: it goes to no session.
    pub quiet: bool,
    /// About a program's job, whose own sessions may be all it is for: said
    /// even when everyone else there is inactive.
    pub job: bool,
}

/// What every way of writing a message checks first. With files the body
/// may be empty (DESIGN §9 messages.body).
pub fn draft(
    body: Option<String>,
    client_msg_id: Option<String>,
    files: Option<Vec<Uuid>>,
) -> ApiResult<Draft> {
    let body = body.unwrap_or_default();
    let client_msg_id = client_msg_id.unwrap_or_default();
    let mut files = files.unwrap_or_default();
    files.sort_unstable();
    files.dedup();
    if files.len() > MAX_FILES {
        return Err(err(
            ErrorCode::InvalidRequest,
            "A message can carry at most 20 files.",
        ));
    }
    if (files.is_empty() && body.trim().is_empty()) || body.chars().count() > MAX_BODY_CHARS {
        return Err(err(
            ErrorCode::BodyInvalid,
            "The message must be 1 to 32000 characters.",
        ));
    }
    check_client_id(&client_msg_id)?;
    Ok(Draft {
        body,
        client_msg_id,
        files,
        quote: None,
        mentions: None,
        closes: None,
        forward: None,
        program: None,
        bot: None,
        quiet: false,
        job: false,
    })
}

pub fn check_client_id(id: &str) -> ApiResult<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(err(
            ErrorCode::InvalidRequest,
            "client_msg_id must be 1 to 64 characters.",
        ));
    }
    Ok(())
}

#[derive(Clone, sqlx::FromRow)]
pub struct AgentRow {
    id: Uuid,
    short_id: String,
    title: String,
    tool: String,
    online: bool,
}

impl AgentRow {
    fn assistant(&self) -> bool {
        ASSISTANTS.contains(&self.tool.as_str())
    }
}

pub enum Target {
    Direct { peer: AccountRef, agent: AgentRow },
    Room(Room),
}

fn session_candidates(peer: &AccountRef, agents: &[AgentRow]) -> Vec<Candidate> {
    agents
        .iter()
        .filter(|a| a.online)
        .map(|a| Candidate {
            to: format!("{}/{}", peer.id, a.short_id),
            label: format!("{} · {} ({}, {})", peer.name, a.title, a.tool, a.short_id),
            online: Some(true),
        })
        .collect()
}

/// `session`: the one asked for, when it was more than the account.
fn contact_candidate(p: &AccountRef, session: Option<&str>) -> Candidate {
    Candidate {
        to: match session {
            Some(s) => format!("{}/{s}", p.id),
            None => p.id.to_string(),
        },
        label: format!("{} ({})", p.name, p.id),
        online: None,
    }
}

fn group_candidate(g: &GroupRef) -> Candidate {
    Candidate {
        to: format!("#{}", g.id),
        label: format!("group {} (#{})", g.name, g.id),
        online: None,
    }
}

async fn my_contacts(db: &PgPool, me: i32) -> Result<Vec<AccountRef>, sqlx::Error> {
    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT a.id, a.name FROM contacts c JOIN accounts a ON a.id = c.peer_id WHERE c.account_id = $1 ORDER BY a.id",
    )
    .bind(me)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| AccountRef { id, name })
        .collect())
}

async fn my_groups(db: &PgPool, me: i32) -> Result<Vec<GroupRef>, sqlx::Error> {
    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT g.id, g.name FROM group_members m JOIN chat_groups g ON g.id = m.group_id WHERE m.account_id = $1 ORDER BY g.id",
    )
    .bind(me)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| GroupRef { id, name })
        .collect())
}

/// The account's sessions the caller may write to: all of them for the
/// account itself, the ones it lets the caller's see otherwise (RULE-018).
/// Its assistants are for the person; a session of theirs answers one that
/// wrote to it, unless they let sessions write first (RULE-ASSISTANT-003).
async fn agents_of(db: &PgPool, account: i32, c: &Caller) -> Result<Vec<AgentRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, short_id, coalesce(custom_title, title) AS title, tool, online FROM agents
         WHERE account_id = $1 AND tool <> 'terminal'
           AND CASE WHEN imbo_assistant(tool) THEN
                 $1 = $2 AND ($3
                   OR EXISTS (SELECT 1 FROM assistants x WHERE x.id = agents.id AND x.open_to_sessions)
                   OR EXISTS (SELECT 1 FROM messages m WHERE m.from_agent_id = agents.id AND m.to_agent_id = $4
                              AND m.created_at > now() - interval '7 days'))
               ELSE $1 = $2 OR imbo_session_visible(account_id, $2, id, device_id) END
         ORDER BY online DESC, last_online_at DESC NULLS LAST",
    )
    .bind(account)
    .bind(c.account_id)
    .bind(c.confirmed)
    .bind(c.actor.as_ref().map(|a| a.id))
    .fetch_all(db)
    .await
}

/// The account's terminal inbox row (ADR-010), created on first use.
async fn terminal_of(db: impl sqlx::PgExecutor<'_>, account: i32) -> Result<AgentRow, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO agents (id, account_id, tool, session_id, short_id, title)
         VALUES ($1, $2, $3, $3, $3, $3)
         ON CONFLICT (account_id, tool, session_id) DO UPDATE SET online = false
         RETURNING id, short_id, title, tool, online",
    )
    .bind(Uuid::now_v7())
    .bind(account)
    .bind(TOOL_TERMINAL)
    .fetch_one(db)
    .await
}

/// `who` matched no contact; an existing 8-digit account ID means "not a contact".
async fn not_contact(db: &PgPool, who: &str) -> Result<Option<ApiError>, sqlx::Error> {
    if who.len() != 8 || !who.chars().all(|c| c.is_ascii_digit()) {
        return Ok(None);
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM accounts WHERE id = $1)")
        .bind(who.parse::<i32>().unwrap_or_default())
        .fetch_one(db)
        .await?;
    Ok(exists.then(|| {
        err(
            ErrorCode::NotContact,
            format!("{who} is not your contact. Add them first."),
        )
    }))
}

fn by_name<'a>(contacts: &'a [AccountRef], who: &str) -> Vec<&'a AccountRef> {
    if let Ok(id) = who.parse::<i32>()
        && who.len() == 8
    {
        return contacts.iter().filter(|c| c.id == id).collect();
    }
    let exact: Vec<_> = contacts.iter().filter(|c| c.name == who).collect();
    if !exact.is_empty() {
        return exact;
    }
    contacts
        .iter()
        .filter(|c| c.name.to_lowercase() == who.to_lowercase())
        .collect()
}

/// Whether `who/session` is written for a session of my own (RULE-011): by my
/// account ID, or by my name. A contact called the same as me goes first,
/// except for the short ID of a session that is mine.
async fn my_own(
    db: &PgPool,
    c: &Caller,
    me: &AccountRef,
    who: &str,
    session: &str,
    nobody_else: bool,
) -> Result<bool, sqlx::Error> {
    if who == me.id.to_string() {
        return Ok(true);
    }
    if by_name(std::slice::from_ref(me), who).is_empty() {
        return Ok(false);
    }
    Ok(nobody_else
        || agents_of(db, me.id, c)
            .await?
            .iter()
            .any(|a| a.short_id.eq_ignore_ascii_case(session)))
}

/// The main channel of a group of mine, unless I left it just now.
async fn main_channel(db: &PgPool, me: i32, g: &GroupRef) -> ApiResult<Target> {
    rooms::main_of(db, g.id, me)
        .await?
        .map(Target::Room)
        .ok_or_else(|| {
            err(
                ErrorCode::NotMember,
                format!("You are not in group #{}.", g.id),
            )
        })
}

/// DESIGN §9 收件人写法. A client that knows channels may write to a channel,
/// a topic or a huddle by its number.
async fn resolve(db: &PgPool, c: &Caller, me: &AccountRef, to: &str) -> ApiResult<Target> {
    let Some(addr) = parse_address(to) else {
        return Err(err(
            ErrorCode::RecipientNotFound,
            "Write the recipient as name/session, account-ID/session, a name or account ID alone, a group name or #group-ID.",
        ));
    };
    let addr = match addr {
        Address::Conversation(_) if !c.channels => Address::Bare(to.trim().to_string()),
        a => a,
    };
    match addr {
        Address::Conversation(id) => match rooms::find(db, id, me.id).await? {
            Some(room) => Ok(Target::Room(room)),
            None => Err(err(
                ErrorCode::RecipientNotFound,
                format!("No channel or topic c{id}."),
            )),
        },
        Address::Group(gid) => {
            let mine = my_groups(db, me.id).await?;
            if let Some(g) = mine.into_iter().find(|g| g.id == gid) {
                return main_channel(db, me.id, &g).await;
            }
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM chat_groups WHERE id = $1 AND dissolved_at IS NULL)",
            )
            .bind(gid)
            .fetch_one(db)
            .await?;
            if exists {
                Err(err(
                    ErrorCode::NotMember,
                    format!("You are not in group #{gid}."),
                ))
            } else {
                Err(err(
                    ErrorCode::RecipientNotFound,
                    format!("No group #{gid}."),
                ))
            }
        }
        Address::Direct { who, session } => {
            let contacts = my_contacts(db, me.id).await?;
            let matched = by_name(&contacts, &who);
            let peer = match matched.as_slice() {
                // My own account ID or name reaches my own sessions (RULE-011).
                _ if my_own(db, c, me, &who, &session, matched.is_empty()).await? => me.clone(),
                [one] => (*one).clone(),
                [] => {
                    if let Some(e) = not_contact(db, &who).await? {
                        return Err(e);
                    }
                    return Err(err(
                        ErrorCode::RecipientNotFound,
                        format!("No contact named {who}."),
                    )
                    .candidates(
                        contacts
                            .iter()
                            .map(|p| contact_candidate(p, Some(&session)))
                            .collect(),
                    ));
                }
                many => {
                    return Err(err(
                        ErrorCode::AmbiguousRecipient,
                        format!(
                            "{} contacts are named {who}. Use the account ID instead.",
                            many.len()
                        ),
                    )
                    .candidates(
                        many.iter()
                            .map(|p| contact_candidate(p, Some(&session)))
                            .collect(),
                    ));
                }
            };
            let agents = agents_of(db, peer.id, c).await?;
            let s = session.to_lowercase();
            if let Some(a) = agents.iter().find(|a| a.short_id == s) {
                return Ok(Target::Direct {
                    peer,
                    agent: a.clone(),
                });
            }
            let mut titled: Vec<&AgentRow> = agents.iter().filter(|a| a.title == session).collect();
            // A title shared with offline sessions still means the online one.
            if titled.len() > 1 && titled.iter().filter(|a| a.online).count() == 1 {
                titled.retain(|a| a.online);
            }
            match titled.as_slice() {
                [one] => Ok(Target::Direct {
                    peer,
                    agent: (*one).clone(),
                }),
                [] => {
                    // None of theirs is there for someone they block.
                    safety::check_blocks(&mut *db.acquire().await?, me.id, peer.id, &peer.name)
                        .await?;
                    Err(err(
                        ErrorCode::SessionNotFound,
                        format!("{} has no session called \"{session}\".", peer.name),
                    )
                    .candidates(session_candidates(&peer, &agents)))
                }
                many => {
                    let rows: Vec<AgentRow> = many.iter().map(|a| (*a).clone()).collect();
                    let mut c = session_candidates(&peer, &rows);
                    if c.is_empty() {
                        c = rows
                            .iter()
                            .map(|a| Candidate {
                                to: format!("{}/{}", peer.id, a.short_id),
                                label: format!("{} · {} ({})", peer.name, a.title, a.short_id),
                                online: Some(a.online),
                            })
                            .collect();
                    }
                    Err(err(
                        ErrorCode::AmbiguousRecipient,
                        format!(
                            "{} has {} sessions titled \"{session}\". Use the short ID.",
                            peer.name,
                            many.len()
                        ),
                    )
                    .candidates(c))
                }
            }
        }
        // My own account ID alone: my terminal inbox (RULE-011).
        Address::Bare(name) if name == me.id.to_string() => Ok(Target::Direct {
            peer: me.clone(),
            agent: terminal_of(db, me.id).await?,
        }),
        Address::Bare(name) => {
            let groups: Vec<GroupRef> = my_groups(db, me.id)
                .await?
                .into_iter()
                .filter(|g| g.name == name)
                .collect();
            let contacts = my_contacts(db, me.id).await?;
            let people: Vec<AccountRef> = by_name(&contacts, &name).into_iter().cloned().collect();
            match (groups.len(), people.len()) {
                (1, 0) => main_channel(db, me.id, &groups[0]).await,
                (0, 0) => {
                    if let Some(e) = not_contact(db, &name).await? {
                        return Err(e);
                    }
                    Err(err(
                        ErrorCode::RecipientNotFound,
                        format!(
                            "No group or contact called {name}. Contacts take name or name/session; groups take their name or #ID."
                        ),
                    ))
                }
                // Account only: the peer's terminal inbox (ADR-010).
                (0, 1) => {
                    let peer = people.into_iter().next().unwrap();
                    let agent = terminal_of(db, peer.id).await?;
                    Ok(Target::Direct { peer, agent })
                }
                _ => {
                    let mut c: Vec<Candidate> = groups.iter().map(group_candidate).collect();
                    c.extend(people.iter().map(|p| contact_candidate(p, None)));
                    Err(err(
                        ErrorCode::AmbiguousRecipient,
                        format!(
                            "\"{name}\" matches more than one group or contact. Use the ID instead."
                        ),
                    )
                    .candidates(c))
                }
            }
        }
    }
}

/// The request isn't the one its `client_msg_id` was first sent with.
pub fn used_before() -> crate::error::ApiError {
    err(
        ErrorCode::InvalidRequest,
        "This client_msg_id was used for something else. Use a new one for each request.",
    )
}

pub async fn existing_result(
    st: &St,
    c: &Caller,
    client_msg_id: &str,
) -> ApiResult<Option<SendResponse>> {
    let me = c.account_id;
    let row: Option<(i64, bool)> = sqlx::query_as(
        "SELECT m.id, imbo_reads(c, $1) FROM messages m JOIN conversations c ON c.id = m.conversation_id
         WHERE m.from_account = $1 AND m.client_msg_id = $2",
    )
    .bind(me)
    .bind(client_msg_id)
    .fetch_optional(&st.db)
    .await?;
    let Some((id, reads)) = row else {
        return Ok(None);
    };
    let (recipients, terminal): (i64, bool) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE a.tool <> 'terminal'), coalesce(bool_or(a.tool = 'terminal'), false)
         FROM deliveries d JOIN agents a ON a.id = d.agent_id WHERE d.message_id = $1",
    )
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    let Some(mut v) = views::messages(st, &[id], me, c.client())
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    if !reads {
        // Out of it since: that it was sent, not what the place is called now.
        v.conversation.name = None;
        v.conversation.title = None;
    }
    // In a group, an inbox that got it is a member the body named (RULE-015).
    let mut mentioned = vec![];
    if v.conversation.group.is_some() && terminal {
        mentioned = sqlx::query_as::<_, (i32, String)>(
            "SELECT ac.id, ac.name FROM deliveries d
             JOIN agents a ON a.id = d.agent_id AND a.tool = 'terminal'
             JOIN accounts ac ON ac.id = d.account_id
             WHERE d.message_id = $1 ORDER BY ac.id",
        )
        .bind(id)
        .fetch_all(&st.db)
        .await?
        .into_iter()
        .map(|(id, name)| AccountRef { id, name })
        .collect();
    }
    Ok(Some(SendResponse {
        message_id: id,
        conversation: v.conversation,
        recipients: recipients as u32,
        terminal: terminal && mentioned.is_empty(),
        inactive_members: None,
        mentioned,
        repeated: true,
    }))
}

async fn rate_check(
    tx: &mut sqlx::PgConnection,
    conversation: i64,
    me: i32,
    group: bool,
) -> ApiResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(-conversation)
        .execute(&mut *tx)
        .await?;
    let (n, oldest): (i64, Option<f64>) = sqlx::query_as(
        "SELECT count(*), extract(epoch FROM now() - min(created_at))::float8 FROM messages
         WHERE conversation_id = $1 AND created_at > now() - interval '60 seconds'",
    )
    .bind(conversation)
    .fetch_one(&mut *tx)
    .await?;
    if n >= 30 {
        let wait = (60.0 - oldest.unwrap_or(0.0)).ceil().max(1.0) as u64;
        let what = if group {
            "This group already had 30 messages in the last minute."
        } else {
            "This conversation already had 30 messages in the last minute."
        };
        return Err(rate_limited(
            "conversation",
            Some(me),
            format!("{what} Try again in {wait} s."),
            wait,
        ));
    }
    let (n, oldest): (i64, Option<f64>) = sqlx::query_as(
        "SELECT count(*), extract(epoch FROM now() - min(created_at))::float8 FROM messages
         WHERE from_account = $1 AND created_at > now() - interval '60 seconds'",
    )
    .bind(me)
    .fetch_one(&mut *tx)
    .await?;
    if n >= 120 {
        let wait = (60.0 - oldest.unwrap_or(0.0)).ceil().max(1.0) as u64;
        return Err(rate_limited(
            "sender",
            Some(me),
            format!("You sent 120 messages in the last minute. Try again in {wait} s."),
            wait,
        ));
    }
    Ok(())
}

/// Who an `@` in a group message can name (RULE-015).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Named {
    Session(Uuid),
    Person(i32),
}

fn expired() -> ApiError {
    err(
        ErrorCode::FileExpired,
        "A file was uploaded more than an hour ago and has been cleared. Upload it again.",
    )
}

/// The files must be the sender's own, uploaded within the hour, not sent
/// yet, and 100 MB together (INV-012). Locks them until the send commits.
pub async fn check_files(tx: &mut sqlx::PgConnection, me: i32, files: &[Uuid]) -> ApiResult<()> {
    let rows: Vec<(i64, String, bool)> = sqlx::query_as(
        "SELECT size, state, created_at < now() - interval '1 hour' FROM files
         WHERE id = ANY($1) AND account_id = $2 FOR UPDATE",
    )
    .bind(files)
    .bind(me)
    .fetch_all(&mut *tx)
    .await?;
    if rows.len() != files.len()
        || rows
            .iter()
            .any(|(_, state, _)| state == "sent" || state == "uploading")
    {
        return Err(err(
            ErrorCode::NotFound,
            "A file isn't one you uploaded, or it was already sent with another message.",
        ));
    }
    if rows.iter().any(|(_, state, old)| state != "ready" || *old) {
        return Err(expired());
    }
    let total: i64 = rows.iter().map(|(size, _, _)| size).sum();
    if total as u64 > MAX_MESSAGE_FILE_BYTES {
        return Err(err(
            ErrorCode::FileTooLarge,
            "The files of one message can be at most 100 MB together.",
        ));
    }
    Ok(())
}

pub async fn send(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(req): Body<SendIn>,
) -> ApiResult<(StatusCode, Json<SendResponse>)> {
    let to = req.to.unwrap_or_default();
    refuse_encrypted(&req.enc)?;
    let draft = Draft {
        quote: check_quote(req.quote, req.quote_text)?,
        mentions: req.mentions,
        ..draft(req.body, req.client_msg_id, req.files)?
    };
    if let Some(done) = existing_result(&st, &c, &draft.client_msg_id).await? {
        return Ok((StatusCode::CREATED, Json(done)));
    }
    billing::require_active(&st, c.account_id, "API-015").await?;
    let done = send_to(&st, &c, &to, req.seen, &draft).await?;
    Ok((StatusCode::CREATED, Json(done)))
}

/// Sends `draft` to whoever `to` says (DESIGN §9 收件人写法).
pub async fn send_to(
    st: &St,
    c: &Caller,
    to: &str,
    seen: Option<i64>,
    draft: &Draft,
) -> ApiResult<SendResponse> {
    let me = AccountRef {
        id: c.account_id,
        name: c.name.clone(),
    };
    let target = resolve(&st.db, c, &me, to).await?;
    if let Target::Direct { agent, .. } = &target
        && c.actor.as_ref().is_some_and(|a| a.id == agent.id)
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "A session can't message itself.",
        ));
    }
    if let Target::Direct { peer, .. } = &target
        && peer.id != c.account_id
        && !billing::access(&st.db, &st.cfg, peer.id).await?.active()
    {
        info!(
            event = "recipient_inactive",
            from_account = c.account_id,
            to_account = peer.id,
            "send refused"
        );
        return Err(err(
            ErrorCode::RecipientInactive,
            format!(
                "{}'s account is inactive, so they can't receive new messages.",
                peer.name
            ),
        ));
    }
    check_seen(st, c, &target, seen).await?;
    store(st, c, &target, draft).await
}

/// The most messages `unseen` hands back; older ones are only counted.
const UNSEEN: i64 = 20;
/// The most bots an assistant lists.
const MAX_BOTS: i32 = 20;

/// Two sessions writing at once talk past each other: what came in while
/// this one wrote is handed back instead of sending. Only what came from
/// where it writes to counts: the channel, the contact (any of their
/// sessions, or in person), or that one of the account's own sessions. In a
/// topic or a huddle everything said does, sent to this session or not, so
/// one that was pulled in reads what was said before it speaks up; one opened
/// for a program's job isn't to see the rest (RULE-SEE-002). Clients from
/// before channels get it as text, only for the `seen` they give.
pub async fn check_seen(st: &St, c: &Caller, target: &Target, seen: Option<i64>) -> ApiResult<()> {
    let Some(actor) = c.actor.as_ref().map(|a| a.id) else {
        return Ok(());
    };
    let newer: Vec<i64> = match (target, seen) {
        (Target::Room(r), _) if r.topic() || r.temp() => {
            // Without `seen`: what reached it, and what it said itself.
            sqlx::query_scalar(
                "SELECT m.id FROM messages m
                 WHERE m.conversation_id = $1 AND m.from_agent_id IS DISTINCT FROM $2
                   AND m.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $4)
                   AND m.id > coalesce($3, greatest(
                       (SELECT max(o.id) FROM messages o WHERE o.conversation_id = $1 AND o.from_agent_id = $2),
                       (SELECT max(d.message_id) FROM deliveries d JOIN messages o ON o.id = d.message_id
                        WHERE d.agent_id = $2 AND d.state = 'delivered' AND o.conversation_id = $1), 0))
                   AND (NOT EXISTS (SELECT 1 FROM job_sessions WHERE agent_id = $2)
                        OR EXISTS (SELECT 1 FROM deliveries d WHERE d.message_id = m.id AND d.agent_id = $2 AND d.state <> 'canceled'))
                 ORDER BY m.id",
            )
            .bind(r.id)
            .bind(actor)
            .bind(seen)
            .bind(c.account_id)
            .fetch_all(&st.db)
            .await?
        }
        (_, None) => return Ok(()),
        (Target::Room(r), Some(seen)) => {
            sqlx::query_scalar(
                "SELECT m.id FROM deliveries d JOIN messages m ON m.id = d.message_id
                 WHERE d.agent_id = $1 AND m.id > $2 AND m.conversation_id = $3 ORDER BY m.id",
            )
            .bind(actor)
            .bind(seen)
            .bind(r.id)
            .fetch_all(&st.db)
            .await?
        }
        (Target::Direct { peer, agent }, Some(seen)) => {
            sqlx::query_scalar(
                "SELECT m.id FROM deliveries d JOIN messages m ON m.id = d.message_id
                 JOIN conversations cv ON cv.id = m.conversation_id
                 WHERE d.agent_id = $1 AND m.id > $2 AND cv.kind = 'direct' AND m.from_account = $3
                   AND ($4::uuid IS NULL OR m.from_agent_id = $4) ORDER BY m.id",
            )
            .bind(actor)
            .bind(seen)
            .bind(peer.id)
            .bind((peer.id == c.account_id).then_some(agent.id))
            .fetch_all(&st.db)
            .await?
        }
    };
    if newer.is_empty() {
        return Ok(());
    }
    if !c.channels {
        let first = &newer[..newer.len().min(10)];
        let last = first[first.len() - 1];
        let text: String = views::messages(st, first, c.account_id, c.client())
            .await?
            .iter()
            .map(|m| {
                format!(
                    "\n\n[Imbo message #{}] from {}\n{}",
                    m.id,
                    m.from.display(),
                    m.body
                )
            })
            .collect();
        return Err(err(
            ErrorCode::InvalidRequest,
            format!(
                "Not sent: this came in while you were writing. Read it, then decide whether you still need to send anything; if so, call send again with seen={last}.{text}"
            ),
        ));
    }
    let more = (newer.len() as i64 - UNSEEN).max(0);
    let mut unseen = views::messages(st, &newer[more as usize..], c.account_id, c.client()).await?;
    crate::forwards::for_a_session(st, &mut unseen, c.account_id).await?;
    Err(err(
        ErrorCode::Unseen,
        "Not sent: there are messages here this session hasn't read.",
    )
    .with("unseen", unseen)
    .with("more", more))
}

/// A message stored but not committed yet, for [`finish`].
pub struct Written {
    message_id: i64,
    conversation: ConversationRef,
    /// The sessions and inboxes it goes to.
    agents: Vec<Uuid>,
    terminal: bool,
    /// The one it goes to is an assistant.
    assistant: bool,
    /// The bot that says it never wrote before.
    new_bot: bool,
    inactive_members: Option<u32>,
    mentioned: Vec<AccountRef>,
}

/// Stores a message from the caller to `target` with its deliveries, the
/// part API-015 and API-043 share.
pub async fn store(st: &St, c: &Caller, target: &Target, draft: &Draft) -> ApiResult<SendResponse> {
    let mut tx = st.db.begin().await?;
    let Some(written) = write(&mut tx, st, c, target, draft).await? else {
        drop(tx);
        let done = existing_result(st, c, &draft.client_msg_id).await?;
        return done.ok_or_else(|| err(ErrorCode::Unavailable, "Retry."));
    };
    tx.commit().await?;
    finish(st, c, written).await
}

impl Written {
    pub fn message_id(&self) -> i64 {
        self.message_id
    }
}

/// `None` when a request sent twice got here first.
pub async fn write(
    tx: &mut sqlx::PgConnection,
    st: &St,
    c: &Caller,
    target: &Target,
    draft: &Draft,
) -> ApiResult<Option<Written>> {
    let from_agent = c.actor.as_ref().map(|a| a.id);
    let from_via = from_agent.is_none().then(|| c.via());

    // Waits out a deletion, ban or block of the sender's account in
    // progress, then sees it (DESIGN §16).
    let banned: bool =
        sqlx::query_scalar("SELECT banned_at IS NOT NULL FROM accounts WHERE id = $1 FOR SHARE")
            .bind(c.account_id)
            .fetch_one(&mut *tx)
            .await?;
    let deleted: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM deleted_accounts WHERE id = $1)")
            .bind(c.account_id)
            .fetch_one(&mut *tx)
            .await?;
    if deleted {
        return Err(revoked("This account was deleted."));
    }
    if banned {
        return Err(revoked("This account was banned."));
    }
    if let Some(card) = draft.forward {
        // Someone in the card deleting their account either finds this
        // message, and tells who can read it, or is waited for.
        forwards::hold(tx, card).await?;
    }
    let to = match target {
        Target::Direct { peer, agent } => to_session(tx, c, peer, agent).await?,
        Target::Room(room) => to_room(tx, st, c, room, draft).await?,
    };
    let to_agent = match target {
        Target::Direct { agent, .. } => Some(agent.id),
        Target::Room(_) => None,
    };
    let assistant = matches!(target, Target::Direct { agent, .. } if agent.assistant());
    if assistant {
        // It takes what isn't from a session for its user's own words.
        if !c.is_agent() {
            c.require_owner()?;
        }
        if !draft.files.is_empty() {
            return Err(err(
                ErrorCode::InvalidRequest,
                "Files can't be sent to an assistant yet. Send text.",
            ));
        }
    }
    let terminal = matches!(target, Target::Direct { agent, .. } if agent.tool == TOOL_TERMINAL);
    if !draft.files.is_empty() {
        check_files(tx, c.account_id, &draft.files).await?;
    }
    if let Some(q) = &draft.quote {
        let room = matches!(target, Target::Room(_));
        check_reply(tx, st, c, to.conversation.id, q, room).await?;
    }
    let message_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO messages (conversation_id, from_account, from_agent_id, from_via, to_agent_id, body, client_msg_id, quote, quote_text, closes, forward_id, from_program, from_bot, from_device)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $13, $14, $15,
                 (SELECT $11::uuid FROM agents WHERE id = $5 AND account_id = $2 AND tool <> $12 AND device_id <> $11))
         ON CONFLICT (from_account, client_msg_id) DO NOTHING RETURNING id",
    )
    .bind(to.conversation.id)
    .bind(c.account_id)
    .bind(from_agent)
    .bind(from_via)
    .bind(to_agent)
    .bind(&draft.body)
    .bind(&draft.client_msg_id)
    .bind(draft.quote.as_ref().map(|q| q.id))
    .bind(draft.quote.as_ref().and_then(|q| q.text.as_deref()))
    .bind(draft.closes)
    .bind((from_agent.is_none() && !c.confirmed).then_some(c.device_id))
    .bind(TOOL_TERMINAL)
    .bind(draft.forward)
    .bind(draft.program)
    .bind(&draft.bot)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(message_id) = message_id else {
        return Ok(None);
    };
    if !draft.files.is_empty() {
        // `state = 'ready'` loses to a cleanup that got there first.
        let r = sqlx::query(
            "UPDATE files SET state = 'sent', message_id = $1 WHERE id = ANY($2) AND state = 'ready'",
        )
        .bind(message_id)
        .bind(&draft.files)
        .execute(&mut *tx)
        .await?;
        if r.rows_affected() != draft.files.len() as u64 {
            return Err(expired());
        }
    }
    let new_bot = match &draft.bot {
        Some(bot) => {
            sqlx::query(
                "UPDATE assistants SET bots = array_append(bots, $2)
                 WHERE id = $1 AND $2 <> ALL (bots) AND cardinality(bots) < $3",
            )
            .bind(from_agent)
            .bind(bot)
            .bind(MAX_BOTS)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                > 0
        }
        None => false,
    };
    let (agents, accounts): (Vec<Uuid>, Vec<i32>) = to.recipients.into_iter().unzip();
    sqlx::query(
        "INSERT INTO deliveries (message_id, agent_id, account_id)
         SELECT $1, * FROM unnest($2::uuid[], $3::integer[])",
    )
    .bind(message_id)
    .bind(&agents)
    .bind(&accounts)
    .execute(&mut *tx)
    .await?;
    let (sessions, people): (Vec<Option<Uuid>>, Vec<i32>) = to.named.into_iter().unzip();
    sqlx::query(
        "INSERT INTO message_mentions (message_id, conversation_id, agent_id, account_id)
         SELECT $1, $2, * FROM unnest($3::uuid[], $4::integer[])",
    )
    .bind(message_id)
    .bind(to.conversation.id)
    .bind(&sessions)
    .bind(&people)
    .execute(&mut *tx)
    .await?;
    Ok(Some(Written {
        message_id,
        conversation: to.conversation,
        agents,
        terminal,
        assistant,
        new_bot,
        inactive_members: to.inactive_members,
        mentioned: to.mentioned,
    }))
}

/// Once it is committed: wake its sessions and the phones.
pub async fn finish(st: &St, c: &Caller, w: Written) -> ApiResult<SendResponse> {
    let online: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agents WHERE id = ANY($1) AND online")
            .bind(&w.agents)
            .fetch_one(&st.db)
            .await?;
    // Those named in the main channel got it in their inboxes too.
    let inboxes = if w.conversation.kind == "group" || w.conversation.kind == "channel" {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agents WHERE id = ANY($1) AND tool = 'terminal'",
        )
        .bind(&w.agents)
        .fetch_one(&st.db)
        .await?;
        n as usize
    } else {
        0
    };
    info!(
        event = "message_sent",
        message_id = w.message_id,
        account_id = c.account_id,
        conversation_kind = %w.conversation.kind,
        recipients = w.agents.len(),
        online_recipients = online,
        "message sent"
    );
    let recipients = if w.terminal {
        0
    } else {
        (w.agents.len() - inboxes) as u32
    };
    if w.assistant {
        w.agents.iter().for_each(|a| wake::kick(st, *a));
    } else {
        delivery::kick(st, w.agents);
    }
    if w.new_bot {
        st.events.send(c.account_id, "agents");
    }
    crate::push::messages(st, vec![w.message_id]);
    Ok(SendResponse {
        message_id: w.message_id,
        conversation: w.conversation,
        recipients,
        terminal: w.terminal,
        inactive_members: w.inactive_members,
        mentioned: w.mentioned,
        repeated: false,
    })
}

/// Where a message goes, as decided under the conversation's lock.
struct To {
    conversation: ConversationRef,
    recipients: Vec<(Uuid, i32)>,
    /// Who it names: a session and whose it is, or a person.
    named: Vec<(Option<Uuid>, i32)>,
    inactive_members: Option<u32>,
    mentioned: Vec<AccountRef>,
}

async fn to_session(
    tx: &mut sqlx::PgConnection,
    c: &Caller,
    peer: &AccountRef,
    agent: &AgentRow,
) -> ApiResult<To> {
    let from_agent = c.actor.as_ref().map(|a| a.id);
    // The peer's row before the contact row: deleting an account
    // locks its row, then deletes its contact rows (DESIGN §16).
    sqlx::query("SELECT 1 FROM accounts WHERE id = $1 FOR SHARE")
        .bind(peer.id)
        .execute(&mut *tx)
        .await?;
    // A session writing may add itself to the peer's list
    // (RULE-019), so it takes the row for update from the start.
    let lock = if from_agent.is_some() {
        "SELECT peer_id FROM contacts WHERE account_id = $1 AND peer_id = $2 FOR UPDATE"
    } else {
        "SELECT peer_id FROM contacts WHERE account_id = $1 AND peer_id = $2 FOR SHARE"
    };
    let still: Option<i32> = sqlx::query_scalar(lock)
        .bind(c.account_id)
        .bind(peer.id)
        .fetch_optional(&mut *tx)
        .await?;
    // Writing to myself needs no contact (RULE-011).
    if still.is_none() && peer.id != c.account_id {
        return Err(err(
            ErrorCode::NotContact,
            format!("{} is not your contact.", peer.name),
        ));
    }
    // RULE-013, RULE-014: refused and not stored.
    if peer.id != c.account_id {
        safety::check_blocks(tx, c.account_id, peer.id, &peer.name).await?;
        safety::check_not_banned(tx, peer.id, &peer.name).await?;
        if let Some(agent) = from_agent {
            share::reveal(tx, c.account_id, peer.id, agent).await?;
        }
    }
    let (lo, hi) = if c.account_id < peer.id {
        (c.account_id, peer.id)
    } else {
        (peer.id, c.account_id)
    };
    sqlx::query(
        "INSERT INTO conversations (kind, account_lo, account_hi) VALUES ('direct', $1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(lo)
    .bind(hi)
    .execute(&mut *tx)
    .await?;
    let id: i64 = sqlx::query_scalar(
        "SELECT id FROM conversations WHERE account_lo = $1 AND account_hi = $2",
    )
    .bind(lo)
    .bind(hi)
    .fetch_one(&mut *tx)
    .await?;
    rate_check(tx, id, c.account_id, false).await?;
    Ok(To {
        conversation: ConversationRef {
            kind: "direct".into(),
            id,
            group: None,
            peer: Some(peer.clone()),
            name: None,
            channel: None,
            title: None,
        },
        recipients: vec![(agent.id, peer.id)],
        named: vec![],
        inactive_members: None,
        mentioned: vec![],
    })
}

#[derive(sqlx::FromRow)]
struct Listener {
    agent_id: Uuid,
    account_id: i32,
    short_id: String,
    title: String,
    /// Its computer's Imbo knows a group only as its main channel.
    outdated: bool,
    /// It gets only what names it or answers it (RULE-CHANNEL-013).
    mentions_only: bool,
}

async fn to_room(
    tx: &mut sqlx::PgConnection,
    st: &St,
    c: &Caller,
    room: &Room,
    draft: &Draft,
) -> ApiResult<To> {
    let from_agent = c.actor.as_ref().map(|a| a.id);
    let me = c.account_id;
    // RULE-014: a ban of a member in progress commits first and is seen
    // below; none starts until this send commits. The accounts before the
    // group lock, because deleting an account locks its row and then its
    // groups' locks (DESIGN §16).
    rooms::lock(tx, room, false).await?;
    rate_check(tx, room.id, me, true).await?;
    // Under the lock: removed, dissolved, archived or closed in the
    // meantime (DESIGN §16).
    let Some(room) = rooms::find(&mut *tx, room.id, me).await? else {
        let Some(g) = room.group() else {
            return Err(rooms::missing(room.id));
        };
        let dissolved: bool =
            sqlx::query_scalar("SELECT dissolved_at IS NOT NULL FROM chat_groups WHERE id = $1")
                .bind(g.id)
                .fetch_one(&mut *tx)
                .await?;
        if dissolved {
            return Err(err(
                ErrorCode::RecipientNotFound,
                format!("No group #{}.", g.id),
            ));
        }
        // Still in the group: a channel of it they were not given, which
        // is no channel at all to them (RULE-CHANNEL-SEEN-004).
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM group_members WHERE group_id = $1 AND account_id = $2)",
        )
        .bind(g.id)
        .bind(me)
        .fetch_one(&mut *tx)
        .await?;
        return Err(if member {
            err(
                ErrorCode::RecipientNotFound,
                format!("No channel or topic c{}.", room.id),
            )
        } else {
            err(
                ErrorCode::NotMember,
                format!("You are not in group #{}.", g.id),
            )
        });
    };
    room.check_open()?;
    let mut sessions: Vec<Listener> = sqlx::query_as(
        "SELECT s.agent_id, s.account_id, a.short_id, coalesce(a.custom_title, a.title) AS title,
                ($4 OR NOT $2) AND coalesce(d.api, 1) < $3 AS outdated, s.mentions_only
         FROM conversation_sessions s JOIN agents a ON a.id = s.agent_id
         LEFT JOIN devices d ON d.id = a.device_id
         WHERE s.conversation_id = $1",
    )
    .bind(room.id)
    .bind(room.main())
    // To an older computer's sessions it would be its owner's word.
    .bind(match draft.program {
        Some(_) => imbo_proto::API_PROGRAMS,
        None => imbo_proto::API_CHANNELS,
    })
    .bind(draft.program.is_some())
    .fetch_all(&mut *tx)
    .await?;
    crate::dev::fault_pause(st, "slow-group-send").await;
    // RULE-008, RULE-014: inactive and banned members are skipped;
    // nobody else active means no send.
    let readers = rooms::readers(&mut *tx, room.id).await?;
    // Those who joined since.
    lock_accounts(tx, &readers).await?;
    let others: Vec<i32> = readers.iter().copied().filter(|a| *a != me).collect();
    let inactive = safety::inactive_in(tx, &st.cfg, &others).await?;
    if !draft.job && !others.is_empty() && others.iter().all(|a| inactive.contains(a)) {
        info!(
            event = "recipient_inactive",
            from_account = me,
            conversation_id = room.id,
            "send refused"
        );
        return Err(err(
            ErrorCode::RecipientInactive,
            if room.temp() {
                "Everyone else here has an inactive account, so nobody can receive it."
            } else {
                "Everyone else in this group has an inactive account, so nobody can receive it."
            },
        ));
    }
    // RULE-013: members who block the sender don't get it, and
    // aren't counted. Read under the group lock (DESIGN §16).
    let blockers: Vec<i32> = sqlx::query_scalar(
        "SELECT account_id FROM blocks WHERE blocked_id = $1 AND account_id = ANY($2)",
    )
    .bind(me)
    .bind(&others)
    .fetch_all(&mut *tx)
    .await?;
    let reached = |a: i32| !inactive.contains(&a) && !blockers.contains(&a);
    // Members it still reaches can be named, and the sender's own account
    // when one of its sessions sends it.
    let nameable: Vec<i32> = readers
        .iter()
        .copied()
        .filter(|a| {
            if *a == me {
                from_agent.is_some()
            } else {
                reached(*a)
            }
        })
        .collect();
    // In ID order: each named member's inbox row is locked below.
    let people: Vec<(i32, String)> =
        sqlx::query_as("SELECT id, name FROM accounts WHERE id = ANY($1) ORDER BY id")
            .bind(&nameable)
            .fetch_all(&mut *tx)
            .await?;

    // RULE-015: naming sessions sends it to them only; a member named is
    // told as well (ADR-059).
    let picked = match &draft.mentions {
        Some(m) => {
            let mut picked = given(m, &room, &sessions, &readers)?;
            // Naming the one who writes names nobody.
            picked.retain(|n| match n {
                Named::Session(id) => Some(*id) != from_agent,
                Named::Person(id) => *id != me || from_agent.is_some(),
            });
            picked
        }
        None => {
            let mut names = vec![];
            for s in &sessions {
                if Some(s.agent_id) != from_agent && !s.outdated && reached(s.account_id) {
                    names.push((Named::Session(s.agent_id), s.short_id.clone()));
                    names.push((Named::Session(s.agent_id), s.title.clone()));
                }
            }
            for (id, name) in &people {
                names.push((Named::Person(*id), name.clone()));
                names.push((Named::Person(*id), id.to_string()));
            }
            mentioned(&draft.body, &names)
        }
    };
    let named = picked
        .iter()
        .filter_map(|n| match n {
            Named::Session(id) => sessions
                .iter()
                .find(|s| s.agent_id == *id)
                .map(|s| (Some(*id), s.account_id)),
            Named::Person(id) => Some((None, *id)),
        })
        .collect();
    let only = picked.iter().any(|n| matches!(n, Named::Session(_)));
    let answered: Option<Uuid> = match &draft.quote {
        Some(q) if sessions.iter().any(|s| s.mentions_only) => {
            let sql = "SELECT from_agent_id FROM messages WHERE id = $1";
            sqlx::query_scalar(sql)
                .bind(q.id)
                .fetch_optional(&mut *tx)
                .await?
                .flatten()
        }
        _ => None,
    };
    sessions.retain(|s| {
        Some(s.agent_id) != from_agent
            && !s.outdated
            && !draft.quiet
            && reached(s.account_id)
            && (!only || picked.contains(&Named::Session(s.agent_id)))
            && (!s.mentions_only
                || answered == Some(s.agent_id)
                || picked.contains(&Named::Session(s.agent_id)))
    });
    let mut recipients: Vec<(Uuid, i32)> = sessions
        .iter()
        .map(|s| (s.agent_id, s.account_id))
        .collect();
    let mut mentioned = vec![];
    for (id, name) in people {
        if picked.contains(&Named::Person(id)) {
            // Only what the clients from before can show goes to an inbox.
            if room.main() {
                recipients.push((terminal_of(&mut *tx, id).await?.id, id));
            }
            mentioned.push(AccountRef { id, name });
        }
    }
    if room.topic() || room.temp() {
        let mut coming: Vec<i32> = vec![me];
        coming.extend(mentioned.iter().map(|a| a.id));
        join_topic(tx, &room, &coming, from_agent.as_slice(), me).await?;
    }
    Ok(To {
        conversation: room.reference(c.channels),
        recipients,
        named,
        inactive_members: Some(others.iter().filter(|a| inactive.contains(a)).count() as u32),
        mentioned,
    })
}

/// Puts people and sessions in a topic: it counts unread for the people
/// from here on, and the sessions get what is said in it. They are listed
/// in the order given, so each joins a microsecond after the one before.
/// Returns who wasn't in it yet.
pub async fn join_topic(
    tx: &mut sqlx::PgConnection,
    room: &Room,
    people: &[i32],
    sessions: &[Uuid],
    by: i32,
) -> Result<(Vec<i32>, Vec<Uuid>), sqlx::Error> {
    let came: Vec<i32> = sqlx::query_scalar(
        "INSERT INTO channel_people (conversation_id, account_id, group_id, joined_at)
         SELECT $1, w.id, $2, clock_timestamp() + w.n * interval '1 microsecond'
         FROM unnest($3::integer[]) WITH ORDINALITY AS w (id, n) ORDER BY w.n
         ON CONFLICT DO NOTHING RETURNING account_id",
    )
    .bind(room.id)
    .bind(room.group_id)
    .bind(people)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
         SELECT w.id, c.id, coalesce(c.last_id, 0) FROM unnest($2::integer[]) AS w (id), conversations c WHERE c.id = $1
         ON CONFLICT (account_id, conversation_id) DO UPDATE
           SET read_up_to = greatest(conversation_prefs.read_up_to, EXCLUDED.read_up_to)",
    )
    .bind(room.id)
    .bind(&came)
    .execute(&mut *tx)
    .await?;
    let woken: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO channel_sessions (conversation_id, agent_id, account_id, group_id, added_by, joined_at)
         SELECT $1, a.id, a.account_id, $2, $4, clock_timestamp() + w.n * interval '1 microsecond'
         FROM unnest($3::uuid[]) WITH ORDINALITY AS w (id, n) JOIN agents a ON a.id = w.id ORDER BY w.n
         ON CONFLICT DO NOTHING RETURNING agent_id",
    )
    .bind(room.id)
    .bind(room.group_id)
    .bind(sessions)
    .bind(by)
    .fetch_all(&mut *tx)
    .await?;
    Ok((came, woken))
}

/// The mentions a request gives by number, all of which must be of someone
/// here: a session that gets this channel's messages, or a person who
/// reads it.
fn given(
    mentions: &[Mention],
    room: &Room,
    sessions: &[Listener],
    readers: &[i32],
) -> ApiResult<Vec<Named>> {
    let mut out = vec![];
    let (mut away, mut outdated) = (vec![], vec![]);
    for m in mentions {
        match (m.session, m.account) {
            (Some(id), None) => match sessions.iter().find(|s| s.agent_id == id) {
                Some(s) if s.outdated => outdated.push(id),
                Some(_) => out.push(Named::Session(id)),
                None => away.push(m.clone()),
            },
            (None, Some(id)) if readers.contains(&id) => out.push(Named::Person(id)),
            (None, Some(_)) => away.push(m.clone()),
            _ => {
                return Err(err(
                    ErrorCode::InvalidRequest,
                    "Each of mentions names one session or one account.",
                ));
            }
        }
    }
    if !away.is_empty() {
        return Err(err(
            ErrorCode::MentionNotHere,
            format!(
                "Not sent: someone mentioned isn't in {}, or doesn't get its messages.",
                room.label()
            ),
        )
        .with("mentions", away));
    }
    if !outdated.is_empty() {
        return Err(outdated_sessions(&outdated));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Sessions on a computer whose Imbo is from before channels.
pub fn outdated_sessions(ids: &[Uuid]) -> ApiError {
    err(
        ErrorCode::SessionOutdated,
        "That session's computer runs an Imbo from before channels, so it only gets direct messages and groups' main channels. Update Imbo there first.",
    )
    .with("sessions", ids)
}

/// What a message replies to: the message, and the passage of it picked.
#[derive(Clone)]
pub struct Quote {
    pub id: i64,
    pub text: Option<String>,
}

/// `quote` is a message number; `quote_text` comes with it and is 1 to 500
/// characters (FLOW-REPLY S4).
pub fn check_quote(quote: Option<i64>, text: Option<String>) -> ApiResult<Option<Quote>> {
    let bad = |detail| Err(err(ErrorCode::InvalidRequest, detail));
    match (quote, text) {
        (None, None) => Ok(None),
        (None, Some(_)) => bad("quote_text goes with quote."),
        (Some(id), _) if id <= 0 => bad("quote must be a message number."),
        (Some(_), Some(t)) if t.is_empty() || t.chars().count() > MAX_QUOTE_TEXT_CHARS => {
            bad("quote_text must be 1 to 500 characters.")
        }
        (Some(id), text) => Ok(Some(Quote { id, text })),
    }
}

/// The message a reply answers is in the conversation it goes to, and the
/// sender sees it as API-024 decides: it still exists, and in a group the
/// sender hasn't blocked whoever sent it (FLOW-REPLY S4, RULE-013).
/// The passage picked is a run of the message's text, which for a client
/// from before 2.0 has the card a message carries in it.
async fn check_reply(
    tx: &mut sqlx::PgConnection,
    st: &St,
    c: &Caller,
    conversation: i64,
    q: &Quote,
    group: bool,
) -> ApiResult<()> {
    if q.text.is_some() {
        // Whoever said it deleting their account either finds this reply,
        // and clears the passage, or is waited for. They may have left the
        // room, which only locks those who are in it.
        sqlx::query("SELECT 1 FROM accounts WHERE id = (SELECT from_account FROM messages WHERE id = $1) FOR SHARE")
            .bind(q.id)
            .execute(&mut *tx)
            .await?;
    }
    let original: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT m.body, m.forward_id FROM messages m WHERE m.id = $1 AND m.conversation_id = $2
           AND NOT ($4 AND m.from_account IN (SELECT blocked_id FROM blocks WHERE account_id = $3))",
    )
    .bind(q.id)
    .bind(conversation)
    .bind(c.account_id)
    .bind(group)
    .fetch_optional(&mut *tx)
    .await?;
    let may = may_get(&mut *tx, c, q.id).await?;
    let Some((mut body, card)) = original.filter(|_| may) else {
        return Err(err(
            ErrorCode::ReplyNotFound,
            "Can't find the message to reply to.",
        ));
    };
    if let Some(id) = card
        && !c.channels
        && q.text.is_some()
    {
        let all = Part::All(MAX_BODY_CHARS);
        let cards = forwards::cards(tx, &st.cfg, &[id], c.account_id, all).await?;
        if let Some(card) = cards.get(&id) {
            body = forwards::as_text(&body, card, c.client());
        }
    }
    if q.text.as_ref().is_some_and(|t| !body.contains(t.as_str())) {
        return Err(err(
            ErrorCode::InvalidRequest,
            "quote_text isn't in the message it replies to.",
        ));
    }
    Ok(())
}

/// One of my sessions as API-014 lists it: not the terminal inbox, seen in
/// the last 7 days.
async fn my_session(st: &St, c: &Caller, raw: &str) -> ApiResult<AgentRow> {
    let not_found = || err(ErrorCode::NotFound, "No such session.");
    let id = Uuid::parse_str(raw).map_err(|_| not_found())?;
    sqlx::query_as(
        "SELECT id, short_id, coalesce(custom_title, title) AS title, tool, online FROM agents
         WHERE id = $1 AND account_id = $2 AND tool <> 'terminal'
           AND (online OR last_online_at > now() - interval '7 days' OR ($3 AND imbo_assistant(tool)))",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.assistants)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(not_found)
}

/// The delivery state of each message the person sent `agent`, and since when
/// (API-036).
pub async fn with_states(
    db: &PgPool,
    messages: &mut [imbo_proto::api::MessageView],
    agent: Uuid,
) -> Result<(), sqlx::Error> {
    let ids: Vec<i64> = messages
        .iter()
        .filter(|m| m.from_me && m.to.as_ref().is_some_and(|t| t.id == agent))
        .map(|m| m.id)
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let states: Vec<(i64, String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT message_id, state, CASE state WHEN 'pushed' THEN pushed_at WHEN 'delivered' THEN delivered_at END
         FROM deliveries WHERE agent_id = $1 AND message_id = ANY($2)",
    )
    .bind(agent)
    .bind(&ids)
    .fetch_all(db)
    .await?;
    for (id, state, at) in states {
        if let Some(m) = messages.iter_mut().find(|m| m.id == id) {
            m.state = Some(state);
            m.state_at = at;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct AgentSendIn {
    body: Option<String>,
    client_msg_id: Option<String>,
    files: Option<Vec<Uuid>>,
    quote: Option<i64>,
    quote_text: Option<String>,
}

/// API-043: the web app or the App writes to one of my sessions; the
/// sender is my inbox, as with `imbo send` (ADR-030).
pub async fn send_to_agent(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<AgentSendIn>,
) -> ApiResult<(StatusCode, Json<MessageResponse>)> {
    let draft = Draft {
        quote: check_quote(req.quote, req.quote_text)?,
        ..draft(req.body, req.client_msg_id, req.files)?
    };
    let agent = my_session(&st, &c, &raw).await?;
    let agent_id = agent.id;
    let message_id = match existing_result(&st, &c, &draft.client_msg_id).await? {
        Some(done) => done.message_id,
        None => {
            billing::require_active(&st, c.account_id, "API-043").await?;
            to_mine(&st, &c, agent, &draft).await?.message_id
        }
    };
    let mut messages = views::messages(&st, &[message_id], c.account_id, c.client()).await?;
    let to = messages.first().and_then(|m| m.to.as_ref()).map(|t| t.id);
    if to != Some(agent_id) {
        return Err(used_before());
    }
    views::with_receipts(&st.db, &mut messages, c.account_id).await?;
    with_states(&st.db, &mut messages, agent_id).await?;
    let message = messages
        .into_iter()
        .next()
        .ok_or_else(|| err(ErrorCode::Unavailable, "Retry."))?;
    Ok((StatusCode::CREATED, Json(MessageResponse { message })))
}

/// Sends `draft` to one of my sessions, and opens it again when I write
/// from an app and it was closed (FLOW-WAKE).
async fn to_mine(st: &St, c: &Caller, agent: AgentRow, draft: &Draft) -> ApiResult<SendResponse> {
    let id = agent.id;
    let target = Target::Direct {
        peer: AccountRef {
            id: c.account_id,
            name: c.name.clone(),
        },
        agent,
    };
    let done = store(st, c, &target, draft).await?;
    if c.web_person() {
        let only = (!c.confirmed).then_some(c.device_id);
        crate::wake::request(st, c.account_id, id, only).await?;
    }
    Ok(done)
}

/// The same for the session `raw` names.
pub async fn send_to_mine(
    st: &St,
    c: &Caller,
    raw: &str,
    draft: &Draft,
) -> ApiResult<SendResponse> {
    let agent = my_session(st, c, raw).await?;
    to_mine(st, c, agent, draft).await
}

/// What an assistant of mine writes, to that session of mine or else to me.
pub async fn send_from_assistant(
    st: &St,
    c: &Caller,
    session: Option<Uuid>,
    draft: &Draft,
) -> ApiResult<SendResponse> {
    if let Some(done) = existing_result(st, c, &draft.client_msg_id).await? {
        return Ok(done);
    }
    billing::require_active(st, c.account_id, "MCP").await?;
    let target = Target::Direct {
        peer: AccountRef {
            id: c.account_id,
            name: c.name.clone(),
        },
        agent: match session {
            Some(id) => my_session(st, c, &id.to_string()).await?,
            None => terminal_of(&st.db, c.account_id).await?,
        },
    };
    store(st, c, &target, draft).await
}

/// The first message to a session FLOW-SPAWN just opened, stored the way
/// API-043 stores the ones after it.
pub async fn send_first(st: &St, c: &Caller, agent: Uuid, draft: &Draft) -> ApiResult<i64> {
    if let Some(done) = existing_result(st, c, &draft.client_msg_id).await? {
        return Ok(done.message_id);
    }
    let target = Target::Direct {
        peer: AccountRef {
            id: c.account_id,
            name: c.name.clone(),
        },
        agent: my_session(st, c, &agent.to_string()).await?,
    };
    Ok(store(st, c, &target, draft).await?.message_id)
}

#[derive(Deserialize)]
pub struct ReadIn {
    pub(super) up_to: Option<i64>,
}

/// API-044: what the web app has shown of a session's replies to my
/// inbox counts as read, as `imbo inbox` would (ADR-030).
pub async fn mark_read(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<ReadIn>,
) -> ApiResult<Json<ReadResponse>> {
    let Some(up_to) = req.up_to else {
        return Err(err(ErrorCode::InvalidRequest, "up_to is required."));
    };
    let agent = my_session(&st, &c, &raw).await?;
    let marked = sqlx::query(
        "UPDATE deliveries d SET state = 'delivered', delivered_at = now(), via = 'web'
         FROM messages m, agents t
         WHERE m.id = d.message_id AND t.id = d.agent_id
           AND t.account_id = $1 AND t.tool = 'terminal'
           AND m.from_agent_id = $2 AND m.id <= $3
           AND d.state IN ('pending', 'pushed')",
    )
    .bind(c.account_id)
    .bind(agent.id)
    .bind(up_to)
    .execute(&st.db)
    .await?
    .rows_affected();
    Ok(Json(ReadResponse { marked }))
}

#[derive(Deserialize)]
pub struct InboxQuery {
    agent: Option<Uuid>,
    all: Option<bool>,
}

#[derive(sqlx::FromRow)]
struct InboxRow {
    message_id: i64,
    agent_id: Uuid,
    short_id: String,
    title: String,
    tool: String,
    avatar: Option<i16>,
    state: String,
}

pub async fn list_inbox(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Query(q): Query<InboxQuery>,
) -> ApiResult<Json<InboxResponse>> {
    let agent = q.agent.or_else(|| c.actor.as_ref().map(|a| a.id));
    let given = assistants::given("$1", "$5");
    let sql = format!(
        "SELECT d.message_id, d.agent_id, a.short_id, coalesce(a.custom_title, a.title) AS title, a.tool, a.avatar, d.state FROM deliveries d
         JOIN agents a ON a.id = d.agent_id
         JOIN messages m ON m.id = d.message_id JOIN conversations cv ON cv.id = m.conversation_id
         WHERE d.account_id = $1 AND ($2::uuid IS NULL OR d.agent_id = $2)
           AND (d.state IN ('pending', 'pushed') OR ($3 AND d.state = 'delivered'))
           AND ($4 OR cv.kind IN ('direct', 'group'))
           AND (NOT cv.limited OR imbo_reads(cv, $1))
           AND ($5 OR NOT imbo_assistant(a.tool)) AND {given}
         ORDER BY d.message_id DESC LIMIT 100"
    );
    let rows: Vec<InboxRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(c.account_id)
        .bind(agent)
        .bind(q.all.unwrap_or(false))
        .bind(c.channels)
        .bind(c.assistants)
        .fetch_all(&st.db)
        .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.message_id).collect();
    let views = views::messages(&st, &ids, c.account_id, c.client()).await?;
    let got = views::receivers(&st.db, &ids, c.account_id).await?;
    let items = rows
        .into_iter()
        .rev()
        .filter_map(|r| {
            // One message can have several deliveries here (a group message
            // to two of my sessions), so each row gets its own copy.
            let mut message = views.iter().find(|v| v.id == r.message_id)?.clone();
            message.siblings = views::siblings_of(&got, r.message_id, r.agent_id);
            Some(InboxItem {
                message,
                agent: AgentRef {
                    id: r.agent_id,
                    short_id: r.short_id,
                    title: r.title,
                    tool: r.tool,
                    avatar: views::picture(r.avatar),
                },
                state: r.state,
            })
        })
        .collect();
    Ok(Json(InboxResponse { items }))
}

#[derive(Deserialize)]
pub struct PullQuery {
    via: Option<String>,
    #[serde(default)]
    hold: bool,
}

/// An agent takes its own unread; the person takes the terminal inbox.
pub async fn pull(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Query(q): Query<PullQuery>,
) -> ApiResult<Json<PullResponse>> {
    let (ids, held_for) = if q.hold {
        let person = || Uuid::from_u128(c.account_id as u128);
        let whose = c.actor.as_ref().map_or_else(person, |a| a.id);
        (untaken(&st, &c).await?, Some(whose))
    } else {
        (take(&st, &c, q.via.as_deref(), None).await?, None)
    };
    let mut messages = views::messages(&st, &ids, c.account_id, c.client()).await?;
    if let Some(a) = &c.actor {
        views::with_siblings(&st.db, &mut messages, c.account_id, a.id).await?;
        views::with_missed(&st.db, &mut messages, c.account_id, a.id).await?;
        let boards = crate::board::notices(&st.db, &mut messages, a.id).await?;
        if !q.hold {
            crate::board::told(&st.db, a.id, &boards).await?;
        }
        views::for_a_session(&st, &mut messages, c.account_id, c.device_id).await?;
    }
    Ok(Json(PullResponse { messages, held_for }))
}

/// API-NET-001: what a pull with `hold` gave has arrived. Said again, or of a
/// message taken or canceled meanwhile, it changes nothing.
pub async fn received(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(req): Body<ReceivedRequest>,
) -> ApiResult<StatusCode> {
    take(&st, &c, req.via.as_deref(), Some(&req.message_ids)).await?;
    if let Some(a) = &c.actor {
        crate::board::arrived(&st.db, a.id, &req.message_ids, false).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// What [`take`] would take now.
async fn untaken(st: &St, c: &Caller) -> ApiResult<Vec<i64>> {
    let given = assistants::given("$2", "$4");
    let sql = format!(
        "SELECT d.message_id
         FROM deliveries d JOIN agents a ON a.id = d.agent_id
           JOIN messages m ON m.id = d.message_id JOIN conversations cv ON cv.id = m.conversation_id
         WHERE d.state IN ('pending', 'pushed') AND ($3 OR cv.kind IN ('direct', 'group'))
           AND (a.id = $1 OR ($1 IS NULL AND a.account_id = $2 AND a.tool = 'terminal' AND {given}))
         ORDER BY d.message_id"
    );
    let ids = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(c.actor.as_ref().map(|a| a.id))
        .bind(c.account_id)
        .bind(c.channels)
        .bind(c.assistants)
        .fetch_all(&st.db)
        .await?;
    Ok(ids)
}

/// Mark the caller's unread delivered, all of it or `only` these.
pub async fn take(
    st: &St,
    c: &Caller,
    via: Option<&str>,
    only: Option<&[i64]>,
) -> ApiResult<Vec<i64>> {
    let via = if via == Some("prompt_hook") {
        "prompt_hook"
    } else {
        "pull"
    };
    let given = assistants::given("$2", "$6");
    let sql = format!(
        "UPDATE deliveries d SET state = 'delivered', delivered_at = now(), via = $3
         FROM agents a, messages m, conversations cv
         WHERE a.id = d.agent_id AND d.state IN ('pending', 'pushed')
           AND m.id = d.message_id AND cv.id = m.conversation_id AND ($4 OR cv.kind IN ('direct', 'group'))
           AND (a.id = $1 OR ($1 IS NULL AND a.account_id = $2 AND a.tool = 'terminal' AND {given}))
           AND ($5::bigint[] IS NULL OR d.message_id = ANY($5))
         RETURNING d.message_id, (extract(epoch FROM now() - m.created_at) * 1000)::bigint"
    );
    let taken: Vec<(i64, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(c.actor.as_ref().map(|a| a.id))
        .bind(c.account_id)
        .bind(via)
        .bind(c.channels)
        .bind(only)
        .bind(c.assistants)
        .fetch_all(&st.db)
        .await?;
    // A session taking its own messages; the person's terminal inbox isn't one.
    if let Some(a) = &c.actor {
        for (message_id, latency_ms) in &taken {
            info!(event = "delivery_acked", message_id, agent_id = %a.id, via, latency_ms, "delivered");
        }
    }
    let mut ids: Vec<i64> = taken.into_iter().map(|(id, _)| id).collect();
    ids.sort_unstable();
    Ok(ids)
}

fn no_message(id: i64) -> ApiError {
    err(ErrorCode::NotFound, format!("No message {id}."))
}

/// Whether API-024 gives the caller message `id`: they sent it, can read
/// where it is, or it was sent to them.
pub async fn check_visible(st: &St, c: &Caller, id: i64) -> ApiResult<()> {
    let visible: bool = sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1 FROM messages m JOIN conversations cv ON cv.id = m.conversation_id
           WHERE m.id = $1 AND ($3 OR cv.kind IN ('direct', 'group'))
             AND (NOT cv.limited OR imbo_reads(cv, $2)) AND (
             m.from_account = $2 OR imbo_reads(cv, $2)
             OR EXISTS (SELECT 1 FROM deliveries d WHERE d.message_id = m.id AND d.account_id = $2)))",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.channels)
    .fetch_one(&st.db)
    .await?;
    if !visible || !may_get(&st.db, c, id).await? {
        return Err(no_message(id));
    }
    Ok(())
}

/// Whether message `id`, which the caller's account can read, is there for
/// the caller too: a number a session guesses shows it nothing it couldn't
/// look up (RULE-SEE-002). What it said and what was sent to it always is;
/// else not what someone its account blocks said outside a direct
/// conversation, and for a session opened for a program's job only what one
/// of those answers.
pub async fn may_get(
    db: impl sqlx::PgExecutor<'_>,
    c: &Caller,
    id: i64,
) -> Result<bool, sqlx::Error> {
    let Some(actor) = &c.actor else {
        return Ok(true);
    };
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE id = $3 AND from_agent_id = $1)
           OR EXISTS (SELECT 1 FROM deliveries WHERE message_id = $3 AND agent_id = $1 AND state <> 'canceled')
           OR (NOT EXISTS (
                 SELECT 1 FROM messages m
                 JOIN conversations cv ON cv.id = m.conversation_id AND cv.kind <> 'direct'
                 JOIN blocks b ON b.account_id = $2 AND b.blocked_id = m.from_account
                 WHERE m.id = $3)
               AND CASE WHEN EXISTS (SELECT 1 FROM job_sessions WHERE agent_id = $1) THEN
                 EXISTS (SELECT 1 FROM messages q WHERE q.from_agent_id = $1 AND q.quote = $3)
                 OR EXISTS (SELECT 1 FROM deliveries d JOIN messages q ON q.id = d.message_id
                            WHERE d.agent_id = $1 AND d.state <> 'canceled' AND q.quote = $3)
               ELSE true END)",
    )
    .bind(actor.id)
    .bind(c.account_id)
    .bind(id)
    .fetch_one(db)
    .await
}

pub async fn get_message(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
) -> ApiResult<Json<MessageResponse>> {
    check_visible(&st, &c, id).await?;
    let mut messages = views::messages(&st, &[id], c.account_id, c.client()).await?;
    if c.actor.is_some() {
        views::for_a_session(&st, &mut messages, c.account_id, c.device_id).await?;
    }
    let message = messages.into_iter().next().ok_or_else(|| no_message(id))?;
    Ok(Json(MessageResponse { message }))
}

/// API-091: my 👍 on a message in one of my conversations now, as API-031
/// lists them; a second one changes nothing (INV-038).
pub async fn like(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
) -> ApiResult<Json<LikesResponse>> {
    listed(&st, &c, id).await?;
    sqlx::query(
        "INSERT INTO message_likes (message_id, account_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(c.account_id)
    .execute(&st.db)
    .await?;
    likes_now(&st, &c, id).await
}

/// API-092: takes my 👍 off; nothing changes when there was none.
pub async fn unlike(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
) -> ApiResult<Json<LikesResponse>> {
    listed(&st, &c, id).await?;
    sqlx::query("DELETE FROM message_likes WHERE message_id = $1 AND account_id = $2")
        .bind(id)
        .bind(c.account_id)
        .execute(&st.db)
        .await?;
    likes_now(&st, &c, id).await
}

/// A message API-031 lists for me: in a direct conversation of mine, or in
/// another I read now and not from someone I block.
async fn listed(st: &St, c: &Caller, id: i64) -> ApiResult<()> {
    c.require_person()?;
    let listed: bool = sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1 FROM messages m JOIN conversations cv ON cv.id = m.conversation_id
           WHERE m.id = $1 AND ($3 OR cv.kind IN ('direct', 'group')) AND imbo_reads(cv, $2)
             AND (cv.kind = 'direct' OR m.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $2)))",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.channels)
    .fetch_one(&st.db)
    .await?;
    if !listed {
        return Err(no_message(id));
    }
    Ok(())
}

async fn likes_now(st: &St, c: &Caller, id: i64) -> ApiResult<Json<LikesResponse>> {
    let likes = views::likes(&st.db, &[id], c.account_id)
        .await?
        .remove(&id)
        .unwrap_or_default();
    Ok(Json(LikesResponse { likes }))
}

/// API-098: the places a message went to that its read mark counts for me,
/// and which of them have taken it (RULE-041, INV-041).
pub async fn receipts(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
) -> ApiResult<Json<ReceiptsResponse>> {
    listed(&st, &c, id).await?;
    let receipts = views::receipts(&st.db, id, c.account_id).await?;
    Ok(Json(ReceiptsResponse { receipts }))
}
