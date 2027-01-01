//! Shared read queries that turn rows into wire views.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use imbo_proto::api::{
    AccountRef, AgentRef, ChatEvent, ConversationRef, Cover, FileView, GroupRef, Mention,
    MessageView, ProgramRef, Project, Receipt, Receipts, ReplyRef, Sender, Sibling, TopicCard,
    TopicRef,
};
use imbo_proto::{MAX_BODY_CHARS, MAX_FILES, MAX_MESSAGE_FILE_BYTES};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use crate::avatar;
use crate::forwards::{self, Part};
use crate::markdown;
use crate::state::St;

/// A session's picture as the apps name it.
pub fn picture(n: Option<i16>) -> Option<String> {
    n.map(|n| format!("a{n:03}"))
}

/// The number of a picture named so.
pub fn parse_picture(name: &str) -> Option<i16> {
    let n = name.strip_prefix('a').filter(|n| n.len() == 3)?;
    n.parse().ok().filter(|n| (1..=160).contains(n))
}

/// The project folder a session was opened in, when its computer told.
pub fn project(key: Option<String>, name: Option<String>) -> Option<Project> {
    let (key, name) = key.zip(name)?;
    Some(Project { key, name })
}

#[derive(sqlx::FromRow)]
struct MessageRow {
    id: i64,
    body: String,
    created_at: DateTime<Utc>,
    conversation_id: i64,
    kind: String,
    group_id: Option<i32>,
    group_name: Option<String>,
    room_name: Option<String>,
    channel_id: Option<i64>,
    room_title: Option<String>,
    closes: Option<i64>,
    closes_title: Option<String>,
    from_account: i32,
    from_name: String,
    from_agent_id: Option<Uuid>,
    from_via: Option<String>,
    unconfirmed: Option<String>,
    program: Option<Uuid>,
    program_name: Option<String>,
    program_avatar: Option<Uuid>,
    from_bot: Option<String>,
    job: Option<Uuid>,
    agent_short_id: Option<String>,
    agent_title: Option<String>,
    agent_tool: Option<String>,
    agent_avatar: Option<i16>,
    account_lo: Option<i32>,
    account_hi: Option<i32>,
    to_agent_id: Option<Uuid>,
    to_short_id: Option<String>,
    to_title: Option<String>,
    to_tool: Option<String>,
    to_avatar: Option<i16>,
    quote: Option<i64>,
    quote_text: Option<String>,
    forward_id: Option<i64>,
    /// People in it by number alone.
    event: Option<Json<ChatEvent>>,
}

#[derive(sqlx::FromRow)]
struct SentFile {
    message_id: i64,
    #[sqlx(flatten)]
    file: FileRow,
}

#[derive(sqlx::FromRow)]
pub struct FileRow {
    id: Uuid,
    name: String,
    size: i64,
    sha256: Vec<u8>,
    expires_at: DateTime<Utc>,
    width: Option<i32>,
    height: Option<i32>,
    cover_width: Option<i32>,
    cover_height: Option<i32>,
}

impl From<FileRow> for FileView {
    fn from(f: FileRow) -> Self {
        // A picture's size and a video's cover, where there is one (ADR-077).
        let side = |v: Option<i32>| v.and_then(|v| u32::try_from(v).ok());
        let picture = side(f.width).zip(side(f.height));
        let cover = side(f.cover_width).zip(side(f.cover_height));
        FileView {
            id: f.id,
            name: f.name,
            size: f.size.max(0) as u64,
            sha256: hex::encode(f.sha256),
            expires_at: f.expires_at,
            width: picture.map(|(w, _)| w),
            height: picture.map(|(_, h)| h),
            cover: cover.map(|(width, height)| Cover { width, height }),
        }
    }
}

/// What a session on `device` is told: one nobody confirmed isn't its user's
/// own words (RULE-012). Imbo 1.x doesn't know `unconfirmed`, and has its
/// sessions do what a contact asks without asking first; of what their user
/// wrote they ask about the four kinds, so there it stays that. A computer
/// is 1.x unless its daemon said otherwise when it connected.
pub async fn for_a_session(
    st: &St,
    messages: &mut [MessageView],
    viewer: i32,
    device: Uuid,
) -> Result<(), sqlx::Error> {
    forwards::for_a_session(st, messages, viewer).await?;
    if messages.iter().all(|m| m.from.unconfirmed.is_none()) {
        return Ok(());
    }
    let knows: Option<bool> =
        sqlx::query_scalar("SELECT coalesce(api, 1) >= $2 FROM devices WHERE id = $1")
            .bind(device)
            .bind(imbo_proto::API_CHANNELS)
            .fetch_optional(&st.db)
            .await?;
    if knows == Some(true) {
        for m in messages {
            m.from_me &= m.from.unconfirmed.is_none();
        }
    }
    Ok(())
}

