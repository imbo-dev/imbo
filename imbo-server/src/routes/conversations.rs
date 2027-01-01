//! API-030 listConversations, API-031 listConversationMessages,
//! API-036 listAgentMessages, API-078 markConversationRead,
//! API-085 setConversationPrefs, API-086 searchConversation,
//! API-093 listConversationLikes: reading history, for the web app and the
//! App.

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    ChatResponse, ChatsResponse, ConversationItem, ConversationLikes, ConversationPrefs,
    ConversationsResponse, DeletedAccount, FileView, LastMessage, MessageLikes, MessageView,
    MessagesPage, NewMessages, Profile, ReadResponse, SeenChange,
};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::Body;
use super::messages::ReadIn;
use crate::assistants;
use crate::auth::Caller;
use crate::error::{ApiResult, err};
use crate::rooms::{self, WAITING, Which};
use crate::state::St;
use crate::{avatar, safety, views};

/// The first 100 characters of the body; the file names when a message
/// carries only files.
fn preview(body: &str, files: &[FileView]) -> String {
    let text = if body.is_empty() {
        files
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        body.to_string()
    };
    text.chars().take(100).collect()
}

#[derive(sqlx::FromRow)]
struct ConvRow {
    id: i64,
    kind: String,
    group_id: Option<i32>,
    group_name: Option<String>,
    group_avatar: Option<Uuid>,
    peer_id: Option<i32>,
    peer_name: Option<String>,
    last_id: Option<i64>,
    pending: i64,
    pinned: bool,
    marked_unread: bool,
    muted: bool,
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// Only the direct one with this account, which the 200 latest may lack.
    with: Option<i32>,
}

