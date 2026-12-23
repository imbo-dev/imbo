//! FLOW-END: the owner ends a session of this computer from the App, the web
//! or the desktop App. What was said in it stays.

use std::time::Duration;

use imbo_proto::api::EndResponse;
use tracing::info;

use super::D;
use super::sessions::Key;
use crate::{adapters, hc};

/// A closed session is gone from its tool's list within a few seconds.
const GONE_WITHIN: Duration = Duration::from_secs(5);

pub async fn end(d: &D, key: Key) -> EndResponse {
    let online = || {
        let s = d.sessions.lock().unwrap();
        s.get(&key).is_some_and(|e| e.online)
    };
    if !online() {
        return ended();
    }
    let done = match adapters::get(&key.0) {
        Some(a) => a.end(&key.1).await,
        None => Err(None),
    };
    info!(tool = %key.0, session = %key.1, ?done, "end");
    if let Err(e) = done {
        return EndResponse {
            ended: false,
            reason: Some(if e.is_some() { "other" } else { "by_hand" }.into()),
            detail: e,
        };
    }
    if let Some(address) = super::spawn::terminal(&d.home, &key.1) {
        hc::kill(&address).await;
    }
    let end = tokio::time::Instant::now() + GONE_WITHIN;
    while online() && tokio::time::Instant::now() < end {
        d.presence_dirty.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    ended()
}

fn ended() -> EndResponse {
    EndResponse {
        ended: true,
        ..Default::default()
    }
}
