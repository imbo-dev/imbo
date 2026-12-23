//! FLOW-ACTIVITY: what each open session is at, as its computer last said.
//! Never stored: a computer tells it all again when it connects.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::Utc;
use imbo_proto::api::{Activity, BUSY, MAX_STEP_CHARS, STUCK, STUCK_ON};
use imbo_proto::frames::ActivityItem;
use uuid::Uuid;

use crate::auth::Caller;
use crate::jobs::session_waits;
use crate::state::St;

/// By session, with the computer that said so.
#[derive(Default)]
pub struct Activities(Mutex<HashMap<Uuid, (Uuid, Activity)>>);

impl Activities {
    pub fn view(&self, agent: Uuid) -> Activity {
        let map = self.0.lock().unwrap();
        map.get(&agent).map(|(_, a)| a.clone()).unwrap_or_default()
    }

    /// The sessions that can't go on by themselves.
    pub fn stuck(&self) -> Vec<Uuid> {
        let map = self.0.lock().unwrap();
        map.iter()
            .filter(|(_, (_, a))| is_stuck(a))
            .map(|(id, _)| *id)
            .collect()
    }

    /// It closed. Returns whether it was stuck.
    pub fn closed(&self, agent: Uuid) -> bool {
        let was = self.0.lock().unwrap().remove(&agent);
        was.is_some_and(|(_, a)| is_stuck(&a))
    }

    /// The computer went away, or begins to tell again. Returns which of its
    /// sessions were stuck.
    pub fn gone(&self, device: Uuid) -> Vec<Uuid> {
        let mut map = self.0.lock().unwrap();
        let was = map.extract_if(|_, (d, _)| *d == device);
        was.filter(|(_, (_, a))| is_stuck(a))
            .map(|(id, _)| id)
            .collect()
    }
}

fn is_stuck(a: &Activity) -> bool {
    a.state.as_deref() == Some(STUCK)
}

pub async fn told(st: &St, caller: &Caller, items: Vec<ActivityItem>) -> sqlx::Result<()> {
    let tools: Vec<&str> = items.iter().map(|i| i.tool.as_str()).collect();
    let sessions: Vec<&str> = items.iter().map(|i| i.session_id.as_str()).collect();
    let known: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, tool, session_id FROM agents
         WHERE account_id = $1 AND device_id = $2 AND online
           AND (tool, session_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))",
    )
    .bind(caller.account_id)
    .bind(caller.device_id)
    .bind(&tools)
    .bind(&sessions)
    .fetch_all(&st.db)
    .await?;
    let mut turned = vec![];
    for i in items {
        let is = |(_, tool, session): &&(Uuid, String, String)| {
            *tool == i.tool && *session == i.session_id
        };
        let Some((agent, ..)) = known.iter().find(is) else {
            continue;
        };
        let a = clean(i.activity);
        let mut map = st.activities.0.lock().unwrap();
        let was = map.insert(*agent, (caller.device_id, a.clone()));
        drop(map);
        if was.is_some_and(|(_, was)| is_stuck(&was)) != is_stuck(&a) {
            turned.push(*agent);
        }
        st.events.activity(caller.account_id, *agent, &a);
    }
    session_waits(st, caller.account_id, &turned).await
}

/// Only what a client can show; what the step says is passed on as it is.
fn clean(a: Activity) -> Activity {
    let state = a.state.filter(|s| [BUSY, STUCK].contains(&s.as_str()));
    let short = |s: &str, max| s.chars().count() <= max;
    Activity {
        // A computer's clock may be ahead.
        state_at: a.state_at.map(|at| at.min(Utc::now())),
        doing: a.doing.filter(|d| {
            state.as_deref() == Some(BUSY)
                && short(&d.about, 32)
                && short(d.text.as_deref().unwrap_or_default(), MAX_STEP_CHARS)
        }),
        stuck_on: (state.as_deref() == Some(STUCK)).then(|| {
            let on = a.stuck_on.filter(|on| STUCK_ON.contains(&on.as_str()));
            on.unwrap_or_else(|| "other".into())
        }),
        state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use imbo_proto::api::Step;

    #[test]
    fn only_what_fits_the_state_is_kept() {
        let step = |text: &str| Step {
            about: "edit".into(),
            text: Some(text.into()),
        };
        let a = |state: Option<&str>, on: Option<&str>, text: &str| {
            clean(Activity {
                state: state.map(String::from),
                state_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
                doing: Some(step(text)),
                stuck_on: on.map(String::from),
            })
        };
        let busy = a(Some("busy"), Some("login"), "a.rs");
        assert_eq!((busy.doing, busy.stuck_on), (Some(step("a.rs")), None));
        assert!(busy.state_at.unwrap() <= Utc::now());
        assert_eq!(a(Some("busy"), None, &"x".repeat(101)).doing, None);
        let stuck = a(Some("stuck"), Some("login"), "a.rs");
        assert_eq!(
            (stuck.doing, stuck.stuck_on.as_deref()),
            (None, Some("login"))
        );
        assert_eq!(
            a(Some("stuck"), Some("?"), "").stuck_on.as_deref(),
            Some("other")
        );
        for none in [None, Some("opening"), Some("?")] {
            let idle = a(none, Some("login"), "a.rs");
            assert_eq!((idle.state, idle.doing, idle.stuck_on), (None, None, None));
        }
    }
}