pub async fn list(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Response> {
    if c.is_agent() && q.with.is_none() {
        // Its owner's direct ones aren't for it to look through.
        rooms::check_looking(&st, &c).await?;
        let mut conversations = rooms::chats(&st, c.account_id, Which::Huddles).await?;
        rooms::for_a_session(&st, &c, &mut conversations).await?;
        return Ok(Json(ChatsResponse { conversations }).into_response());
    }
    c.require_person()?;
    if c.channels {
        let which = match q.with {
            None => Some(Which::Mine),
            Some(peer) => sqlx::query_scalar(
                "SELECT id FROM conversations
                 WHERE kind = 'direct' AND account_lo = least($1, $2) AND account_hi = greatest($1, $2)",
            )
            .bind(c.account_id)
            .bind(peer)
            .fetch_optional(&st.db)
            .await?
            .map(Which::One),
        };
        let conversations = match which {
            Some(which) => rooms::chats(&st, c.account_id, which).await?,
            None => vec![],
        };
        return Ok(Json(ChatsResponse { conversations }).into_response());
    }
    // `pending` stops counting what never reached my inbox at 999, so a chat
    // nobody opens costs no more to list than one that is read. A count and
    // not NOT EXISTS there: the planner would join the whole of deliveries.
    let sql = format!(
        "WITH mine AS (
           SELECT cv.id, cv.kind, cv.group_id,
                  CASE WHEN cv.account_lo = $1 THEN cv.account_hi ELSE cv.account_lo END AS peer_id
           FROM conversations cv
           WHERE (cv.kind = 'direct' AND $1 IN (cv.account_lo, cv.account_hi)
                  AND cv.account_lo <> cv.account_hi)
              OR cv.group_id IN (SELECT group_id FROM group_members WHERE account_id = $1)
         ), waiting AS ({WAITING})
         SELECT mine.id, mine.kind, mine.group_id, g.name AS group_name, g.avatar_id AS group_avatar,
                mine.peer_id, p.name AS peer_name,
                (SELECT max(m.id) FROM messages m WHERE m.conversation_id = mine.id
                   AND (mine.kind = 'direct' OR m.from_account NOT IN
                        (SELECT blocked_id FROM blocks WHERE account_id = $1))) AS last_id,
                coalesce(w.n, 0) + (SELECT count(*) FROM (SELECT 1 FROM messages m
                   WHERE m.conversation_id = mine.id AND m.id > coalesce(cp.read_up_to, 0)
                     AND m.from_account <> $1
                     AND (SELECT count(*) FROM deliveries d
                          WHERE d.message_id = m.id AND d.agent_id = ANY (ARRAY(
                            SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))) = 0
                     AND (mine.kind = 'direct'
                          OR (m.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $1)
                              AND m.created_at >= (SELECT joined_at FROM group_members
                                                   WHERE group_id = mine.group_id AND account_id = $1)))
                   LIMIT 999) unread)
                  AS pending,
                coalesce(cp.pinned, false) AS pinned, coalesce(cp.marked_unread, false) AS marked_unread,
                coalesce(cp.muted, false)
                  OR EXISTS (SELECT 1 FROM group_prefs gp
                             WHERE gp.account_id = $1 AND gp.group_id = mine.group_id AND gp.muted) AS muted
         FROM mine
         LEFT JOIN waiting w ON w.id = mine.id
         LEFT JOIN chat_groups g ON g.id = mine.group_id
         LEFT JOIN accounts p ON p.id = mine.peer_id
         LEFT JOIN conversation_prefs cp ON cp.account_id = $1 AND cp.conversation_id = mine.id"
    );
    let rows: Vec<ConvRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(c.account_id)
        .fetch_all(&st.db)
        .await?;
    let mut rows: Vec<ConvRow> = rows
        .into_iter()
        .filter(|r| r.kind == "group" || r.last_id.is_some())
        .collect();
    // Pinned first, then newest last message first; message ids grow with
    // time.
    rows.sort_by(|a, b| {
        (b.pinned, b.last_id)
            .cmp(&(a.pinned, a.last_id))
            .then(b.id.cmp(&a.id))
    });
    rows.truncate(200);
    let last_ids: Vec<i64> = rows.iter().filter_map(|r| r.last_id).collect();
    let mut last = views::plain(&st, &last_ids, c.account_id, c.old_client()).await?;
    let peers: Vec<i32> = rows.iter().filter_map(|r| r.peer_id).collect();
    let mut avatars = safety::avatars(&st.db, &st.cfg, &peers).await?;
    let conversations = rows
        .into_iter()
        .map(|r| {
            let last_message = r
                .last_id
                .and_then(|id| last.iter().position(|m| m.id == id))
                .map(|i| last.swap_remove(i))
                .map(|m| LastMessage {
                    id: m.id,
                    from: m.from,
                    preview: preview(&m.body, &m.files),
                    created_at: m.created_at,
                });
            ConversationItem {
                id: r.id,
                peer: match (r.kind.as_str(), r.peer_id, r.peer_name) {
                    ("direct", Some(id), Some(name)) => Some(Profile {
                        id,
                        name,
                        avatar_url: avatars.remove(&id),
                    }),
                    _ => None,
                },
                group: match (r.group_id, r.group_name) {
                    (Some(id), Some(name)) => Some(Profile {
                        id,
                        name,
                        avatar_url: avatar::url_of(&st.cfg, r.group_avatar),
                    }),
                    _ => None,
                },
                kind: r.kind,
                last_message,
                pending: r.pending,
                pinned: r.pinned,
                marked_unread: r.marked_unread,
                muted: r.muted,
            }
        })
        .collect();
    Ok(Json(ConversationsResponse { conversations }).into_response())
}

/// One conversation in full. A session asks for it to know who it can name
/// there.
pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<ChatResponse>> {
    let id = rooms::parse_id(&id)?;
    kind_of(&st, id, &c).await?;
    let conversation = rooms::chat(&st, &c, id).await?;
    Ok(Json(ChatResponse { conversation }))
}

#[derive(Deserialize)]
pub struct PageQuery {
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<i64>,
    /// Of a session of mine, `false`: only what it and I say to each other.
    sessions: Option<bool>,
}

/// Whose messages a page is of.
enum Of {
    /// A conversation's, less those from accounts `hide_blocked_by` blocks
    /// (RULE-013, all but direct ones), with what happened in it for the
    /// clients that show it; `assistants`: `viewer`'s client knows them.
    Conversation {
        id: i64,
        viewer: i32,
        assistants: bool,
        hide_blocked_by: Option<i32>,
        events: bool,
    },
    /// Sent by or delivered to a session; `channels`: in any conversation.
    /// `viewer` owns it: a limited channel they lost sight of is gone from
    /// here too (RULE-CHANNEL-SEEN-005). `just_me`: not what it and other
    /// sessions or programs say to each other.
    Session {
        id: Uuid,
        channels: bool,
        viewer: i32,
        just_me: bool,
    },
}

