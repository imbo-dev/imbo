//! A group's channels and their sections, topics opened from a message, and
//! huddles: making and changing them, and who is in them.

use std::collections::HashSet;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use imbo_proto::api::{
    ChannelsResponse, ChatResponse, ClosedResponse, GroupRef, Mention, OpenedResponse, Section,
    SectionResponse, TopicsResponse,
};
use imbo_proto::text::{strip_control, turns_text};
use imbo_proto::{
    API_CHANNELS, ErrorCode, MAX_ABOUT_CHARS, MAX_CHANNEL_NAME_CHARS, MAX_TITLE_CHARS,
};
use serde::{Deserialize, Deserializer};
use sqlx::PgConnection;
use uuid::Uuid;

use super::Body;
use super::groups::{not_manager, owned_sessions, require_member, role_locked};
use super::messages::{
    self, Draft, Target, check_seen, draft, existing_result, finish, join_topic, may_get,
    outdated_sessions, used_before, write,
};
use crate::auth::Caller;
use crate::error::{ApiResult, err};
use crate::rooms::{self, Room, Which};
use crate::seen::{self, Want};
use crate::state::St;
use crate::{delivery, safety};

/// Channels in one group, the main and the archived ones included.
const MAX_CHANNELS: i64 = 200;
const MAX_SECTIONS: i64 = 30;
/// People, and sessions, brought in by one request.
const MAX_PULL: usize = 50;

/// `raw` as a name of 1 to `max` characters on one line. A name someone
/// types is read by everyone in the group, so one that turns itself around
/// is refused rather than cleaned (ADR-ASK-003).
fn name_of(raw: &str, max: usize, what: &str) -> ApiResult<String> {
    let name = strip_control(raw, false).trim().to_string();
    if name.is_empty() || name.chars().count() > max {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("The {what} must be 1 to {max} characters."),
        ));
    }
    if name.chars().any(turns_text) {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("The {what} cannot contain characters that change the direction of text."),
        ));
    }
    Ok(name)
}

fn about_of(raw: &str) -> ApiResult<Option<String>> {
    let about = strip_control(raw, false).trim().to_string();
    if about.chars().count() > MAX_ABOUT_CHARS {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("What a channel is about can be at most {MAX_ABOUT_CHARS} characters."),
        ));
    }
    if about.chars().any(turns_text) {
        return Err(err(
            ErrorCode::InvalidRequest,
            "What a channel is about cannot contain characters that change the direction of text."
                .to_string(),
        ));
    }
    Ok(Some(about).filter(|a| !a.is_empty()))
}

/// The room in the path, locked against anyone else changing what it is or
/// who is in it.
pub async fn locked(tx: &mut PgConnection, c: &Caller, id: i64) -> ApiResult<Room> {
    let missing = || rooms::missing(id);
    let room = rooms::find(&mut *tx, id, c.account_id)
        .await?
        .ok_or_else(missing)?;
    rooms::lock(tx, &room, true).await?;
    rooms::find(&mut *tx, id, c.account_id)
        .await?
        .ok_or_else(missing)
}

/// RULE-010, with the group lock taken.
async fn manage(tx: &mut PgConnection, g: &GroupRef, c: &Caller, what: &str) -> ApiResult<()> {
    match role_locked(tx, g, c.account_id).await?.as_str() {
        "member" => Err(not_manager(g, what)),
        _ => Ok(()),
    }
}

/// Making and changing channels, and which sessions listen in them, is for
/// the person, and for the sessions of theirs they let do it, never one
/// opened for a program's job (RULE-CHANNEL-005). Such a session has the
/// role its owner has in the group, and who sees a channel stays up to them.
async fn may_manage(st: &St, c: &Caller, viewers: bool) -> ApiResult<()> {
    let Some(actor) = &c.actor else {
        return Ok(());
    };
    let lets: bool = sqlx::query_scalar(
        "SELECT manages AND NOT EXISTS (SELECT 1 FROM job_sessions WHERE agent_id = $1)
         FROM agents WHERE id = $1",
    )
    .bind(actor.id)
    .fetch_one(&st.db)
    .await?;
    let detail = match (lets && c.channels, viewers) {
        (false, _) => {
            "This session may not manage channels. Your user turns that on in the session's details, in the Imbo app, the web app or the desktop app."
        }
        (true, true) => "Who can see a channel is up to your user alone.",
        (true, false) => return Ok(()),
    };
    Err(err(ErrorCode::Forbidden, detail))
}

/// A section of the group, or none.
async fn check_section(tx: &mut PgConnection, group: i32, section: Option<i64>) -> ApiResult<()> {
    let Some(id) = section else {
        return Ok(());
    };
    let there: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM channel_sections WHERE id = $1 AND group_id = $2)",
    )
    .bind(id)
    .bind(group)
    .fetch_one(&mut *tx)
    .await?;
    if !there {
        return Err(err(ErrorCode::NotFound, format!("No section {id}.")));
    }
    Ok(())
}

/// Room for one more channel, and the place after the last.
async fn next_place(tx: &mut PgConnection, group: i32) -> ApiResult<i32> {
    let (count, place): (i64, i32) = sqlx::query_as(
        "SELECT count(*), coalesce(max(place), -1) + 1 FROM conversations
         WHERE in_group = $1 AND kind IN ('group', 'channel')",
    )
    .bind(group)
    .fetch_one(&mut *tx)
    .await?;
    if count >= MAX_CHANNELS {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("A group can have at most {MAX_CHANNELS} channels."),
        ));
    }
    Ok(place)
}

/// Sessions on a computer from before channels, among these.
async fn check_current(tx: &mut PgConnection, sessions: &[Uuid]) -> ApiResult<()> {
    let outdated: Vec<Uuid> = sqlx::query_scalar(
        "SELECT a.id FROM agents a LEFT JOIN devices d ON d.id = a.device_id
         WHERE a.id = ANY($1) AND coalesce(d.api, 1) < $2",
    )
    .bind(sessions)
    .bind(API_CHANNELS)
    .fetch_all(&mut *tx)
    .await?;
    if outdated.is_empty() {
        Ok(())
    } else {
        Err(outdated_sessions(&outdated))
    }
}