/// What messages are written for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// It knows channels, cards and programs.
    Now,
    /// 2.0 and 2.1: it takes what a program says for its owner's words.
    NoPrograms,
    /// The web page or the App from before 2.0: a person reads it.
    OldApp,
    /// A computer from before 2.0: its sessions read it too.
    OldComputer,
}

impl Client {
    fn channels(self) -> bool {
        matches!(self, Self::Now | Self::NoPrograms)
    }
}

/// Message views by id, in id order. `viewer` decides which side of a direct
/// conversation is the "peer". Clients from before 2.0 see a group's main
/// channel as the group, and never get here with a message of another channel.
pub async fn messages(
    st: &St,
    ids: &[i64],
    viewer: i32,
    client: Client,
) -> Result<Vec<MessageView>, sqlx::Error> {
    let mut messages = plain(st, ids, viewer, client).await?;
    if client == Client::OldApp {
        for m in &mut messages {
            m.body = markdown::for_old_apps(std::mem::take(&mut m.body));
        }
    }
    Ok(messages)
}

/// The same for where a message is shown as plain text, not read as Markdown.
pub async fn plain(
    st: &St,
    ids: &[i64],
    viewer: i32,
    client: Client,
) -> Result<Vec<MessageView>, sqlx::Error> {
    let channels = client.channels();
    let db = &st.db;
    if ids.is_empty() {
        return Ok(vec![]);
    }
    // What hangs on the messages is read before they are, so that one deleted
    // in between isn't there, rather than there without its files.

    // Attachments, in upload order.
    let file_rows: Vec<SentFile> = sqlx::query_as(
        "SELECT message_id, id, name, size, sha256, expires_at,
                width, height, cover_width, cover_height
         FROM files WHERE message_id = ANY($1) ORDER BY created_at, id",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    let mut files: HashMap<i64, Vec<FileView>> = HashMap::new();
    for f in file_rows {
        files.entry(f.message_id).or_default().push(f.file.into());
    }

    let (mut mentions, mut topics) = if channels {
        (mentions_of(db, ids).await?, topics_of(st, ids).await?)
    } else {
        Default::default()
    };

    let mut rows: Vec<MessageRow> = sqlx::query_as(
        "SELECT m.id, m.body, m.created_at, m.conversation_id, c.kind, c.in_group AS group_id, g.name AS group_name,
                c.name AS room_name, c.channel_id, c.title AS room_title, m.closes, t.title AS closes_title,
                m.from_account, fa.name AS from_name, m.from_agent_id, m.from_via,
                CASE WHEN m.from_device IS NOT NULL THEN coalesce(fd.name, '') END AS unconfirmed,
                p.id AS program, p.name AS program_name, p.avatar_id AS program_avatar, m.from_bot,
                (SELECT j.id FROM jobs j WHERE m.from_program = j.program_id AND j.message_id = coalesce(m.quote, m.id)
                   AND j.agent_id IS NULL AND j.finished_at IS NULL) AS job,
                ag.short_id AS agent_short_id, coalesce(ag.custom_title, ag.title) AS agent_title, ag.tool AS agent_tool, ag.avatar AS agent_avatar,
                c.account_lo, c.account_hi,
                m.to_agent_id, ta.short_id AS to_short_id, coalesce(ta.custom_title, ta.title) AS to_title, ta.tool AS to_tool, ta.avatar AS to_avatar,
                m.quote, m.quote_text, m.forward_id, CASE WHEN $2 THEN m.event END AS event
         FROM messages m
         JOIN conversations c ON c.id = m.conversation_id
         LEFT JOIN chat_groups g ON g.id = c.in_group
         LEFT JOIN conversations t ON t.id = m.closes
         JOIN accounts fa ON fa.id = m.from_account
         LEFT JOIN agents ag ON ag.id = m.from_agent_id
         LEFT JOIN agents ta ON ta.id = m.to_agent_id
         LEFT JOIN devices fd ON fd.id = m.from_device
         LEFT JOIN programs p ON p.id = m.from_program
         WHERE m.id = ANY($1)
         ORDER BY m.id",
    )
    .bind(ids)
    .bind(channels)
    .fetch_all(db)
    .await?;

    // Names of the "other side" of direct conversations, and of both in
    // what happened there.
    let mut peer_ids: Vec<i32> = rows
        .iter()
        .filter_map(|r| match (r.account_lo, r.account_hi) {
            (Some(lo), Some(hi)) => Some(if lo == viewer { hi } else { lo }),
            _ => None,
        })
        .collect();
    if rows.iter().any(|r| r.event.is_some()) {
        peer_ids.push(viewer);
    }
    peer_ids.sort_unstable();
    peer_ids.dedup();
    let names: HashMap<i32, String> = if peer_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i32, String)>("SELECT id, name FROM accounts WHERE id = ANY($1)")
            .bind(&peer_ids)
            .fetch_all(db)
            .await?
            .into_iter()
            .collect()
    };

    // What replies show of the messages they answer (API-024): the number
    // alone when the viewer can't see it (INV-035).
    let mut originals: Vec<i64> = rows.iter().filter_map(|r| r.quote).collect();
    originals.sort_unstable();
    originals.dedup();
    let replied: HashMap<i64, (String, String, Option<u32>)> = if originals.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, String, String, Option<String>, i64)>(
            "SELECT m.id, coalesce(p.name, a.name), m.body,
                    (SELECT f.name FROM files f WHERE f.message_id = m.id ORDER BY f.created_at, f.id LIMIT 1),
                    (SELECT count(*) FROM forward_items i WHERE i.forward_id = m.forward_id)
             FROM messages m
             JOIN accounts a ON a.id = m.from_account
             JOIN conversations c ON c.id = m.conversation_id
             LEFT JOIN programs p ON p.id = m.from_program
             WHERE m.id = ANY($1)
               AND (c.kind = 'direct' OR m.from_account NOT IN
                    (SELECT blocked_id FROM blocks WHERE account_id = $2))",
        )
        .bind(&originals)
        .bind(viewer)
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|(id, name, body, file, forwarded)| {
            let forward = (forwarded > 0).then_some(forwarded as u32);
            // Clients from before 2.0 have only the words to go by.
            let file = file.or_else(|| (forward.is_some() && !channels).then(|| forwards::name(client).into()));
            (id, (name, preview(&body, file), forward))
        })
        .collect()
    };

    let which: Vec<i64> = rows.iter().filter_map(|r| r.forward_id).collect();
    let part = if channels {
        Part::Shown
    } else {
        Part::All(MAX_BODY_CHARS)
    };
    let cards = if which.is_empty() {
        HashMap::new()
    } else {
        forwards::cards(&mut *db.acquire().await?, &st.cfg, &which, viewer, part).await?
    };
    // A card goes only after its message.
    rows.retain(|r| r.forward_id.is_none_or(|id| cards.contains_key(&id)));

    Ok(rows
        .into_iter()
        .map(|r| {
            let agent = match (
                r.from_agent_id,
                r.agent_short_id,
                r.agent_title,
                r.agent_tool,
            ) {
                (Some(id), Some(short_id), Some(title), Some(tool)) => Some(AgentRef {
                    id,
                    short_id,
                    title,
                    tool,
                    avatar: picture(r.agent_avatar),
                }),
                _ => None,
            };
            let group = match (r.group_id, r.group_name) {
                (Some(id), Some(name)) => Some(GroupRef { id, name }),
                _ => None,
            };
            let peer = match (r.account_lo, r.account_hi) {
                (Some(lo), Some(hi)) => {
                    let id = if lo == viewer { hi } else { lo };
                    names.get(&id).map(|name| AccountRef {
                        id,
                        name: name.clone(),
                    })
                }
                _ => None,
            };
            let main = r.kind == "group";
            let reply_to = match (&group, &agent) {
                (Some(g), _) if main => format!("#{}", g.id),
                _ if r.kind != "direct" => format!("c{}", r.conversation_id),
                (Some(g), _) => format!("#{}", g.id),
                (None, Some(a)) => format!("{}/{}", r.from_account, a.short_id),
                (None, None) => r.from_account.to_string(),
            };
            let mut body = r.body;
            let mut files = files.remove(&r.id).unwrap_or_default();
            let mut forward = r.forward_id.and_then(|id| cards.get(&id)).cloned();
            if !channels && let Some(card) = forward.take() {
                body = forwards::as_text(&body, &card, client);
                // No more than one message brings, or its sessions wait for
                // them all.
                let mut left = MAX_MESSAGE_FILE_BYTES;
                let its = card.items.into_iter().flat_map(|i| i.files);
                files = its
                    .map_while(|f| {
                        left = left.checked_sub(f.size)?;
                        Some(f)
                    })
                    .take(MAX_FILES)
                    .collect();
            }
            let program = r.program.zip(r.program_name);
            if client != Client::Now
                && let Some((_, name)) = &program
            {
                body = format!("[{name}]\n\n{body}");
            }
            let to = match (r.to_agent_id, r.to_short_id, r.to_title, r.to_tool) {
                (Some(id), Some(short_id), Some(title), Some(tool)) => Some(AgentRef {
                    id,
                    short_id,
                    title,
                    tool,
                    avatar: picture(r.to_avatar),
                }),
                _ => None,
            };
            MessageView {
                mentions: mentions.remove(&r.id).unwrap_or_default(),
                topic: topics.remove(&r.id),
                closes: r
                    .closes
                    .zip(r.closes_title)
                    .filter(|_| channels)
                    .map(|(id, title)| TopicRef { id, title }),
                event: r.event.map(|Json(mut e)| {
                    for who in e.by.iter_mut().chain(&mut e.accounts) {
                        who.name = who.account.and_then(|id| names.get(&id)).cloned();
                    }
                    e
                }),
                enc: None,
                forward,
                from_me: r.from_account == viewer && r.from_agent_id.is_none() && program.is_none(),
                job: r.job,
                missed: None,
                board: None,
                state: None,
                state_at: None,
                siblings: vec![],
                likes: vec![],
                receipts: None,
                id: r.id,
                from: Sender {
                    account_id: r.from_account,
                    name: r.from_name,
                    agent,
                    via: r.from_via.filter(|_| program.is_none()),
                    unconfirmed: r.unconfirmed,
                    program: program.map(|(id, name)| ProgramRef {
                        id,
                        name,
                        avatar_url: avatar::url_of(&st.cfg, r.program_avatar),
                    }),
                    bot: r.from_bot,
                },
                conversation: ConversationRef {
                    kind: kind_for(&r.kind, channels).into(),
                    id: r.conversation_id,
                    group,
                    peer,
                    name: r.room_name.filter(|_| channels),
                    channel: r.channel_id,
                    title: r.room_title,
                },
                body,
                created_at: r.created_at,
                reply_to,
                files,
                to,
                quote: r.quote.map(|id| match replied.get(&id) {
                    Some((name, preview, forward)) => ReplyRef {
                        id,
                        from_name: Some(name.clone()),
                        preview: Some(preview.clone()),
                        text: r.quote_text.as_deref().map(one_line),
                        forward: *forward,
                    },
                    None => ReplyRef {
                        id,
                        from_name: None,
                        preview: None,
                        text: None,
                        forward: None,
                    },
                }),
            }
        })
        .collect())
}

