//! FLOW-ACTIVITY: what this computer's sessions are at, for their owner to
//! see from the App, the web and the desktop.

use std::time::Duration;

use imbo_proto::api::BUSY;
use imbo_proto::frames::{ActivityItem, ClientFrame};

use super::D;
use crate::adapters;

/// The server and the clients hear of a session at most this often.
const EVERY: Duration = Duration::from_secs(3);

pub async fn watch(d: D) {
    let mut tick = tokio::time::interval(EVERY);
    loop {
        tick.tick().await;
        if !d.link.lock().unwrap().connected {
            continue;
        }
        let told = d.sessions.lock().unwrap().told();
        let mut now = vec![];
        for key in told {
            let a = adapters::get(&key.0).and_then(|a| a.activity(&key.1));
            let mut a = a.unwrap_or_default();
            // Its owner can answer the card from anywhere.
            if a.stuck_on.as_deref() == Some("other") && d.asks.lock().unwrap().waits(&key) {
                a.state = Some(BUSY.into());
                a.stuck_on = None;
            }
            now.push(ActivityItem {
                tool: key.0,
                session_id: key.1,
                activity: a,
            });
        }
        let sessions = d.sessions.lock().unwrap().at_now(now);
        if !sessions.is_empty() {
            d.send_frame(ClientFrame::Activity { sessions });
        }
    }
}