async fn chat(st: &St, c: &Caller, id: i64) -> ApiResult<Json<ChatResponse>> {
    let conversation = rooms::chat(st, c, id).await?;
    Ok(Json(ChatResponse { conversation }))
}

// ---- channels ----

pub async fn list(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<Json<ChannelsResponse>> {
    rooms::check_looking(&st, &c).await?;
    let g = require_member(&st, &c, &raw).await?;
    // A section whose channels this member can see none of isn't there for
    // them; an empty one is, as it is for everyone.
    let sections: Vec<(i64, String)> = sqlx::query_as(
        "SELECT s.id, s.name FROM channel_sections s
         WHERE s.group_id = $1 AND (
           NOT EXISTS (SELECT 1 FROM conversations c WHERE c.section_id = s.id)
           OR EXISTS (SELECT 1 FROM conversations c WHERE c.section_id = s.id AND imbo_reads(c, $2)))
         ORDER BY s.place, s.id",
    )
    .bind(g.id)
    .bind(c.account_id)
    .fetch_all(&st.db)
    .await?;
    let mut chats = rooms::chats(&st, c.account_id, Which::Group(g.id)).await?;
    rooms::for_a_session(&st, &c, &mut chats).await?;
    let (topics, channels) = chats.into_iter().partition(|x| x.kind == "topic");
    Ok(Json(ChannelsResponse {
        sections: sections
            .into_iter()
            .map(|(id, name)| Section { id, name })
            .collect(),
        channels,
        topics,
        sessions: rooms::group_sessions(&st, g.id, c.account_id).await?,
        takes_viewers: true,
        has_boards: true,
    }))
}

#[derive(Deserialize)]
pub struct ClosedQuery {
    channel: Option<i64>,
    /// The only state to ask for; the open ones come with the channels.
    state: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}

pub async fn closed_topics(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Query(q): Query<ClosedQuery>,
) -> ApiResult<Json<TopicsResponse>> {
    rooms::check_looking(&st, &c).await?;
    let g = require_member(&st, &c, &raw).await?;
    let limit = q.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) || q.state.is_some_and(|s| s != "closed") {
        return Err(err(
            ErrorCode::InvalidRequest,
            "state must be closed, and limit 1 to 100.",
        ));
    }
    let which = Which::Closed {
        group: g.id,
        channel: q.channel,
        before: q.before,
        limit: limit + 1,
    };
    let mut topics = rooms::chats(&st, c.account_id, which).await?;
    let more = topics.len() as i64 > limit;
    topics.truncate(limit as usize);
    rooms::for_a_session(&st, &c, &mut topics).await?;
    Ok(Json(TopicsResponse { topics, more }))
}

#[derive(Deserialize)]
pub struct NewChannel {
    name: String,
    about: Option<String>,
    section: Option<i64>,
    /// Which of my sessions get its messages from the start.
    sessions: Option<Vec<Uuid>>,
    /// Only these people see it, besides the owner and the admins; without
    /// it the whole group does.
    viewers: Option<Vec<i32>>,
}

pub async fn create(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<NewChannel>,
) -> ApiResult<(StatusCode, Json<ChatResponse>)> {
    may_manage(&st, &c, req.viewers.is_some()).await?;
    let g = require_member(&st, &c, &raw).await?;
    crate::billing::require_active(&st, c.account_id, "channels").await?;
    let name = name_of(&req.name, MAX_CHANNEL_NAME_CHARS, "channel's name")?;
    let about = about_of(&req.about.unwrap_or_default())?;
    let sessions = owned_sessions(&st, &c, &req.sessions.unwrap_or_default()).await?;
    let mut tx = st.db.begin().await?;
    manage(&mut tx, &g, &c, "add a channel").await?;
    check_section(&mut tx, g.id, req.section).await?;
    check_current(&mut tx, &sessions).await?;
    let place = next_place(&mut tx, g.id).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO conversations (kind, in_group, name, about, section_id, place, opened_by, limited)
         VALUES ('channel', $1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(g.id)
    .bind(&name)
    .bind(&about)
    .bind(req.section)
    .bind(place)
    .bind(c.account_id)
    .bind(req.viewers.is_some())
    .fetch_one(&mut *tx)
    .await?;
    // Nobody is told they lost sight of a channel that wasn't there before,
    // and `created` tells those who have it that it starts here.
    if let Some(who) = &req.viewers {
        seen::start(&mut tx, id, &g, &c, who).await?;
    }
    listen(&mut tx, id, g.id, c.account_id, &sessions).await?;
    rooms::happened(&mut tx, id, "created", &c, &[], &[]).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, chat(&st, &c, id).await?))
}

/// My own sessions get a channel's messages from here on.
async fn listen(
    tx: &mut PgConnection,
    channel: i64,
    group: i32,
    me: i32,
    sessions: &[Uuid],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO channel_sessions (conversation_id, agent_id, account_id, group_id, added_by)
         SELECT $1, id, $3, $4, $3 FROM unnest($2::uuid[]) AS a (id) ON CONFLICT DO NOTHING",
    )
    .bind(channel)
    .bind(sessions)
    .bind(me)
    .bind(group)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// `null` is an answer of its own, apart from the field not being there.
fn given<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(d).map(Some)
}

#[derive(Deserialize)]
pub struct ChannelIn {
    name: Option<String>,
    about: Option<String>,
    #[serde(default, deserialize_with = "given")]
    section: Option<Option<i64>>,
    archived: Option<bool>,
    /// Who can see it: `null` the whole group, a list only those people,
    /// besides the owner and the admins. Not given, nothing changes.
    #[serde(default, deserialize_with = "given")]
    viewers: Option<Option<Vec<i32>>>,
}

