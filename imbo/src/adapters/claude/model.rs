//! FLOW-MODEL for Claude Code: Imbo's plugin in a window sees and changes
//! what its session runs on (`mods.ts`), and `claude -p` lists what else
//! there is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use imbo_proto::api::ModelOffer;
use serde::Deserialize;
use serde_json::Value;

use super::{SETTINGS, SessionFile, claude_bin, config_dir, default_dir, in_dir, plugin_dir};
use crate::adapters::models::{NoModel, Pick, claude_name};
use crate::adapters::mods::{self, Choice, LISTED_FOR, Ours};
use crate::adapters::{Folder, version_in};
use crate::paths::Home;

pub(super) const OURS: Ours = Ours {
    tool: imbo_proto::TOOL_CLAUDE,
    list: list_here,
    settings: || config_dir().join(SETTINGS),
    kept: &["model", "effortLevel", "modelSettings"],
};

/// The first whose plugins can do it.
const MIN_VERSION: [u32; 3] = [2, 1, 287];

/// Long enough for the plugin's helper to come after a window or the daemon
/// started.
const COMES_WITHIN: Duration = Duration::from_secs(20);

/// A model as Claude Code lists it. That it does so isn't in its public
/// docs (risk in DESIGN §28).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    /// Its short name, such as `opus`, or `default` for one of the others.
    value: String,
    resolved_model: Option<String>,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    supported_effort_levels: Vec<String>,
}

impl Row {
    fn id(&self) -> &str {
        self.resolved_model.as_deref().unwrap_or(&self.value)
    }

    fn offer(&self) -> ModelOffer {
        let about = self.description.to_lowercase();
        let extra = about.contains("usage credits") || about.contains("extra usage");
        ModelOffer {
            id: self.id().into(),
            name: claude_name(self.id()).unwrap_or_else(|| self.display_name.clone()),
            efforts: self.supported_effort_levels.clone(),
            note: extra.then(|| "credits".into()),
            ..Default::default()
        }
    }

    /// A window's settings take the short names alone.
    fn is_short(&self) -> bool {
        let name = self.value.strip_suffix("[1m]").unwrap_or(&self.value);
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase())
    }
}

/// `default` comes last: it is one of the others, and under its own name
/// when it isn't.
fn rows(listed: Value) -> Vec<Row> {
    let listed: Vec<Value> = serde_json::from_value(listed).unwrap_or_default();
    let mut rows: Vec<Row> = listed
        .into_iter()
        .filter_map(|r| serde_json::from_value(r).ok())
        .collect();
    rows.sort_by_key(|r| r.value == "default");
    rows
}

/// What a window could go on with. It may leave out that it has the long
/// context, or say so where the list doesn't.
pub(super) fn choices(listed: Value) -> Vec<Choice> {
    let choice = |r: Row| Choice {
        also: vec![match r.id().strip_suffix("[1m]") {
            Some(id) => id.into(),
            None => format!("{}[1m]", r.id()),
        }],
        offer: r.offer(),
        value: r.value,
    };
    let rows = rows(listed).into_iter().filter(Row::is_short);
    rows.map(choice).collect()
}

/// What new sessions could be opened with, by config directory.
pub(super) struct Lists(Mutex<BTreeMap<PathBuf, (Instant, Vec<Row>)>>);

impl Lists {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }
}

/// Why nobody can change a window's model from elsewhere whose plugin isn't
/// there; `None` as long as it may still come.
pub(super) fn fixed(f: &SessionFile, installed: Option<SystemTime>) -> Option<&'static str> {
    if f.entrypoint.as_deref().is_some_and(|e| e != "cli") {
        return Some("by_hand");
    }
    let version = f.version.as_deref().and_then(version_in);
    if version.is_some_and(|v| v < MIN_VERSION) {
        return Some("update");
    }
    let started = f.started_at.and_then(|ms| u64::try_from(ms).ok())?;
    let started = SystemTime::UNIX_EPOCH + Duration::from_millis(started);
    if started.elapsed().is_ok_and(|e| e < COMES_WITHIN) {
        return None;
    }
    Some(match installed.is_some_and(|at| started < at) {
        true => "reopen",
        // Plugins like this are turned off there.
        false => "by_hand",
    })
}