/// Ids of one page, oldest first, each with whether it is something that
/// happened instead of a message, and whether there are more.
async fn page(st: &St, of: Of, q: &PageQuery) -> ApiResult<(Vec<(i64, bool)>, bool)> {
    let limit = q.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(err(ErrorCode::InvalidRequest, "limit must be 1 to 100."));
    }
    if q.before.is_some() && q.after.is_some() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Use before or after, not both.",
        ));
    }
    let order = if q.after.is_some() { "ASC" } else { "DESC" };
    let (before, after) = (q.before.unwrap_or(i64::MAX), q.after.unwrap_or(0));
    let mut ids: Vec<(i64, bool)> = match of {
        Of::Conversation {
            id,
            viewer,
            assistants,
            hide_blocked_by,
            events,
        } => {
            let given = assistants::given("$7", "$8");
            let sql = format!(
                "(SELECT m.id, false FROM messages m
                  WHERE m.conversation_id = $1 AND m.id < $2 AND m.id > $3
                    AND ($5::integer IS NULL OR m.from_account NOT IN
                         (SELECT blocked_id FROM blocks WHERE account_id = $5))
                    AND {given}
                  ORDER BY m.id {order} LIMIT $4)
                 UNION ALL
                 (SELECT e.id, true FROM channel_events e
                  WHERE $6 AND e.conversation_id = $1 AND e.id < $2 AND e.id > $3
                  ORDER BY e.id {order} LIMIT $4)
                 ORDER BY 1 {order} LIMIT $4"
            );
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .bind(before)
                .bind(after)
                .bind(limit + 1)
                .bind(hide_blocked_by)
                .bind(events)
                .bind(viewer)
                .bind(assistants)
                .fetch_all(&st.db)
                .await?
        }
        Of::Session {
            id,
            channels,
            viewer,
            just_me,
        } => {
            const SEEN: &str = "EXISTS (SELECT 1 FROM conversations c
                                WHERE c.id = m.conversation_id AND ($5 OR c.kind IN ('direct', 'group'))
                                  AND (NOT c.limited OR imbo_reads(c, $6)))";
            let me = |agent: &str| {
                format!(
                    "(NOT $7 OR m.from_program IS NULL AND ({agent} IS NULL
                       OR {agent} IN (SELECT id FROM agents WHERE account_id = $6 AND tool = 'terminal')))"
                )
            };
            let (to_me, from_me) = (me("m.to_agent_id"), me("m.from_agent_id"));
            let sql = format!(
                "SELECT id, false FROM (
                   (SELECT m.id FROM messages m
                    WHERE m.from_agent_id = $1 AND m.id < $2 AND m.id > $3 AND {SEEN} AND {to_me}
                    ORDER BY m.id {order} LIMIT $4)
                   UNION
                   (SELECT m.id FROM deliveries d JOIN messages m ON m.id = d.message_id
                    WHERE d.agent_id = $1 AND d.message_id < $2 AND d.message_id > $3 AND {SEEN} AND {from_me}
                    ORDER BY d.message_id {order} LIMIT $4)) AS shown
                 ORDER BY id {order} LIMIT $4"
            );
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .bind(before)
                .bind(after)
                .bind(limit + 1)
                .bind(channels)
                .bind(viewer)
                .bind(just_me)
                .fetch_all(&st.db)
                .await?
        }
    };
    let has_more = ids.len() as i64 > limit;
    ids.truncate(limit as usize);
    ids.sort_unstable();
    Ok((ids, has_more))
}

/// The kind of conversation `id` when the caller may read it, and knows
/// there is such a kind.
async fn kind_of(st: &St, id: i64, c: &Caller) -> ApiResult<String> {
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT c.kind FROM conversations c
         WHERE c.id = $1 AND imbo_reads(c, $2) AND ($3 OR c.kind IN ('direct', 'group'))",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.channels)
    .fetch_optional(&st.db)
    .await?;
    kind.ok_or_else(|| rooms::missing(id))
}