/// A conversation's kind as a client is told it: the main channel is a
/// channel to those that know them, and the group itself to the others.
pub fn kind_for(kind: &str, channels: bool) -> &str {
    match kind {
        "group" if channels => "channel",
        k => k,
    }
}

/// Who each of the messages names, sessions first.
async fn mentions_of(db: &PgPool, ids: &[i64]) -> Result<HashMap<i64, Vec<Mention>>, sqlx::Error> {
    let rows: Vec<(i64, Option<Uuid>, i32, String)> = sqlx::query_as(
        "SELECT mm.message_id, mm.agent_id, mm.account_id, coalesce(a.custom_title, a.title, ac.name)
         FROM message_mentions mm JOIN accounts ac ON ac.id = mm.account_id
         LEFT JOIN agents a ON a.id = mm.agent_id
         WHERE mm.message_id = ANY($1) ORDER BY mm.message_id, mm.agent_id NULLS LAST, mm.account_id",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    let mut out: HashMap<i64, Vec<Mention>> = HashMap::new();
    for (message, session, account, name) in rows {
        out.entry(message).or_default().push(Mention {
            account: session.is_none().then_some(account),
            session,
            name: Some(name),
            ..Default::default()
        });
    }
    Ok(out)
}

/// The topics opened from these messages.
async fn topics_of(st: &St, ids: &[i64]) -> Result<HashMap<i64, TopicCard>, sqlx::Error> {
    type Row = (i64, i64, String, bool, i64, Option<DateTime<Utc>>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.root_id, t.id, t.title, t.closed_at IS NOT NULL,
                (SELECT count(*) FROM messages m WHERE m.conversation_id = t.id),
                (SELECT created_at FROM messages m WHERE m.id = t.last_id)
         FROM conversations t WHERE t.root_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(&st.db)
    .await?;
    let topics: Vec<i64> = rows.iter().map(|r| r.1).collect();
    let mut who = first_in(st, &topics).await?;
    Ok(rows
        .into_iter()
        .map(|(root, id, title, closed, messages, last_at)| {
            let card = TopicCard {
                id,
                title,
                state: if closed { "closed" } else { "open" }.into(),
                messages,
                last_at,
                who: who.remove(&id).unwrap_or_default(),
            };
            (root, card)
        })
        .collect())
}

/// The first three people and sessions to come into each topic.
async fn first_in(st: &St, topics: &[i64]) -> Result<HashMap<i64, Vec<Mention>>, sqlx::Error> {
    if topics.is_empty() {
        return Ok(HashMap::new());
    }
    type Row = (
        i64,
        Option<Uuid>,
        Option<i32>,
        String,
        Option<i16>,
        Option<Uuid>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.id, w.agent_id, w.account_id, w.name, w.avatar, w.avatar_id
         FROM unnest($1::bigint[]) AS t (id)
         CROSS JOIN LATERAL (
           SELECT NULL::uuid AS agent_id, p.account_id, a.name, NULL::smallint AS avatar, a.avatar_id, p.joined_at
           FROM channel_people p JOIN accounts a ON a.id = p.account_id WHERE p.conversation_id = t.id
           UNION ALL
           SELECT s.agent_id, NULL, coalesce(a.custom_title, a.title), a.avatar, NULL, s.joined_at
           FROM channel_sessions s JOIN agents a ON a.id = s.agent_id WHERE s.conversation_id = t.id
           ORDER BY joined_at LIMIT 3) w
         ORDER BY t.id, w.joined_at",
    )
    .bind(topics)
    .fetch_all(&st.db)
    .await?;
    let mut out: HashMap<i64, Vec<Mention>> = HashMap::new();
    for (topic, session, account, name, avatar, avatar_id) in rows {
        out.entry(topic).or_default().push(Mention {
            session,
            account,
            name: Some(name),
            avatar: picture(avatar),
            avatar_url: avatar::url_of(&st.cfg, avatar_id),
        });
    }
    Ok(out)
}

#[derive(sqlx::FromRow)]
struct EventRow {
    id: i64,
    kind: String,
    created_at: DateTime<Utc>,
    by_account: i32,
    by_name: String,
    by_agent: Option<Uuid>,
    by_short_id: Option<String>,
    by_title: Option<String>,
    by_tool: Option<String>,
    by_avatar: Option<i16>,
    accounts: Vec<i32>,
    agents: Vec<Uuid>,
    seen: Option<String>,
    conversation_id: i64,
    conversation_kind: String,
    group_id: Option<i32>,
    group_name: Option<String>,
    room_name: Option<String>,
    channel_id: Option<i64>,
    room_title: Option<String>,
}

/// What happened in conversations, by number, shaped like messages so the
/// two can be listed together.
pub async fn events(st: &St, ids: &[i64], viewer: i32) -> Result<Vec<MessageView>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows: Vec<EventRow> = sqlx::query_as(
        "SELECT e.id, e.kind, e.created_at, e.by_account, a.name AS by_name, e.by_agent,
                ag.short_id AS by_short_id, coalesce(ag.custom_title, ag.title) AS by_title, ag.tool AS by_tool,
                ag.avatar AS by_avatar, e.accounts, e.agents,
                e.seen,
                c.id AS conversation_id, c.kind AS conversation_kind, c.in_group AS group_id, g.name AS group_name,
                c.name AS room_name, c.channel_id, c.title AS room_title
         FROM channel_events e JOIN conversations c ON c.id = e.conversation_id
         JOIN accounts a ON a.id = e.by_account
         LEFT JOIN agents ag ON ag.id = e.by_agent
         LEFT JOIN chat_groups g ON g.id = c.in_group
         WHERE e.id = ANY($1) ORDER BY e.id",
    )
    .bind(ids)
    .fetch_all(&st.db)
    .await?;
    let accounts: Vec<i32> = rows
        .iter()
        .flat_map(|r| r.accounts.iter().copied())
        .collect();
    let people: HashMap<i32, String> =
        sqlx::query_as::<_, (i32, String)>("SELECT id, name FROM accounts WHERE id = ANY($1)")
            .bind(&accounts)
            .fetch_all(&st.db)
            .await?
            .into_iter()
            .collect();
    let agents: Vec<Uuid> = rows.iter().flat_map(|r| r.agents.iter().copied()).collect();
    let sessions = agent_refs(&st.db, &agents).await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let agent = match (r.by_agent, r.by_short_id, r.by_title, r.by_tool) {
                (Some(id), Some(short_id), Some(title), Some(tool)) => Some(AgentRef {
                    id,
                    short_id,
                    title,
                    tool,
                    avatar: picture(r.by_avatar),
                }),
                _ => None,
            };
            let by = match &agent {
                Some(a) => Mention {
                    session: Some(a.id),
                    name: Some(a.title.clone()),
                    ..Default::default()
                },
                None => Mention {
                    account: Some(r.by_account),
                    name: Some(r.by_name.clone()),
                    ..Default::default()
                },
            };
            let main = r.conversation_kind == "group";
            MessageView {
                id: r.id,
                reply_to: match r.group_id {
                    Some(g) if main => format!("#{g}"),
                    _ => format!("c{}", r.conversation_id),
                },
                conversation: ConversationRef {
                    kind: kind_for(&r.conversation_kind, true).into(),
                    id: r.conversation_id,
                    group: r
                        .group_id
                        .zip(r.group_name)
                        .map(|(id, name)| GroupRef { id, name }),
                    peer: None,
                    name: r.room_name,
                    channel: r.channel_id,
                    title: r.room_title,
                },
                from_me: r.by_account == viewer && r.by_agent.is_none(),
                from: Sender {
                    account_id: r.by_account,
                    name: r.by_name,
                    agent,
                    via: None,
                    unconfirmed: None,
                    program: None,
                    bot: None,
                },
                job: None,
                missed: None,
                board: None,
                body: String::new(),
                created_at: r.created_at,
                files: vec![],
                to: None,
                state: None,
                state_at: None,
                siblings: vec![],
                quote: None,
                likes: vec![],
                receipts: None,
                mentions: vec![],
                topic: None,
                closes: None,
                enc: None,
                forward: None,
                event: Some(ChatEvent {
                    // Nobody moved the old groups over.
                    by: (r.kind != "migrated").then_some(by),
                    kind: r.kind,
                    accounts: r
                        .accounts
                        .iter()
                        .filter_map(|id| {
                            people.get(id).map(|name| Mention {
                                account: Some(*id),
                                name: Some(name.clone()),
                                ..Default::default()
                            })
                        })
                        .collect(),
                    sessions: r
                        .agents
                        .iter()
                        .filter_map(|id| {
                            sessions.iter().find(|s| s.id == *id).map(|s| Mention {
                                session: Some(s.id),
                                name: Some(s.title.clone()),
                                avatar: s.avatar.clone(),
                                ..Default::default()
                            })
                        })
                        .collect(),
                    group: None,
                    seen: r.seen,
                }),
            }
        })
        .collect())
}