/// When the plugin was last put on this computer.
pub(super) fn installed() -> Option<SystemTime> {
    let file = plugin_dir(&Home::resolve()).join("plugin/hooks/register.ts");
    file.metadata().ok()?.modified().ok()
}

/// Whether the daemon only just started, and the windows' helpers are on
/// their way back to it.
pub(super) fn settling() -> bool {
    static SINCE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    SINCE.get_or_init(Instant::now).elapsed() < Duration::from_secs(10)
}

/// What a new session in `folder` could be opened with.
pub(super) async fn of_new(
    lists: &Lists,
    folder: Option<&Folder>,
) -> Result<Vec<ModelOffer>, NoModel> {
    let dir = folder.map_or_else(default_dir, |f| f.config.clone());
    let listed = {
        let map = lists.0.lock().unwrap();
        let fresh = map.get(&dir).filter(|(at, _)| at.elapsed() < LISTED_FOR);
        fresh.map(|(_, rows)| rows.clone())
    };
    let rows = match listed {
        Some(rows) => rows,
        None => {
            let from = dir.clone();
            let list = move || list(claude_bin(), &from);
            let listed = tokio::task::spawn_blocking(list).await;
            let rows = rows(listed.map_err(|e| NoModel::other(e.to_string()))??);
            let now = (Instant::now(), rows.clone());
            lists.0.lock().unwrap().insert(dir.clone(), now);
            rows
        }
    };
    let set = std::fs::read(dir.join(SETTINGS)).unwrap_or_default();
    let set: Value = serde_json::from_slice(&set).unwrap_or_default();
    Ok(rows.iter().map(|r| with_usual(r.offer(), &set)).collect())
}

/// How hard it thinks there unless told otherwise, when its person has said:
/// Claude Code keeps that with each model.
fn with_usual(mut m: ModelOffer, settings: &Value) -> ModelOffer {
    let usual = settings["modelSettings"][&m.id]["effortLevel"].as_str();
    m.effort = usual.map(String::from);
    m
}

pub(super) fn args(pick: Option<&Pick>) -> Vec<String> {
    let Some(p) = pick else { return vec![] };
    let mut args = vec!["--model".to_string(), p.model.id.clone()];
    if let Some(e) = &p.effort {
        args.extend(["--effort".into(), e.clone()]);
    }
    args
}

/// In the helper: what the window's own program has, by its sign-in and
/// environment.
fn list_here() -> Result<Value, String> {
    let own =
        crate::procs::exe(crate::procs::my_parent()).filter(|p| p.is_file() && !runs_scripts(p));
    list(own.or_else(claude_bin), &config_dir()).map_err(NoModel::said)
}

fn runs_scripts(program: &Path) -> bool {
    let name = program.file_stem().unwrap_or_default().to_string_lossy();
    matches!(&*name, "node" | "bun" | "deno")
}

