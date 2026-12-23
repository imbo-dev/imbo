//! FLOW-WAKE: a message from me in the App or on the web opens my closed
//! Claude Code or Codex session on its computer. Tries are kept in memory
//! only (ADR-049).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use imbo_proto::api::WakeView;
use imbo_proto::frames::ServerFrame;
use uuid::Uuid;

use crate::state::St;

/// Computers on older versions ignore `wake`. For tools besides Claude Code
/// a computer says in `hello` which ones it opens.
const MIN_CLIENT: (u32, u32, u32) = (0, 2, 14);
/// A try with no answer after this long counts as failed.
const ANSWER_SECS: i64 = 60;
/// How long after a restart computers coming back are asked again.
const AGAIN_SECS: i64 = 120;
const NO_ANSWER: &str = "The computer didn't answer.";

struct Try {
    account_id: i32,
    at: DateTime<Utc>,
    error: Option<String>,
}

#[derive(Default)]
pub struct Wakes(Mutex<HashMap<Uuid, Try>>);

impl Wakes {
    /// API-014's `wake` for an offline session.
    pub fn view(&self, agent: Uuid) -> Option<WakeView> {
        let map = self.0.lock().unwrap();
        let t = map.get(&agent)?;
        let failed = |detail: &str| WakeView {
            state: "failed".into(),
            detail: Some(detail.into()),
            at: t.at,
        };
        Some(match &t.error {
            Some(e) => failed(e),
            None if unanswered(t) => failed(NO_ANSWER),
            None => WakeView {
                state: "waking".into(),
                detail: None,
                at: t.at,
            },
        })
    }

    /// The computer's `woken`; a success means the session is online, and
    /// presence clears the try.
    pub fn answer(&self, account_id: i32, agent: Uuid, error: Option<String>) {
        let mut map = self.0.lock().unwrap();
        if let Some(t) = map.get_mut(&agent).filter(|t| t.account_id == account_id) {
            match error {
                Some(e) => t.error = Some(e),
                None => {
                    map.remove(&agent);
                }
            }
        }
    }

    /// Whether the try begun `at` got no answer and none came after it.
    fn gave_up(&self, agent: Uuid, at: DateTime<Utc>) -> bool {
        let map = self.0.lock().unwrap();
        map.get(&agent).is_some_and(|t| t.at == at && unanswered(t))
    }

    /// Sessions that came online are done waking.
    pub fn online(&self, agents: &[Uuid]) {
        let mut map = self.0.lock().unwrap();
        for a in agents {
            map.remove(a);
        }
    }
}

fn unanswered(t: &Try) -> bool {
    t.error.is_none() && (Utc::now() - t.at).num_seconds() > ANSWER_SECS
}

/// Whether `device`, on `version`, opens closed sessions of `tool` (API-014
/// `wakeable`).
pub fn opens(st: &St, device: Uuid, tool: &str, version: Option<&str>) -> bool {
    if tool == imbo_proto::TOOL_CLAUDE {
        st.hub.connected(device) && supports(version)
    } else {
        st.hub.wakes(device, tool)
    }
}

fn supports(version: Option<&str>) -> bool {
    let Some(v) = version else { return false };
    let mut parts = v.split(['.', '-']).map(|p| p.parse::<u32>().unwrap_or(0));
    let v = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    v >= MIN_CLIENT
}

/// After I send one of my sessions a message from the App or the web: if it
/// is closed, its computer can open it, and no try is under way, ask that
/// computer to. With `only`, no other computer than that one.
pub async fn request(
    st: &St,
    account_id: i32,
    agent: Uuid,
    only: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let row: Option<(Uuid, String, String, Option<String>)> = sqlx::query_as(
        "SELECT a.device_id, a.tool, a.session_id, d.client_version FROM agents a
         JOIN devices d ON d.id = a.device_id
         WHERE a.id = $1 AND a.account_id = $2 AND NOT a.online AND d.revoked_at IS NULL
           AND ($3::uuid IS NULL OR d.id = $3)",
    )
    .bind(agent)
    .bind(account_id)
    .bind(only)
    .fetch_optional(&st.db)
    .await?;
    let Some((device, tool, session_id, version)) = row else {
        return Ok(());
    };
    if !opens(st, device, &tool, version.as_deref()) {
        return Ok(());
    }
    let at = Utc::now();
    {
        let mut map = st.wakes.0.lock().unwrap();
        if map
            .get(&agent)
            .is_some_and(|t| t.error.is_none() && !unanswered(t))
        {
            return Ok(());
        }
        map.insert(
            agent,
            Try {
                account_id,
                at,
                error: None,
            },
        );
    }
    st.events.send(account_id, "agents");
    let frame = ServerFrame::Wake {
        agent_id: agent,
        tool,
        session_id,
    };
    if !st.hub.send(device, frame) {
        st.wakes.0.lock().unwrap().remove(&agent);
    }
    tracing::info!(%agent, %device, "wake");
    // Nobody is told by the computer when it doesn't answer.
    let st = st.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(ANSWER_SECS as u64 + 1)).await;
        if st.wakes.gave_up(agent, at) {
            st.events.send(account_id, "agents");
        }
    });
    Ok(())
}