/// A replied-to message as a reply shows it: its first 80 characters with
/// line breaks as spaces, or its first file name when it has no text.
fn preview(body: &str, file: Option<String>) -> String {
    if body.is_empty()
        && let Some(name) = file
    {
        return name;
    }
    one_line(body).chars().take(80).collect()
}

/// Line breaks as spaces.
fn one_line(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

/// For each group message in `ids`: which of `viewer`'s sessions got it,
/// as (message, receiving session, how to reach it). Canceled deliveries
/// don't count (ADR-052).
pub async fn receivers(
    db: &PgPool,
    ids: &[i64],
    viewer: i32,
) -> Result<Vec<(i64, Uuid, Sibling)>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows: Vec<(i64, Uuid, String, String)> = sqlx::query_as(
        "SELECT d.message_id, a.id, a.short_id, coalesce(a.custom_title, a.title)
         FROM deliveries d
         JOIN agents a ON a.id = d.agent_id
         JOIN messages m ON m.id = d.message_id
         JOIN conversations cv ON cv.id = m.conversation_id
         WHERE d.message_id = ANY($1) AND d.account_id = $2 AND cv.kind <> 'direct'
           AND d.state <> 'canceled' AND a.tool <> 'terminal'
         ORDER BY d.message_id, a.short_id",
    )
    .bind(ids)
    .bind(viewer)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(message, agent, short_id, title)| {
            let to = format!("{viewer}/{short_id}");
            (message, agent, Sibling { to, title })
        })
        .collect())
}

