//! Channels, topics and huddles as the clients that know them see them:
//! which there are, who reads them, what is unread in them and what
//! happened in them. A group's main channel is the conversation it had
//! before channels (migration 0023).

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    AccountRef, AgentRef, Chat, ChatSession, Closed, ConversationRef, GroupRef, Profile,
};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

use crate::auth::Caller;
use crate::avatar;
use crate::error::{ApiError, ApiResult, err};
use crate::state::St;
use crate::views::{self, picture};

/// A huddle folds away after this long without a word.
const QUIET: Duration = Duration::days(1);

/// Any conversation but a direct one.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Room {
    pub id: i64,
    /// As stored: the main channel is `group`.
    pub kind: String,
    pub group_id: Option<i32>,
    group_name: Option<String>,
    pub name: Option<String>,
    pub channel_id: Option<i64>,
    pub title: Option<String>,
    /// It, or the channel its topic hangs in.
    pub archived: bool,
    /// Only the people picked see it, the owner and the admins apart; a
    /// topic carries what its channel has (migration 0045).
    pub limited: bool,
    pub closed: bool,
    pub opened_by: Option<i32>,
    /// The group's main channel, whose number is the group's lock.
    main_id: Option<i64>,
}

impl Room {
    pub fn main(&self) -> bool {
        self.kind == "group"
    }

    pub fn topic(&self) -> bool {
        self.kind == "topic"
    }

    pub fn temp(&self) -> bool {
        self.kind == "temp"
    }

    pub fn group(&self) -> Option<GroupRef> {
        Some(GroupRef {
            id: self.group_id?,
            name: self.group_name.clone()?,
        })
    }

    pub fn reference(&self, channels: bool) -> ConversationRef {
        ConversationRef {
            kind: views::kind_for(&self.kind, channels).into(),
            id: self.id,
            group: self.group(),
            peer: None,
            name: self.name.clone().filter(|_| channels),
            channel: self.channel_id,
            title: self.title.clone(),
        }
    }

    /// What to call it in an error.
    pub fn label(&self) -> String {
        match self.group() {
            Some(g) if self.main() => format!("group {} (#{})", g.name, g.id),
            _ => format!("c{}", self.id),
        }
    }

    /// Nothing can be said in a closed topic or an archived channel.
    pub fn check_open(&self) -> ApiResult<()> {
        if self.archived {
            return Err(err(
                ErrorCode::ChannelArchived,
                "This channel is archived. Its owner or an admin can restore it.",
            ));
        }
        if self.closed {
            return Err(err(
                ErrorCode::TopicClosed,
                "This topic is closed. Reopen it to go on.",
            ));
        }
        Ok(())
    }
}

/// A room `$2` reads now.
const FIND: &str = "SELECT c.id, c.kind, c.in_group AS group_id, g.name AS group_name, c.name, c.channel_id, c.title,
       c.archived_at IS NOT NULL OR up.archived_at IS NOT NULL AS archived, c.limited,
       c.closed_at IS NOT NULL AS closed, c.opened_by, main.id AS main_id
FROM conversations c
LEFT JOIN chat_groups g ON g.id = c.in_group
LEFT JOIN conversations main ON main.group_id = c.in_group
LEFT JOIN conversations up ON up.id = c.channel_id
WHERE c.kind <> 'direct' AND g.dissolved_at IS NULL AND imbo_reads(c, $2) AND";

/// The room `id` when `me` reads it now.
pub async fn find(db: impl PgExecutor<'_>, id: i64, me: i32) -> Result<Option<Room>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{FIND} c.id = $1")))
        .bind(id)
        .bind(me)
        .fetch_optional(db)
        .await
}

/// A group's main channel.
pub async fn main_of(
    db: impl PgExecutor<'_>,
    group: i32,
    me: i32,
) -> Result<Option<Room>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!("{FIND} c.group_id = $1")))
        .bind(group)
        .bind(me)
        .fetch_optional(db)
        .await
}

