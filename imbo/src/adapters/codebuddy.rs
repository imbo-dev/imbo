//! CodeBuddy Code: a session takes its messages on the MCP connection it
//! already has, as `notifications/claude/channel` events, so the listener is
//! the session's own `imbo mcp` process (see `mcp::push`). CodeBuddy writes
//! the session each of its processes started with into
//! `~/.codebuddy/sessions/<pid>.json` and leaves that alone when the window
//! moves to another one: `/clear` shows in the SessionStart hook, `/resume`
//! only in the next prompt or tool call.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::{MessageView, Model, ModelOffer};
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value, json};

use super::models::{NoModel, Pick};
use super::mods::{self, Mods, marketplace_name};
use super::{
    Adapter, Change, Connected, Found, Install, More, Paste, PastedImage, Registration, allow_rule,
    drop_empty, edit_json, hook_command, object, on_path, read_json, remember, remembered_all, run,
    run_in, server_env, set_hook,
};
use crate::paths::{Home, exe, user_home};

mod model;

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [2, 191, 3];
/// Lets Imbo's tools run without asking each time.
const RULE: &str = "mcp__imbo";
const EVENTS: [&str; 2] = ["SessionStart", "UserPromptSubmit"];
/// How much of the waiting messages one prompt takes along.
const CONTEXT_LIMIT: usize = 8000;

pub static CODEBUDDY: CodeBuddy = CodeBuddy {
    mods: Mods::new(model::choices),
};

pub struct CodeBuddy {
    mods: Mods,
}