fn list(claude: Option<PathBuf>, dir: &Path) -> Result<Value, NoModel> {
    let claude = claude
        .ok_or_else(|| NoModel::other("Claude Code isn't installed where Imbo can find it."))?;
    let mut cmd = Command::new(claude);
    cmd.args(["--safe-mode", "--tools", "", "--no-session-persistence"]);
    in_dir(&mut cmd, dir);
    cmd.env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT");
    mods::listed(cmd, "list_models", "models")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::adapters::models::tidy;

    fn row(value: &str, id: &str, about: &str, efforts: &[&str]) -> Value {
        json!({ "value": value, "resolvedModel": id, "displayName": "x", "description": about,
                "supportedEffortLevels": efforts })
    }

    fn listed() -> Value {
        json!([
            row("default", "claude-opus-5-6", "Use the default model", &["low", "high"]),
            row("opus", "claude-opus-5-6", "Opus 5.6 · $4/$20 per Mtok", &["low", "high"]),
            row("fable", "claude-fable-5-2", "Fable 5.2 · Draws from usage credits", &["low", "max"]),
            row("sonnet", "claude-sonnet-5", "Sonnet 5", &["low", "high"]),
            row("sonnet[1m]", "claude-sonnet-5[1m]", "Sonnet 5 for long sessions", &["low", "high"]),
            { "value": "haiku", "resolvedModel": "claude-haiku-4-5-20251001", "displayName": "Haiku", "description": "Haiku 4.5" },
            { "value": "glm-5", "displayName": "GLM 5", "description": "Custom model" },
            { "unknown": true },
        ])
    }

    #[test]
    fn each_model_is_offered_once_by_the_name_it_goes_by() {
        let offers = tidy(rows(listed()).iter().map(Row::offer).collect());
        let names: Vec<_> = offers.iter().map(|m| m.name.as_str()).collect();
        let want = [
            "Opus 5.6",
            "Fable 5.2",
            "Sonnet 5",
            "Sonnet 5 1M",
            "Haiku 4.5",
            "GLM 5",
        ];
        assert_eq!(names, want);
        let extra: Vec<_> = offers.iter().filter(|m| m.note.is_some()).collect();
        assert_eq!(extra.len(), 1);
        assert_eq!(extra[0].id, "claude-fable-5-2");
        assert_eq!(offers[0].efforts, ["low", "high"]);
        assert!(offers[4].efforts.is_empty());
        // A window's settings wouldn't take that one.
        assert!(choices(listed()).iter().all(|c| c.value != "glm-5"));
    }

    #[test]
    fn a_window_may_or_may_not_say_it_has_the_long_context() {
        let also = |value: &str| {
            let mut all = choices(listed()).into_iter();
            all.find(|c| c.value == value).unwrap().also
        };
        assert_eq!(also("sonnet[1m]"), ["claude-sonnet-5"]);
        assert_eq!(also("opus"), ["claude-opus-5-6[1m]"]);
    }

    #[test]
    fn a_window_without_the_plugin_says_why() {
        let now = SystemTime::now();
        let ago = |s| now - Duration::from_secs(s);
        let ms = |at: SystemTime| {
            let since = at.duration_since(SystemTime::UNIX_EPOCH).unwrap();
            since.as_millis() as i64
        };
        let why = |entrypoint: &str,
                   version: &str,
                   started: SystemTime,
                   put: Option<SystemTime>| {
            let f =
                json!({ "entrypoint": entrypoint, "version": version, "startedAt": ms(started) });
            fixed(&serde_json::from_value(f).unwrap(), put)
        };
        let (opened, put) = (ago(600), Some(ago(60)));
        assert_eq!(why("cli", "2.1.354", opened, put), Some("reopen"));
        assert_eq!(why("cli", "2.1.286", opened, put), Some("update"));
        assert_eq!(
            why("claude-desktop", "2.1.354", opened, put),
            Some("by_hand")
        );
        // Plugins like this are off there.
        assert_eq!(why("cli", "2.1.354", ago(40), put), Some("by_hand"));
        assert_eq!(why("cli", "2.1.354", opened, None), Some("by_hand"));
        // It may still come.
        assert_eq!(why("cli", "2.1.354", ago(3), put), None);
    }

    #[test]
    fn a_new_session_thinks_as_hard_as_its_person_set_for_the_model() {
        let set = json!({ "modelSettings": { "claude-opus-5-6": { "effortLevel": "high" } } });
        let offers: Vec<_> = rows(listed())
            .iter()
            .map(|r| with_usual(r.offer(), &set))
            .collect();
        assert_eq!(offers[0].effort.as_deref(), Some("high"));
        assert_eq!(offers[1].effort, None);
        let pick = |effort: Option<&str>| Pick {
            model: offers[0].clone(),
            effort: effort.map(String::from),
        };
        assert_eq!(args(Some(&pick(None))), ["--model", "claude-opus-5-6"]);
        let both = ["--model", "claude-opus-5-6", "--effort", "low"];
        assert_eq!(args(Some(&pick(Some("low")))), both);
        assert!(args(None).is_empty());
    }
}
