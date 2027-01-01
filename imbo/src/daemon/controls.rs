//! What the owner does to an open session of this computer from the App, the
//! web or the desktop App, besides picking its model: have it stop asking
//! first (FLOW-BYPASS) and compact its context (FLOW-COMPACT).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use imbo_proto::api::{Activity, BUSY, Controls, DoneResponse, Step, Stopped};
use imbo_proto::frames::{ClientFrame, ControlsItem};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::sessions::Key;
use super::{D, asks, spawn};
use crate::adapters::{self, Adapter, now};
use crate::hc;
use crate::paths::{Home, write_private};

/// The owner waits this long to hear that a compaction came to nothing; one
/// that goes on is seen in what the session is at.
const SOON: Duration = Duration::from_secs(8);
/// A command typed into a terminal is at work by then.
const BEGINS_WITHIN: Duration = Duration::from_secs(15);
const ENDS_WITHIN: Duration = Duration::from_secs(600);
/// Sessions that needn't ask; the ones set longest ago go first.
const KEEP: usize = 1000;

/// A session that needn't ask, for as long as this account is signed in.
#[derive(Serialize, Deserialize, PartialEq)]
struct Free {
    account: i32,
    tool: String,
    session_id: String,
}

/// Compactions this computer was asked for.
#[derive(Default)]
pub struct Compacts(Mutex<HashMap<Key, Compact>>);

enum Compact {
    Goes,
    /// It came to nothing while the session was idle since then.
    Failed(Stopped, Option<chrono::DateTime<chrono::Utc>>),
}

impl Compacts {
    /// What the session is at, with that in it.
    pub fn with(&self, key: &Key, mut a: Activity) -> Activity {
        let mut map = self.0.lock().unwrap();
        match map.get(key) {
            Some(Compact::Goes) => {
                a.state = Some(BUSY.into());
                a.stuck_on = None;
                a.stopped = None;
                a.doing = Some(Step {
                    about: "compact".into(),
                    text: None,
                });
            }
            Some(Compact::Failed(why, since)) => {
                if a.state.is_some() || a.state_at > *since {
                    map.remove(key);
                } else {
                    a.stopped = Some(why.clone());
                }
            }
            None => {}
        }
        a
    }

    fn goes(&self, key: &Key) -> bool {
        matches!(self.0.lock().unwrap().get(key), Some(Compact::Goes))
    }
}