impl Adapter for CodeBuddy {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_CODEBUDDY
    }

    fn name(&self) -> &'static str {
        "CodeBuddy Code"
    }

    /// Every tool call says which session it comes from; the MCP process
    /// itself has to look up what the CodeBuddy process above it has open.
    fn session(&self, meta: &[&Map<String, Value>]) -> Option<String> {
        if let Some(session_id) = meta.iter().find_map(|m| calling(m)) {
            return Some(session_id);
        }
        let mine = crate::procs::ancestors();
        open_sessions()
            .into_iter()
            .find(|(_, pid)| mine.contains(pid))
            .map(|(session_id, _)| session_id)
    }

    /// At initialize CodeBuddy sends the name Imbo's server has in its
    /// config, not its own, so `IMBO_HOST` is what says who the host is.
    fn mcp_client(&self) -> Option<&'static str> {
        None
    }

    /// CodeBuddy sets nothing for the commands it runs; what tells is a
    /// registered CodeBuddy process above, even one whose session doesn't
    /// exist yet (RULE-005).
    fn marked(&self) -> bool {
        let mine = crate::procs::ancestors();
        processes().iter().any(|(_, pid)| mine.contains(pid))
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[]
    }

    /// The MCP process is a child of the CodeBuddy process.
    fn announce_call(&self, session_id: &str) -> Option<Registration> {
        Some(Registration {
            session_id: session_id.into(),
            messaging_socket: None,
            messaging_token: None,
            pid: crate::procs::my_parent(),
            config_dir: None,
        })
    }

    fn register(&self, r: Registration) -> Option<Found> {
        remember(self.id(), r.pid, &r.session_id);
        Some(found(&r.session_id, r.pid))
    }

    fn adopt(&self, session_id: &str) -> Option<Found> {
        open_sessions()
            .into_iter()
            .find(|(id, _)| id == session_id)
            .map(|(id, pid)| found(&id, pid))
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// The session each running CodeBuddy process has open; one that ended
    /// takes its entry with it.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        let list = open_sessions()
            .into_iter()
            .map(|(id, pid)| found(&id, pid))
            .collect();
        Box::pin(std::future::ready(Ok(list)))
    }

    fn channel(&self, session_id: &str) -> &'static str {
        super::listen_channel(self.id(), session_id)
    }

    fn listens(&self) -> bool {
        true
    }

    /// The listener is the session's MCP process, which waits again by
    /// itself: a message never needs one started.
    fn channel_push(&self) -> bool {
        true
    }

    /// `None` for a window that was open before the plugin was.
    fn model(&self, session_id: &str) -> Option<Model> {
        let pid = window(session_id).filter(|p| self.mods.attended(*p))?;
        let mut m = self.mods.model(pid)?;
        // One of its person's own that nobody has listed yet.
        let own =
            m.id.as_deref()
                .and_then(|id| id.strip_prefix("custom-local:"));
        m.name = m.name.or(own.map(String::from));
        Some(m)
    }

    fn models<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let pid = window(session_id).ok_or(NoModel("closed", None))?;
            self.mods.models(pid).await
        })
    }

    fn set_model<'a>(
        &'a self,
        session_id: &'a str,
        pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(async move {
            let pid = window(session_id).ok_or(NoModel("closed", None))?;
            self.mods.set(pid, pick).await
        })
    }

    fn mods(&self) -> Option<&Mods> {
        Some(&self.mods)
    }

    /// A message the agent was told of and didn't fetch goes along with the
    /// next prompt.
    fn hook<'a>(&'a self, event: &'a str, input: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if mods::EVENTS.contains(&event) {
                return mods::hook(&model::OURS, event, input).await;
            }
            let session_id = input["session_id"].as_str().filter(|s| !s.is_empty())?;
            super::hook_register(self.id(), session_id, super::tool_process()?).await;
            if event != "UserPromptSubmit" {
                return None;
            }
            let ctx = super::hook_context(self.id(), session_id, CONTEXT_LIMIT).await?;
            let out = json!({ "hookSpecificOutput": {
                "hookEventName": event, "additionalContext": ctx } });
            Some(out.to_string())
        })
    }

    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        self.adopt(session_id).map(|_| ()).ok_or("session-offline")
    }

    fn deliver<'a>(
        &'a self,
        _session_id: &'a str,
        _m: &'a MessageView,
        _files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(std::future::ready(Err(
            "CodeBuddy sessions take messages on their MCP connection".into(),
        )))
    }

    fn paste(&self) -> Paste {
        Paste::Path(
            " To send an image the user pasted, put the path CodeBuddy shows for it in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("CodeBuddy sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("codebuddy") else {
            return Install::Missing;
        };
        let text = run(&bin, &["--version"]).unwrap_or_default();
        match version(&text) {
            None => Install::Missing,
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            Some(v) => Install::Unsupported(format!(
                "CodeBuddy Code {} is too old; Imbo works with {} or later",
                dotted(v),
                dotted(MIN_VERSION)
            )),
        }
    }

    /// Its other command, `cbc`, could be anyone's.
    fn processes(&self) -> &'static [&'static str] {
        &[
            "codebuddy",
            "codebuddy-code",
            "/@tencent-ai/codebuddy-code/",
        ]
    }

    fn more(&self, _home: &Home) -> Option<More> {
        (!allowed()).then(|| More {
            question: format!(
                "Let CodeBuddy Code run Imbo's tools without asking you each time? Your agent can then send and read messages on its own. It adds {RULE} to permissions.allow, which covers any MCP server named imbo and nothing else"
            ),
            change: (settings_file(), format!("permissions.allow: {RULE}")),
            optional: false,
            unset: "",
        })
    }

    fn changes(&self) -> Vec<Change> {
        vec![
            (mcp_file(), "mcpServers.imbo".into()),
            (
                settings_file(),
                format!("{RULE} in permissions.allow, SessionStart and UserPromptSubmit hooks"),
            ),
            (dir().join("plugins"), "plugin imbo".into()),
        ]
    }

    fn connect(&self, home: &Home, bin: &Path) -> Result<Connected, String> {
        let server = json!({
            "command": exe().to_string_lossy(),
            "args": ["mcp"],
            "env": server_env(home, self.id()),
        });
        edit_json(&mcp_file(), "mcpServers.imbo", |root| {
            object(root, "mcpServers")?.insert("imbo".into(), server);
            Ok(())
        })?;
        edit_json(
            &settings_file(),
            &format!("{RULE} in permissions.allow"),
            |root| {
                allow_rule(root, RULE, true)?;
                let hooks = object(root, "hooks")?;
                for event in EVENTS {
                    let command = hook_command(home, &format!("hook {} {event}", self.id()));
                    set_hook(hooks, event, home, self.id(), Some(&command))?;
                }
                Ok(())
            },
        )?;
        // Messages do without it.
        let warning = add_plugin(home, bin).err().map(|e| {
            format!(
                "Couldn't add its plugin ({e}): Imbo won't show or change what its sessions run on"
            )
        });
        Ok(Connected {
            detail: "MCP server imbo + session and prompt hooks + plugin; restart running sessions to load them",
            warning,
        })
    }

    fn disconnect(&self, home: &Home, bin: Option<&Path>) {
        let plugin = format!("imbo@{}", marketplace_name(home));
        if let Some(bin) = bin {
            let _ = with_plugins(bin, &["uninstall", &plugin]);
            let _ = with_plugins(bin, &["marketplace", "remove", &marketplace_name(home)]);
        }
        let _ = std::fs::remove_dir_all(plugin_dir(home));
        let _ = edit_json(&mcp_file(), "", |root| {
            if let Some(Value::Object(servers)) = root.get_mut("mcpServers") {
                servers.remove("imbo");
                drop_empty(root, "mcpServers");
            }
            Ok(())
        });
        let _ = edit_json(&settings_file(), "", |root| {
            allow_rule(root, RULE, false)?;
            if let Some(Value::Object(permissions)) = root.get_mut("permissions") {
                drop_empty(permissions, "allow");
                drop_empty(root, "permissions");
            }
            if let Some(Value::Object(hooks)) = root.get_mut("hooks") {
                for event in EVENTS {
                    set_hook(hooks, event, home, self.id(), None)?;
                }
                drop_empty(root, "hooks");
            }
            if let Some(Value::Object(plugins)) = root.get_mut("enabledPlugins") {
                plugins.remove(&plugin);
                drop_empty(root, "enabledPlugins");
            }
            Ok(())
        });
    }
}