pub async fn update(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<ChannelIn>,
) -> ApiResult<Json<ChatResponse>> {
    may_manage(&st, &c, req.viewers.is_some()).await?;
    let id = rooms::parse_id(&raw)?;
    let name = req
        .name
        .map(|n| name_of(&n, MAX_CHANNEL_NAME_CHARS, "channel's name"))
        .transpose()?;
    let about = req.about.map(|a| about_of(&a)).transpose()?;
    let mut tx = st.db.begin().await?;
    let room = locked(&mut tx, &c, id).await?;
    let Some(g) = room.group().filter(|_| !room.topic()) else {
        return Err(rooms::missing(id));
    };
    manage(&mut tx, &g, &c, "change its channels").await?;
    if room.main() && req.archived == Some(true) {
        return Err(err(
            ErrorCode::MainChannel,
            "A group's main channel can't be archived.",
        ));
    }
    if let Some(section) = req.section {
        check_section(&mut tx, g.id, section).await?;
    }
    sqlx::query(
        "UPDATE conversations SET
           name = coalesce($2, name),
           about = CASE WHEN $3 THEN $4 ELSE about END,
           section_id = CASE WHEN $5 THEN $6 ELSE section_id END,
           archived_at = CASE $7 WHEN true THEN coalesce(archived_at, now()) WHEN false THEN NULL ELSE archived_at END
         WHERE id = $1",
    )
    .bind(id)
    .bind(&name)
    .bind(about.is_some())
    .bind(about.flatten())
    .bind(req.section.is_some())
    .bind(req.section.flatten())
    .bind(req.archived)
    .execute(&mut *tx)
    .await?;
    if let Some(archived) = req.archived.filter(|a| *a != room.archived) {
        let what = if archived { "archived" } else { "restored" };
        rooms::happened(&mut tx, id, what, &c, &[], &[]).await?;
    }
    let canceled = match req.viewers {
        Some(Some(who)) => seen::set(&mut tx, &room, &g, &c, Want::These(who)).await?,
        Some(None) => seen::set(&mut tx, &room, &g, &c, Want::Everyone).await?,
        None => vec![],
    };
    tx.commit().await?;
    delivery::notify_canceled(&st, canceled).await;
    chat(&st, &c, id).await
}

#[derive(Deserialize)]
pub struct Order {
    order: Vec<OrderPart>,
}

#[derive(Deserialize)]
struct OrderPart {
    section: Option<i64>,
    channels: Vec<i64>,
}

/// Sections and the channels in each, in the order they are shown.
pub async fn order(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<Order>,
) -> ApiResult<StatusCode> {
    may_manage(&st, &c, false).await?;
    let g = require_member(&st, &c, &raw).await?;
    let mut tx = st.db.begin().await?;
    manage(&mut tx, &g, &c, "change its channels").await?;
    let channels: HashSet<i64> = sqlx::query_scalar(
        "SELECT id FROM conversations
         WHERE in_group = $1 AND kind IN ('group', 'channel') AND archived_at IS NULL",
    )
    .bind(g.id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    let there: HashSet<i64> =
        sqlx::query_scalar("SELECT id FROM channel_sections WHERE group_id = $1")
            .bind(g.id)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let sections: Vec<i64> = req.order.iter().filter_map(|p| p.section).collect();
    let (mut ids, mut into) = (vec![], vec![]);
    for part in &req.order {
        for id in &part.channels {
            ids.push(*id);
            into.push(part.section);
        }
    }
    let all: HashSet<i64> = ids.iter().copied().collect();
    if all != channels
        || all.len() != ids.len()
        || sections.iter().any(|s| !there.contains(s))
        || sections.iter().collect::<HashSet<_>>().len() != sections.len()
    {
        return Err(err(
            ErrorCode::ChannelsChanged,
            "The channels changed in the meantime, or some are missing here. Fetch them and try again.",
        ));
    }
    sqlx::query(
        "UPDATE conversations c SET section_id = o.section, place = o.place - 1
         FROM unnest($1::bigint[], $2::bigint[]) WITH ORDINALITY AS o (id, section, place)
         WHERE c.id = o.id AND (c.section_id, c.place) IS DISTINCT FROM (o.section, (o.place - 1)::integer)",
    )
    .bind(&ids)
    .bind(&into)
    .execute(&mut *tx)
    .await?;
    // Sections left out, being empty, go after the others.
    sqlx::query(
        "UPDATE channel_sections s SET place = n.place
         FROM (SELECT s.id, row_number() OVER (ORDER BY o.place NULLS LAST, s.place, s.id) - 1 AS place
               FROM channel_sections s LEFT JOIN unnest($2::bigint[]) WITH ORDINALITY AS o (id, place) ON o.id = s.id
               WHERE s.group_id = $1) n
         WHERE s.id = n.id AND s.place <> n.place",
    )
    .bind(g.id)
    .bind(&sections)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- sections ----

#[derive(Deserialize)]
pub struct SectionIn {
    name: String,
}

pub async fn create_section(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<SectionIn>,
) -> ApiResult<(StatusCode, Json<SectionResponse>)> {
    may_manage(&st, &c, false).await?;
    let g = require_member(&st, &c, &raw).await?;
    let name = name_of(&req.name, MAX_CHANNEL_NAME_CHARS, "section's name")?;
    let mut tx = st.db.begin().await?;
    manage(&mut tx, &g, &c, "add a section").await?;
    let (count, place): (i64, i32) = sqlx::query_as(
        "SELECT count(*), coalesce(max(place), -1) + 1 FROM channel_sections WHERE group_id = $1",
    )
    .bind(g.id)
    .fetch_one(&mut *tx)
    .await?;
    if count >= MAX_SECTIONS {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("A group can have at most {MAX_SECTIONS} sections."),
        ));
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO channel_sections (group_id, name, place) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(g.id)
    .bind(&name)
    .bind(place)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let section = Section { id, name };
    Ok((StatusCode::CREATED, Json(SectionResponse { section })))
}

/// A transaction to change this section in: I manage its group, whose lock
/// it holds.
async fn my_section(
    st: &St,
    c: &Caller,
    id: i64,
) -> ApiResult<sqlx::Transaction<'static, sqlx::Postgres>> {
    may_manage(st, c, false).await?;
    let missing = || err(ErrorCode::NotFound, format!("No section {id}."));
    let group: Option<i32> = sqlx::query_scalar(
        "SELECT s.group_id FROM channel_sections s JOIN group_members m ON m.group_id = s.group_id
         WHERE s.id = $1 AND m.account_id = $2",
    )
    .bind(id)
    .bind(c.account_id)
    .fetch_optional(&st.db)
    .await?;
    let g = require_member(st, c, &group.ok_or_else(missing)?.to_string()).await?;
    let mut tx = st.db.begin().await?;
    manage(&mut tx, &g, c, "change its sections").await?;
    Ok(tx)
}

