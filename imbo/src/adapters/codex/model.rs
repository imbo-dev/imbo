//! FLOW-MODEL for Codex: its app-server lists the models, and tells and
//! changes what a loaded thread goes on with, which its window follows.

use std::path::Path;

use imbo_proto::api::{Model, ModelOffer};
use serde_json::{Value, json};

use super::{NO_RECORD, Rpc, TOO_OLD, record, tail};
use crate::adapters::Folder;
use crate::adapters::models::{NoModel, Pick};

/// What a thread from `thread/read` goes on with. Codex tells since 0.156.0.
pub(super) fn on(thread: &Value) -> Model {
    let text = |k: &str| thread[k].as_str().map(String::from);
    named(Model {
        id: text("model"),
        effort: text("reasoningEffort"),
        fixed: thread["model"].is_null().then(|| "update".into()),
        ..Default::default()
    })
}

/// What a thread without the app-server ran its last turn on: only what has
/// it open can change that.
pub(super) fn ran_on(home: &Path, thread: &str) -> Option<Model> {
    let mut file = std::fs::File::open(record(home, thread)?).ok()?;
    let size = file.metadata().ok()?.len();
    let tail = tail(&mut file, size);
    let turns = tail.lines().rev().filter(|l| l.contains("turn_context"));
    let mut turns = turns.filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let turn = turns.find(|v| v["type"] == "turn_context")?;
    let text = |k: &str| turn["payload"][k].as_str().map(String::from);
    Some(by_hand(named(Model {
        id: Some(text("model")?),
        effort: text("effort"),
        ..Default::default()
    })))
}

pub(super) fn by_hand(m: Model) -> Model {
    let fixed = Some("by_hand".into());
    Model { fixed, ..m }
}

fn named(mut m: Model) -> Model {
    m.name = m.id.as_deref().and_then(shown);
    m
}

/// `gpt-6.3-astra`, or `GPT-6.3-Astra` as it is listed, the way Codex shows
/// it: `GPT-6.3 Astra`. `None` for anything else.
fn shown(model: &str) -> Option<String> {
    let (gpt, rest) = model.split_once('-')?;
    let parts = rest.split('-').map(|p| {
        let (first, more) = p.split_at(p.chars().next().map_or(0, char::len_utf8));
        first.to_uppercase() + more
    });
    let name = || format!("GPT-{}", parts.collect::<Vec<_>>().join(" "));
    gpt.eq_ignore_ascii_case("gpt").then(name)
}

/// What a loaded thread goes on with, and whether it is at a turn: that one
/// ends on what it began with.
pub(super) async fn read(rpc: &mut Rpc, thread: &str) -> Result<(Model, bool), NoModel> {
    let r = rpc.call("thread/read", json!({ "threadId": thread })).await;
    let t = r.map_err(why)?["thread"].take();
    Ok((on(&t), t["status"]["type"] == "active"))
}

pub(super) async fn set(
    rpc: &mut Rpc,
    thread: &str,
    pick: &Pick,
) -> Result<(Model, bool), NoModel> {
    let to = json!({ "threadId": thread, "model": pick.model.id, "effort": pick.effort });
    let r = rpc.call("thread/settings/update", to).await;
    r.map_err(why)?;
    read(rpc, thread).await
}

pub(super) async fn offers(rpc: &mut Rpc) -> Result<Vec<ModelOffer>, NoModel> {
    let r = rpc.call("model/list", json!({ "includeHidden": false }));
    let r = r.await.map_err(why)?;
    let listed = r["data"].as_array().into_iter().flatten();
    Ok(listed.map(offer).collect())
}

fn offer(m: &Value) -> ModelOffer {
    let text = |v: &Value| v.as_str().map(String::from);
    let name = text(&m["displayName"]).unwrap_or_default();
    let efforts = m["supportedReasoningEfforts"].as_array();
    let efforts = efforts.into_iter().flatten();
    ModelOffer {
        id: text(&m["model"]).unwrap_or_default(),
        name: shown(&name).unwrap_or(name),
        efforts: efforts
            .filter_map(|e| text(&e["reasoningEffort"]))
            .collect(),
        effort: text(&m["defaultReasoningEffort"]),
        ..Default::default()
    }
}

/// What a new thread could begin with. How hard it thinks there, unless told
/// otherwise, is for the settings to say, whichever the model.
pub(super) async fn for_new(
    rpc: &mut Rpc,
    folder: Option<&Folder>,
) -> Result<Vec<ModelOffer>, NoModel> {
    let mut listed = offers(rpc).await?;
    let at = json!({ "cwd": folder.map(|f| &f.path) });
    let set = rpc.call("config/read", at).await.unwrap_or_default();
    if let Some(usual) = set["config"]["model_reasoning_effort"].as_str() {
        let takes = listed.iter_mut();
        takes
            .filter(|m| m.efforts.iter().any(|e| e == usual))
            .for_each(|m| m.effort = Some(usual.into()));
    }
    Ok(listed)
}

