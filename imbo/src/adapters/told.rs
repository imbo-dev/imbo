//! FLOW-ACTIVITY for tools that say themselves what their sessions are at.

use std::collections::BTreeMap;
use std::sync::Mutex;

use imbo_proto::api::{Activity, BUSY, STUCK, Step};
use imbo_proto::local::At;

use super::now::Last;

/// By session ID, what each was at when it was last told.
pub struct Told(Mutex<BTreeMap<String, (At, Option<Last>)>>);

impl Told {
    pub const fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }

    /// `step` puts the newest one in words, from the tool's name for it and
    /// what it is given; `None` for one there is nothing to say of.
    pub fn heard(&self, session_id: &str, at: At, step: impl Fn(&At) -> Option<Step>) {
        let last = step(&at).map(|step| Last {
            step,
            ended: at.step.as_ref().and_then(|s| s.ended),
        });
        self.0.lock().unwrap().insert(session_id.into(), (at, last));
    }

    /// Nobody can tell any more.
    pub fn forget(&self, gone: impl Fn(&str) -> bool) {
        self.0.lock().unwrap().retain(|id, _| !gone(id));
    }

    pub fn activity(&self, session_id: &str) -> Option<Activity> {
        let map = self.0.lock().unwrap();
        let (at, last) = map.get(session_id)?;
        let mut a = Activity {
            state_at: Some(at.since),
            ..Default::default()
        };
        if at.busy && at.waits {
            a.state = Some(STUCK.into());
            a.stuck_on = Some("other".into());
        } else if at.busy {
            a.state = Some(BUSY.into());
            a.doing = last.as_ref().and_then(Last::now);
        }
        Some(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::now;
    use chrono::Utc;
    use imbo_proto::local::AtStep;
    use serde_json::json;

    fn told(t: &Told, busy: bool, waits: bool, ended: bool) -> (Option<String>, Option<String>) {
        let at = At {
            busy,
            waits,
            since: Utc::now(),
            step: Some(AtStep {
                name: "bash".into(),
                input: json!({ "command": "pnpm test --run" }),
                ended: ended.then(|| Utc::now() - chrono::TimeDelta::minutes(1)),
            }),
        };
        t.heard("s", at, |at| {
            now::command(at.step.as_ref()?.input["command"].as_str()?).into()
        });
        let a = t.activity("s").unwrap();
        (a.state, a.doing.and_then(|d| d.text))
    }

    #[test]
    fn a_session_is_at_what_it_was_told_last() {
        let t = Told::new();
        assert!(t.activity("s").is_none());
        let step = Some("pnpm test".to_string());
        assert_eq!(told(&t, true, false, false), (Some(BUSY.into()), step));
        assert_eq!(told(&t, true, false, true), (Some(BUSY.into()), None));
        assert_eq!(told(&t, true, true, false), (Some(STUCK.into()), None));
        assert_eq!(told(&t, false, false, true), (None, None));
        t.forget(|id| id == "s");
        assert!(t.activity("s").is_none());
    }
}