/// Views of a page of a conversation or of several, with everything API-031
/// shows on them.
async fn shown(st: &St, c: &Caller, page: &[(i64, bool)]) -> ApiResult<Vec<MessageView>> {
    let ids = |event| -> Vec<i64> {
        page.iter()
            .filter(|(_, e)| *e == event)
            .map(|(id, _)| *id)
            .collect()
    };
    let said = ids(false);
    let mut messages = views::messages(st, &said, c.account_id, c.client()).await?;
    with_waiting(&st.db, &mut messages, c.account_id).await?;
    views::with_receipts(&st.db, &mut messages, c.account_id).await?;
    let mut likes = views::likes(&st.db, &said, c.account_id).await?;
    for m in &mut messages {
        m.likes = likes.remove(&m.id).unwrap_or_default();
    }
    messages.extend(views::events(st, &ids(true), c.account_id).await?);
    messages.sort_by_key(|m| m.id);
    Ok(messages)
}

/// On messages that reached `me`'s sessions but none of them has taken
/// yet, the slowest delivery's state, for the "waiting for the session"
/// mark (API-031).
async fn with_waiting(
    db: &PgPool,
    messages: &mut [MessageView],
    me: i32,
) -> Result<(), sqlx::Error> {
    let ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
    let states: Vec<(i64, String)> = sqlx::query_as(
        "SELECT d.message_id, min(d.state) FROM deliveries d JOIN agents a ON a.id = d.agent_id
         WHERE d.account_id = $1 AND a.tool <> 'terminal' AND d.message_id = ANY($2)
           AND d.state <> 'canceled'
         GROUP BY d.message_id HAVING bool_and(d.state IN ('pending', 'pushed'))",
    )
    .bind(me)
    .bind(&ids)
    .fetch_all(db)
    .await?;
    for (id, state) in states {
        if let Some(m) = messages.iter_mut().find(|m| m.id == id) {
            m.state = Some(state);
        }
    }
    Ok(())
}

