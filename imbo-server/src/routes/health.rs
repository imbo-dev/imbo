//! API-025 health, the figures of DESIGN §21 behind it, and API-074 stats.

use std::time::{Duration, Instant, SystemTime};

use axum::Json;
use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use imbo_proto::ErrorCode;
use imbo_proto::api::{Figures, Health, Stats};

use crate::error::{ApiResult, err};
use crate::state::St;

fn disk_free_pct(path: &std::path::Path) -> Option<f64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 || s.f_blocks == 0 {
        return None;
    }
    Some((s.f_bavail as f64 / s.f_blocks as f64 * 1000.0).round() / 10.0)
}

/// Free bytes on the disk holding `path`.
#[allow(clippy::unnecessary_cast)] // field widths differ between macOS and Linux
pub(crate) fn disk_free_bytes(path: &std::path::Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

pub async fn health(State(st): State<St>) -> ApiResult<Json<Health>> {
    let ok: Result<i32, _> = sqlx::query_scalar("SELECT 1").fetch_one(&st.db).await;
    if ok.is_err() {
        return Err(err(ErrorCode::Unavailable, "Database unavailable."));
    }
    Ok(Json(Health {
        status: "ok".into(),
        name: "imbo-server".into(),
        version: crate::VERSION.into(),
        db: "ok".into(),
        needs_attention: !figures(&st).await?.over.is_empty(),
    }))
}

/// Those past the limits of DESIGN §21. One that can't be told isn't.
fn over(f: &Figures) -> Vec<String> {
    let past = |n: Option<f64>, limit: f64| n.is_some_and(|n| n > limit);
    let count = |n: i64| Some(n as f64);
    [
        ("stuck_deliveries", past(count(f.stuck_deliveries), 20.)),
        ("ack_p95_ms", past(f.ack_p95_ms, 10_000.)),
        ("backup_age_h", past(f.backup_age_h, 30.)),
        ("disk_free_pct", f.disk_free_pct.is_some_and(|n| n < 15.)),
        (
            "billing_webhook_errors_24h",
            past(f.billing_webhook_errors_24h.and_then(count), 3.),
        ),
        // Reports are to be handled within 24 hours (ADR-039): four are left.
        ("oldest_open_report_h", past(f.oldest_open_report_h, 20.)),
    ]
    .into_iter()
    .filter(|(_, past)| *past)
    .map(|(name, _)| name.into())
    .collect()
}

pub async fn figures(st: &St) -> Result<Figures, sqlx::Error> {
    // From the online sessions' side, and it stops at 1000: this is an alarm,
    // and what waits for sessions that are gone is never cleared, so starting
    // at deliveries reads the whole table.
    let stuck: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (
           SELECT 1 FROM deliveries d
           WHERE d.agent_id = ANY (ARRAY(SELECT id FROM agents WHERE online))
             AND d.state IN ('pending', 'pushed') AND d.created_at < now() - interval '5 minutes'
           LIMIT 1000) x",
    )
    .fetch_one(&st.db)
    .await?;
    let p95: Option<f64> = sqlx::query_scalar(
        "SELECT percentile_cont(0.95) WITHIN GROUP (ORDER BY extract(epoch FROM d.delivered_at - m.created_at) * 1000)
         FROM deliveries d JOIN messages m ON m.id = d.message_id
         WHERE d.via = 'inject' AND d.attempts = 1 AND d.delivered_at > now() - interval '1 hour'",
    )
    .fetch_one(&st.db)
    .await?;
    let oldest_open_report_h: Option<f64> = sqlx::query_scalar(
        "SELECT round((extract(epoch FROM now() - min(created_at)) / 3600)::numeric, 1)::float8
         FROM reports WHERE status = 'open'",
    )
    .fetch_one(&st.db)
    .await?;
    let backup_age_h = st.cfg.backup_stamp.as_ref().and_then(|p| {
        let modified = std::fs::metadata(p).ok()?.modified().ok()?;
        let age = SystemTime::now().duration_since(modified).ok()?;
        Some((age.as_secs_f64() / 360.0).round() / 10.0)
    });
    let mut f = Figures {
        computers_online: st.hub.count(),
        stuck_deliveries: stuck,
        ack_p95_ms: p95.map(|v| v.round()),
        backup_age_h,
        disk_free_pct: disk_free_pct(&st.cfg.data_dir),
        billing_webhook_errors_24h: st.cfg.waffo.as_ref().map(|_| st.webhook_errors_24h()),
        oldest_open_report_h,
        over: vec![],
    };
    f.over = over(&f);
    Ok(f)
}

/// How long one count of API-074 is served.
const STATS_TTL: Duration = Duration::from_secs(60);

pub async fn stats(State(st): State<St>) -> ApiResult<impl IntoResponse> {
    let cached = *st.stats.lock().unwrap();
    let sessions_live = match cached {
        Some((at, n)) if at.elapsed() < STATS_TTL => n,
        _ => {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM agents WHERE online AND tool <> 'terminal'",
            )
            .fetch_one(&st.db)
            .await
            .map_err(|_| err(ErrorCode::Unavailable, "Database unavailable."))?;
            *st.stats.lock().unwrap() = Some((Instant::now(), n));
            n
        }
    };
    Ok((
        [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
        Json(Stats { sessions_live }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_figure_is_over_only_past_its_limit() {
        let at = Figures {
            stuck_deliveries: 20,
            ack_p95_ms: Some(10_000.),
            backup_age_h: Some(30.),
            disk_free_pct: Some(15.),
            billing_webhook_errors_24h: Some(3),
            oldest_open_report_h: Some(20.),
            ..Default::default()
        };
        assert!(over(&at).is_empty());
        // What can't be told doesn't call anyone.
        assert!(over(&Figures::default()).is_empty());
        let past = Figures {
            stuck_deliveries: 21,
            ack_p95_ms: Some(10_001.),
            backup_age_h: Some(30.1),
            disk_free_pct: Some(14.9),
            billing_webhook_errors_24h: Some(4),
            oldest_open_report_h: Some(20.1),
            ..Default::default()
        };
        assert_eq!(over(&past).len(), 6);
        let one = Figures {
            backup_age_h: Some(31.),
            ..at
        };
        assert_eq!(over(&one), ["backup_age_h"]);
    }

    /// What the scripts in `deploy` match, letter by letter.
    #[test]
    fn version_follows_name() {
        let health = Health {
            status: "ok".into(),
            name: "imbo-server".into(),
            version: "2.0.0".into(),
            db: "ok".into(),
            needs_attention: false,
        };
        let json = serde_json::to_string(&health).unwrap();
        assert!(
            json.contains(r#""name":"imbo-server","version":"2.0.0""#),
            "{json}"
        );
    }
}
