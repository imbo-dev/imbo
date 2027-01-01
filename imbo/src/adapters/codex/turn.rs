//! FLOW-ACTIVITY for Codex: what a thread is at, from what its app-server
//! tells those who joined it.

use chrono::{DateTime, Utc};
use imbo_proto::api::{Activity, BUSY, STUCK, Step};
use serde_json::Value;

use super::asks::script;
use crate::adapters::now::{self, Cut, Last};

#[derive(Default)]
pub(super) struct Turn {
    status: Status,
    since: Option<DateTime<Utc>>,
    /// The newest step and its item.
    last: Option<(String, Last)>,
    cut: Option<Cut>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Status {
    #[default]
    Idle,
    Busy,
    /// For the person.
    Waits,
}

impl Turn {
    pub(super) fn status(&mut self, status: &Value, at: DateTime<Utc>) {
        let flags = status["activeFlags"].as_array();
        let now = match status["type"].as_str() {
            Some("active") if flags.is_some_and(|f| !f.is_empty()) => Status::Waits,
            Some("active") => Status::Busy,
            _ => Status::Idle,
        };
        if now == Status::Busy && self.status == Status::Idle {
            self.last = None;
            self.cut = None;
        }
        if now != self.status || self.since.is_none() {
            self.status = now;
            self.since = Some(at);
        }
    }

    pub(super) fn begins(&mut self, item: &Value) {
        if let (Some(id), Some(step)) = (item["id"].as_str(), step(item)) {
            self.last = Some((id.into(), Last { step, ended: None }));
        }
    }

    pub(super) fn ended(&mut self, item: &str) {
        if let Some((id, last)) = &mut self.last
            && id == item
        {
            last.ended = Some(Utc::now());
        }
    }

    /// The turn is over, with what went wrong if anything did.
    pub(super) fn failed(&mut self, error: &Value) {
        self.cut = cut(error);
    }