pub fn missing(id: i64) -> ApiError {
    err(ErrorCode::NotFound, format!("No conversation {id}."))
}

/// `c912` or `912` in a path.
pub fn parse_id(raw: &str) -> ApiResult<i64> {
    raw.strip_prefix('c')
        .unwrap_or(raw)
        .parse()
        .map_err(|_| err(ErrorCode::NotFound, "No such conversation."))
}

/// Everyone who reads it.
pub async fn readers(db: impl PgExecutor<'_>, id: i64) -> Result<Vec<i32>, sqlx::Error> {
    sqlx::query_scalar("SELECT unnest(imbo_readers(c)) FROM conversations c WHERE c.id = $1")
        .bind(id)
        .fetch_all(db)
        .await
}

/// Share locks on the readers' accounts, in ID order, then the lock its
/// membership changes under: the group's, or its own when it is a huddle.
/// `alone` takes that one exclusively, for changing who is in it or what
/// it is; saying something in it only has to keep such a change out.
pub async fn lock(tx: &mut PgConnection, room: &Room, alone: bool) -> Result<(), sqlx::Error> {
    let who = readers(&mut *tx, room.id).await?;
    lock_accounts(tx, &who).await?;
    let sql = if alone || room.main() || room.temp() {
        "SELECT pg_advisory_xact_lock($1)"
    } else {
        "SELECT pg_advisory_xact_lock_shared($1)"
    };
    sqlx::query(sql)
        .bind(-room.main_id.unwrap_or(room.id))
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Share locks on these accounts' rows, in ID order.
pub async fn lock_accounts(tx: &mut PgConnection, ids: &[i32]) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM accounts WHERE id = ANY($1) ORDER BY id FOR SHARE")
        .bind(ids)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Writes down that something happened in a conversation.
pub async fn happened(
    tx: &mut PgConnection,
    conversation: i64,
    kind: &str,
    c: &Caller,
    accounts: &[i32],
    agents: &[Uuid],
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO channel_events (conversation_id, kind, by_account, by_agent, accounts, agents)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(conversation)
    .bind(kind)
    .bind(c.account_id)
    .bind(c.actor.as_ref().map(|a| a.id))
    .bind(accounts)
    .bind(agents)
    .fetch_one(tx)
    .await
}

/// The same about who can see a channel: `pulled` gives sight of it, so
/// that a client of 2.0 fetches it from the start, `unseen` takes it away
/// (migration 0045). Whoever lost it is told nothing: they no longer read
/// the channel this is in.
pub async fn happened_seen(
    tx: &mut PgConnection,
    conversation: i64,
    c: &Caller,
    accounts: &[i32],
    how: &str,
) -> Result<i64, sqlx::Error> {
    let kind = match how {
        "added" | "shared" => "pulled",
        _ => "unseen",
    };
    sqlx::query_scalar(
        "INSERT INTO channel_events (conversation_id, kind, by_account, by_agent, accounts, seen)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(conversation)
    .bind(kind)
    .bind(c.account_id)
    .bind(c.actor.as_ref().map(|a| a.id))
    .bind(accounts)
    .bind(how)
    .fetch_one(tx)
    .await
}

/// The same in a group's main channel: who joined, left or was removed.
pub async fn happened_in_group(
    tx: &mut PgConnection,
    group: i32,
    kind: &str,
    c: &Caller,
    account: i32,
) -> Result<(), sqlx::Error> {
    let main: i64 = sqlx::query_scalar("SELECT id FROM conversations WHERE group_id = $1")
        .bind(group)
        .fetch_one(&mut *tx)
        .await?;
    happened(tx, main, kind, c, &[account], &[]).await?;
    Ok(())
}

/// Which conversations to list.
pub enum Which {
    /// Direct ones and huddles: pinned first, then the latest.
    Mine,
    /// Huddles alone, the latest first.
    Huddles,
    /// A group's channels in their order, archived ones last, then its open
    /// topics, the latest first.
    Group(i32),
    /// A group's closed topics, newest first, from before one of them.
    Closed {
        group: i32,
        channel: Option<i64>,
        before: Option<i64>,
        limit: i64,
    },
    One(i64),
}

#[derive(sqlx::FromRow)]
struct ChatRow {
    id: i64,
    kind: String,
    created_at: DateTime<Utc>,
    in_group: Option<i32>,
    name: Option<String>,
    about: Option<String>,
    section_id: Option<i64>,
    archived: bool,
    limited: bool,
    channel_id: Option<i64>,
    title: Option<String>,
    root_id: Option<i64>,
    closed_at: Option<DateTime<Utc>>,
    closed_by: Option<i32>,
    closed_name: Option<String>,
    closing_id: Option<i64>,
    closing_body: Option<String>,
    peer_id: Option<i32>,
    peer_name: Option<String>,
    read_up_to: i64,
    pinned: bool,
    marked_unread: bool,
    level: String,
    last_id: Option<i64>,
    joined: bool,
    messages: Option<i64>,
    unread: i64,
    at: i64,
}

/// The rows of `conversations` picked, each with the reader's own settings
/// as `c`. `$1` is the reader, `$2` the accounts they block.
pub const PICK: &str = "SELECT c.*, coalesce(cp.read_up_to, 0) AS read_up_to, coalesce(cp.pinned, false) AS pinned,
       coalesce(cp.marked_unread, false) AS marked_unread,
       imbo_notify_level(c.kind, cp.notify, coalesce(cp.muted, false)) AS level
FROM conversations c LEFT JOIN conversation_prefs cp ON cp.account_id = $1 AND cp.conversation_id = c.id";

/// What waits in the reader's inbox, by conversation: only direct ones and
/// main channels put anything there. `said` leaves out what nobody said,
/// which the clients from before count with the rest.
pub const WAITING: &str =
    "SELECT m.conversation_id AS id, count(*) AS n, count(*) FILTER (WHERE m.event IS NULL) AS said
FROM deliveries d JOIN messages m ON m.id = d.message_id
WHERE d.agent_id = ANY (ARRAY(SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))
  AND d.state IN ('pending', 'pushed') GROUP BY m.conversation_id";

/// `unread` and `at` of a row `c` of [`PICK`], with `w` of [`WAITING`] and
/// the reader's `channel_people` row `p`. For a direct conversation and a
/// main channel unread is what the clients from before count, less what
/// nobody said: what waits in the inbox, and what came after `read_up_to`
/// without going there. In the others it is what came after from someone
/// else, one of the reader's programs included, or named the reader. A
/// topic counts for those in it.
pub const COUNT: &str = "SELECT
  CASE WHEN c.kind = 'topic' AND p.account_id IS NULL THEN 0 ELSE least(999, coalesce(w.said, 0) + CASE
    WHEN c.last_id > c.read_up_to THEN (SELECT count(*) FROM (
      SELECT 1 FROM messages m
      WHERE m.conversation_id = c.id AND m.id > c.read_up_to
        AND (m.from_account <> $1
             OR (c.kind <> 'direct' AND m.from_agent_id IS NOT NULL AND EXISTS (
                 SELECT 1 FROM message_mentions mm
                 WHERE mm.message_id = m.id AND mm.account_id = $1 AND mm.agent_id IS NULL))
             OR (c.kind <> 'direct' AND m.from_agent_id IS NULL AND EXISTS (
                 SELECT 1 FROM messages said WHERE said.id = m.id AND said.from_program IS NOT NULL)))
        AND (c.kind = 'direct' OR m.from_account <> ALL ($2))
        AND (c.kind NOT IN ('direct', 'group') OR NOT EXISTS (
             SELECT 1 FROM deliveries d WHERE d.message_id = m.id AND d.agent_id = ANY (ARRAY(
               SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))))
      LIMIT 999) AS counted)
    ELSE 0 END) END AS unread,
  CASE WHEN c.kind = 'direct' OR (c.kind = 'topic' AND p.account_id IS NULL)
         OR c.last_id IS NULL OR c.last_id <= c.read_up_to THEN 0
    ELSE (SELECT count(*) FROM (
      SELECT 1 FROM message_mentions mm
      WHERE mm.account_id = $1 AND mm.agent_id IS NULL AND mm.conversation_id = c.id
        AND mm.message_id > c.read_up_to
        AND (cardinality($2::integer[]) = 0 OR NOT EXISTS (
             SELECT 1 FROM messages m WHERE m.id = mm.message_id AND m.from_account = ANY ($2)))
        AND (c.kind <> 'group' OR NOT EXISTS (
             SELECT 1 FROM deliveries d
             WHERE d.message_id = mm.message_id AND d.agent_id = ANY (ARRAY(
               SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal')) AND d.state = 'delivered'))
      LIMIT 999) AS counted) END AS at";

/// The last of a direct conversation `c` for the reader who did what
/// happened in it last: that doesn't move it up their own list.
const BEFORE_MINE: &str = "(SELECT m.id FROM messages m
   WHERE m.conversation_id = c.id AND (m.event IS NULL OR m.from_account <> $1)
   ORDER BY m.id DESC LIMIT 1)";

pub async fn blocked(db: impl PgExecutor<'_>, me: i32) -> Result<Vec<i32>, sqlx::Error> {
    sqlx::query_scalar("SELECT blocked_id FROM blocks WHERE account_id = $1")
        .bind(me)
        .fetch_all(db)
        .await
}

pub async fn chats(st: &St, me: i32, which: Which) -> Result<Vec<Chat>, sqlx::Error> {
    // One that has only what I did myself isn't there for me.
    let mine = format!(
        "LEFT JOIN messages own ON own.id = c.last_id AND own.event IS NOT NULL AND own.from_account = $1
             CROSS JOIN LATERAL (SELECT CASE WHEN own.id IS NULL THEN c.last_id ELSE {BEFORE_MINE} END AS id) shown
             WHERE c.id IN (
               SELECT id FROM conversations WHERE account_lo = $1 AND account_hi <> $1
               UNION ALL SELECT id FROM conversations WHERE account_hi = $1 AND account_lo <> $1
               UNION ALL SELECT p.conversation_id FROM channel_people p WHERE p.account_id = $1 AND p.group_id IS NULL)
             AND shown.id IS NOT NULL
             ORDER BY coalesce(cp.pinned, false) DESC, shown.id DESC LIMIT $3"
    );
    // `$3` is a number the choice needs, `$4` a channel and `$5` where to
    // start.
    let (pick, order) = match which {
        Which::Mine => (
            mine.as_str(),
            "c.pinned DESC, last_id DESC NULLS LAST",
        ),
        Which::Huddles => (
            "WHERE c.id IN (SELECT p.conversation_id FROM channel_people p WHERE p.account_id = $1 AND p.group_id IS NULL)
             ORDER BY c.last_id DESC NULLS LAST LIMIT $3",
            "c.last_id DESC NULLS LAST",
        ),
        Which::Group(_) => (
            "WHERE c.in_group = $3 AND c.closed_at IS NULL AND (NOT c.limited OR imbo_reads(c, $1))
               AND (c.channel_id IS NULL
                    OR EXISTS (SELECT 1 FROM conversations up WHERE up.id = c.channel_id AND up.archived_at IS NULL))",
            "c.kind = 'topic', c.archived_at IS NOT NULL,
             CASE WHEN c.kind = 'topic' THEN -coalesce(c.last_id, 0) END,
             c.section_id IS NOT NULL,
             (SELECT s.place FROM channel_sections s WHERE s.id = c.section_id), c.section_id, c.place, c.id",
        ),
        Which::Closed { .. } => (
            "WHERE c.in_group = $3 AND c.kind = 'topic' AND c.closed_at IS NOT NULL
               AND (NOT c.limited OR imbo_reads(c, $1))
               AND ($4::bigint IS NULL OR c.channel_id = $4) AND ($5::bigint IS NULL OR c.id < $5)
             ORDER BY c.id DESC LIMIT $6",
            "c.id DESC",
        ),
        Which::One(_) => ("WHERE c.id = $3 AND imbo_reads(c, $1)", "c.id"),
    };
    let (number, channel, before, limit) = match which {
        Which::Mine | Which::Huddles => (200, None, None, 0),
        Which::Group(g) => (g.into(), None, None, 0),
        Which::Closed {
            group,
            channel,
            before,
            limit,
        } => (group.into(), channel, before, limit),
        Which::One(id) => (id, None, None, 0),
    };
    let sql = format!(
        "WITH c AS MATERIALIZED ({PICK} {pick}), waiting AS ({WAITING})
         SELECT c.id, c.kind, c.created_at, c.in_group, c.name, c.about, c.section_id,
                c.archived_at IS NOT NULL AS archived, c.limited, c.channel_id, c.title, c.root_id,
                c.closed_at, c.closed_by, closer.name AS closed_name, c.closing_id, closing.body AS closing_body,
                peer.id AS peer_id, peer.name AS peer_name,
                c.read_up_to, c.pinned, c.marked_unread, c.level,
                CASE WHEN c.kind <> 'direct' AND newest.from_account = ANY ($2) THEN
                       (SELECT max(m.id) FROM messages m
                        WHERE m.conversation_id = c.id AND m.from_account <> ALL ($2))
                     WHEN newest.event IS NOT NULL AND newest.from_account = $1 THEN {BEFORE_MINE}
                     ELSE c.last_id END AS last_id,
                p.account_id IS NOT NULL AS joined,
                CASE WHEN c.kind = 'topic' THEN
                  (SELECT count(*) FROM messages m
                   WHERE m.conversation_id = c.id AND m.from_account <> ALL ($2)) END AS messages,
                n.unread, n.at
         FROM c
         LEFT JOIN waiting w ON w.id = c.id
         LEFT JOIN channel_people p ON p.conversation_id = c.id AND p.account_id = $1
         LEFT JOIN messages newest ON newest.id = c.last_id
         LEFT JOIN accounts closer ON closer.id = c.closed_by
         LEFT JOIN messages closing ON closing.id = c.closing_id
         LEFT JOIN accounts peer ON c.kind = 'direct'
              AND peer.id = CASE WHEN c.account_lo = $1 THEN c.account_hi ELSE c.account_lo END
         CROSS JOIN LATERAL ({COUNT}) n
         ORDER BY {order}"
    );
    let rows: Vec<ChatRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(me)
        .bind(blocked(&st.db, me).await?)
        .bind(number)
        .bind(channel)
        .bind(before)
        .bind(limit)
        .fetch_all(&st.db)
        .await?;
    let one = matches!(which, Which::One(_));
    fill(st, me, rows, one).await
}

/// `one`: a single conversation on its own, with everyone in it.
async fn fill(st: &St, me: i32, rows: Vec<ChatRow>, one: bool) -> Result<Vec<Chat>, sqlx::Error> {
    let last: Vec<i64> = rows.iter().filter_map(|r| r.last_id).collect();
    let mut last: HashMap<i64, _> = views::messages(st, &last, me, views::Client::Now)
        .await?
        .into_iter()
        .map(|m| (m.id, m))
        .collect();
    let peers: Vec<i32> = rows.iter().filter_map(|r| r.peer_id).collect();
    let mut avatars = crate::safety::avatars(&st.db, &st.cfg, &peers).await?;
    let channels: Vec<i64> = rows
        .iter()
        .filter(|r| matches!(r.kind.as_str(), "group" | "channel"))
        .map(|r| r.id)
        .collect();
    let mut listening: HashMap<i64, Vec<Uuid>> = HashMap::new();
    let mut on_mention: HashMap<i64, Vec<Uuid>> = HashMap::new();
    let heard: Vec<(i64, Uuid, bool)> = sqlx::query_as(
        "SELECT conversation_id, agent_id, mentions_only FROM conversation_sessions
         WHERE conversation_id = ANY($1) ORDER BY conversation_id, agent_id",
    )
    .bind(&channels)
    .fetch_all(&st.db)
    .await?;
    for (id, agent, mentions_only) in heard {
        listening.entry(id).or_default().push(agent);
        if mentions_only {
            on_mention.entry(id).or_default().push(agent);
        }
    }
    let mut boards = crate::board::of(&st.db, &channels).await?;
    let full: Vec<i64> = rows
        .iter()
        .filter(|r| r.kind == "temp" || (one && r.kind != "direct"))
        .map(|r| r.id)
        .collect();
    let mut people = people_of(st, &full).await?;
    let mut sessions = sessions_of(st, &full).await?;
    let mut viewers = viewers_of(st, &rows).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let kind = r.kind.as_str();
            let (direct, topic, temp) = (kind == "direct", kind == "topic", kind == "temp");
            let channel = !(direct || topic || temp);
            let last = r.last_id.and_then(|id| last.remove(&id));
            Chat {
                id: r.id,
                kind: views::kind_for(kind, true).into(),
                to: (!direct).then(|| format!("c{}", r.id)),
                unread: r.unread,
                at: (!direct).then_some(r.at),
                read_up_to: r.read_up_to,
                notify: r.level,
                pinned: r.pinned,
                marked_unread: r.marked_unread,
                peer: r.peer_id.zip(r.peer_name).map(|(id, name)| Profile {
                    id,
                    name,
                    avatar_url: avatars.remove(&id),
                }),
                group: r.in_group,
                about: r.about.filter(|a| !a.is_empty()),
                section: r.section_id,
                main: kind == "group",
                archived: r.archived,
                listening: channel.then(|| listening.remove(&r.id).unwrap_or_default()),
                on_mention: channel.then(|| on_mention.remove(&r.id).unwrap_or_default()),
                board: boards.remove(&r.id),
                name: r.name,
                channel: r.channel_id,
                root: r.root_id,
                state: topic.then(|| {
                    if r.closed_at.is_some() {
                        "closed"
                    } else {
                        "open"
                    }
                    .into()
                }),
                closed: r.closed_at.map(|at| Closed {
                    by: r
                        .closed_by
                        .zip(r.closed_name)
                        .map(|(id, name)| AccountRef { id, name }),
                    at,
                    message_id: r.closing_id,
                    body: r.closing_body,
                }),
                title: r.title,
                messages: r.messages,
                joined: topic.then_some(r.joined),
                quiet_at: temp
                    .then(|| last.as_ref().map_or(r.created_at, |m| m.created_at) + QUIET),
                // A topic's sight follows its channel, so only the channel
                // carries the list.
                viewers: (r.limited && channel).then(|| viewers.remove(&r.id).unwrap_or_default()),
                here: None,
                here_on_mention: false,
                people: people.remove(&r.id).filter(|_| !channel),
                sessions: full
                    .contains(&r.id)
                    .then(|| sessions.remove(&r.id).unwrap_or_default()),
                last,
            }
        })
        .collect())
}

/// One conversation the caller reads, in full, with who is in it.
pub async fn chat(st: &St, c: &Caller, id: i64) -> ApiResult<Chat> {
    let mut chats = chats(st, c.account_id, Which::One(id)).await?;
    for_a_session(st, c, &mut chats).await?;
    chats.pop().ok_or_else(|| missing(id))
}

/// To a session these say whether it gets what is said there, and nothing
/// that was: what it wants to read it asks for (RULE-SEE-001). Who a
/// channel was given to is for people.
pub async fn for_a_session(st: &St, c: &Caller, chats: &mut [Chat]) -> Result<(), sqlx::Error> {
    let Some(actor) = &c.actor else {
        return Ok(());
    };
    let ids: Vec<i64> = chats.iter().map(|c| c.id).collect();
    let here: HashMap<i64, bool> = sqlx::query_as(
        "SELECT conversation_id, mentions_only FROM conversation_sessions
         WHERE agent_id = $1 AND conversation_id = ANY($2)",
    )
    .bind(actor.id)
    .bind(&ids)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect();
    for chat in chats {
        chat.viewers = None;
        chat.last = None;
        if let Some(closed) = &mut chat.closed {
            closed.body = None;
        }
        chat.here = Some(here.contains_key(&chat.id));
        chat.here_on_mention = here.get(&chat.id) == Some(&true);
    }
    Ok(())
}

/// Whether the caller may look through channels, topics and huddles on its
/// own (RULE-SEE-001): a person, or a session of theirs, which sees there
/// what they do. Not one opened for a program's job: what the program gives
/// it to read could have it hand on what was said there. Nor one on a
/// computer from before channels, which doesn't ask.
pub async fn check_looking(st: &St, c: &Caller) -> ApiResult<()> {
    let Some(actor) = &c.actor else {
        return Ok(());
    };
    if !c.channels {
        return c.require_person();
    }
    let job: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM job_sessions WHERE agent_id = $1)")
            .bind(actor.id)
            .fetch_one(&st.db)
            .await?;
    if job {
        return Err(err(
            ErrorCode::Forbidden,
            "A session opened for a program's job can't look through channels, topics and huddles.",
        ));
    }
    Ok(())
}

/// Who was given each limited channel among these, first given first. The
/// owner and the admins are not in it; they see every channel by their role
/// (RULE-CHANNEL-SEEN-001).
async fn viewers_of(st: &St, rows: &[ChatRow]) -> Result<HashMap<i64, Vec<i32>>, sqlx::Error> {
    let ids: Vec<i64> = rows
        .iter()
        .filter(|r| r.limited && r.kind == "channel")
        .map(|r| r.id)
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let pairs: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT conversation_id, account_id FROM channel_viewers WHERE conversation_id = ANY($1)
         ORDER BY conversation_id, added_at, account_id",
    )
    .bind(&ids)
    .fetch_all(&st.db)
    .await?;
    let mut out: HashMap<i64, Vec<i32>> = ids.iter().map(|id| (*id, vec![])).collect();
    for (conversation, account) in pairs {
        out.entry(conversation).or_default().push(account);
    }
    Ok(out)
}

