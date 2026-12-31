//! What is sent to a program's callback address, signed the Standard
//! Webhooks way (standardwebhooks.com). Every event carries the job as it is
//! when it is sent, so a later event for a job makes the earlier ones that
//! haven't arrived pointless.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::http::header;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use imbo_proto::api::JobCall;
use serde_json::json;
use sqlx::PgConnection;
use tracing::{info, warn};
use uuid::Uuid;

use super::{For, Job, row, view};
use crate::state::St;

const TRIES: i32 = 20;
/// The next try after `attempts` failed ones: 5 s, 30 s, 2, 10, 30 minutes,
/// then every 2 hours; given up after [`TRIES`], about 30 hours.
const RETRY_SQL: &str = "CASE
    WHEN next_at IS NULL OR attempts >= 19 THEN NULL
    WHEN attempts = 0 THEN now() + interval '5 seconds'
    WHEN attempts = 1 THEN now() + interval '30 seconds'
    WHEN attempts = 2 THEN now() + interval '2 minutes'
    WHEN attempts = 3 THEN now() + interval '10 minutes'
    WHEN attempts = 4 THEN now() + interval '30 minutes'
    ELSE now() + interval '2 hours' END";

/// These jobs moved on: what is still on its way about them is overtaken,
/// and `kind` goes out for those whose program has an address.
pub(super) async fn add(
    tx: &mut PgConnection,
    jobs: &[Job],
    kind: Option<&str>,
) -> Result<(), sqlx::Error> {
    let calls: Vec<&Job> = jobs.iter().filter(|j| j.calls_back).collect();
    if calls.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = calls.iter().map(|j| j.id).collect();
    sqlx::query(
        "UPDATE job_calls SET next_at = NULL WHERE job_id = ANY($1) AND next_at IS NOT NULL",
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    for id in kind.map(|_| ids).unwrap_or_default() {
        sqlx::query("INSERT INTO job_calls (id, job_id, kind) VALUES ($1, $2, $3)")
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// These jobs' events of one kind no longer hold.
pub(super) async fn drop_kind(
    tx: &mut PgConnection,
    jobs: &[Job],
    kind: &str,
) -> Result<(), sqlx::Error> {
    let ids: Vec<Uuid> = jobs.iter().map(|j| j.id).collect();
    sqlx::query("UPDATE job_calls SET next_at = NULL WHERE job_id = ANY($1) AND kind = $2")
        .bind(&ids)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

type CallRow = (
    String,
    i32,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    Option<String>,
);

pub(super) async fn of(st: &St, job: Uuid) -> Result<Vec<JobCall>, sqlx::Error> {
    let rows: Vec<CallRow> = sqlx::query_as(
        "SELECT kind, attempts, created_at, next_at, sent_at, error FROM job_calls
         WHERE job_id = $1 ORDER BY id",
    )
    .bind(job)
    .fetch_all(&st.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(kind, attempts, at, next, sent, error)| JobCall {
            state: match (sent, next) {
                (Some(_), _) => "delivered",
                (None, Some(_)) => "trying",
                (None, None) if attempts >= TRIES => "given_up",
                (None, None) => "overtaken",
            }
            .into(),
            kind,
            attempts,
            error: error.filter(|_| sent.is_none()),
            at: sent.unwrap_or(at),
        })
        .collect())
}

#[derive(sqlx::FromRow)]
struct Due {
    id: Uuid,
    job_id: Uuid,
    account_id: i32,
    kind: String,
    created_at: DateTime<Utc>,
    callback: String,
    secret: Vec<u8>,
}

pub(super) async fn due(st: &St) -> Result<(), sqlx::Error> {
    // Held off for a minute while this try runs.
    let due: Vec<Due> = sqlx::query_as(
        "UPDATE job_calls c SET next_at = now() + interval '1 minute' FROM jobs j, programs p
         WHERE j.id = c.job_id AND p.id = j.program_id AND p.callback IS NOT NULL AND c.id IN
           (SELECT id FROM job_calls WHERE next_at <= now() ORDER BY next_at LIMIT 50)
         RETURNING c.id, c.job_id, p.account_id, c.kind, c.created_at, p.callback, p.secret",
    )
    .fetch_all(&st.db)
    .await?;
    for call in due {
        let st = st.clone();
        tokio::spawn(async move {
            let r = send(&st, &call).await;
            info!(event = "job_call", job = %call.job_id, kind = %call.kind, ok = r.is_ok(), error = r.as_ref().err(), "job");
            let sql = format!(
                "UPDATE job_calls SET attempts = attempts + 1, error = $2,
                        sent_at = CASE WHEN $2::text IS NULL THEN now() END,
                        next_at = CASE WHEN $2::text IS NOT NULL THEN {RETRY_SQL} END
                 WHERE id = $1"
            );
            let done = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(call.id)
                .bind(r.err())
                .execute(&st.db)
                .await;
            match done {
                Ok(_) => st.events.send(call.account_id, "programs"),
                Err(e) => warn!(error = %e, "jobs.call"),
            }
        });
    }
    Ok(())
}

/// One try. Only a 2xx counts.
async fn send(st: &St, call: &Due) -> Result<(), String> {
    let gone = || "the job is gone".to_string();
    let r = row(st, call.job_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(gone)?;
    let job = view(st, r, For::Program).await.map_err(|e| e.0.detail)?;
    let body = json!({ "type": call.kind, "timestamp": call.created_at, "data": job }).to_string();
    let signed = signature(&call.secret, &call.id.to_string(), &body);
    let r = post(st, &call.callback, signed, body).await?;
    if r.status().is_success() {
        Ok(())
    } else {
        Err(format!("answered {}", r.status().as_u16()))
    }
}

/// The Standard Webhooks headers of an event.
pub(crate) fn signature(secret: &[u8], id: &str, body: &str) -> Vec<(&'static str, String)> {
    let at = Utc::now().timestamp();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    let tag = ring::hmac::sign(&key, format!("{id}.{at}.{body}").as_bytes());
    vec![
        ("webhook-id", id.to_string()),
        ("webhook-timestamp", at.to_string()),
        (
            "webhook-signature",
            format!("v1,{}", STANDARD.encode(tag.as_ref())),
        ),
    ]
}

/// Posts JSON to an address someone gave. A redirect isn't followed.
pub(crate) async fn post(
    st: &St,
    url: &str,
    headers: Vec<(&'static str, String)>,
    body: String,
) -> Result<reqwest::Response, String> {
    let (host, addrs) = address(st, url).await?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        // The address that was checked is the one it connects to.
        .resolve_to_addrs(&host, &addrs)
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = http
        .post(url)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        req = req.header(name, value);
    }
    req.body(body).send().await.map_err(|e| {
        if e.is_timeout() {
            "timed out"
        } else {
            "couldn't connect"
        }
        .to_string()
    })
}

/// Where a callback URL leads, if results may go there: HTTPS on the open
/// internet, unless this is a test server (`IMBO_CALLBACK_PRIVATE`).
pub(super) async fn address(st: &St, url: &str) -> Result<(String, Vec<SocketAddr>), String> {
    let u = reqwest::Url::parse(url).map_err(|_| "isn't a URL.".to_string())?;
    let private = st.cfg.callback_private;
    if u.scheme() != "https" && !(private && u.scheme() == "http") {
        return Err("must start with https://.".into());
    }
    let (Some(host), Some(port)) = (u.host_str(), u.port_or_known_default()) else {
        return Err("has no host.".into());
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|_| "can't be found.".to_string())?
        .collect();
    if !private && !addrs.iter().all(|a| public(a.ip())) {
        return Err("is inside a private network.".into());
    }
    Ok((bare.into(), addrs))
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_multicast()
                || v.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(v4) => public(v4.into()),
            // Global unicast, less the ranges that carry an IPv4 address.
            None => {
                let s = v.segments();
                s[0] & 0xe000 == 0x2000 && s[0] != 0x2002 && !(s[0] == 0x2001 && s[1] < 0x200)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.35",
            "169.254.169.254",
            "100.100.1.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "2002:7f00:1::",
            "64:ff9b::a00:1",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "2606:4700::1111"] {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
    }
}
