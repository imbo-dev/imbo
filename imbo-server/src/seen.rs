//! Who can see a channel (RULE-CHANNEL-SEEN-001): a channel is for the
//! whole group, as every channel was until 0045, or only for the people the
//! owner and the admins picked. To everyone else it is not there at all, so
//! losing sight of one takes with it the sessions listening in it, what it
//! had not delivered yet, and what the person's own devices keep of it.

use std::collections::HashSet;

use imbo_proto::ErrorCode;
use imbo_proto::api::GroupRef;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::{ApiResult, err};
use crate::rooms::{self, Room};

/// What a request asks who can see a channel to be.
pub enum Want {
    /// Everyone in the group, as it was before channels could be limited.
    Everyone,
    /// Only these people, besides the owner and the admins. None of them is
    /// an answer of its own: the owner and the admins alone.
    These(Vec<i32>),
}

/// A channel and the topics in it: what one change of who can see it is
/// about.
async fn under(tx: &mut PgConnection, channel: i64) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM conversations WHERE id = $1 UNION ALL
         SELECT id FROM conversations WHERE channel_id = $1",
    )
    .bind(channel)
    .fetch_all(tx)
    .await
}

/// Only people in the group can be given a channel of it.
async fn check_members(tx: &mut PgConnection, g: &GroupRef, accounts: &[i32]) -> ApiResult<()> {
    let outside: Vec<i32> = sqlx::query_scalar(
        "SELECT w.id FROM unnest($1::integer[]) AS w (id)
         WHERE NOT EXISTS (SELECT 1 FROM group_members m WHERE m.group_id = $2 AND m.account_id = w.id)
         ORDER BY w.id",
    )
    .bind(accounts)
    .bind(g.id)
    .fetch_all(tx)
    .await?;
    if !outside.is_empty() {
        let detail = format!(
            "Only people in {} (#{}) can be given one of its channels. Invite them first.",
            g.name, g.id
        );
        return Err(err(ErrorCode::NotInGroup, detail).with("accounts", outside));
    }
    Ok(())
}

/// Puts these people in a channel's list, in the order given, so each is
/// added a microsecond after the one before.
async fn add(
    tx: &mut PgConnection,
    channel: i64,
    group: i32,
    who: &[i32],
    by: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO channel_viewers (conversation_id, account_id, group_id, added_by, added_at)
         SELECT $1, w.id, $2, $4, clock_timestamp() + w.n * interval '1 microsecond'
         FROM unnest($3::integer[]) WITH ORDINALITY AS w (id, n) ORDER BY w.n
         ON CONFLICT DO NOTHING",
    )
    .bind(channel)
    .bind(group)
    .bind(who)
    .bind(by)
    .execute(tx)
    .await?;
    Ok(())
}

/// The list a channel starts out with, as it is made or as a huddle becomes
/// one. Nobody is told they can't see it: it wasn't there before, and
/// `created` says where it begins for those who can.
pub async fn start(
    tx: &mut PgConnection,
    channel: i64,
    g: &GroupRef,
    c: &Caller,
    who: &[i32],
) -> ApiResult<()> {
    check_members(tx, g, who).await?;
    add(tx, channel, g.id, who, c.account_id).await?;
    Ok(())
}

/// Deliveries taken back by a change, to tell their sessions of once it is
/// committed.
pub type Canceled = Vec<(i64, Uuid)>;

/// Sets who can see the channel `room`, with the group's lock held and
/// `room` read under it. Returns what was taken back.
pub async fn set(
    tx: &mut PgConnection,
    room: &Room,
    g: &GroupRef,
    c: &Caller,
    want: Want,
) -> ApiResult<Canceled> {
    if room.main() {
        return Err(err(
            ErrorCode::MainChannel,
            "A group's main channel is for everyone in it.",
        ));
    }
    let before: HashSet<i32> = rooms::readers(&mut *tx, room.id)
        .await?
        .into_iter()
        .collect();
    let (was, limited) = (room.limited, !matches!(want, Want::Everyone));
    match want {
        Want::Everyone if !was => return Ok(vec![]),
        Want::Everyone => {
            sqlx::query("UPDATE conversations SET limited = false WHERE id = $1")
                .bind(room.id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM channel_viewers WHERE conversation_id = $1")
                .bind(room.id)
                .execute(&mut *tx)
                .await?;
        }
        Want::These(who) => {
            check_members(tx, g, &who).await?;
            sqlx::query("UPDATE conversations SET limited = true WHERE id = $1")
                .bind(room.id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "DELETE FROM channel_viewers WHERE conversation_id = $1 AND account_id <> ALL ($2)",
            )
            .bind(room.id)
            .bind(&who)
            .execute(&mut *tx)
            .await?;
            add(tx, room.id, g.id, &who, c.account_id).await?;
        }
    }
    let now: HashSet<i32> = rooms::readers(&mut *tx, room.id)
        .await?
        .into_iter()
        .collect();
    let gained: Vec<i32> = sorted(now.difference(&before));
    let lost: Vec<i32> = sorted(before.difference(&now));
    let mut canceled = vec![];
    if !gained.is_empty() {
        let how = if limited { "added" } else { "shared" };
        give(tx, room, c, &gained, how).await?;
    }
    if !lost.is_empty() {
        let how = if was { "dropped" } else { "limited" };
        canceled = take_sight(tx, room, c, &lost, how).await?;
    }
    if gained.is_empty() && lost.is_empty() && was != limited {
        // Nobody's sight changed, but the channel did: one every member
        // manages, or one given to everyone there is.
        let how = if limited { "limited" } else { "shared" };
        rooms::happened_seen(tx, room.id, c, &[], how).await?;
    }
    Ok(canceled)
}

fn sorted<'a>(ids: impl Iterator<Item = &'a i32>) -> Vec<i32> {
    let mut out: Vec<i32> = ids.copied().collect();
    out.sort_unstable();
    out
}