/// Who is in each topic and huddle, first in first.
async fn people_of(st: &St, ids: &[i64]) -> Result<HashMap<i64, Vec<Profile>>, sqlx::Error> {
    let rows: Vec<(i64, i32, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT p.conversation_id, a.id, a.name, a.avatar_id
         FROM channel_people p JOIN accounts a ON a.id = p.account_id
         WHERE p.conversation_id = ANY($1) ORDER BY p.joined_at, a.id",
    )
    .bind(ids)
    .fetch_all(&st.db)
    .await?;
    let mut out: HashMap<i64, Vec<Profile>> = HashMap::new();
    for (conversation, id, name, picture) in rows {
        out.entry(conversation).or_default().push(Profile {
            id,
            name,
            avatar_url: avatar::url_of(&st.cfg, picture),
        });
    }
    Ok(out)
}

const SESSION: &str =
    "a.id, a.short_id, coalesce(a.custom_title, a.title), a.tool, a.avatar, a.account_id, a.online";
type SessionRow = (Uuid, String, String, String, Option<i16>, i32, bool);

fn session((id, short_id, title, tool, avatar, account_id, online): SessionRow) -> ChatSession {
    ChatSession {
        agent: AgentRef {
            id,
            short_id,
            title,
            tool,
            avatar: picture(avatar),
        },
        account_id,
        online,
    }
}