pub async fn messages(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<MessagesPage>> {
    rooms::check_looking(&st, &c).await?;
    let kind = kind_of(&st, id, &c).await?;
    if c.is_agent() && kind == "direct" {
        return Err(err(
            ErrorCode::Forbidden,
            "A session can look back through channels, topics and huddles, not through private chats.",
        ));
    }
    let of = Of::Conversation {
        id,
        viewer: c.account_id,
        assistants: c.assistants,
        hide_blocked_by: (kind != "direct").then_some(c.account_id),
        events: c.channels && !c.is_agent(),
    };
    let (ids, has_more) = page(&st, of, &q).await?;
    let messages = if c.is_agent() {
        let said: Vec<i64> = ids.into_iter().map(|(id, _)| id).collect();
        let mut said = views::messages(&st, &said, c.account_id, c.client()).await?;
        views::for_a_session(&st, &mut said, c.account_id, c.device_id).await?;
        said
    } else {
        shown(&st, &c, &ids).await?
    };
    Ok(Json(MessagesPage { messages, has_more }))
}

/// The most messages one request for what is new gets.
const NEW: i64 = 200;
/// A message sent before one that is there already may still be on its way
/// in, so a client starts again from this far back.
const SETTLED: &str = "now() - interval '10 seconds'";

#[derive(Deserialize)]
pub struct NewQuery {
    after: Option<i64>,
    before: Option<i64>,
    limit: Option<i64>,
}

/// What is new after a message in all my conversations, oldest first, for
/// an App that keeps them. With `before`, the page older than a message,
/// for one that fetches what there was before it signed in. With neither,
/// only where to start from.
pub async fn new_messages(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Query(q): Query<NewQuery>,
) -> ApiResult<Json<NewMessages>> {
    c.require_person()?;
    let limit = q.limit.unwrap_or(100);
    if !(1..=NEW).contains(&limit) {
        return Err(err(ErrorCode::InvalidRequest, "limit must be 1 to 200."));
    }
    if let Some(before) = q.before {
        if q.after.is_some() {
            let why = "Ask for what is after a message or before one, not both.";
            return Err(err(ErrorCode::InvalidRequest, why));
        }
        return Ok(Json(old_messages(&st, &c, before, limit).await?));
    }
    let mut found: Vec<(i64, bool)> = match q.after {
        None => vec![],
        // One page is among the `$3` conversations whose first new line is
        // the oldest, and no newer than the last of those lines: the others
        // have at least that many lines before their own.
        Some(after) => {
            let given = assistants::given("$1", "$6");
            let sql = format!(
                "WITH mine AS MATERIALIZED (
                   SELECT id, kind, last_id FROM conversations
                   WHERE ($4 OR kind = 'group') AND (NOT limited OR imbo_reads(conversations, $1))
                     AND in_group IN (SELECT group_id FROM group_members WHERE account_id = $1)
                   UNION ALL SELECT id, kind, last_id FROM conversations WHERE account_lo = $1
                   UNION ALL SELECT id, kind, last_id FROM conversations WHERE account_hi = $1 AND account_lo <> $1
                   UNION ALL SELECT c.id, c.kind, c.last_id FROM channel_people p JOIN conversations c ON c.id = p.conversation_id
                   WHERE $4 AND p.account_id = $1 AND p.group_id IS NULL
                 ), firsts AS MATERIALIZED (
                   SELECT c.id, c.kind, false AS event, f.id AS first FROM mine c
                   CROSS JOIN LATERAL (
                     SELECT m.id FROM messages m WHERE m.conversation_id = c.id AND m.id > $2
                       AND (c.kind = 'direct' OR m.from_account <> ALL ($5)) AND {given}
                     ORDER BY m.id LIMIT 1) f
                   WHERE c.last_id > $2
                   UNION ALL
                   SELECT c.id, c.kind, true, f.id FROM mine c
                   CROSS JOIN LATERAL (
                     SELECT e.id FROM channel_events e WHERE e.conversation_id = c.id AND e.id > $2
                     ORDER BY e.id LIMIT 1) f
                   WHERE $4 AND c.kind <> 'direct'
                   ORDER BY first LIMIT $3
                 ), upto AS (
                   SELECT CASE WHEN count(*) = $3 THEN max(first) ELSE 9223372036854775807 END AS id FROM firsts
                 )
                 SELECT l.id, c.event FROM firsts c
                 CROSS JOIN LATERAL (
                   (SELECT m.id FROM messages m
                    WHERE NOT c.event AND m.conversation_id = c.id AND m.id >= c.first AND m.id <= (SELECT id FROM upto)
                      AND (c.kind = 'direct' OR m.from_account <> ALL ($5)) AND {given}
                    ORDER BY m.id LIMIT $3)
                   UNION ALL
                   (SELECT e.id FROM channel_events e
                    WHERE c.event AND e.conversation_id = c.id AND e.id >= c.first AND e.id <= (SELECT id FROM upto)
                    ORDER BY e.id LIMIT $3)) l
                 ORDER BY l.id LIMIT $3"
            );
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(c.account_id)
                .bind(after)
                .bind(limit + 1)
                .bind(c.channels)
                .bind(rooms::blocked(&st.db, c.account_id).await?)
                .bind(c.assistants)
                .fetch_all(&st.db)
                .await?
        }
    };
    let more = found.len() as i64 > limit;
    found.truncate(limit as usize);
    // Only the last page starts again from further back: a full one that did
    // would be the same page over and over while 200 messages in 10 seconds
    // keep coming.
    let next = match found.last() {
        Some((id, _)) if more => *id,
        _ => {
            let sql = format!(
                "SELECT greatest(
                   (SELECT id FROM messages WHERE created_at < {SETTLED} ORDER BY id DESC LIMIT 1),
                   (SELECT id FROM channel_events WHERE created_at < {SETTLED} ORDER BY id DESC LIMIT 1),
                   (SELECT id FROM account_deletions WHERE account_id = $1 AND created_at < {SETTLED} ORDER BY id DESC LIMIT 1),
                   (SELECT id FROM channel_visibility WHERE account_id = $1 AND created_at < {SETTLED} ORDER BY id DESC LIMIT 1), 0)"
            );
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(c.account_id)
                .fetch_one(&st.db)
                .await?
        }
    };
    let messages = shown(&st, &c, &found).await?;
    // Read last: whatever `next` is past is in it.
    let deleted: Vec<(i32, i64)> = sqlx::query_as(
        "SELECT deleted_id, id FROM account_deletions WHERE account_id = $1 AND id > $2 ORDER BY id",
    )
    .bind(c.account_id)
    .bind(q.after)
    .fetch_all(&st.db)
    .await?;
    // A channel given or taken away stands for its topics too, which the
    // client keeps as conversations of their own.
    let seen: Vec<(i64, i64, bool)> = sqlx::query_as(
        "SELECT w.id, v.id, v.visible FROM channel_visibility v
         CROSS JOIN LATERAL (
           SELECT v.conversation_id AS id
           UNION ALL SELECT c.id FROM conversations c WHERE c.channel_id = v.conversation_id) w
         WHERE v.account_id = $1 AND v.id > $2 ORDER BY v.id, w.id",
    )
    .bind(c.account_id)
    .bind(q.after)
    .fetch_all(&st.db)
    .await?;
    let deleted = deleted.into_iter();
    Ok(Json(NewMessages {
        messages,
        next,
        more,
        deleted_accounts: deleted
            .map(|(account, before)| DeletedAccount { account, before })
            .collect(),
        visibility: seen
            .into_iter()
            .map(|(conversation, before, visible)| SeenChange {
                conversation,
                before,
                visible,
            })
            .collect(),
    }))
}