/// Fill `siblings` for what `reader`, one of `viewer`'s sessions, is about
/// to read.
pub async fn with_siblings(
    db: &PgPool,
    messages: &mut [MessageView],
    viewer: i32,
    reader: Uuid,
) -> Result<(), sqlx::Error> {
    let ids: Vec<i64> = messages
        .iter()
        .filter(|m| m.conversation.kind != "direct")
        .map(|m| m.id)
        .collect();
    let got = receivers(db, &ids, viewer).await?;
    for m in messages.iter_mut() {
        m.siblings = siblings_of(&got, m.id, reader);
    }
    Ok(())
}

/// To a session that a channel wakes only when it names it: how much was
/// said there, since the last message it got or sent, that it wasn't sent.
pub async fn with_missed(
    db: &PgPool,
    messages: &mut [MessageView],
    viewer: i32,
    reader: Uuid,
) -> Result<(), sqlx::Error> {
    let ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
    let missed: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT m.id, (SELECT count(*) FROM (
           SELECT 1 FROM messages o
           WHERE o.conversation_id = m.conversation_id AND o.id < m.id AND o.event IS NULL
             AND o.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $3)
             AND o.id > greatest(0,
               (SELECT max(d.message_id) FROM deliveries d JOIN messages x ON x.id = d.message_id
                WHERE d.agent_id = $2 AND d.state <> 'canceled' AND d.message_id < m.id
                  AND x.conversation_id = m.conversation_id),
               (SELECT max(x.id) FROM messages x
                WHERE x.conversation_id = m.conversation_id AND x.from_agent_id = $2 AND x.id < m.id))
           LIMIT 100) n)
         FROM messages m JOIN conversation_sessions s ON s.conversation_id = m.conversation_id
         WHERE m.id = ANY($1) AND s.agent_id = $2 AND s.mentions_only",
    )
    .bind(&ids)
    .bind(reader)
    .bind(viewer)
    .fetch_all(db)
    .await?;
    for (id, n) in missed.into_iter().filter(|(_, n)| *n > 0) {
        if let Some(m) = messages.iter_mut().find(|m| m.id == id) {
            m.missed = Some(n as u32);
        }
    }
    Ok(())
}