async fn sessions_of(st: &St, ids: &[i64]) -> Result<HashMap<i64, Vec<ChatSession>>, sqlx::Error> {
    let sql = format!(
        "SELECT s.conversation_id, {SESSION}
         FROM conversation_sessions s JOIN agents a ON a.id = s.agent_id
         WHERE s.conversation_id = ANY($1) ORDER BY 4, a.id"
    );
    type Row = (i64, Uuid, String, String, String, Option<i16>, i32, bool);
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(&st.db)
        .await?;
    let mut out: HashMap<i64, Vec<ChatSession>> = HashMap::new();
    for (conversation, a, b, c, d, e, f, g) in rows {
        out.entry(conversation)
            .or_default()
            .push(session((a, b, c, d, e, f, g)));
    }
    Ok(out)
}

/// Every session that gets the messages of a channel in the group that
/// `me` can see.
pub async fn group_sessions(st: &St, group: i32, me: i32) -> Result<Vec<ChatSession>, sqlx::Error> {
    let sql = format!(
        "SELECT {SESSION} FROM agents a
         WHERE a.id IN (SELECT s.agent_id FROM conversation_sessions s JOIN conversations c ON c.id = s.conversation_id
                        WHERE c.in_group = $1 AND c.kind IN ('group', 'channel')
                          AND (NOT c.limited OR imbo_reads(c, $2)))
         ORDER BY 3, a.id"
    );
    let rows: Vec<SessionRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(group)
        .bind(me)
        .fetch_all(&st.db)
        .await?;
    Ok(rows.into_iter().map(session).collect())
}

