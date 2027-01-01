//! FLOW-ACTIVITY: what each open session is at, as its computer last said.
//! Never stored: a computer tells it all again when it connects.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, TimeDelta, Utc};
use imbo_proto::api::{
    Activity, BUSY, MAX_STEP_CHARS, MAX_STOPPED_CHARS, STOPPED, STUCK, STUCK_ON, Stopped,
};
use imbo_proto::frames::ActivityItem;
use uuid::Uuid;

use crate::auth::Caller;
use crate::calls;
use crate::jobs::session_waits;
use crate::state::St;

/// A clock this close to ours is taken as right: that much can be the way
/// here, and what is told again after a break stays the same.
const CLOSE: TimeDelta = TimeDelta::milliseconds(500);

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

/// `clock` is what the computer's showed as it sent this.
pub async fn told(
    st: &St,
    caller: &Caller,
    items: Vec<ActivityItem>,
    clock: Option<DateTime<Utc>>,
) -> sqlx::Result<()> {
    let now = Utc::now();
    let keys = items.iter().map(|i| (&*i.tool, &*i.session_id));
    let known = calls::open_there(st, caller, keys).await?;
    let mut turned = vec![];
    for i in items {
        let Some(agent) = known.get(&(i.tool, i.session_id)) else {
            continue;
        };
        let a = clean(i.activity, clock, now);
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
/// Clients hold `state_at` against the server's times, so it is by our clock.
fn clean(a: Activity, clock: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Activity {
    let behind = clock.map(|c| now - c).filter(|d| d.abs() >= CLOSE);
    let state = a.state.filter(|s| [BUSY, STUCK].contains(&s.as_str()));
    let short = |s: &str, max| s.chars().count() <= max;
    Activity {
        state_at: a.state_at.map(|at| {
            let ours = at.checked_add_signed(behind.unwrap_or_default());
            ours.map_or(now, |at| at.min(now))
        }),
        doing: a.doing.filter(|d| {
            state.as_deref() == Some(BUSY)
                && short(&d.about, 32)
                && short(d.text.as_deref().unwrap_or_default(), MAX_STEP_CHARS)
        }),
        stuck_on: (state.as_deref() == Some(STUCK)).then(|| {
            let on = a.stuck_on.filter(|on| STUCK_ON.contains(&on.as_str()));
            on.unwrap_or_else(|| "other".into())
        }),
        stopped: a.stopped.filter(|_| state.is_none()).map(|s| Stopped {
            about: match STOPPED.contains(&s.about.as_str()) {
                true => s.about,
                false => "error".into(),
            },
            text: s.text.filter(|t| short(t, MAX_STOPPED_CHARS)),
            until: s.until,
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
            let told = Activity {
                state: state.map(String::from),
                state_at: Some(Utc::now() + TimeDelta::hours(1)),
                doing: Some(step(text)),
                stuck_on: on.map(String::from),
                stopped: Some(Stopped {
                    about: "?".into(),
                    text: Some("No.".into()),
                    until: None,
                }),
            };
            clean(told, None, Utc::now())
        };
        let busy = a(Some("busy"), Some("login"), "a.rs");
        assert_eq!((busy.doing, busy.stuck_on), (Some(step("a.rs")), None));
        assert_eq!(busy.stopped, None);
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
            assert_eq!(idle.stopped.unwrap().about, "error");
        }
    }

    #[test]
    fn since_when_is_by_our_clock() {
        let now = Utc::now();
        let ms = TimeDelta::milliseconds;
        // It stopped `ago` before now, on a computer whose clock is `off`.
        let kept = |off: TimeDelta, ago: TimeDelta, says: bool| {
            let told = Activity {
                state_at: Some(now + off - ago),
                ..Default::default()
            };
            let kept = clean(told, says.then_some(now + off), now);
            now - kept.state_at.unwrap()
        };
        let ago = TimeDelta::seconds(20);
        let day = TimeDelta::days(1);
        for off in [ms(-900), ms(-600_000), ms(600_000), day * -400, day * 400] {
            assert_eq!(kept(off, ago, true), ago, "{off}");
        }
        // Too close to tell from the way here.
        assert_eq!(kept(ms(-300), ago, true), ago + ms(300));
        assert_eq!(kept(ms(-600_000), -ago, true), TimeDelta::zero());
        // It doesn't say.
        assert_eq!(kept(ms(-600_000), ago, false), ago + ms(600_000));
        assert_eq!(kept(ms(600_000), ago, false), TimeDelta::zero());
        let far = Activity {
            state_at: Some(DateTime::<Utc>::MAX_UTC),
            ..Default::default()
        };
        let clock = Some(now - day);
        assert_eq!(clean(far, clock, now).state_at, Some(now));
    }
}