/// The others among `got` that received `message` besides `reader`.
pub fn siblings_of(got: &[(i64, Uuid, Sibling)], message: i64, reader: Uuid) -> Vec<Sibling> {
    let mine: Vec<&(i64, Uuid, Sibling)> = got.iter().filter(|(m, _, _)| *m == message).collect();
    if !mine.iter().any(|(_, a, _)| *a == reader) {
        return vec![];
    }
    mine.into_iter()
        .filter(|(_, a, _)| *a != reader)
        .map(|(_, _, s)| s.clone())
        .collect()
}

pub async fn agent_refs(db: &PgPool, ids: &[Uuid]) -> Result<Vec<AgentRef>, sqlx::Error> {
    let rows: Vec<(Uuid, String, String, String, Option<i16>)> = sqlx::query_as(
        "SELECT id, short_id, coalesce(custom_title, title) AS title, tool, avatar FROM agents WHERE id = ANY($1) ORDER BY title",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, short_id, title, tool, avatar)| AgentRef {
            id,
            short_id,
            title,
            tool,
            avatar: picture(avatar),
        })
        .collect())
}

/// Who put a 👍 on each of `ids`, first first, leaving out the people
/// `viewer` blocks (API-031, RULE-013). Messages nobody liked aren't keys.
pub async fn likes(
    db: &PgPool,
    ids: &[i64],
    viewer: i32,
) -> Result<HashMap<i64, Vec<AccountRef>>, sqlx::Error> {
    let rows: Vec<(i64, i32, String)> = sqlx::query_as(
        "SELECT l.message_id, a.id, a.name FROM message_likes l JOIN accounts a ON a.id = l.account_id
         WHERE l.message_id = ANY($1)
           AND l.account_id NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $2)
         ORDER BY l.message_id, l.created_at, l.account_id",
    )
    .bind(ids)
    .bind(viewer)
    .fetch_all(db)
    .await?;
    let mut out: HashMap<i64, Vec<AccountRef>> = HashMap::new();
    for (message, id, name) in rows {
        out.entry(message)
            .or_default()
            .push(AccountRef { id, name });
    }
    Ok(out)
}

