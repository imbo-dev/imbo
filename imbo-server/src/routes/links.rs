//! Links that let whoever has one into a group, for seven days.

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    AccountRef, GroupLink, GroupLinkRequest, GroupLinkResponse, GroupLinksResponse, GroupRef,
    GroupResponse, LinkPreview, Profile,
};
use imbo_proto::text::validate_link_note;
use rand::Rng;
use rand::distr::Alphanumeric;
use uuid::Uuid;

use super::groups::{lock_group, require_member, view};
use crate::auth::{Caller, revoked};
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::state::St;
use crate::{avatar, rooms};

const SITE: &str = "https://imbo.dev/i/";
/// About 95 bits: whoever tries codes gets nowhere.
const CODE_CHARS: usize = 16;

#[derive(sqlx::FromRow)]
struct LinkRow {
    id: i64,
    code: String,
    by_id: i32,
    by_name: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    joined: i64,
    note: Option<String>,
}

impl LinkRow {
    fn into_link(self) -> GroupLink {
        GroupLink {
            id: self.id,
            url: format!("{SITE}{}", self.code),
            code: self.code,
            by: AccountRef {
                id: self.by_id,
                name: self.by_name,
            },
            created_at: self.created_at,
            expires_at: self.expires_at,
            joined: self.joined,
            note: self.note,
        }
    }
}

pub async fn create(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<GroupLinkResponse>)> {
    c.require_person()?;
    let bad = |detail: String| err(ErrorCode::InvalidRequest, detail);
    // Everything in it may be left out, and so may the body.
    let req: GroupLinkRequest = if body.is_empty() {
        GroupLinkRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| bad(format!("Invalid JSON body: {e}")))?
    };
    let note = validate_link_note(&req.note.unwrap_or_default()).map_err(|e| bad(e.to_string()))?;
    let g = require_member(&st, &c, &raw).await?;
    crate::billing::require_active(&st, c.account_id, "links").await?;
    if let Err(wait) = st.limiter.hit(
        &format!("links:{}", c.account_id),
        20,
        Duration::from_secs(3600),
    ) {
        return Err(rate_limited(
            "group-links",
            Some(c.account_id),
            "At most 20 new group links an hour.",
            wait,
        ));
    }
    let code: String = rand::rng()
        .sample_iter(Alphanumeric)
        .take(CODE_CHARS)
        .map(char::from)
        .collect();
    let mut tx = st.db.begin().await?;
    // Leaving revokes my links: not one made while I left.
    lock_group(&mut tx, g.id).await?;
    let row: Option<LinkRow> = sqlx::query_as(
        "INSERT INTO group_links (group_id, code, created_by, note)
         SELECT group_id, $2, account_id, $5 FROM group_members WHERE group_id = $1 AND account_id = $3
         RETURNING id, code, created_by AS by_id, $4 AS by_name, created_at, expires_at, 0::bigint AS joined, note",
    )
    .bind(g.id)
    .bind(&code)
    .bind(c.account_id)
    .bind(&c.name)
    .bind(note)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let link = row
        .ok_or_else(|| {
            err(
                ErrorCode::NotMember,
                format!("You are not in group {} (#{}).", g.name, g.id),
            )
        })?
        .into_link();
    Ok((StatusCode::CREATED, Json(GroupLinkResponse { link })))
}

/// The group's owner and admins see every link that still works, others
/// their own.
pub async fn list(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(raw): Path<String>,
) -> ApiResult<Json<GroupLinksResponse>> {
    c.require_person()?;
    let g = require_member(&st, &c, &raw).await?;
    let rows: Vec<LinkRow> = sqlx::query_as(
        "SELECT l.id, l.code, a.id AS by_id, a.name AS by_name, l.created_at, l.expires_at, l.note,
                (SELECT count(*) FROM group_link_uses u WHERE u.link_id = l.id) AS joined
         FROM group_links l JOIN accounts a ON a.id = l.created_by
         WHERE l.group_id = $1 AND l.revoked_at IS NULL AND l.expires_at > now()
           AND (l.created_by = $2 OR EXISTS (
                SELECT 1 FROM group_members m
                WHERE m.group_id = $1 AND m.account_id = $2 AND m.role IN ('owner', 'admin')))
         ORDER BY l.id DESC",
    )
    .bind(g.id)
    .bind(c.account_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(GroupLinksResponse {
        links: rows.into_iter().map(LinkRow::into_link).collect(),
    }))
}