/// Installs the plugin that sees and changes what a window runs on.
fn add_plugin(home: &Home, codebuddy: &Path) -> Result<(), String> {
    let from = plugin_dir(home);
    mods::marketplace(home, &from, |root| {
        mods::manifest(root)?;
        std::fs::write(
            root.join("hooks/hooks.json"),
            r#"{ "modules": ["./register.ts"] }"#,
        )?;
        let module = mods::module(home, imbo_proto::TOOL_CODEBUDDY);
        Ok(std::fs::write(root.join("hooks/register.ts"), module)?)
    })
    .map_err(|e| e.to_string())?;
    let market = marketplace_name(home);
    let _ = with_plugins(codebuddy, &["marketplace", "remove", &market]);
    with_plugins(codebuddy, &["marketplace", "add", &from.to_string_lossy()])?;
    // It keeps what it has of a version, which may call an `imbo` that has
    // moved since.
    let _ = std::fs::remove_dir_all(cached(home));
    with_plugins(codebuddy, &["install", &format!("imbo@{market}")])
}

fn with_plugins(codebuddy: &Path, args: &[&str]) -> Result<(), String> {
    let args = [&["plugin"], args].concat();
    let set = |cmd: &mut Command| {
        cmd.env("DISABLE_AUTOUPDATER", "1");
    };
    run_in(codebuddy, &args, set).map(|_| ())
}

/// Where `imbo setup` keeps the plugin it has CodeBuddy install.
fn plugin_dir(home: &Home) -> PathBuf {
    home.dir.join("codebuddy-plugin")
}

/// Where CodeBuddy keeps the plugin.
fn cached(home: &Home) -> PathBuf {
    dir().join("plugins/cache").join(marketplace_name(home))
}