/// The deliveries of message `m` that its read mark counts for account `$2`
/// (RULE-041): of what their side sent, every place it went to but their own
/// inbox; of what others sent, their own sessions. Canceled ones never count,
/// and nothing counts in a channel they can't see or from someone they block,
/// whose messages API-031 no longer lists for them (INV-041).
const COUNTED: &str = "d.state <> 'canceled' AND CASE WHEN m.from_account = $2
     THEN NOT (d.account_id = $2 AND a.tool = 'terminal')
     ELSE d.account_id = $2 AND a.tool <> 'terminal' END
     AND EXISTS (SELECT 1 FROM conversations cv WHERE cv.id = m.conversation_id AND (
       cv.kind = 'direct'
       OR (imbo_reads(cv, $2)
           AND m.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $2))))";

/// Fill `receipts` for `viewer` (API-031, API-036). A message with nothing
/// to count keeps none, as does one nobody said.
pub async fn with_receipts(
    db: &PgPool,
    messages: &mut [MessageView],
    viewer: i32,
) -> Result<(), sqlx::Error> {
    let said = messages.iter().filter(|m| m.event.is_none());
    let ids: Vec<i64> = said.map(|m| m.id).collect();
    let sql = format!(
        "SELECT d.message_id, count(*) FILTER (WHERE d.state = 'delivered'), count(*)
         FROM deliveries d JOIN messages m ON m.id = d.message_id JOIN agents a ON a.id = d.agent_id
         WHERE d.message_id = ANY($1) AND {COUNTED}
         GROUP BY d.message_id"
    );
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&ids)
        .bind(viewer)
        .fetch_all(db)
        .await?;
    for (id, read, total) in rows {
        if let Some(m) = messages.iter_mut().find(|m| m.id == id) {
            m.receipts = Some(Receipts {
                read: read as u32,
                total: total as u32,
            });
        }
    }
    Ok(())
}