pub async fn rename_section(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Body(req): Body<SectionIn>,
) -> ApiResult<Json<SectionResponse>> {
    let name = name_of(&req.name, MAX_CHANNEL_NAME_CHARS, "section's name")?;
    let mut tx = my_section(&st, &c, id).await?;
    sqlx::query("UPDATE channel_sections SET name = $2 WHERE id = $1")
        .bind(id)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let section = Section { id, name };
    Ok(Json(SectionResponse { section }))
}

/// Its channels are in no section afterwards.
pub async fn delete_section(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let mut tx = my_section(&st, &c, id).await?;
    sqlx::query("DELETE FROM channel_sections WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- who gets the messages, who is in it ----

fn session_id(raw: &str) -> ApiResult<Uuid> {
    Uuid::parse_str(raw).map_err(|_| err(ErrorCode::SessionNotFound, "No such session."))
}

/// What of a channel's messages wakes a session.
#[derive(Default, Deserialize)]
pub struct WakeIn {
    /// `all`, or `mention`: only those that name it or answer it. Not
    /// given, one that listens already stays as it is.
    wake: Option<String>,
}

/// A session gets this conversation's messages from now on. In a channel
/// that is up to its owner alone; in a topic or a huddle it is brought in,
/// as `pull` does.
pub async fn add_session(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path((raw, session)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<ChatResponse>> {
    let id = rooms::parse_id(&raw)?;
    // Clients from before send nothing, some of them as JSON.
    let req: WakeIn = match body.is_empty() {
        true => WakeIn::default(),
        false => serde_json::from_slice(&body)
            .map_err(|e| err(ErrorCode::InvalidRequest, format!("The body: {e}.")))?,
    };
    let only = match req.wake.as_deref() {
        None => None,
        Some("all") => Some(false),
        Some("mention") => Some(true),
        Some(_) => {
            return Err(err(
                ErrorCode::InvalidRequest,
                "wake must be all or mention.",
            ));
        }
    };
    let session = session_id(&session)?;
    let room = rooms::find(&st.db, id, c.account_id)
        .await?
        .ok_or_else(|| rooms::missing(id))?;
    if room.topic() || room.temp() {
        if only == Some(true) {
            return Err(err(
                ErrorCode::InvalidRequest,
                "Only a channel can wake a session just when it names it. In topics and huddles everyone gets everything.",
            ));
        }
        return bring(&st, &c, id, &[], &[session]).await;
    }
    may_manage(&st, &c, false).await?;
    owned_sessions(&st, &c, &[session]).await?;
    let mut tx = st.db.begin().await?;
    let room = locked(&mut tx, &c, id).await?;
    room.check_open()?;
    let Some(group) = room.group_id else {
        return Err(rooms::missing(id));
    };
    if room.main() {
        sqlx::query(
            "INSERT INTO member_sessions (group_id, account_id, agent_id) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(group)
        .bind(c.account_id)
        .bind(session)
        .execute(&mut *tx)
        .await?;
    } else {
        check_current(&mut tx, &[session]).await?;
        listen(&mut tx, id, group, c.account_id, &[session]).await?;
    }
    if let Some(only) = only {
        let sql = match room.main() {
            true => {
                "UPDATE member_sessions SET mentions_only = $3 WHERE group_id = $1 AND agent_id = $2"
            }
            false => {
                "UPDATE channel_sessions SET mentions_only = $3 WHERE conversation_id = $1 AND agent_id = $2"
            }
        };
        sqlx::query(sql)
            .bind(if room.main() { group.into() } else { id })
            .bind(session)
            .bind(only)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    chat(&st, &c, id).await
}

/// Its owner takes a session out; in a topic or a huddle whoever brought it
/// in, and whoever opened that, may too.
pub async fn remove_session(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path((raw, session)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let id = rooms::parse_id(&raw)?;
    let session = session_id(&session)?;
    let mut tx = st.db.begin().await?;
    let room = locked(&mut tx, &c, id).await?;
    if !(room.topic() || room.temp()) {
        may_manage(&st, &c, false).await?;
    }
    let there: Option<(i32, Option<i32>)> = sqlx::query_as(
        "SELECT account_id, added_by FROM channel_sessions WHERE conversation_id = $1 AND agent_id = $2
         UNION ALL
         SELECT s.account_id, NULL FROM member_sessions s JOIN conversations cv ON cv.group_id = s.group_id
         WHERE cv.id = $1 AND s.agent_id = $2",
    )
    .bind(id)
    .bind(session)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((owner, added_by)) = there else {
        return Ok(StatusCode::NO_CONTENT);
    };
    let me = c.account_id;
    let theirs =
        (room.topic() || room.temp()) && (added_by == Some(me) || room.opened_by == Some(me));
    if owner != me && !theirs {
        return Err(err(
            ErrorCode::Forbidden,
            "Only the session's owner can do this.",
        ));
    }
    sqlx::query("DELETE FROM channel_sessions WHERE conversation_id = $1 AND agent_id = $2")
        .bind(id)
        .bind(session)
        .execute(&mut *tx)
        .await?;
    if room.main() {
        sqlx::query("DELETE FROM member_sessions WHERE group_id = $1 AND agent_id = $2")
            .bind(room.group_id)
            .bind(session)
            .execute(&mut *tx)
            .await?;
    }
    if room.topic() || room.temp() {
        rooms::happened(&mut tx, id, "left", &c, &[], &[session]).await?;
    }
    let canceled = take_back(&mut tx, id, &[session]).await?;
    tx.commit().await?;
    delivery::notify_canceled(&st, canceled).await;
    Ok(StatusCode::NO_CONTENT)
}

/// What these sessions haven't got yet of a conversation they no longer get
/// messages from.
async fn take_back(
    tx: &mut PgConnection,
    conversation: i64,
    sessions: &[Uuid],
) -> Result<Vec<(i64, Uuid)>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE deliveries d SET state = 'canceled', canceled_at = now(), cancel_reason = 'session_unselected'
         FROM messages m
         WHERE d.message_id = m.id AND m.conversation_id = $1 AND d.agent_id = ANY($2)
           AND d.state IN ('pending', 'pushed')
         RETURNING d.message_id, d.agent_id",
    )
    .bind(conversation)
    .bind(sessions)
    .fetch_all(&mut *tx)
    .await
}

#[derive(Deserialize)]
pub struct PullIn {
    #[serde(default)]
    accounts: Vec<i32>,
    #[serde(default)]
    sessions: Vec<Uuid>,
}

/// Brings people and sessions into a topic or a huddle.
pub async fn pull(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<PullIn>,
) -> ApiResult<Json<ChatResponse>> {
    let id = rooms::parse_id(&raw)?;
    bring(&st, &c, id, &req.accounts, &req.sessions).await
}

async fn bring(
    st: &St,
    c: &Caller,
    id: i64,
    accounts: &[i32],
    sessions: &[Uuid],
) -> ApiResult<Json<ChatResponse>> {
    if accounts.is_empty() && sessions.is_empty() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Give accounts or sessions to bring in.",
        ));
    }
    let mut tx = st.db.begin().await?;
    lock_people(&mut tx, c.account_id, accounts, sessions).await?;
    let room = locked(&mut tx, c, id).await?;
    if !(room.topic() || room.temp()) {
        return Err(err(
            ErrorCode::InvalidRequest,
            "People join a channel by joining its group, and its sessions are up to their owners.",
        ));
    }
    room.check_open()?;
    let (people, agents) = pull_in(&mut tx, c, &room, accounts, sessions).await?;
    if !people.is_empty() {
        // It shows up unread, though nothing was said to them yet.
        sqlx::query(
            "UPDATE conversation_prefs SET marked_unread = true
             WHERE conversation_id = $1 AND account_id = ANY($2)",
        )
        .bind(id)
        .bind(&people)
        .execute(&mut *tx)
        .await?;
    }
    if !(people.is_empty() && agents.is_empty()) {
        rooms::happened(&mut tx, id, "pulled", c, &people, &agents).await?;
    }
    tx.commit().await?;
    chat(st, c, id).await
}

/// Share locks on everyone about to come in, before any group's lock: an
/// account being deleted has its row locked and then waits for those.
pub async fn lock_people(
    tx: &mut PgConnection,
    me: i32,
    accounts: &[i32],
    sessions: &[Uuid],
) -> ApiResult<()> {
    if accounts.len() > MAX_PULL || sessions.len() > MAX_PULL {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!("Bring in at most {MAX_PULL} people and {MAX_PULL} sessions at a time."),
        ));
    }
    sqlx::query(
        "SELECT 1 FROM accounts WHERE id = $1 OR id = ANY($2)
           OR id IN (SELECT account_id FROM agents WHERE id = ANY($3)) ORDER BY id FOR SHARE",
    )
    .bind(me)
    .bind(accounts)
    .bind(sessions)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Puts these people and sessions in a topic or a huddle, the sessions'
/// owners with them, and me when I'm not in it yet. A topic takes only the
/// people of its group and their sessions; a huddle my contacts and those
/// in a group with me. Someone's session comes when they let me see it, or
/// when it gets a channel's messages in a group we share. Returns who else
/// came in.
async fn pull_in(
    tx: &mut PgConnection,
    c: &Caller,
    room: &Room,
    accounts: &[i32],
    sessions: &[Uuid],
) -> ApiResult<(Vec<i32>, Vec<Uuid>)> {
    let me = c.account_id;
    let wanted: HashSet<Uuid> = sessions.iter().copied().collect();
    let found: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT a.id, a.account_id FROM agents a
         WHERE a.id = ANY($1) AND a.tool <> 'terminal' AND NOT imbo_assistant(a.tool) AND (
           a.account_id = $2
           OR imbo_session_visible(a.account_id, $2, a.id, a.device_id)
           OR EXISTS (SELECT 1 FROM conversation_sessions s
                      JOIN conversations cv ON cv.id = s.conversation_id AND cv.kind IN ('group', 'channel')
                      WHERE s.agent_id = a.id AND imbo_reads(cv, $2)
                        AND ($3::integer IS NULL OR cv.in_group = $3)))
         ORDER BY array_position($1, a.id)",
    )
    .bind(sessions)
    .bind(me)
    .bind(room.group_id)
    .fetch_all(&mut *tx)
    .await?;
    if found.len() != wanted.len() {
        return Err(err(
            ErrorCode::SessionNotFound,
            "Some of those sessions don't exist or aren't ones you can bring in.",
        ));
    }
    check_current(tx, sessions).await?;
    // In the order given, the sessions' owners after the accounts.
    let mut people: Vec<i32> = vec![];
    for a in accounts.iter().copied().chain(found.iter().map(|f| f.1)) {
        if a != me && !people.contains(&a) {
            people.push(a);
        }
    }
    // Into a topic come those who read it, which in a limited channel is
    // fewer than the group.
    let names: Vec<(i32, String, bool)> = sqlx::query_as(
        "SELECT a.id, a.name, CASE WHEN $3::integer IS NOT NULL
             THEN EXISTS (SELECT 1 FROM conversations cv WHERE cv.id = $4 AND imbo_reads(cv, a.id))
             ELSE EXISTS (SELECT 1 FROM contacts k WHERE k.account_id = $2 AND k.peer_id = a.id)
               OR EXISTS (SELECT 1 FROM group_members m JOIN group_members n ON n.group_id = m.group_id
                          WHERE m.account_id = $2 AND n.account_id = a.id) END
         FROM accounts a WHERE a.id = ANY($1) ORDER BY array_position($1, a.id)",
    )
    .bind(&people)
    .bind(me)
    .bind(room.group_id)
    .bind(room.id)
    .fetch_all(&mut *tx)
    .await?;
    let known: Vec<i32> = names.iter().filter(|n| n.2).map(|n| n.0).collect();
    let strangers: Vec<i32> = people.into_iter().filter(|p| !known.contains(p)).collect();
    if !strangers.is_empty() {
        return Err(match room.group() {
            Some(g) if room.limited => err(
                ErrorCode::NotInGroup,
                format!(
                    "Only people who can see this channel of {} (#{}) can be brought into its topics.",
                    g.name, g.id
                ),
            )
            .with("accounts", &strangers),
            Some(g) => err(
                ErrorCode::NotInGroup,
                format!(
                    "Only people in {} (#{}) can be brought into its topics.",
                    g.name, g.id
                ),
            )
            .with("accounts", &strangers),
            None => err(
                ErrorCode::NotContact,
                "Only your contacts and people in a group with you can be brought in.",
            )
            .with("accounts", &strangers),
        });
    }
    for (id, name, _) in &names {
        safety::check_blocks(tx, me, *id, name).await?;
        safety::check_not_banned(tx, *id, name).await?;
    }
    let coming: Vec<i32> = std::iter::once(me).chain(known).collect();
    let (mut came, agents) = join_topic(tx, room, &coming, sessions, me).await?;
    came.retain(|a| *a != me);
    Ok((came, agents))
}