/// Whether the settings let Imbo's tools run without asking.
fn allowed() -> bool {
    read_json(&settings_file()).is_ok_and(|v| {
        v["permissions"]["allow"]
            .as_array()
            .is_some_and(|rules| rules.iter().any(|r| r == RULE))
    })
}

/// The session each live CodeBuddy process has open, with that process: as
/// its hooks or tool calls last reported it, otherwise the one it started
/// with.
fn open_sessions() -> Vec<(String, u32)> {
    let reported = remembered_all(imbo_proto::TOOL_CODEBUDDY);
    processes()
        .into_iter()
        .filter_map(|(first, pid)| {
            let now = reported.iter().find(|(p, _)| *p == pid);
            let session_id = match now {
                Some((_, now)) => now.clone(),
                None => started(&first).then_some(first)?,
            };
            Some((session_id, pid))
        })
        .collect()
}

/// The process that has a session open.
fn window(session_id: &str) -> Option<u32> {
    let mut all = open_sessions().into_iter();
    all.find(|(id, _)| id == session_id).map(|(_, pid)| pid)
}

/// What each live CodeBuddy process registered: a session, or a placeholder
/// (see `started`).
fn processes() -> Vec<(String, u32)> {
    let Ok(entries) = std::fs::read_dir(dir().join("sessions")) else {
        return vec![];
    };
    entries
        .filter_map(|e| {
            let v = read_json(&e.ok()?.path()).ok()?;
            let pid = v["pid"].as_u64()? as u32;
            crate::procs::alive(pid).then(|| Some((v["sessionId"].as_str()?.to_string(), pid)))?
        })
        .collect()
}

/// The session a tool call comes from. A sub-agent has a conversation of its
/// own, which nobody can write to; `baggage` names the session it works for.
fn calling(meta: &Map<String, Value>) -> Option<String> {
    let text = |key: &str| meta.get(key).and_then(Value::as_str);
    let session = text("baggage")
        .unwrap_or_default()
        .split(',')
        .find_map(|kv| kv.trim().strip_prefix("codebuddy.session_id="));
    session
        .or_else(|| text("workbuddy.ai/conversationId"))
        .map(str::to_string)
}

/// Whether an entry holds a session at all: a process that just started is
/// down as `interactive-<pid>` until its session exists.
fn started(session_id: &str) -> bool {
    !["interactive-", "bg-", "daemon-"]
        .iter()
        .any(|kind| session_id.starts_with(kind))
}

fn found(session_id: &str, pid: u32) -> Found {
    Found {
        session_id: session_id.into(),
        title: String::new(),
        online: true,
        folder: crate::procs::cwd(pid),
    }
}

fn dir() -> PathBuf {
    user_home().join(".codebuddy")
}

fn mcp_file() -> PathBuf {
    dir().join(".mcp.json")
}

fn settings_file() -> PathBuf {
    dir().join("settings.json")
}

/// From `2.191.3`.
fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.trim().split('.').map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

fn dotted(v: [u32; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version() {
        assert_eq!(version("2.191.3\n"), Some([2, 191, 3]));
        assert_eq!(version("codebuddy"), None);
        assert!(version("2.190.0").unwrap() < MIN_VERSION);
    }

    #[test]
    fn a_sub_agent_calls_as_the_session_it_works_for() {
        let meta = json!({
            "workbuddy.ai/conversationId": "sub",
            "baggage": "codebuddy.session_id=main,workbuddy.client_platform=pc",
        });
        assert_eq!(calling(meta.as_object().unwrap()).as_deref(), Some("main"));
        let meta = json!({ "workbuddy.ai/conversationId": "main" });
        assert_eq!(calling(meta.as_object().unwrap()).as_deref(), Some("main"));
        assert_eq!(calling(&Map::new()), None);
    }

    #[test]
    fn a_process_without_a_session_yet_is_not_one() {
        assert!(!started("interactive-4912"));
        assert!(!started("bg-77"));
        assert!(started("01a29e3f-a590-7d02-bb2c-8fdba2b0c76f"));
    }
}