    pub(super) fn activity(&self) -> Activity {
        let mut a = Activity {
            state_at: self.since,
            ..Default::default()
        };
        match (self.status, &self.cut) {
            (Status::Idle, Some(cut)) => cut.onto(&mut a),
            (Status::Idle, None) => {}
            (Status::Waits, _) => {
                a.state = Some(STUCK.into());
                a.stuck_on = Some("other".into());
            }
            (Status::Busy, _) => {
                a.state = Some(BUSY.into());
                a.doing = self.last.as_ref().and_then(|(_, l)| l.now());
            }
        }
        a
    }
}

fn cut(error: &Value) -> Option<Cut> {
    if error.is_null() {
        return None;
    }
    let info = &error["codexErrorInfo"];
    // A model service of the person's own says so with a status.
    let status = |v: &Value| v["httpStatusCode"] == 401;
    if info == "unauthorized" || info.as_object().is_some_and(|o| o.values().any(status)) {
        return Some(Cut::SignedOut);
    }
    let text = error["message"].as_str();
    let about = match info.as_str().unwrap_or_default() {
        "contextWindowExceeded" => "context",
        i if i.ends_with("LimitExceeded") || i.ends_with("BudgetExceeded") => "quota",
        _ => return Some(Cut::Short(now::stopped_by(text.unwrap_or_default()))),
    };
    Some(Cut::Short(now::stopped(about, text, None)))
}

fn step(item: &Value) -> Option<Step> {
    let text = |k: &str| item[k].as_str();
    Some(match text("type")? {
        "commandExecution" => ran(item),
        "fileChange" => now::file("edit", item["changes"][0]["path"].as_str()),
        "mcpToolCall" => now::step(
            "other",
            Some(&format!("{} · {}", text("server")?, text("tool")?)),
        ),
        "webSearch" => now::search(text("query")),
        "contextCompaction" => now::step("compact", None),
        _ => return None,
    })
}

/// A command, or what Codex makes of one that only reads or searches.
fn ran(item: &Value) -> Step {
    let parts = item["commandActions"].as_array().map(Vec::as_slice);
    let only = |kind: &str| parts.is_some_and(|p| p.iter().all(|a| a["type"] == kind));
    let first = &item["commandActions"][0];
    let name = first["name"].as_str();
    let query = first["query"].as_str();
    if name.is_some() && only("read") {
        return now::file("read", name);
    }
    if query.is_some() && only("search") {
        return now::search(query);
    }
    now::command(&script(item["command"].as_str().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_797_987_600 + secs, 0).unwrap()
    }

    fn active(flags: &[&str]) -> Value {
        json!({ "type": "active", "activeFlags": flags })
    }

    fn shown(t: &Turn) -> (Option<String>, Option<String>) {
        let a = t.activity();
        (a.state.or(a.stuck_on), a.doing.and_then(|d| d.text))
    }

    #[test]
    fn a_turn_goes_from_step_to_step() {
        let mut t = Turn::default();
        t.status(&json!({ "type": "idle" }), at(0));
        assert_eq!(t.activity().state_at, Some(at(0)));
        assert_eq!(shown(&t), (None, None));
        t.status(&active(&[]), at(5));
        assert_eq!(shown(&t), (Some(BUSY.into()), None));
        t.begins(&json!({ "type": "reasoning", "id": "r" }));
        t.begins(&json!({
            "type": "commandExecution", "id": "c", "command": "/bin/zsh -lc 'pnpm test --run'",
            "commandActions": [{ "type": "unknown", "command": "pnpm test --run" }],
        }));
        assert_eq!(shown(&t), (Some(BUSY.into()), Some("pnpm test".into())));
        t.status(&active(&["waitingOnApproval"]), at(9));
        assert_eq!(t.activity().state.as_deref(), Some(STUCK));
        assert_eq!(t.activity().stuck_on.as_deref(), Some("other"));
        // It goes on with the same step.
        t.status(&active(&[]), at(12));
        t.ended("c");
        assert_eq!(shown(&t), (Some(BUSY.into()), Some("pnpm test".into())));
        assert_eq!(t.activity().state_at, Some(at(12)));
        t.failed(&Value::Null);
        t.status(&json!({ "type": "idle" }), at(20));
        assert_eq!(shown(&t), (None, None));
        t.status(&active(&[]), at(30));
        assert_eq!(shown(&t), (Some(BUSY.into()), None));
    }

    #[test]
    fn a_turn_that_failed_to_sign_in_waits_for_the_person() {
        let mut t = Turn::default();
        t.status(&active(&[]), at(0));
        t.failed(&json!({ "message": "401", "codexErrorInfo": "unauthorized" }));
        t.status(&json!({ "type": "systemError" }), at(1));
        assert_eq!(t.activity().stuck_on.as_deref(), Some("login"));
        t.status(&active(&[]), at(2));
        assert_eq!(shown(&t), (Some(BUSY.into()), None));
        let failed = |status: u16| json!({ "codexErrorInfo": { "httpConnectionFailed": { "httpStatusCode": status } } });
        t.failed(&failed(401));
        assert_eq!(t.cut, Some(Cut::SignedOut));
        t.failed(&failed(503));
        assert_ne!(t.cut, Some(Cut::SignedOut));
    }

    #[test]
    fn a_turn_that_was_cut_short_says_why_until_the_next() {
        let mut t = Turn::default();
        for (info, about) in [
            ("usageLimitExceeded", "quota"),
            ("sessionBudgetExceeded", "quota"),
            ("contextWindowExceeded", "context"),
            ("serverOverloaded", "error"),
        ] {
            t.status(&active(&[]), at(0));
            assert_eq!(t.activity().stopped, None);
            t.failed(&json!({ "message": "No.", "codexErrorInfo": info }));
            t.status(&json!({ "type": "idle" }), at(1));
            let why = t.activity().stopped.unwrap();
            assert_eq!(
                (why.about.as_str(), why.text.as_deref()),
                (about, Some("No."))
            );
        }
    }

    #[test]
    fn what_codex_makes_of_a_command() {
        let of = |command: &str, actions: Value| {
            let item = json!({ "type": "commandExecution", "command": command, "commandActions": actions });
            let s = step(&item).unwrap();
            (s.about, s.text.unwrap_or_default())
        };
        let read =
            json!({ "type": "read", "command": "cat a.rs", "name": "a.rs", "path": "/w/a.rs" });
        let is = |about: &str, text: &str| (about.to_string(), text.to_string());
        assert_eq!(of("bash -lc 'cat a.rs'", json!([read])), is("read", "a.rs"));
        let search = json!({ "type": "search", "command": "rg x", "query": "x", "path": null });
        assert_eq!(of("rg x", json!([search])), is("search", "x"));
        let other = json!({ "type": "unknown", "command": "make" });
        assert_eq!(
            of("cat a.rs && make", json!([read, other])),
            is("command", "cat a.rs")
        );
        assert_eq!(of("make all", json!([])), is("command", "make all"));
        let edit = json!({ "type": "fileChange", "changes": [{ "path": "/w/pay/b.rs" }] });
        assert_eq!(step(&edit).unwrap().text.as_deref(), Some("b.rs"));
        let tool = json!({ "type": "mcpToolCall", "server": "shop", "tool": "refund" });
        assert_eq!(step(&tool).unwrap().text.as_deref(), Some("shop · refund"));
    }
}