/// Leaves a topic or a huddle, my sessions with me.
pub async fn leave(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    let id = rooms::parse_id(&raw)?;
    let mut tx = st.db.begin().await?;
    let room = locked(&mut tx, &c, id).await?;
    if !(room.topic() || room.temp()) {
        return Err(err(
            ErrorCode::InvalidRequest,
            "A channel is left by leaving its group.",
        ));
    }
    let sessions: Vec<Uuid> = sqlx::query_scalar(
        "DELETE FROM channel_sessions WHERE conversation_id = $1 AND account_id = $2 RETURNING agent_id",
    )
    .bind(id)
    .bind(c.account_id)
    .fetch_all(&mut *tx)
    .await?;
    let left =
        sqlx::query("DELETE FROM channel_people WHERE conversation_id = $1 AND account_id = $2")
            .bind(id)
            .bind(c.account_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if left > 0 {
        rooms::happened(&mut tx, id, "left", &c, &[c.account_id], &sessions).await?;
    }
    let canceled = take_back(&mut tx, id, &sessions).await?;
    tx.commit().await?;
    delivery::notify_canceled(&st, canceled).await;
    Ok(StatusCode::NO_CONTENT)
}

// ---- topics and huddles ----

#[derive(Deserialize)]
pub struct OpenIn {
    /// The message a topic is opened from.
    message: Option<i64>,
    title: Option<String>,
    #[serde(default)]
    accounts: Vec<i32>,
    #[serde(default)]
    sessions: Vec<Uuid>,
    body: Option<String>,
    mentions: Option<Vec<Mention>>,
    files: Option<Vec<Uuid>>,
    client_msg_id: Option<String>,
    /// As in a send, of the topic.
    seen: Option<i64>,
    enc: Option<serde_json::Value>,
}

impl OpenIn {
    fn draft(&mut self) -> ApiResult<Draft> {
        messages::refuse_encrypted(&self.enc)?;
        Ok(Draft {
            mentions: self.mentions.take(),
            ..draft(
                self.body.take(),
                self.client_msg_id.take(),
                self.files.take(),
            )?
        })
    }

    fn title(&self) -> ApiResult<String> {
        let title = self.title.as_deref().unwrap_or_default();
        name_of(title, MAX_TITLE_CHARS, "title")
    }
}

/// What the same request did the first time it was sent: opened a topic from
/// `root`, or without one a huddle.
async fn done_before(
    st: &St,
    c: &Caller,
    client_msg_id: &str,
    root: Option<i64>,
) -> ApiResult<Option<(StatusCode, Json<OpenedResponse>)>> {
    let Some(done) = existing_result(st, c, client_msg_id).await? else {
        return Ok(None);
    };
    let conversation = rooms::chat(st, c, done.conversation.id).await?;
    let kind = if root.is_some() { "topic" } else { "temp" };
    // The message it was opened from may be gone since.
    if conversation.kind != kind || (conversation.root.is_some() && conversation.root != root) {
        return Err(used_before());
    }
    let opened = OpenedResponse {
        conversation,
        message_id: done.message_id,
        recipients: done.recipients,
        created: false,
    };
    Ok(Some((StatusCode::OK, Json(opened))))
}

pub async fn topic_of(
    db: impl sqlx::PgExecutor<'_>,
    root: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM conversations WHERE root_id = $1")
        .bind(root)
        .fetch_optional(db)
        .await
}

/// A session reads what was said in a topic before it speaks there or says
/// what came of it, as it does before a send.
pub async fn read_first(st: &St, c: &Caller, id: i64, seen: Option<i64>) -> ApiResult<()> {
    match rooms::find(&st.db, id, c.account_id).await? {
        Some(room) if room.topic() => {
            room.check_open()?;
            check_seen(st, c, &Target::Room(room), seen).await
        }
        _ => Ok(()),
    }
}

/// Opens a topic from a message of a channel and says the first thing in
/// it; when the message has one already, just says it there.
pub async fn open_topic(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(mut req): Body<OpenIn>,
) -> ApiResult<(StatusCode, Json<OpenedResponse>)> {
    let draft = req.draft()?;
    let Some(root) = req.message else {
        return Err(err(
            ErrorCode::InvalidRequest,
            "message is required: a topic is opened from one.",
        ));
    };
    if let Some(done) = done_before(&st, &c, &draft.client_msg_id, Some(root)).await? {
        return Ok(done);
    }
    crate::billing::require_active(&st, c.account_id, "topics").await?;
    let me = c.account_id;
    let channel: Option<i64> = sqlx::query_scalar(
        "SELECT cv.id FROM messages m JOIN conversations cv ON cv.id = m.conversation_id
         WHERE m.id = $1 AND cv.kind IN ('group', 'channel') AND imbo_reads(cv, $2)
           AND m.from_account NOT IN (SELECT blocked_id FROM blocks WHERE account_id = $2)",
    )
    .bind(root)
    .bind(me)
    .fetch_optional(&st.db)
    .await?;
    let may = may_get(&st.db, &c, root).await?;
    let Some(channel) = channel.filter(|_| may) else {
        return Err(err(
            ErrorCode::NotFound,
            format!("No message {root} in a channel of yours."),
        ));
    };
    if let Some(id) = topic_of(&st.db, root).await? {
        read_first(&st, &c, id, req.seen).await?;
    }
    let mut tx = st.db.begin().await?;
    lock_people(&mut tx, me, &req.accounts, &req.sessions).await?;
    let parent = locked(&mut tx, &c, channel).await?;
    parent.check_open()?;
    let there = topic_of(&mut *tx, root).await?;
    let id = match there {
        Some(id) => id,
        None => new_topic(&mut tx, &parent, root, &req.title()?, me).await?,
    };
    say_first(&st, &c, tx, id, there.is_none(), &req, draft).await
}

pub async fn new_topic(
    tx: &mut PgConnection,
    parent: &Room,
    root: i64,
    title: &str,
    by: i32,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO conversations (kind, in_group, channel_id, root_id, title, opened_by)
         VALUES ('topic', $1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(parent.group_id)
    .bind(parent.id)
    .bind(root)
    .bind(title)
    .bind(by)
    .fetch_one(tx)
    .await
}

/// Opens a huddle, which belongs to no group.
pub async fn open_temp(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Body(mut req): Body<OpenIn>,
) -> ApiResult<(StatusCode, Json<OpenedResponse>)> {
    let draft = req.draft()?;
    if let Some(done) = done_before(&st, &c, &draft.client_msg_id, None).await? {
        return Ok(done);
    }
    crate::billing::require_active(&st, c.account_id, "temps").await?;
    if req.accounts.is_empty() && req.sessions.is_empty() {
        return Err(err(
            ErrorCode::InvalidRequest,
            "Give accounts or sessions to bring in.",
        ));
    }
    let title = req.title()?;
    let me = c.account_id;
    let mut tx = st.db.begin().await?;
    lock_people(&mut tx, me, &req.accounts, &req.sessions).await?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO conversations (kind, title, opened_by) VALUES ('temp', $1, $2) RETURNING id",
    )
    .bind(&title)
    .bind(me)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO channel_people (conversation_id, account_id) VALUES ($1, $2)")
        .bind(id)
        .bind(me)
        .execute(&mut *tx)
        .await?;
    say_first(&st, &c, tx, id, true, &req, draft).await
}

/// Brings in who the request asks for, then says its message.
async fn say_first(
    st: &St,
    c: &Caller,
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    id: i64,
    created: bool,
    req: &OpenIn,
    draft: Draft,
) -> ApiResult<(StatusCode, Json<OpenedResponse>)> {
    let room = rooms::find(&mut *tx, id, c.account_id)
        .await?
        .ok_or_else(|| rooms::missing(id))?;
    room.check_open()?;
    let (people, agents) = pull_in(&mut tx, c, &room, &req.accounts, &req.sessions).await?;
    if !created && !(people.is_empty() && agents.is_empty()) {
        rooms::happened(&mut tx, id, "pulled", c, &people, &agents).await?;
    }
    let Some(written) = write(&mut tx, st, c, &Target::Room(room), &draft).await? else {
        drop(tx);
        return done_before(st, c, &draft.client_msg_id, req.message)
            .await?
            .ok_or_else(|| err(ErrorCode::Unavailable, "Retry."));
    };
    tx.commit().await?;
    let sent = finish(st, c, written).await?;
    let opened = OpenedResponse {
        conversation: rooms::chat(st, c, id).await?,
        message_id: sent.message_id,
        recipients: sent.recipients,
        created,
    };
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(opened)))
}