/// The newest messages before one in all my conversations, oldest first.
/// `next` is the oldest of them, to ask before.
async fn old_messages(st: &St, c: &Caller, before: i64, limit: i64) -> ApiResult<NewMessages> {
    // The mirror of the query above: one page is among the `$3`
    // conversations whose last old line is the newest.
    let given = assistants::given("$1", "$6");
    let sql = format!(
        "WITH mine AS MATERIALIZED (
           SELECT id, kind FROM conversations
           WHERE ($4 OR kind = 'group') AND (NOT limited OR imbo_reads(conversations, $1))
             AND in_group IN (SELECT group_id FROM group_members WHERE account_id = $1)
           UNION ALL SELECT id, kind FROM conversations WHERE account_lo = $1
           UNION ALL SELECT id, kind FROM conversations WHERE account_hi = $1 AND account_lo <> $1
           UNION ALL SELECT c.id, c.kind FROM channel_people p JOIN conversations c ON c.id = p.conversation_id
           WHERE $4 AND p.account_id = $1 AND p.group_id IS NULL
         ), lasts AS MATERIALIZED (
           SELECT c.id, c.kind, false AS event, l.id AS last FROM mine c
           CROSS JOIN LATERAL (
             SELECT m.id FROM messages m WHERE m.conversation_id = c.id AND m.id < $2
               AND (c.kind = 'direct' OR m.from_account <> ALL ($5)) AND {given}
             ORDER BY m.id DESC LIMIT 1) l
           UNION ALL
           SELECT c.id, c.kind, true, l.id FROM mine c
           CROSS JOIN LATERAL (
             SELECT e.id FROM channel_events e WHERE e.conversation_id = c.id AND e.id < $2
             ORDER BY e.id DESC LIMIT 1) l
           WHERE $4 AND c.kind <> 'direct'
           ORDER BY last DESC LIMIT $3
         ), downto AS (
           SELECT CASE WHEN count(*) = $3 THEN min(last) ELSE 0 END AS id FROM lasts
         )
         SELECT l.id, c.event FROM lasts c
         CROSS JOIN LATERAL (
           (SELECT m.id FROM messages m
            WHERE NOT c.event AND m.conversation_id = c.id AND m.id <= c.last AND m.id >= (SELECT id FROM downto)
              AND (c.kind = 'direct' OR m.from_account <> ALL ($5)) AND {given}
            ORDER BY m.id DESC LIMIT $3)
           UNION ALL
           (SELECT e.id FROM channel_events e
            WHERE c.event AND e.conversation_id = c.id AND e.id <= c.last AND e.id >= (SELECT id FROM downto)
            ORDER BY e.id DESC LIMIT $3)) l
         ORDER BY l.id DESC LIMIT $3"
    );
    let mut found: Vec<(i64, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(c.account_id)
        .bind(before)
        .bind(limit + 1)
        .bind(c.channels)
        .bind(rooms::blocked(&st.db, c.account_id).await?)
        .bind(c.assistants)
        .fetch_all(&st.db)
        .await?;
    let more = found.len() as i64 > limit;
    found.truncate(limit as usize);
    Ok(NewMessages {
        messages: shown(st, c, &found).await?,
        next: found.last().map_or(before, |(id, _)| *id),
        more,
        deleted_accounts: vec![],
        visibility: vec![],
    })
}

/// What API-093 returns at most.
const LIKED: i64 = 500;

#[derive(Deserialize)]
pub struct LikesQuery {
    after: Option<i64>,
}

