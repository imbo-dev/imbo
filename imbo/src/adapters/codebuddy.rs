//! CodeBuddy Code: a session takes its messages on the MCP connection it
//! already has, as `notifications/claude/channel` events, so the listener is
//! the session's own `imbo mcp` process (see `mcp::push`). CodeBuddy writes
//! the session each of its processes started with into
//! `~/.codebuddy/sessions/<pid>.json` and leaves that alone when the window
//! moves to another one: `/clear` shows in the SessionStart hook, `/resume`
//! only in the next prompt or tool call.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value, json};

use super::{
    Adapter, Change, Connected, Found, Install, More, Paste, PastedImage, Registration, allow_rule,
    drop_empty, edit_json, hook_command, object, on_path, read_json, remember, remembered_all, run,
    server_env, set_hook,
};
use crate::paths::{Home, exe, user_home};

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [2, 191, 3];
/// Lets Imbo's tools run without asking each time.
const RULE: &str = "mcp__imbo";
const EVENTS: [&str; 2] = ["SessionStart", "UserPromptSubmit"];
/// How much of the waiting messages one prompt takes along.
const CONTEXT_LIMIT: usize = 8000;

pub static CODEBUDDY: CodeBuddy = CodeBuddy;

pub struct CodeBuddy;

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
            pid: std::os::unix::process::parent_id(),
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

    /// A message the agent was told of and didn't fetch goes along with the
    /// next prompt.
    fn hook<'a>(&'a self, event: &'a str, input: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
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
        ]
    }

    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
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
        Ok(Connected {
            detail: "MCP server imbo + session and prompt hooks; restart running sessions to load them",
            warning: None,
        })
    }

    fn disconnect(&self, home: &Home, _bin: Option<&Path>) {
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
            Ok(())
        });
    }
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