pub async fn revoke(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path((raw, link)): Path<(String, i64)>,
) -> ApiResult<StatusCode> {
    c.require_person()?;
    let g = require_member(&st, &c, &raw).await?;
    let done = sqlx::query(
        "UPDATE group_links SET revoked_at = coalesce(revoked_at, now())
         WHERE id = $1 AND group_id = $2 AND (created_by = $3 OR EXISTS (
           SELECT 1 FROM group_members m
           WHERE m.group_id = $2 AND m.account_id = $3 AND m.role IN ('owner', 'admin')))",
    )
    .bind(link)
    .bind(g.id)
    .bind(c.account_id)
    .execute(&st.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(err(ErrorCode::NotFound, "No such link of yours."));
    }
    Ok(StatusCode::NO_CONTENT)
}

fn no_such_link() -> ApiError {
    err(ErrorCode::NotFound, "No such link.")
}

/// Why a link no longer works, if it doesn't.
fn check_link(expires_at: DateTime<Utc>, revoked: bool) -> ApiResult<()> {
    let (reason, detail) = if revoked {
        ("revoked", "This link was revoked. Ask for a new one.")
    } else if expires_at <= Utc::now() {
        ("expired", "This link has expired. Ask for a new one.")
    } else {
        return Ok(());
    };
    Err(err(ErrorCode::LinkClosed, detail).with("reason", reason))
}

#[derive(sqlx::FromRow)]
struct PreviewRow {
    group_id: i32,
    group_name: String,
    group_avatar: Option<Uuid>,
    member_count: i64,
    sessions_online: i64,
    by_id: i32,
    by_name: String,
    by_avatar: Option<Uuid>,
    expires_at: DateTime<Utc>,
    revoked: bool,
    note: Option<String>,
}

/// What the page a link opens shows, to anyone who has it.
pub async fn preview(
    State(st): State<St>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> ApiResult<Json<LinkPreview>> {
    let ip = super::auth::client_ip(&headers, peer);
    if let Err(wait) = st
        .limiter
        .hit(&format!("link-ip:{ip}"), 30, Duration::from_secs(60))
    {
        return Err(rate_limited(
            "link-ip",
            None,
            "Too many requests from this network. Try again shortly.",
            wait,
        ));
    }
    let row: Option<PreviewRow> = sqlx::query_as(
        "SELECT g.id AS group_id, g.name AS group_name, g.avatar_id AS group_avatar,
                (SELECT count(*) FROM group_members m WHERE m.group_id = g.id) AS member_count,
                (SELECT count(DISTINCT s.agent_id)
                 FROM conversation_sessions s JOIN conversations c ON c.id = s.conversation_id
                 JOIN agents o ON o.id = s.agent_id
                 WHERE c.in_group = g.id AND c.kind IN ('group', 'channel') AND o.online) AS sessions_online,
                a.id AS by_id, a.name AS by_name, a.avatar_id AS by_avatar, l.expires_at,
                l.revoked_at IS NOT NULL OR g.dissolved_at IS NOT NULL AS revoked,
                CASE WHEN a.banned_at IS NULL THEN l.note END AS note
         FROM group_links l JOIN chat_groups g ON g.id = l.group_id JOIN accounts a ON a.id = l.created_by
         WHERE l.code = $1",
    )
    .bind(&code)
    .fetch_optional(&st.db)
    .await?;
    let r = row.ok_or_else(no_such_link)?;
    check_link(r.expires_at, r.revoked)?;
    // Signing in isn't needed here, so a sign-in that no longer works is no error.
    let member = match crate::auth::resolve(&st, &headers).await {
        Ok(c) => {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM group_members WHERE group_id = $1 AND account_id = $2)",
            )
            .bind(r.group_id)
            .bind(c.account_id)
            .fetch_one(&st.db)
            .await?
        }
        Err(_) => false,
    };
    Ok(Json(LinkPreview {
        group: Profile {
            id: r.group_id,
            name: r.group_name,
            avatar_url: avatar::url_of(&st.cfg, r.group_avatar),
        },
        member_count: r.member_count,
        sessions_online: r.sessions_online,
        by: Profile {
            id: r.by_id,
            name: r.by_name,
            avatar_url: avatar::url_of(&st.cfg, r.by_avatar),
        },
        expires_at: r.expires_at,
        note: r.note,
        member,
    }))
}