/// Retitling, closing and reopening are for those in a topic or a huddle,
/// and for the group's owner and admins.
async fn check_in_it(tx: &mut PgConnection, room: &Room, c: &Caller) -> ApiResult<()> {
    let may: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM channel_people WHERE conversation_id = $1 AND account_id = $2)
             OR EXISTS (SELECT 1 FROM group_members
                        WHERE group_id = $3 AND account_id = $2 AND role IN ('owner', 'admin'))",
    )
    .bind(room.id)
    .bind(c.account_id)
    .bind(room.group_id)
    .fetch_one(&mut *tx)
    .await?;
    if !may {
        return Err(err(
            ErrorCode::Forbidden,
            "Only those in this topic and the group's owner and admins can do this. Say something in it to join.",
        ));
    }
    Ok(())
}

/// The topic, or with `temps` the huddle, in the path, locked.
pub async fn my_topic(
    tx: &mut PgConnection,
    c: &Caller,
    raw: &str,
    temps: bool,
) -> ApiResult<Room> {
    let id = rooms::parse_id(raw)?;
    let room = locked(tx, c, id).await?;
    if !(room.topic() || (temps && room.temp())) {
        return Err(rooms::missing(id));
    }
    check_in_it(tx, &room, c).await?;
    Ok(room)
}