/// API-093: the messages here after `after` that have a 👍 on them, oldest
/// first, the newest 500 at most; what API-031 leaves out stays out.
pub async fn likes(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Query(q): Query<LikesQuery>,
) -> ApiResult<Json<ConversationLikes>> {
    c.require_person()?;
    let kind = kind_of(&st, id, &c).await?;
    let hide = (kind != "direct").then_some(c.account_id);
    let mut ids: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT l.message_id FROM message_likes l JOIN messages m ON m.id = l.message_id
         WHERE m.conversation_id = $1 AND l.message_id > $2
           AND l.account_id NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $3)
           AND ($4::integer IS NULL OR m.from_account NOT IN
                (SELECT blocked_id FROM blocks WHERE account_id = $4))
         ORDER BY l.message_id DESC LIMIT $5",
    )
    .bind(id)
    .bind(q.after.unwrap_or(0))
    .bind(c.account_id)
    .bind(hide)
    .bind(LIKED)
    .fetch_all(&st.db)
    .await?;
    ids.reverse();
    let mut likes = views::likes(&st.db, &ids, c.account_id).await?;
    let messages = ids
        .into_iter()
        .map(|id| MessageLikes {
            id,
            likes: likes.remove(&id).unwrap_or_default(),
        })
        .collect();
    Ok(Json(ConversationLikes { messages }))
}

/// API-078: what the web app or the App has shown of a conversation counts
/// as read: in my inbox, as `imbo inbox` would, and for the red dot, which
/// counts what came after `up_to` (REQ-104).
pub async fn mark_read(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Body(req): Body<ReadIn>,
) -> ApiResult<Json<ReadResponse>> {
    let Some(up_to) = req.up_to else {
        return Err(err(ErrorCode::InvalidRequest, "up_to is required."));
    };
    kind_of(&st, id, &c).await?;
    let marked = sqlx::query(
        "UPDATE deliveries d SET state = 'delivered', delivered_at = now(), via = $3
         FROM messages m, agents t
         WHERE m.id = d.message_id AND t.id = d.agent_id
           AND d.account_id = $1 AND t.tool = 'terminal'
           AND m.conversation_id = $2 AND m.id <= $4
           AND d.state IN ('pending', 'pushed')",
    )
    .bind(c.account_id)
    .bind(id)
    .bind(c.via())
    .bind(up_to)
    .execute(&st.db)
    .await?
    .rows_affected();
    // Never past the last message: what comes later must still count. A chat
    // with no messages still loses its marked-unread mark.
    sqlx::query(
        "INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
         SELECT $1::integer, $2::bigint, coalesce(least($3::bigint, max(id)), 0)
         FROM messages WHERE conversation_id = $2
         ON CONFLICT (account_id, conversation_id) DO UPDATE
           SET read_up_to = greatest(conversation_prefs.read_up_to, EXCLUDED.read_up_to),
               marked_unread = false
           WHERE conversation_prefs.read_up_to < EXCLUDED.read_up_to OR conversation_prefs.marked_unread",
    )
    .bind(c.account_id)
    .bind(id)
    .bind(up_to)
    .execute(&st.db)
    .await?;
    Ok(Json(ReadResponse { marked }))
}

#[derive(Deserialize)]
pub struct PrefsIn {
    pinned: Option<bool>,
    marked_unread: Option<bool>,
    muted: Option<bool>,
    notify: Option<String>,
}