/// Tries under way are lost when the server restarts. A computer that is
/// back soon after is asked again to open what I wrote to just before.
pub async fn again(st: &St, account_id: i32, device: Uuid) -> Result<(), sqlx::Error> {
    if Utc::now() - st.started > TimeDelta::seconds(AGAIN_SECS) {
        return Ok(());
    }
    let lost: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT a.id FROM messages m
         JOIN deliveries d ON d.message_id = m.id AND d.agent_id = m.to_agent_id
         JOIN agents a ON a.id = m.to_agent_id
         WHERE m.from_account = $1 AND m.created_at BETWEEN $3 AND $4 AND m.from_via <> 'terminal'
           AND m.from_device IS NULL AND d.state IN ('pending', 'pushed') AND a.device_id = $2 AND NOT a.online",
    )
    .bind(account_id)
    .bind(device)
    .bind(st.started - TimeDelta::seconds(ANSWER_SECS))
    .bind(st.started)
    .fetch_all(&st.db)
    .await?;
    for agent in lost {
        request(st, account_id, agent, Some(device)).await?;
    }
    Ok(())
}

/// Codex unloads a session up to 5 seconds before its computer says it is
/// offline. What I sent from the App or the web in between came back
/// undelivered with nothing to open the session; now it does.
pub async fn just_missed(st: &St, device: Uuid) -> Result<(), sqlx::Error> {
    let missed: Vec<(i32, Uuid)> = sqlx::query_as(
        "SELECT a.account_id, a.id FROM agents a
         WHERE a.device_id = $1 AND a.tool = $2 AND NOT a.online
           AND a.last_online_at > now() - interval '5 seconds'
           AND EXISTS (SELECT 1 FROM deliveries d JOIN messages m ON m.id = d.message_id
                       WHERE d.agent_id = a.id AND d.state IN ('pending', 'pushed')
                         AND m.to_agent_id = a.id AND m.from_account = a.account_id
                         AND m.from_via <> 'terminal'
                         AND m.created_at > now() - interval '10 seconds')",
    )
    .bind(device)
    .bind(imbo_proto::TOOL_CODEX)
    .fetch_all(&st.db)
    .await?;
    for (account_id, agent) in missed {
        request(st, account_id, agent, None).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_computers_on_0_2_14_or_later_open_sessions() {
        assert!(supports(Some("0.2.14")));
        assert!(supports(Some("0.3.0")));
        assert!(supports(Some("1.0.0-rc.1")));
        assert!(!supports(Some("0.2.13")));
        assert!(!supports(Some("")));
        assert!(!supports(None));
    }

    #[test]
    fn a_try_shows_waking_then_the_answer() {
        let w = Wakes::default();
        let a = Uuid::now_v7();
        let fresh = |at| Try {
            account_id: 1,
            at,
            error: None,
        };
        w.0.lock().unwrap().insert(a, fresh(Utc::now()));
        assert_eq!(w.view(a).unwrap().state, "waking");
        w.answer(2, a, Some("not mine".into()));
        assert_eq!(w.view(a).unwrap().state, "waking");
        w.answer(1, a, Some("Its folder /x is gone.".into()));
        let v = w.view(a).unwrap();
        assert_eq!(
            (v.state.as_str(), v.detail.as_deref()),
            ("failed", Some("Its folder /x is gone."))
        );
        w.online(&[a]);
        assert!(w.view(a).is_none());

        let old = Utc::now() - chrono::Duration::seconds(ANSWER_SECS + 1);
        w.0.lock().unwrap().insert(a, fresh(old));
        assert_eq!(w.view(a).unwrap().detail.as_deref(), Some(NO_ANSWER));
    }
}