/// For `codex`.
pub(super) fn args(pick: Option<&Pick>) -> Vec<String> {
    let Some(p) = pick else { return vec![] };
    let mut args = vec!["-m".to_string(), p.model.id.clone()];
    if let Some(e) = &p.effort {
        args.extend(["-c".into(), format!("model_reasoning_effort={e}")]);
    }
    args
}

/// For `thread/start`.
pub(super) fn start(folder: &Path, pick: Option<&Pick>) -> Value {
    let mut start = json!({ "cwd": folder });
    if let Some(p) = pick {
        start["model"] = json!(p.model.id);
        if let Some(e) = &p.effort {
            start["config"] = json!({ "model_reasoning_effort": e });
        }
    }
    start
}

pub(super) fn why(e: String) -> NoModel {
    if e.contains("thread not found") || e.contains(NO_RECORD) {
        NoModel("closed", None)
    } else if e == TOO_OLD {
        NoModel("update", None)
    } else if e.ends_with("timed out") {
        NoModel("silent", None)
    } else {
        NoModel::other(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_thread_goes_on_with() {
        let of = |v: Value| {
            let m = on(&v);
            (m.name, m.effort, m.fixed)
        };
        let some = |s: &str| Some(s.to_string());
        let new = json!({ "model": "gpt-6.3-astra", "reasoningEffort": "high" });
        assert_eq!(of(new), (some("GPT-6.3 Astra"), some("high"), None));
        // A provider of the person's own.
        let own = json!({ "model": "qwen/qwen4-coder", "reasoningEffort": null });
        assert_eq!(of(own), (None, None, None));
        // Whichever way Codex lists it.
        for listed in ["GPT-6.1-Terra", "GPT-6.1 Terra", "gpt-6.1-terra"] {
            assert_eq!(shown(listed).as_deref(), Some("GPT-6.1 Terra"));
        }
        assert_eq!(shown("GPT-5.5").as_deref(), Some("GPT-5.5"));
        assert_eq!(shown("Daybreak Blue"), None);
        // Before 0.156.0.
        assert_eq!(of(json!({ "id": "t" })), (None, None, some("update")));
    }

    #[test]
    fn a_record_says_what_the_last_turn_ran_on() {
        let home = std::env::temp_dir().join(format!("imbo-cx-{}", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::now_v7().to_string();
        let day = chrono::Utc::now().format("sessions/%Y/%m/%d").to_string();
        let dir = home.join(day);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(ran_on(&home, &id), None);
        let turn = |model: &str, effort: Value| json!({ "type": "turn_context", "payload": { "cwd": "/w", "model": model, "effort": effort } });
        // Someone may write about these lines too.
        let said =
            json!({ "type": "response_item", "payload": { "text": "\"turn_context\" gpt-1" } });
        let lines = [
            turn("gpt-6-sol", json!("low")),
            turn("gpt-6.2-sol", json!("max")),
            said,
        ];
        let text = lines.map(|l| l.to_string()).join("\n");
        std::fs::write(dir.join(format!("rollout-x-{id}.jsonl")), text).unwrap();
        let m = ran_on(&home, &id).unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(m.name.as_deref(), Some("GPT-6.2 Sol"));
        assert_eq!(m.effort.as_deref(), Some("max"));
        assert_eq!(m.fixed.as_deref(), Some("by_hand"));
    }

    #[test]
    fn a_new_thread_begins_with_what_was_picked() {
        let listed = json!({
            "model": "gpt-6-luna", "displayName": "GPT-6-Luna", "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": [{ "reasoningEffort": "low", "description": "Fast" }, { "reasoningEffort": "medium" }],
        });
        let model = offer(&listed);
        assert_eq!(model.efforts, ["low", "medium"]);
        assert_eq!(model.effort.as_deref(), Some("medium"));
        let effort = Some("low".to_string());
        let pick = Pick { model, effort };
        let folder = Path::new("/w");
        let all = ["-m", "gpt-6-luna", "-c", "model_reasoning_effort=low"];
        assert_eq!(args(Some(&pick)), all);
        let want = json!({ "cwd": "/w", "model": "gpt-6-luna", "config": { "model_reasoning_effort": "low" } });
        assert_eq!(start(folder, Some(&pick)), want);
        let pick = Pick {
            effort: None,
            ..pick
        };
        assert_eq!(args(Some(&pick)), all[..2]);
        assert_eq!(start(folder, None), json!({ "cwd": "/w" }));
        assert!(args(None).is_empty());
    }
}
