//! Telling an assistant that something waits for it. It is told once for all
//! that waits, not for each message: told twice it would run twice at the
//! same time. Only that something waits is said, so that it comes for the
//! messages and its owner sees that it read them.

use std::time::Duration;

use chrono::{DateTime, Utc};
use imbo_proto::TOOL_DUET;
use serde_json::json;
use tracing::{info, warn};
use uuid::Uuid;

use super::{Kind, Told, oauth, silent};
use crate::jobs::calls;
use crate::state::St;

/// What waits for this long with nobody coming for it means that the
/// assistant doesn't listen any more.
const DEAF: &str = "interval '24 hours'";
const DEAF_WAKES: i32 = 5;

pub enum Failed {
    /// Nothing is there, or the key to it isn't good: no use in trying again.
    Url,
    Key,
    Other(String),
}

/// How long after telling it for the `n`th time it is told again, when it
/// didn't come, or couldn't be told.
pub fn again(n: i32, told: bool) -> Duration {
    let secs = match (n, told) {
        (0, true) => 180,
        (1, true) => 900,
        (0, false) => 10,
        (1, false) => 60,
        (2, false) => 300,
        (3, false) => 1800,
        (2, true) | (4, false) => 3600,
        _ => 6 * 3600,
    };
    Duration::from_secs(secs)
}

pub fn spawn_worker(st: St) {
    {
        let st = st.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            loop {
                tick.tick().await;
                match due(&st).await {
                    Ok(ids) => ids.into_iter().for_each(|id| kick(&st, id)),
                    Err(e) => warn!(error = %e, "assistants.due"),
                }
                if let Err(e) = oauth::lost(&st).await {
                    warn!(error = %e, "assistants.lost");
                }
            }
        });
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let done = async {
                oauth::sweep(&st).await?;
                gone_quiet(&st).await
            };
            if let Err(e) = done.await {
                warn!(error = %e, "assistants.cleanup");
            }
        }
    });
}

/// Those to tell again, and those with something new nobody told them of,
/// because the server went down in between.
async fn due(st: &St) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT x.id FROM assistants x JOIN agents a ON a.id = x.id
         WHERE x.ready_at IS NOT NULL AND a.tool <> $1
           AND (x.wake_next <= now() OR (x.wake_next IS NULL AND EXISTS (
                SELECT 1 FROM deliveries d WHERE d.agent_id = x.id AND d.state = 'pending')))",
    )
    .bind(TOOL_DUET)
    .fetch_all(&st.db)
    .await
}

/// Those that weren't heard of for so long that they stopped looking, or
/// whose subscriptions ran out.
async fn gone_quiet(st: &St) -> Result<(), sqlx::Error> {
    let sql = format!(
        "SELECT x.id, x.account_id FROM assistants x JOIN agents a ON a.id = x.id
         WHERE x.ready_at < now() - {DEAF} AND a.tool = $1 AND x.heard_at < now() - {DEAF}"
    );
    let looked: Vec<(Uuid, i32)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(TOOL_DUET)
        .fetch_all(&st.db)
        .await?;
    for (id, account) in looked {
        silent(st, account, id, "quiet", None).await?;
    }
    let ran_out: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT x.id, x.account_id FROM assistants x
         WHERE x.ready_at IS NOT NULL AND EXISTS (SELECT 1 FROM assistant_subscriptions s WHERE s.assistant_id = x.id)
           AND NOT EXISTS (SELECT 1 FROM assistant_subscriptions s
                           WHERE s.assistant_id = x.id AND (s.until IS NULL OR s.until > now()))",
    )
    .fetch_all(&st.db)
    .await?;
    for (id, account) in ran_out {
        silent(st, account, id, "expired", None).await?;
    }
    Ok(())
}

pub async fn listens(st: &St, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM assistant_subscriptions
                        WHERE assistant_id = $1 AND (until IS NULL OR until > now()))",
    )
    .bind(id)
    .fetch_one(&st.db)
    .await
}