#[derive(Deserialize)]
pub struct TitleIn {
    title: String,
}

pub async fn retitle(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<TitleIn>,
) -> ApiResult<Json<ChatResponse>> {
    c.require_person()?;
    let title = name_of(&req.title, MAX_TITLE_CHARS, "title")?;
    let mut tx = st.db.begin().await?;
    let room = my_topic(&mut tx, &c, &raw, true).await?;
    sqlx::query("UPDATE conversations SET title = $2 WHERE id = $1")
        .bind(room.id)
        .bind(&title)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    chat(&st, &c, room.id).await
}

#[derive(Deserialize)]
pub struct CloseIn {
    body: Option<String>,
    mentions: Option<Vec<Mention>>,
    files: Option<Vec<Uuid>>,
    client_msg_id: Option<String>,
    /// As in a send, of the topic.
    seen: Option<i64>,
    enc: Option<serde_json::Value>,
}

/// Closes a topic with what came of it, said in the channel it hangs in.
pub async fn close(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<CloseIn>,
) -> ApiResult<Json<ClosedResponse>> {
    messages::refuse_encrypted(&req.enc)?;
    let id = rooms::parse_id(&raw)?;
    let draft = Draft {
        mentions: req.mentions,
        closes: Some(id),
        ..draft(req.body, req.client_msg_id, req.files)?
    };
    let closed = async |message_id| -> ApiResult<Json<ClosedResponse>> {
        let conversation = rooms::chat(&st, &c, id).await?;
        let its: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE id = $1 AND closes = $2)",
        )
        .bind(message_id)
        .bind(id)
        .fetch_one(&st.db)
        .await?;
        if !its {
            return Err(used_before());
        }
        Ok(Json(ClosedResponse {
            conversation,
            message_id,
        }))
    };
    if let Some(done) = existing_result(&st, &c, &draft.client_msg_id).await? {
        return closed(done.message_id).await;
    }
    crate::billing::require_active(&st, c.account_id, "topics").await?;
    read_first(&st, &c, id, req.seen).await?;
    let mut tx = st.db.begin().await?;
    let room = my_topic(&mut tx, &c, &raw, false).await?;
    room.check_open()?;
    let parent = room.channel_id.unwrap_or_default();
    let parent = rooms::find(&mut *tx, parent, c.account_id)
        .await?
        .ok_or_else(|| rooms::missing(parent))?;
    let Some(written) = write(&mut tx, &st, &c, &Target::Room(parent), &draft).await? else {
        drop(tx);
        let done = existing_result(&st, &c, &draft.client_msg_id).await?;
        let done = done.ok_or_else(|| err(ErrorCode::Unavailable, "Retry."))?;
        return closed(done.message_id).await;
    };
    let drafts = shut(&mut tx, &c, id, written.message_id()).await?;
    tx.commit().await?;
    drafts.tell(&st);
    let sent = finish(&st, &c, written).await?;
    closed(sent.message_id).await
}