fn load(home: &Home) -> Vec<Free> {
    std::fs::read(home.bypass_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Whether everything this session asks is allowed.
pub fn bypasses(d: &D, key: &Key) -> bool {
    let account = d.creds().map(|c| c.account_id);
    load(&d.home)
        .iter()
        .any(|f| Some(f.account) == account && f.tool == key.0 && f.session_id == key.1)
}

/// From now on, and for what it asks already.
pub fn bypass(d: &D, key: &Key, on: bool) -> Result<(), String> {
    static ONE: Mutex<()> = Mutex::new(());
    let Some(account) = d.creds().map(|c| c.account_id) else {
        return Err("Nobody is signed in on this computer.".into());
    };
    {
        let _one = ONE.lock().unwrap();
        let mut all = load(&d.home);
        all.retain(|f| f.tool != key.0 || f.session_id != key.1);
        if on {
            all.push(Free {
                account,
                tool: key.0.clone(),
                session_id: key.1.clone(),
            });
        }
        let first = all.len().saturating_sub(KEEP);
        let text = serde_json::to_vec_pretty(&all[first..]).unwrap_or_default();
        if let Err(e) = write_private(&d.home.bypass_path(), &text) {
            warn!("{e:#}");
            return Err("This couldn't be saved on this computer.".into());
        }
    }
    info!(tool = %key.0, session = %key.1, on, "bypass");
    if on {
        asks::allow_all(d, key);
    }
    Ok(())
}

fn of(d: &D, key: &Key) -> Controls {
    let Some(a) = adapters::get(&key.0) else {
        return Controls::default();
    };
    // A program's job has its own rules on what it may do.
    let job = d
        .sessions
        .lock()
        .unwrap()
        .get(key)
        .is_some_and(|e| e.for_job);
    let bypass = match a.opened_free(&key.1) {
        true => Some(true),
        false => (!job && a.asks_imbo(&key.1)).then(|| bypasses(d, key)),
    };
    Controls {
        bypass,
        compacts: a.compacts(&key.1) || types_it(d, a, key).is_some(),
    }
}

/// The terminal of a session whose tool compacts only when told to in its
/// own window, and what to type there.
fn types_it(d: &D, a: &dyn Adapter, key: &Key) -> Option<(String, &'static str)> {
    let words = a.compact_command()?;
    Some((spawn::terminal(&d.home, &key.1)?, words))
}

/// Tell the server what has changed since it was told.
pub fn tell(d: &D) {
    let told = d.sessions.lock().unwrap().told();
    let now = told.into_iter().map(|key| ControlsItem {
        controls: of(d, &key),
        tool: key.0,
        session_id: key.1,
    });
    let now = now.collect();
    let mut sessions = d.sessions.lock().unwrap();
    if d.out.lock().unwrap().is_none() {
        return;
    }
    let sessions = sessions.controls_now(now);
    if !sessions.is_empty() {
        d.send_frame(ClientFrame::Controls { sessions });
    }
}

fn online(d: &D, key: &Key) -> bool {
    let s = d.sessions.lock().unwrap();
    s.get(key).is_some_and(|e| e.online)
}

fn done() -> DoneResponse {
    DoneResponse {
        done: true,
        ..Default::default()
    }
}

pub fn set_bypass(d: &D, key: Key, on: bool) -> DoneResponse {
    if !online(d, &key) {
        return DoneResponse::no("closed", None);
    }
    match of(d, &key).bypass {
        None => return DoneResponse::no("by_hand", None),
        // It was opened that way.
        Some(true) if !on && !bypasses(d, &key) => return DoneResponse::no("by_hand", None),
        Some(now) if now == on => return done(),
        Some(_) => {}
    }
    let saved = bypass(d, &key, on);
    tell(d);
    match saved {
        Ok(()) => done(),
        Err(e) => DoneResponse::no("refused", Some(e)),
    }
}

pub async fn compact(d: &D, key: Key) -> DoneResponse {
    let a = match adapters::get(&key.0) {
        Some(a) if online(d, &key) => a,
        _ => return DoneResponse::no("closed", None),
    };
    if !of(d, &key).compacts {
        return DoneResponse::no("by_hand", None);
    }
    let at = a.activity(&key.1).unwrap_or_default();
    if at.state.is_some() && at.stuck_on.as_deref() != Some("login") || d.compacts.goes(&key) {
        return DoneResponse::no("busy", None);
    }
    let run = {
        let (d, key) = (d.clone(), key.clone());
        d.compacts
            .0
            .lock()
            .unwrap()
            .insert(key.clone(), Compact::Goes);
        tokio::spawn(async move {
            let how = match types_it(&d, a, &key) {
                Some((terminal, words)) if !a.compacts(&key.1) => {
                    typed(a, &key.1, &terminal, words).await
                }
                _ => a.compact(&key.1).await,
            };
            info!(tool = %key.0, session = %key.1, ?how, "compact");
            let since = a.activity(&key.1).and_then(|a| a.state_at);
            let mut map = d.compacts.0.lock().unwrap();
            match &how {
                Err(no) if no.reason.as_deref() != Some("busy") => {
                    let why = now::stopped("compact", no.detail.as_deref(), None);
                    map.insert(key, Compact::Failed(why, since));
                }
                _ => {
                    map.remove(&key);
                }
            }
            how
        })
    };
    match tokio::time::timeout(SOON, run).await {
        Ok(Ok(Err(no))) => no,
        // It is at it, or done.
        _ => done(),
    }
}

/// Types the tool's own command into its terminal, and waits until that is
/// over.
async fn typed(
    a: &dyn Adapter,
    session: &str,
    terminal: &str,
    words: &str,
) -> Result<(), DoneResponse> {
    let refused = |e: String| DoneResponse::no("refused", Some(e));
    hc::send(terminal, words).await.map_err(refused)?;
    let busy = || a.activity(session).is_some_and(|a| a.state.is_some());
    let silent = || DoneResponse::no("silent", None);
    until(BEGINS_WITHIN, busy).await.ok_or_else(silent)?;
    until(ENDS_WITHIN, || !busy()).await.ok_or_else(silent)
}

async fn until(limit: Duration, is: impl Fn() -> bool) -> Option<()> {
    let end = tokio::time::Instant::now() + limit;
    while !is() {
        if tokio::time::Instant::now() > end {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn a_compaction_shows_in_what_the_session_is_at() {
        let c = Compacts::default();
        let key = ("claude-code".to_string(), "a".to_string());
        let since = Some(Utc::now());
        let idle = || Activity {
            state_at: since,
            ..Default::default()
        };
        assert_eq!(c.with(&key, idle()), idle());
        c.0.lock().unwrap().insert(key.clone(), Compact::Goes);
        let at = c.with(&key, idle());
        assert_eq!(at.state.as_deref(), Some(BUSY));
        assert_eq!(at.doing.unwrap().about, "compact");
        let why = now::stopped("compact", Some("No messages to compact"), None);
        let failed = Compact::Failed(why.clone(), since);
        c.0.lock().unwrap().insert(key.clone(), failed);
        assert_eq!(c.with(&key, idle()).stopped, Some(why));
        // Its next turn is another matter.
        let busy = Activity {
            state: Some(BUSY.into()),
            ..idle()
        };
        assert_eq!(c.with(&key, busy.clone()), busy);
        assert_eq!(c.with(&key, idle()), idle());
    }
}
