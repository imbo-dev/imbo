//! A channel's board (FLOW-BOARD): one page that whoever reads the channel
//! keeps up to date, their sessions among them. The highest version is the
//! board; the ones before it are kept to go back to.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::api::{
    AccountRef, AgentRef, Board, BoardInfo, BoardResponse, BoardVersionsResponse, MessageView,
};
use imbo_proto::text::strip_control;
use imbo_proto::{ErrorCode, MAX_BOARD_CHARS};
use serde::Deserialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiError, ApiResult, err};
use crate::rooms::{self, Room};
use crate::routes::Body;
use crate::routes::channels::locked;
use crate::state::St;
use crate::views::picture;

/// Versions kept of each, the one it is at included.
const KEPT: i32 = 50;
/// Changes to one board in a minute.
const A_MINUTE: i64 = 30;

#[derive(sqlx::FromRow)]
struct Row {
    conversation_id: i64,
    version: i32,
    at: DateTime<Utc>,
    size: i32,
    account_id: Option<i32>,
    account_name: Option<String>,
    agent_id: Option<Uuid>,
    short_id: Option<String>,
    title: Option<String>,
    tool: Option<String>,
    avatar: Option<i16>,
}

impl Row {
    fn info(self) -> BoardInfo {
        let agent = self.agent_id.zip(self.short_id).zip(self.title);
        BoardInfo {
            version: self.version,
            at: Some(self.at),
            by: self
                .account_id
                .zip(self.account_name)
                .map(|(id, name)| AccountRef { id, name }),
            agent: agent.map(|((id, short_id), title)| AgentRef {
                id,
                short_id,
                title,
                tool: self.tool.unwrap_or_default(),
                avatar: picture(self.avatar),
            }),
            size: self.size as u32,
        }
    }
}

/// The rows `b` of `board_versions` picked, without what they say.
fn rows(picked: &str) -> String {
    format!(
        "SELECT b.conversation_id, b.version, b.created_at AS at, char_length(b.body) AS size,
                a.id AS account_id, a.name AS account_name, g.id AS agent_id, g.short_id,
                coalesce(g.custom_title, g.title) AS title, g.tool, g.avatar
         FROM ({picked}) b LEFT JOIN accounts a ON a.id = b.by_account LEFT JOIN agents g ON g.id = b.by_agent
         ORDER BY b.conversation_id, b.version DESC"
    )
}

/// The boards of these channels that have something on them.
pub async fn of(db: &PgPool, channels: &[i64]) -> Result<HashMap<i64, BoardInfo>, sqlx::Error> {
    if channels.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = rows(
        "SELECT n.* FROM unnest($1::bigint[]) AS c (id)
         CROSS JOIN LATERAL (SELECT * FROM board_versions v WHERE v.conversation_id = c.id
                             ORDER BY v.version DESC LIMIT 1) n WHERE n.body <> ''",
    );
    let found: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(channels)
        .fetch_all(db)
        .await?;
    Ok(found
        .into_iter()
        .map(|r| (r.conversation_id, r.info()))
        .collect())
}

/// Tells a session with its messages that a board changed since it last
/// read it: on the newest of them in each channel, its topics included.
/// Returns what it is told of.
pub async fn notices(
    db: &PgPool,
    messages: &mut [MessageView],
    agent: Uuid,
) -> Result<Vec<(i64, i32)>, sqlx::Error> {
    let places: Vec<i64> = messages.iter().map(|m| m.conversation.id).collect();
    let pairs: Vec<(i64, i64, i32)> = sqlx::query_as(
        "SELECT c.id, coalesce(c.channel_id, c.id), coalesce(t.version, 0)
         FROM conversations c LEFT JOIN board_told t ON t.agent_id = $2 AND t.conversation_id = coalesce(c.channel_id, c.id)
         WHERE c.id = ANY($1) AND c.in_group IS NOT NULL",
    )
    .bind(&places)
    .bind(agent)
    .fetch_all(db)
    .await?;
    let channels: Vec<i64> = pairs.iter().map(|p| p.1).collect();
    let mut boards = of(db, &channels).await?;
    let mut told = vec![];
    for m in messages.iter_mut().rev() {
        let place = pairs.iter().find(|p| p.0 == m.conversation.id);
        let Some((_, channel, read)) = place else {
            continue;
        };
        if let Some(board) = boards.remove(channel).filter(|b| b.version > *read) {
            told.push((*channel, board.version));
            m.board = Some(board);
        }
    }
    Ok(told)
}