/// Tells it in the background, if it is time to.
pub fn kick(st: &St, id: Uuid) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = tell(&st, id).await {
            warn!(error = %e, assistant = %id, "assistants.tell");
        }
    });
}

#[derive(sqlx::FromRow)]
struct Row {
    account_id: i32,
    tool: String,
    hook_url: Option<String>,
    hook_key: Option<String>,
    wakes: i32,
    told_rev: i32,
    /// The newest message that waits, and how many do.
    newest: Option<i64>,
    waiting: i64,
    /// It is time to tell it.
    due: bool,
    /// The last try reached it.
    reached: bool,
    /// It had long enough to come for what waits.
    deaf: bool,
}

async fn tell(st: &St, id: Uuid) -> Result<(), sqlx::Error> {
    let lock = st.push_lock(id);
    let _guard = lock.lock().await;
    let sql = format!(
        "SELECT x.account_id, a.tool, x.hook_url, x.hook_key, x.wakes, x.told_rev, w.newest, w.waiting,
                coalesce(CASE WHEN x.wake_error IS NOT NULL THEN x.wake_next <= now()
                              ELSE x.woken_at IS NULL OR x.heard_at >= x.woken_at OR x.wake_next <= now()
                                   OR (x.woken_at < now() - interval '3 minutes' AND w.newest_at > x.woken_at) END, false) AS due,
                x.wake_error IS NULL AS reached,
                coalesce(w.oldest_at < now() - {DEAF}, false) AND coalesce(x.heard_at < now() - {DEAF}, true) AS deaf
         FROM assistants x JOIN agents a ON a.id = x.id
         CROSS JOIN LATERAL (
           SELECT max(d.message_id) AS newest, count(*) AS waiting, min(m.created_at) AS oldest_at, max(m.created_at) AS newest_at
           FROM deliveries d JOIN messages m ON m.id = d.message_id
           WHERE d.agent_id = x.id AND d.state IN ('pending', 'pushed')) w
         WHERE x.id = $1 AND x.ready_at IS NOT NULL"
    );
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&st.db)
        .await?;
    let Some(r) = row else {
        return Ok(());
    };
    let Some(newest) = r.newest else {
        sqlx::query("UPDATE assistants SET wake_next = NULL WHERE id = $1")
            .bind(id)
            .execute(&st.db)
            .await?;
        return Ok(());
    };
    let Some(kind) = Kind::of(&r.tool).filter(|k| k.told != Told::Never) else {
        return Ok(());
    };
    if !r.due {
        // It was told and is on its way: it gets this one too.
        if r.reached {
            told(st, id, newest).await?;
        }
        return Ok(());
    }
    let begun: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&st.db).await?;
    let say = json!({ "message_id": newest.to_string(), "waiting": r.waiting });
    let sent = match (kind.told, &r.hook_url, &r.hook_key) {
        (Told::Hook(_), Some(url), Some(key)) => {
            let body = json!({ "type": "message.received", "data": say }).to_string();
            hook(st, url, key, body).await
        }
        (Told::Events(_), _, _) => events(st, id, &format!("evt_{}", Uuid::new_v4()), say).await?,
        _ => Err(Failed::Url),
    };
    let (error, why) = match &sent {
        Ok(()) => (None, None),
        Err(Failed::Url) => (Some("url"), None),
        Err(Failed::Key) => (Some("key"), None),
        Err(Failed::Other(why)) => (Some("unreachable"), Some(why)),
    };
    info!(event = "assistant_told", account_id = r.account_id, assistant = %id, tool = r.tool, waiting = r.waiting, n = r.wakes + 1, error, why, "assistant");
    if let Some(e @ ("url" | "key")) = error {
        return silent(st, r.account_id, id, e, Some(r.told_rev)).await;
    }
    if r.deaf && r.wakes >= DEAF_WAKES {
        let why = error.unwrap_or("quiet");
        return silent(st, r.account_id, id, why, Some(r.told_rev)).await;
    }
    let same = sqlx::query(
        "UPDATE assistants SET wakes = wakes + 1, wake_next = now() + make_interval(secs => $2), wake_error = $3,
                woken_at = CASE WHEN $3::text IS NULL THEN $4 ELSE woken_at END
         WHERE id = $1 AND ready_at IS NOT NULL AND told_rev = $5",
    )
    .bind(id)
    .bind(again(r.wakes, error.is_none()).as_secs_f64())
    .bind(error)
    .bind(begun)
    .bind(r.told_rev)
    .execute(&st.db)
    .await?
    .rows_affected();
    if error.is_none() && same > 0 {
        told(st, id, newest).await?;
    }
    Ok(())
}