/// `who` can see the channel from now on, and what was said in it before:
/// that is nothing they missed, so it shows up unread without a count, as
/// being brought into a topic does. Their devices fetch it from the start.
pub async fn give(
    tx: &mut PgConnection,
    room: &Room,
    c: &Caller,
    who: &[i32],
    how: &str,
) -> ApiResult<()> {
    let rooms = under(tx, room.id).await?;
    sqlx::query(
        "INSERT INTO conversation_prefs (account_id, conversation_id, read_up_to)
         SELECT w.id, c.id, coalesce(c.last_id, 0)
         FROM unnest($2::integer[]) AS w (id), conversations c WHERE c.id = ANY ($1)
         ON CONFLICT (account_id, conversation_id) DO UPDATE
           SET read_up_to = greatest(conversation_prefs.read_up_to, EXCLUDED.read_up_to)",
    )
    .bind(&rooms)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE conversation_prefs SET marked_unread = true
         WHERE conversation_id = $1 AND account_id = ANY ($2)",
    )
    .bind(room.id)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    tell_devices(tx, room.id, who, true).await?;
    // `pulled` with it, so that a client of 2.0 fetches it from the start.
    rooms::happened_seen(tx, room.id, c, who, how).await?;
    Ok(())
}

/// `who` cannot see the channel any more: their sessions stop listening in
/// it and in its topics, they are out of those topics, what had not reached
/// them is taken back, and their devices drop what they keep of it.
pub async fn take_sight(
    tx: &mut PgConnection,
    room: &Room,
    c: &Caller,
    who: &[i32],
    how: &str,
) -> ApiResult<Canceled> {
    let rooms = under(tx, room.id).await?;
    sqlx::query(
        "DELETE FROM channel_sessions WHERE conversation_id = ANY ($1) AND account_id = ANY ($2)",
    )
    .bind(&rooms)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM channel_people WHERE conversation_id = ANY ($1) AND account_id = ANY ($2)",
    )
    .bind(&rooms)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM topic_drafts WHERE conversation_id = ANY ($1) AND account_id = ANY ($2)",
    )
    .bind(&rooms)
    .bind(who)
    .execute(&mut *tx)
    .await?;
    let canceled: Canceled = sqlx::query_as(
        "UPDATE deliveries d SET state = 'canceled', canceled_at = now(), cancel_reason = 'channel_unseen'
         FROM messages m
         WHERE d.message_id = m.id AND m.conversation_id = ANY ($1) AND d.account_id = ANY ($2)
           AND d.state IN ('pending', 'pushed')
         RETURNING d.message_id, d.agent_id",
    )
    .bind(&rooms)
    .bind(who)
    .fetch_all(&mut *tx)
    .await?;
    tell_devices(tx, room.id, who, false).await?;
    // Not to them: they no longer read the channel it is in.
    rooms::happened_seen(tx, room.id, c, who, how).await?;
    Ok(canceled)
}

/// Writes down for each of `who` that what their devices keep of the
/// channel, and of its topics, is no longer to be trusted (migration 0045).
async fn tell_devices(
    tx: &mut PgConnection,
    channel: i64,
    who: &[i32],
    visible: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT imbo_seen_changed($1, $2, $3)")
        .bind(who)
        .bind(channel)
        .bind(visible)
        .execute(tx)
        .await?;
    Ok(())
}

/// The channels of `group` someone was not given, for when they are no
/// longer an admin and go by the list like everyone else.
pub async fn not_given(
    tx: &mut PgConnection,
    group: i32,
    who: i32,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.id FROM conversations c
         WHERE c.in_group = $1 AND c.kind = 'channel' AND c.limited
           AND NOT EXISTS (SELECT 1 FROM channel_viewers v
                           WHERE v.conversation_id = c.id AND v.account_id = $2)
         ORDER BY c.id",
    )
    .bind(group)
    .bind(who)
    .fetch_all(tx)
    .await
}

/// Every limited channel of `group`, for the owner who hands it on and
/// stays in the list of each.
pub async fn limited_of(tx: &mut PgConnection, group: i32) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM conversations WHERE in_group = $1 AND kind = 'channel' AND limited ORDER BY id",
    )
    .bind(group)
    .fetch_all(tx)
    .await
}

/// Puts `who` in the list of these channels without a word of it: the owner
/// handing the group on keeps the sight their role gave them, and whoever
/// is made an admin has it anyway.
pub async fn keep(
    tx: &mut PgConnection,
    channels: &[i64],
    group: i32,
    who: i32,
    by: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO channel_viewers (conversation_id, account_id, group_id, added_by)
         SELECT c.id, $2, $3, $4 FROM unnest($1::bigint[]) AS c (id) ON CONFLICT DO NOTHING",
    )
    .bind(channels)
    .bind(who)
    .bind(group)
    .bind(by)
    .execute(tx)
    .await?;
    Ok(())
}
