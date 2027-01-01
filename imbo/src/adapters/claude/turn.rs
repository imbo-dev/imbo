//! FLOW-ACTIVITY for Claude Code: its session file says whether it is busy
//! and since when, the end of its transcript with what. Neither format is in
//! its public docs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use imbo_proto::api::{Activity, BUSY, STUCK, Step};
use serde_json::Value;

use super::{SessionFile, last_lines};
use crate::adapters::now::{self, Cut, Last};

/// What a session's transcript says of its newest turn, read again when it
/// grows.
#[derive(Default)]
pub(super) struct Turn {
    /// The session file's `statusUpdatedAt` it was looked for at.
    since: Option<DateTime<Utc>>,
    path: Option<PathBuf>,
    len: u64,
    last: Option<Last>,
    cut: Option<Cut>,
    /// See [`Turn::answered`], as of this length.
    from: (u64, Option<(String, Option<String>)>),
}

impl Turn {
    /// What the session with this file in `dir` is at.
    pub(super) fn activity(&mut self, f: &SessionFile, id: &str, dir: &Path) -> Option<Activity> {
        let since = f
            .status_updated_at
            .and_then(DateTime::from_timestamp_millis);
        let new = since.is_none() || self.since != since;
        // A folder change moves the transcript.
        if new || self.path.is_none() {
            self.since = since;
            self.path = transcript(dir, id);
        }
        let status = f.status.as_deref()?;
        // Idle too: a compaction is written down after it is over.
        self.read();
        let mut a = Activity {
            state_at: since,
            ..Default::default()
        };
        match (status, &self.cut) {
            ("idle", Some(cut)) => cut.onto(&mut a),
            ("idle", None) => {}
            ("waiting", _) => {
                a.state = Some(STUCK.into());
                a.stuck_on = Some("other".into());
            }
            _ => {
                a.state = Some(BUSY.into());
                a.doing = self.last.as_ref().and_then(Last::now);
            }
        }
        Some(a)
    }

    /// The model its newest answer came from, and how hard that thought.
    pub(super) fn answered(&mut self) -> Option<&(String, Option<String>)> {
        if self.from.0 != self.len {
            let newest = last_lines(self.path.as_ref()?).find_map(|v| from(&v));
            self.from = (self.len, newest.or(self.from.1.take()));
        }
        self.from.1.as_ref()
    }

    fn read(&mut self) {
        let len = |p: &PathBuf| Some(std::fs::metadata(p).ok()?.len());
        let Some((path, len)) = self.path.as_ref().and_then(|p| Some((p, len(p)?))) else {
            return;
        };
        if len != self.len {
            self.len = len;
            (self.last, self.cut) = newest(last_lines(path));
        }
    }
}

fn transcript(dir: &Path, id: &str) -> Option<PathBuf> {
    let name = format!("{id}.jsonl");
    let written = |p: &PathBuf| -> Option<SystemTime> { p.metadata().ok()?.modified().ok() };
    std::fs::read_dir(dir.join("projects"))
        .ok()?
        .filter_map(|e| Some(e.ok()?.path().join(&name)))
        .filter_map(|p| Some((written(&p)?, p)))
        .max()
        .map(|(_, p)| p)
}

/// The newest step of the turn, one still going first, and what it ended on
/// if that was nothing of its own; `lines` are the newest first.
fn newest(lines: impl Iterator<Item = Value>) -> (Option<Last>, Option<Cut>) {
    // A step's result comes before the step.
    let mut ended: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut last: Option<Last> = None;
    // Steps begun together are in one message, over several lines.
    let mut of = Value::Null;
    let mut end = None;
    for v in lines.filter(|v| v["isSidechain"] != true) {
        let message = &v["message"];
        let blocks = || message["content"].as_array().into_iter().flatten();
        match v["type"].as_str() {
            Some("assistant") => {
                end.get_or_insert_with(|| cut(&v));
                if last.is_some() && message["id"] != of {
                    break;
                }
                for b in blocks().rev().filter(|b| b["type"] == "tool_use") {
                    let Some(step) = step(b) else { continue };
                    let ended = ended.get(b["id"].as_str().unwrap_or_default()).copied();
                    if ended.is_none() {
                        return (Some(Last { step, ended }), None);
                    }
                    if last.is_none() {
                        of = message["id"].clone();
                        last = Some(Last { step, ended });
                    }
                }
            }
            Some("user") => {
                end.get_or_insert(None);
                let at = v["timestamp"].as_str().and_then(|t| t.parse().ok());
                let results = blocks().filter_map(|b| b["tool_use_id"].as_str());
                let before = ended.len();
                ended.extend(results.map(|id| (id.to_string(), at.unwrap_or_default())));
                // What the person said: the turn began.
                if ended.len() == before && v["isMeta"] != true {
                    break;
                }
            }
            _ => {}
        }
    }
    (last, end.flatten())
}