/// What a group shows in the list of groups.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub main: i64,
    pub unread: i64,
    pub at: i64,
    pub muted: bool,
}

/// Unread over the channels and my topics of each of my groups, less the
/// archived ones and the ones that never ring.
pub async fn summaries(
    st: &St,
    me: i32,
    groups: &[i32],
) -> Result<HashMap<i32, Summary>, sqlx::Error> {
    let sql = format!(
        "WITH c AS MATERIALIZED (
           SELECT * FROM ({PICK} WHERE c.in_group = ANY ($3) AND c.archived_at IS NULL AND c.closed_at IS NULL
                          AND (NOT c.limited OR imbo_reads(c, $1))
                          AND (c.last_id > coalesce(cp.read_up_to, 0) OR c.kind = 'group')) c
           WHERE c.kind <> 'topic' OR EXISTS (
             SELECT 1 FROM conversations up WHERE up.id = c.channel_id AND up.archived_at IS NULL)
         ), waiting AS ({WAITING}), counted AS (
           SELECT c.in_group, n.unread, n.at FROM c
           LEFT JOIN waiting w ON w.id = c.id
           LEFT JOIN channel_people p ON p.conversation_id = c.id AND p.account_id = $1
           CROSS JOIN LATERAL ({COUNT}) n
           WHERE c.level <> 'none')
         SELECT main.group_id, main.id, coalesce(n.unread, 0)::bigint, coalesce(n.at, 0)::bigint,
                coalesce(gp.muted, false)
         FROM conversations main
         LEFT JOIN (SELECT in_group, sum(unread) AS unread, sum(at) AS at FROM counted GROUP BY in_group) n
           ON n.in_group = main.group_id
         LEFT JOIN group_prefs gp ON gp.group_id = main.group_id AND gp.account_id = $1
         WHERE main.group_id = ANY ($3)"
    );
    let rows: Vec<(i32, i64, i64, i64, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(me)
        .bind(blocked(&st.db, me).await?)
        .bind(groups)
        .fetch_all(&st.db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(group, main, unread, at, muted)| {
            (
                group,
                Summary {
                    main,
                    unread,
                    at,
                    muted,
                },
            )
        })
        .collect())
}