/// The session knows of these versions.
pub async fn told(db: &PgPool, agent: Uuid, boards: &[(i64, i32)]) -> Result<(), sqlx::Error> {
    let (channels, versions): (Vec<i64>, Vec<i32>) = boards.iter().copied().unzip();
    sqlx::query(
        "INSERT INTO board_told AS t (agent_id, conversation_id, version)
         SELECT $1, * FROM unnest($2::bigint[], $3::integer[])
         ON CONFLICT (agent_id, conversation_id) DO UPDATE SET version = greatest(t.version, EXCLUDED.version)",
    )
    .bind(agent)
    .bind(&channels)
    .bind(&versions)
    .execute(db)
    .await?;
    Ok(())
}

/// The same, of what came with messages that have arrived: the boards as
/// they were when those were `pushed` to it, or as they are when it has just
/// fetched them.
pub async fn arrived(
    db: &PgPool,
    agent: Uuid,
    messages: &[i64],
    pushed: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO board_told AS t (agent_id, conversation_id, version)
         SELECT $1, b.conversation_id, max(b.version)
         FROM deliveries d JOIN messages m ON m.id = d.message_id JOIN conversations c ON c.id = m.conversation_id
         JOIN board_versions b ON b.conversation_id = coalesce(c.channel_id, c.id)
           AND (NOT $3 OR b.created_at <= d.pushed_at)
         WHERE d.agent_id = $1 AND d.message_id = ANY($2) GROUP BY b.conversation_id
         ON CONFLICT (agent_id, conversation_id) DO UPDATE SET version = greatest(t.version, EXCLUDED.version)",
    )
    .bind(agent)
    .bind(messages)
    .bind(pushed)
    .execute(db)
    .await?;
    Ok(())
}

// ---- endpoints ----

fn no_board(id: i64) -> ApiError {
    err(
        ErrorCode::NotFound,
        format!("c{id} isn't a channel you can see. Only a group's channels have a board."),
    )
}

async fn channel(st: &St, c: &Caller, raw: &str) -> ApiResult<Room> {
    rooms::check_looking(st, c).await?;
    let id = rooms::parse_id(raw)?;
    let mut room = rooms::find(&st.db, id, c.account_id).await?;
    // A topic goes by the board of the channel it hangs in.
    if let Some(up) = room.as_ref().and_then(|r| r.channel_id) {
        room = rooms::find(&st.db, up, c.account_id).await?;
    }
    room.filter(|r| !r.topic() && !r.temp())
        .ok_or_else(|| no_board(id))
}

/// Its `version`, or without one the board as it is.
async fn read(db: &mut PgConnection, channel: i64, version: Option<i32>) -> ApiResult<Board> {
    let sql = rows(
        "SELECT * FROM board_versions v WHERE v.conversation_id = $1 AND ($2::integer IS NULL OR v.version = $2)
         ORDER BY v.version DESC LIMIT 1",
    );
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(channel)
        .bind(version)
        .fetch_optional(&mut *db)
        .await?;
    let Some(row) = row else {
        return match version {
            None | Some(0) => Ok(Board::default()),
            Some(n) => Err(err(
                ErrorCode::NotFound,
                format!("Version {n} of this board isn't kept."),
            )),
        };
    };
    let body = sqlx::query_scalar(
        "SELECT body FROM board_versions WHERE conversation_id = $1 AND version = $2",
    )
    .bind(channel)
    .bind(row.version)
    .fetch_one(db)
    .await?;
    Ok(Board {
        info: row.info(),
        body,
    })
}

#[derive(Deserialize)]
pub struct ReadQuery {
    version: Option<i32>,
}

/// `GET /v1/channels/{id}/board`.
pub async fn get(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Query(q): Query<ReadQuery>,
) -> ApiResult<Json<BoardResponse>> {
    let room = channel(&st, &c, &raw).await?;
    let board = read(&mut *st.db.acquire().await?, room.id, q.version).await?;
    if let (Some(a), None) = (&c.actor, q.version) {
        told(&st.db, a.id, &[(room.id, board.info.version)]).await?;
    }
    Ok(Json(BoardResponse { board }))
}