/// What Claude Code wrote instead of an answer, with why.
fn cut(v: &Value) -> Option<Cut> {
    if v["isApiErrorMessage"] != true {
        return None;
    }
    let text = v["message"]["content"][0]["text"].as_str();
    Some(Cut::Short(match v["error"].as_str().unwrap_or_default() {
        "authentication_failed" => return Some(Cut::SignedOut),
        "rate_limit" | "billing_error" => {
            let at = v["apiErrorParams"]["rate_limit_info"]["resetsAt"].as_i64();
            let until = at.and_then(|s| DateTime::from_timestamp(s, 0));
            now::stopped("quota", text, until)
        }
        "invalid_request" => now::stopped_by(text.unwrap_or_default()),
        _ => now::stopped("error", text, None),
    }))
}

fn from(v: &Value) -> Option<(String, Option<String>)> {
    if v["type"] != "assistant" || v["isSidechain"] == true {
        return None;
    }
    // What Claude Code wrote itself is from none.
    let model = v["message"]["model"]
        .as_str()
        .filter(|m| *m != "<synthetic>")?;
    Some((model.into(), v["effort"].as_str().map(String::from)))
}

fn step(b: &Value) -> Option<Step> {
    let given = |k: &str| b["input"][k].as_str();
    Some(match b["name"].as_str()? {
        "Bash" => now::command(given("command")?),
        "Edit" | "MultiEdit" | "Write" => now::file("edit", given("file_path")),
        "NotebookEdit" => now::file("edit", given("notebook_path")),
        "Read" => now::file("read", given("file_path")),
        "WebFetch" => now::page(given("url")),
        "Grep" | "Glob" => now::search(given("pattern")),
        "WebSearch" => now::search(given("query")),
        name => {
            let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
            now::step("other", Some(&format!("{server} · {tool}")))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn uses(message: &str, id: &str, name: &str, input: Value) -> Value {
        let block = json!({ "type": "tool_use", "id": id, "name": name, "input": input });
        json!({ "type": "assistant", "message": { "id": message, "content": [block] } })
    }

    fn result(id: &str) -> Value {
        let block = json!({ "type": "tool_result", "tool_use_id": id, "content": "ok" });
        json!({ "type": "user", "timestamp": "2026-12-23T01:00:00.000Z", "message": { "content": [block] } })
    }

    fn said(text: &str) -> Value {
        json!({ "type": "user", "message": { "content": text } })
    }

    fn of(lines: &[Value]) -> Option<(String, Option<String>, bool)> {
        let last = newest(lines.iter().rev().cloned()).0?;
        Some((last.step.about, last.step.text, last.ended.is_some()))
    }

    fn is(about: &str, text: &str, over: bool) -> Option<(String, Option<String>, bool)> {
        Some((about.into(), Some(text.into()), over))
    }

    #[test]
    fn the_newest_step_of_the_turn_is_what_it_is_at() {
        let bash = |m, id| uses(m, id, "Bash", json!({ "command": "pnpm test --run" }));
        let edit = |m, id| {
            uses(
                m,
                id,
                "Edit",
                json!({ "file_path": "/w/pay/AddressForm.tsx" }),
            )
        };
        let begun = [said("改一下"), edit("m1", "a")];
        assert_eq!(of(&begun), is("edit", "AddressForm.tsx", false));
        let over = [&begun[..], &[result("a")]].concat();
        assert_eq!(of(&over), is("edit", "AddressForm.tsx", true));
        let next = [&over[..], &[bash("m2", "b")]].concat();
        assert_eq!(of(&next), is("command", "pnpm test", false));
        // Its words after a step aren't one.
        let talks = json!({ "type": "assistant", "message": { "id": "m3", "content": [{ "type": "text", "text": "好" }] } });
        let after = [&next[..], &[result("b"), talks]].concat();
        assert_eq!(of(&after), is("command", "pnpm test", true));
        // The next turn begins with nothing.
        assert_eq!(of(&[&after[..], &[said("再来")]].concat()), None);
    }

    #[test]
    fn of_steps_begun_together_the_one_still_going_counts() {
        let read = |id, f| uses("m1", id, "Read", json!({ "file_path": f }));
        let lines = [
            said("看看"),
            read("a", "/w/a.rs"),
            read("b", "/w/b.rs"),
            result("b"),
        ];
        assert_eq!(of(&lines), is("read", "a.rs", false));
        assert_eq!(
            of(&[&lines[..], &[result("a")]].concat()),
            is("read", "b.rs", true)
        );
    }

    #[test]
    fn a_helpers_steps_and_its_own_bookkeeping_are_left_out() {
        let mut helper = uses("h1", "h", "Bash", json!({ "command": "ls" }));
        helper["isSidechain"] = json!(true);
        let todo = uses("m1", "t", "TodoWrite", json!({ "todos": [] }));
        assert_eq!(of(&[said("x"), todo, helper]), None);
        let tool = uses("m1", "o", "mcp__shop__refund", json!({ "order": 7 }));
        assert_eq!(of(&[said("x"), tool]), is("other", "shop · refund", false));
    }

    #[test]
    fn what_answered_last_is_told_from_helpers_and_notices() {
        let by = |model: &str, effort: Value| json!({ "type": "assistant", "effort": effort, "message": { "model": model } });
        let mut helper = by("claude-haiku-5-5", json!("low"));
        helper["isSidechain"] = json!(true);
        let lines = [
            by("claude-opus-5-6", json!("high")),
            by("claude-sonnet-5-6", Value::Null),
            helper,
            by("<synthetic>", Value::Null),
            said("x"),
        ];
        let newest = lines.iter().rev().find_map(from);
        assert_eq!(newest, Some(("claude-sonnet-5-6".into(), None)));
        let high = Some("high".to_string());
        assert_eq!(from(&lines[0]), Some(("claude-opus-5-6".into(), high)));
    }

    #[test]
    fn a_turn_that_failed_to_sign_in_waits_for_the_person() {
        let out = json!({ "type": "assistant", "isApiErrorMessage": true, "error": "authentication_failed",
                          "message": { "id": "e", "content": [{ "type": "text", "text": "Please run /login" }] } });
        let end = |lines: &[Value]| newest(lines.iter().rev().cloned()).1;
        assert_eq!(end(&[said("x"), out.clone()]), Some(Cut::SignedOut));
        assert_eq!(end(&[said("x"), out, said("y")]), None);
        assert_eq!(end(&[said("x")]), None);
    }

    #[test]
    fn a_turn_that_was_cut_short_says_why() {
        let end = |error: &str, text: &str, more: Value| {
            let v = json!({ "type": "assistant", "isApiErrorMessage": true, "error": error, "apiErrorParams": more,
                            "message": { "id": "e", "content": [{ "type": "text", "text": text }] } });
            match newest([v, said("x")].into_iter()).1 {
                Some(Cut::Short(s)) => (s.about, s.text, s.until.map(|t| t.timestamp())),
                other => panic!("{other:?}"),
            }
        };
        let is =
            |about: &str, text: &str, until| (about.to_string(), Some(text.to_string()), until);
        let limit = "You've hit your session limit · resets 2am (Asia/Shanghai)";
        let info = json!({ "rate_limit_info": { "resetsAt": 1_798_830_000 } });
        assert_eq!(
            end("rate_limit", limit, info),
            is("quota", limit, Some(1_798_830_000))
        );
        assert_eq!(
            end("rate_limit", limit, Value::Null),
            is("quota", limit, None)
        );
        let full = "Prompt is too long";
        assert_eq!(
            end("invalid_request", full, Value::Null),
            is("context", full, None)
        );
        let image = "API Error: an image in the conversation could not be processed";
        assert_eq!(
            end("invalid_request", image, Value::Null),
            is("error", image, None)
        );
        let down = "API Error: 529 Overloaded";
        assert_eq!(
            end("server_error", down, Value::Null),
            is("error", down, None)
        );
    }
}