pub async fn join(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(code): Path<String>,
) -> ApiResult<Json<GroupResponse>> {
    c.require_person()?;
    crate::billing::require_active(&st, c.account_id, "links").await?;
    let me = c.account_id;
    let group: Option<i32> = sqlx::query_scalar("SELECT group_id FROM group_links WHERE code = $1")
        .bind(&code)
        .fetch_optional(&st.db)
        .await?;
    let gid = group.ok_or_else(no_such_link)?;
    let mut tx = st.db.begin().await?;
    // A ban or deletion of my account in progress finishes first (DESIGN §16).
    let banned: bool =
        sqlx::query_scalar("SELECT banned_at IS NOT NULL FROM accounts WHERE id = $1 FOR SHARE")
            .bind(me)
            .fetch_one(&mut *tx)
            .await?;
    if banned {
        return Err(revoked("This account was banned."));
    }
    lock_group(&mut tx, gid).await?;
    let (id, name, expires_at, revoked, member, removed): (
        i64,
        String,
        DateTime<Utc>,
        bool,
        bool,
        bool,
    ) = sqlx::query_as(
        "SELECT l.id, g.name, l.expires_at, l.revoked_at IS NOT NULL OR g.dissolved_at IS NOT NULL,
                EXISTS (SELECT 1 FROM group_members m WHERE m.group_id = g.id AND m.account_id = $2),
                EXISTS (SELECT 1 FROM group_removals r WHERE r.group_id = g.id AND r.account_id = $2)
         FROM group_links l JOIN chat_groups g ON g.id = l.group_id WHERE l.code = $1",
    )
    .bind(&code)
    .bind(me)
    .fetch_one(&mut *tx)
    .await?;
    check_link(expires_at, revoked)?;
    if !member {
        // RULE-009: a link anyone can pass on isn't the owner's invite.
        if removed {
            return Err(err(
                ErrorCode::RemovedFromGroup,
                format!(
                    "You were removed from {name}. Only its owner and admins can invite you back."
                ),
            ));
        }
        sqlx::query("INSERT INTO group_members (group_id, account_id) VALUES ($1, $2)")
            .bind(gid)
            .bind(me)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO group_link_uses (link_id, account_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(me)
            .execute(&mut *tx)
            .await?;
        // Nothing is left to answer of my invites and requests to join.
        sqlx::query(
            "UPDATE requests SET status = 'accepted', decided_by = 'person', decided_at = now()
             WHERE group_id = $1 AND status = 'pending'
               AND ((kind = 'join' AND from_account = $2) OR (kind = 'group' AND to_account = $2))",
        )
        .bind(gid)
        .bind(me)
        .execute(&mut *tx)
        .await?;
        rooms::happened_in_group(&mut tx, gid, "joined", &c, me).await?;
    }
    tx.commit().await?;
    let group = view(&st, &c, GroupRef { id: gid, name }).await?;
    Ok(Json(GroupResponse { group }))
}