/// The topic is over, with this message for what came of it.
pub async fn shut(
    tx: &mut PgConnection,
    c: &Caller,
    topic: i64,
    message: i64,
) -> Result<crate::drafts::Gone, sqlx::Error> {
    sqlx::query(
        "UPDATE conversations SET closed_at = now(), closed_by = $2, closing_id = $3 WHERE id = $1",
    )
    .bind(topic)
    .bind(c.account_id)
    .bind(message)
    .execute(&mut *tx)
    .await?;
    crate::drafts::close(tx, topic).await
}

pub async fn reopen(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<Json<ChatResponse>> {
    let mut tx = st.db.begin().await?;
    let room = my_topic(&mut tx, &c, &raw, false).await?;
    if room.closed {
        sqlx::query(
            "UPDATE conversations SET closed_at = NULL, closed_by = NULL, closing_id = NULL WHERE id = $1",
        )
        .bind(room.id)
        .execute(&mut *tx)
        .await?;
        rooms::happened(&mut tx, room.id, "reopened", &c, &[], &[]).await?;
    }
    tx.commit().await?;
    chat(&st, &c, room.id).await
}

#[derive(Deserialize)]
pub struct ToChannel {
    group: i32,
    name: String,
    about: Option<String>,
    section: Option<i64>,
    /// As in a new channel: only these people see it, besides the owner and
    /// the admins.
    viewers: Option<Vec<i32>>,
}

/// Turns a huddle into a channel of a group everyone in it is in, under the
/// same number and with all that was said.
pub async fn to_channel(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<ToChannel>,
) -> ApiResult<Json<ChatResponse>> {
    c.require_person()?;
    let id = rooms::parse_id(&raw)?;
    let name = name_of(&req.name, MAX_CHANNEL_NAME_CHARS, "channel's name")?;
    let about = about_of(&req.about.unwrap_or_default())?;
    let g = require_member(&st, &c, &req.group.to_string()).await?;
    let mut tx = st.db.begin().await?;
    // Everyone's accounts, the group's lock, then the huddle's own.
    let who = rooms::readers(&mut *tx, id).await?;
    rooms::lock_accounts(&mut tx, &who).await?;
    manage(&mut tx, &g, &c, "add a channel").await?;
    let room = locked(&mut tx, &c, id).await?;
    if !room.temp() {
        return Err(rooms::missing(id));
    }
    check_section(&mut tx, g.id, req.section).await?;
    let outside: Vec<(i32, String)> = sqlx::query_as(
        "SELECT a.id, a.name FROM channel_people p JOIN accounts a ON a.id = p.account_id
         WHERE p.conversation_id = $1 AND NOT EXISTS (
           SELECT 1 FROM group_members m WHERE m.group_id = $2 AND m.account_id = p.account_id)
         ORDER BY a.id",
    )
    .bind(id)
    .bind(g.id)
    .fetch_all(&mut *tx)
    .await?;
    if !outside.is_empty() {
        let names: Vec<&str> = outside.iter().map(|(_, n)| n.as_str()).collect();
        let detail = format!(
            "Not everyone here is in {} (#{}): {}. Invite them first.",
            g.name,
            g.id,
            names.join(", ")
        );
        let outside: Vec<i32> = outside.iter().map(|(id, _)| *id).collect();
        return Err(err(ErrorCode::NotInGroup, detail).with("accounts", outside));
    }
    let place = next_place(&mut tx, g.id).await?;
    sqlx::query(
        "UPDATE conversations SET kind = 'channel', in_group = $2, name = $3, about = $4, section_id = $5,
           place = $6, title = NULL, limited = $7 WHERE id = $1",
    )
    .bind(id)
    .bind(g.id)
    .bind(&name)
    .bind(&about)
    .bind(req.section)
    .bind(place)
    .bind(req.viewers.is_some())
    .execute(&mut *tx)
    .await?;
    if let Some(who) = &req.viewers {
        seen::start(&mut tx, id, &g, &c, who).await?;
    }
    // Whoever wasn't in it has nothing to catch up on; one who can't see it
    // gets no read mark at all.
    sqlx::query(
        "INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
         SELECT m.account_id, c.id, coalesce(c.last_id, 0) FROM group_members m, conversations c
         WHERE m.group_id = $2 AND c.id = $1 AND imbo_reads(c, m.account_id) AND NOT EXISTS (
           SELECT 1 FROM channel_people p WHERE p.conversation_id = c.id AND p.account_id = m.account_id)
         ON CONFLICT (account_id, conversation_id) DO UPDATE
           SET read_up_to = greatest(conversation_prefs.read_up_to, EXCLUDED.read_up_to)",
    )
    .bind(id)
    .bind(g.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM channel_people WHERE conversation_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE channel_sessions SET group_id = $2 WHERE conversation_id = $1")
        .bind(id)
        .bind(g.id)
        .execute(&mut *tx)
        .await?;
    rooms::happened(&mut tx, id, "moved", &c, &[], &[]).await?;
    tx.commit().await?;
    chat(&st, &c, id).await
}