/// API-098: the places `with_receipts` counts for one message, by owner,
/// then by title.
pub async fn receipts(db: &PgPool, id: i64, viewer: i32) -> Result<Vec<Receipt>, sqlx::Error> {
    let sql = format!(
        "SELECT a.id, a.short_id, coalesce(a.custom_title, a.title), a.tool, a.avatar, ac.id, ac.name,
                d.state = 'delivered'
         FROM deliveries d JOIN messages m ON m.id = d.message_id JOIN agents a ON a.id = d.agent_id
         JOIN accounts ac ON ac.id = d.account_id
         WHERE d.message_id = $1 AND {COUNTED}
         ORDER BY ac.id, 3, a.short_id"
    );
    type Row = (Uuid, String, String, String, Option<i16>, i32, String, bool);
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(viewer)
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, short_id, title, tool, avatar, account, name, read)| Receipt {
                agent: AgentRef {
                    id,
                    short_id,
                    title,
                    tool,
                    avatar: picture(avatar),
                },
                account: AccountRef { id: account, name },
                read,
            },
        )
        .collect())
}

pub async fn account_ref(db: &PgPool, id: i32) -> Result<Option<AccountRef>, sqlx::Error> {
    // A deleted account keeps its row for others' messages, but is gone (ADR-035).
    let row: Option<(i32, String)> = sqlx::query_as(
        "SELECT id, name FROM accounts
         WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM deleted_accounts WHERE id = $1)",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id, name)| AccountRef { id, name }))
}