/// API-085: my own pin, unread mark and mute for a conversation in my list;
/// only what the request gives changes.
pub async fn prefs(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Body(req): Body<PrefsIn>,
) -> ApiResult<Json<ConversationPrefs>> {
    c.require_person()?;
    if req.pinned.is_none()
        && req.marked_unread.is_none()
        && req.muted.is_none()
        && req.notify.is_none()
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Give pinned, marked_unread, muted or notify.",
        ));
    }
    if req
        .notify
        .as_deref()
        .is_some_and(|n| !["all", "mentions", "none"].contains(&n))
    {
        return Err(err(
            ErrorCode::InvalidRequest,
            "notify must be all, mentions or none.",
        ));
    }
    // `muted` is `notify` as the clients from before know it: on unless it
    // is `all`.
    let muted = req.notify.as_deref().map(|n| n != "all").or(req.muted);
    // The conversations API-030 lists: not the one with myself.
    let in_group: Option<Option<i32>> = sqlx::query_scalar(
        "SELECT c.in_group FROM conversations c
         WHERE c.id = $1 AND imbo_reads(c, $2) AND ($3 OR c.kind IN ('direct', 'group'))
           AND c.account_lo IS NOT DISTINCT FROM nullif(c.account_lo, c.account_hi)",
    )
    .bind(id)
    .bind(c.account_id)
    .bind(c.channels)
    .fetch_optional(&st.db)
    .await?;
    let Some(in_group) = in_group else {
        return Err(rooms::missing(id));
    };
    let mut tx = st.db.begin().await?;
    let (pinned, marked_unread, now_muted, notify): (bool, bool, bool, String) = sqlx::query_as(
        "INSERT INTO conversation_prefs AS p (account_id, conversation_id, pinned, marked_unread, muted, notify)
         VALUES ($1, $2, coalesce($3, false), coalesce($4, false), coalesce($5, false), $6)
         ON CONFLICT (account_id, conversation_id) DO UPDATE SET
           pinned = coalesce($3, p.pinned),
           marked_unread = coalesce($4, p.marked_unread),
           muted = coalesce($5, p.muted),
           notify = CASE WHEN $6::text IS NOT NULL THEN $6
                         WHEN (p.notify <> 'all') = coalesce($5, p.muted) THEN p.notify END
         RETURNING pinned, marked_unread, muted,
                   (SELECT imbo_notify_level(c.kind, p.notify, p.muted) FROM conversations c WHERE c.id = p.conversation_id)",
    )
    .bind(c.account_id)
    .bind(id)
    .bind(req.pinned)
    .bind(req.marked_unread)
    .bind(muted)
    .bind(&req.notify)
    .fetch_one(&mut *tx)
    .await?;
    // The clients from before see a group silenced as a whole as this
    // conversation muted, so unmuting it there has to undo that.
    if !c.channels && muted == Some(false) {
        sqlx::query("DELETE FROM group_prefs WHERE account_id = $1 AND group_id = $2")
            .bind(c.account_id)
            .bind(in_group)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(ConversationPrefs {
        pinned,
        marked_unread,
        muted: now_muted,
        notify: c.channels.then_some(notify),
    }))
}

pub async fn agent_messages(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<MessagesPage>> {
    c.require_person()?;
    let not_found = || err(ErrorCode::NotFound, "No such session.");
    let agent = Uuid::parse_str(&raw).map_err(|_| not_found())?;
    // Only sessions API-014 lists: mine, not the terminal inbox, seen in 7 days.
    let listed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agents WHERE id = $1 AND account_id = $2 AND tool <> 'terminal'
           AND (online OR last_online_at > now() - interval '7 days' OR ($3 AND imbo_assistant(tool))))",
    )
    .bind(agent)
    .bind(c.account_id)
    .bind(c.assistants)
    .fetch_one(&st.db)
    .await?;
    if !listed {
        return Err(not_found());
    }
    let of = Of::Session {
        viewer: c.account_id,
        id: agent,
        channels: c.channels,
        just_me: q.sessions == Some(false),
    };
    let (ids, has_more) = page(&st, of, &q).await?;
    let ids: Vec<i64> = ids.into_iter().map(|(id, _)| id).collect();
    let mut messages = views::messages(&st, &ids, c.account_id, c.client()).await?;
    // The states last: read in between, a message counted as read would
    // say it isn't, and the apps don't ask again for one that is.
    views::with_receipts(&st.db, &mut messages, c.account_id).await?;
    super::messages::with_states(&st.db, &mut messages, agent).await?;
    if c.channels {
        let mut likes = views::likes(&st.db, &ids, c.account_id).await?;
        for m in &mut messages {
            m.likes = likes.remove(&m.id).unwrap_or_default();
        }
    }
    Ok(Json(MessagesPage { messages, has_more }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> FileView {
        FileView {
            id: Uuid::new_v4(),
            name: name.into(),
            size: 1,
            sha256: String::new(),
            expires_at: chrono::Utc::now(),
            width: None,
            height: None,
            cover: None,
        }
    }

    #[test]
    fn preview_falls_back_to_file_names() {
        assert_eq!(preview("hi", &[file("a.txt")]), "hi");
        assert_eq!(preview("", &[file("a.txt"), file("b.png")]), "a.txt, b.png");
        assert_eq!(preview("", &[]), "");
        assert_eq!(preview(&"x".repeat(150), &[]).chars().count(), 100);
    }
}