/// All up to `newest` has reached it, as far as anyone here can tell.
async fn told(st: &St, id: Uuid, newest: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE deliveries SET state = 'pushed', attempts = attempts + 1, pushed_at = now()
         WHERE agent_id = $1 AND message_id <= $2 AND state = 'pending'",
    )
    .bind(id)
    .bind(newest)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// Whether a webhook its owner gave works.
pub async fn try_hook(st: &St, url: &str, key: &str) -> Result<(), Failed> {
    let body = json!({ "type": "test", "data": {} }).to_string();
    hook(st, url, key, body).await
}

async fn hook(st: &St, url: &str, key: &str, body: String) -> Result<(), Failed> {
    let auth = vec![("authorization", format!("Bearer {key}"))];
    let r = calls::post(st, url, auth, body)
        .await
        .map_err(Failed::Other)?;
    match r.status().as_u16() {
        200..=299 => Ok(()),
        401 | 403 => Err(Failed::Key),
        400 | 404 | 405 | 410 | 422 => Err(Failed::Url),
        n => Err(Failed::Other(format!("answered {n}"))),
    }
}

/// Posts to where an assistant listens for events, by way of the relay if
/// there is one; the status it answered with, and the rest.
pub async fn post(
    st: &St,
    url: &str,
    mut headers: Vec<(&'static str, String)>,
    body: String,
) -> Result<(u16, reqwest::Response), String> {
    let Some(relay) = &st.cfg.relay else {
        let r = calls::post(st, url, headers, body).await?;
        return Ok((r.status().as_u16(), r));
    };
    headers.push(("authorization", format!("Bearer {}", relay.key)));
    headers.push(("x-relay-to", url.to_string()));
    let r = calls::post(st, &relay.url, headers, body)
        .await
        .map_err(|e| format!("relay: {e}"))?;
    let theirs = r.headers().get("x-relay-status");
    match theirs.and_then(|v| v.to_str().ok()?.parse().ok()) {
        Some(status) => Ok((status, r)),
        None => Err(format!("relay: answered {}", r.status().as_u16())),
    }
}

/// Tells every subscription of an assistant; one that takes it is enough.
async fn events(
    st: &St,
    assistant: Uuid,
    id: &str,
    data: serde_json::Value,
) -> Result<Result<(), Failed>, sqlx::Error> {
    let subs: Vec<(String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT id, url, secret FROM assistant_subscriptions
         WHERE assistant_id = $1 AND (until IS NULL OR until > now()) ORDER BY created_at DESC",
    )
    .bind(assistant)
    .fetch_all(&st.db)
    .await?;
    let mut sent = Err(Failed::Url);
    let body = json!({
        "eventId": id, "name": "message.received", "timestamp": Utc::now(), "data": data, "cursor": null,
    })
    .to_string();
    for (sub, url, secret) in subs {
        let mut headers = calls::signature(&secret, id, &body);
        headers.push(("x-mcp-subscription-id", sub.clone()));
        match post(st, &url, headers, body.clone()).await {
            Ok((200..=299, _)) => sent = Ok(()),
            Ok((404 | 410, _)) => {
                sqlx::query(
                    "DELETE FROM assistant_subscriptions WHERE assistant_id = $1 AND id = $2",
                )
                .bind(assistant)
                .bind(&sub)
                .execute(&st.db)
                .await?;
            }
            other if sent.is_err() => {
                sent = Err(Failed::Other(match other {
                    Ok((status, _)) => format!("answered {status}"),
                    Err(e) => e,
                }));
            }
            _ => {}
        }
    }
    Ok(sent)
}
