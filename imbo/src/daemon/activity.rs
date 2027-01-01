//! FLOW-ACTIVITY: what this computer's sessions are at, for their owner to
//! see from the App, the web and the desktop.

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use imbo_proto::api::BUSY;
use imbo_proto::frames::{ActivityItem, ClientFrame};

use super::{D, spawn};
use crate::{adapters, hc};

/// The server and the clients hear of a session at most this often.
const EVERY: Duration = Duration::from_secs(3);

pub async fn watch(d: D) {
    let mut tick = tokio::time::interval(EVERY);
    // Those that waited at the computer at the last look. A session waits a
    // moment longer than its card is there, before it and after it.
    let mut waited = HashSet::new();
    loop {
        tick.tick().await;
        if !d.link.lock().unwrap().connected {
            continue;
        }
        super::models::tell(&d);
        super::controls::tell(&d);
        let told = d.sessions.lock().unwrap().told();
        let (mut now, mut waits) = (vec![], HashSet::new());
        for key in told {
            let mut a = adapters::get(&key.0).and_then(|a| a.activity(&key.1));
            if a.is_none()
                && let Some(t) = spawn::terminal(&d.home, &key.1)
            {
                a = hc::activity(&t).await;
            }
            let mut a = a.unwrap_or_default();
            if a.stuck_on.as_deref() == Some("other") {
                // Its owner can answer the card from anywhere.
                let card = d.asks.lock().unwrap().waits(&key);
                if card || !waited.contains(&key) {
                    a.state = Some(BUSY.into());
                    a.stuck_on = None;
                }
                if !card {
                    waits.insert(key.clone());
                }
            }
            now.push(ActivityItem {
                activity: d.compacts.with(&key, a),
                tool: key.0,
                session_id: key.1,
            });
        }
        waited = waits;
        let sessions = d.sessions.lock().unwrap().at_now(now);
        if !sessions.is_empty() {
            d.send_frame(ClientFrame::Activity {
                sessions,
                now: Some(Utc::now()),
            });
        }
    }
}