/// `GET /v1/channels/{id}/board/versions`.
pub async fn versions(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<Json<BoardVersionsResponse>> {
    let room = channel(&st, &c, &raw).await?;
    let sql = rows("SELECT * FROM board_versions v WHERE v.conversation_id = $1");
    let all: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(room.id)
        .fetch_all(&st.db)
        .await?;
    let versions = all.into_iter().map(Row::info).collect();
    Ok(Json(BoardVersionsResponse { versions }))
}

#[derive(Deserialize)]
pub struct WriteIn {
    body: String,
    /// The one it was written from, 0 for none.
    version: i32,
}

/// `PUT /v1/channels/{id}/board`: all of it anew.
pub async fn write(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<WriteIn>,
) -> ApiResult<Json<BoardResponse>> {
    change(&st, &c, &raw, |now| {
        if now.info.version != req.version {
            return Err(err(
                ErrorCode::BoardChanged,
                "Someone changed the board since you read it. Read it again, then put in what is yours.",
            )
            .with("version", now.info.version));
        }
        Ok(req.body)
    })
    .await
}

#[derive(Deserialize)]
pub struct EditIn {
    /// What is there now, word for word; empty puts `new` at the end.
    #[serde(default)]
    old: String,
    new: String,
}

/// `PATCH /v1/channels/{id}/board`: one piece of it, whatever else changed.
pub async fn edit(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    Body(req): Body<EditIn>,
) -> ApiResult<Json<BoardResponse>> {
    change(&st, &c, &raw, |now| replaced(&now.body, &req.old, &req.new)).await
}

fn replaced(body: &str, old: &str, new: &str) -> ApiResult<String> {
    if old.is_empty() {
        return Ok(match body {
            "" => new.into(),
            _ => format!("{body}\n{new}"),
        });
    }
    match body.matches(old).count() {
        1 => Ok(body.replacen(old, new, 1)),
        0 => Err(err(
            ErrorCode::BoardChanged,
            "The board doesn't have that text, or no longer. Read it again and give the text as it is there, word for word.",
        )),
        n => Err(err(
            ErrorCode::InvalidRequest,
            format!("The board has that text {n} times. Give more of what is around it."),
        )),
    }
}

async fn change(
    st: &St,
    c: &Caller,
    raw: &str,
    to: impl FnOnce(&Board) -> ApiResult<String>,
) -> ApiResult<Json<BoardResponse>> {
    let id = channel(st, c, raw).await?.id;
    let mut tx = st.db.begin().await?;
    // One at a time, and not while the channel is archived meanwhile.
    locked(&mut tx, c, id).await?.check_open()?;
    let now = read(&mut tx, id, None).await?;
    let body = strip_control(&to(&now)?, true).trim_end().to_string();
    let size = body.chars().count();
    if size > MAX_BOARD_CHARS {
        return Err(err(
            ErrorCode::InvalidRequest,
            format!(
                "A board can be at most {MAX_BOARD_CHARS} characters, and this makes it {size}. Take out what no longer holds."
            ),
        ));
    }
    if body != now.body {
        let lately: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM board_versions WHERE conversation_id = $1 AND created_at > now() - interval '1 minute'",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if lately >= A_MINUTE {
            return Err(err(
                ErrorCode::RateLimited,
                format!(
                    "This board was changed {A_MINUTE} times in the last minute. Try again in a minute."
                ),
            ));
        }
        let version = now.info.version + 1;
        sqlx::query(
            "INSERT INTO board_versions (conversation_id, version, body, by_account, by_agent)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(version)
        .bind(&body)
        .bind(c.account_id)
        .bind(c.actor.as_ref().map(|a| a.id))
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM board_versions WHERE conversation_id = $1 AND version <= $2")
            .bind(id)
            .bind(version - KEPT)
            .execute(&mut *tx)
            .await?;
    }
    let board = read(&mut tx, id, None).await?;
    tx.commit().await?;
    if let Some(a) = &c.actor {
        told(&st.db, a.id, &[(id, board.info.version)]).await?;
    }
    tracing::info!(
        event = "board_written",
        conversation_id = id,
        version = board.info.version,
        size,
        "board"
    );
    Ok(Json(BoardResponse { board }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_is_changed_where_it_is_the_only_one() {
        let on = "server A: alice\nserver B: bob";
        let to = |old: &str, new: &str| replaced(on, old, new).map_err(|e| e.0.status);
        assert_eq!(
            to("B: bob", "B: carol").unwrap(),
            "server A: alice\nserver B: carol"
        );
        assert_eq!(
            to("", "server C: eve").unwrap(),
            format!("{on}\nserver C: eve")
        );
        assert_eq!(
            replaced("", "", "first").map_err(|e| e.0.status),
            Ok("first".into())
        );
        assert_eq!(to("server C", "x"), Err(409));
        assert_eq!(to("server", "x"), Err(400));
    }
}
