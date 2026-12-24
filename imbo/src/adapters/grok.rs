//! Grok Build (`grok`, also installed as `agent`, `gork` and `agent-host`,
//! and as `cursor-agent` when that name is free): the agent runs `imbo wait`
//! as a background command and it waits for the session's messages; when one
//! comes it exits, and Grok starts a turn of its own accord (FLOW-LISTEN).
//! The stop hook asks for that listener whenever none is running. Grok reads
//! one hook file per source, so Imbo keeps its hooks in a file of its own
//! instead of sharing the user's.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value, json};

use super::{
    Adapter, Change, Connected, Found, Install, Paste, PastedImage, Registration, drop_key, env,
    hook_command, our_hook, read_json, remember, remembered, remembered_all, server_env, set_key,
    write_json, write_text,
};
use crate::paths::{Home, exe, user_home};

/// The oldest version Imbo was tried with. The unified package says
/// `grok 2.0.25 (public 1.0.116)`, the plain one `grok 1.0.116`.
const MIN_VERSION: [u32; 3] = [1, 0, 116];
/// Seconds Grok lets a hook run.
const HOOK_TIMEOUT: u64 = 10;
/// How much of the waiting messages the stop hook hands over at once.
const CONTEXT_LIMIT: usize = 8000;
/// Lets Imbo's tools run without asking.
const RULE: &str = "MCPTool(imbo__*)";
/// The names the installer links, any of which could be another program.
const NAMES: [&str; 5] = ["grok", "agent", "gork", "cursor-agent", "agent-host"];

pub static GROK: Grok = Grok;

pub struct Grok;

impl Adapter for Grok {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_GROK
    }

    fn name(&self) -> &'static str {
        "Grok Build"
    }

    /// Grok puts the session in the environment of the commands it runs. The
    /// unified package clears that of the MCP server, whose session is the
    /// one the hooks reported for a process above it.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        env("GROK_SESSION_ID").or_else(|| {
            crate::procs::ancestors()
                .into_iter()
                .find_map(|pid| remembered(self.id(), pid))
        })
    }

    fn mcp_client(&self) -> Option<&'static str> {
        None
    }

    /// The unified package says `Cursor` at initialize, the name of the CLI
    /// it grew out of.
    fn owns_mcp(&self, client: &str) -> bool {
        client == "Cursor"
    }

    /// Grok calls MCP tools as `imbo__<tool>`, so Imbo's names stay bare.
    fn tool_prefix(&self) -> &'static str {
        ""
    }

    fn marked(&self) -> bool {
        env("GROK_AGENT").as_deref() == Some("1") || env("GROK_SESSION_ID").is_some()
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &["GROK_SESSION_ID", "GROK_WORKSPACE_ROOT", "GROK_AGENT"]
    }

    /// The MCP process is a child of the Grok process.
    fn announce_call(&self, session_id: &str) -> Option<Registration> {
        Some(Registration {
            session_id: session_id.into(),
            messaging_socket: None,
            messaging_token: None,
            pid: unsafe { libc::getppid() } as u32,
            config_dir: None,
        })
    }

    fn register(&self, r: Registration) -> Option<Found> {
        remember(self.id(), r.pid, &r.session_id);
        Some(found(&r.session_id, r.pid))
    }

    fn adopt(&self, session_id: &str) -> Option<Found> {
        remembered_all(self.id())
            .into_iter()
            .find(|(_, s)| s == session_id)
            .map(|(pid, s)| found(&s, pid))
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// The session each running Grok process has open, as its hooks last
    /// reported it.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        let list = remembered_all(self.id())
            .into_iter()
            .map(|(pid, id)| found(&id, pid))
            .collect();
        Box::pin(std::future::ready(Ok(list)))
    }

    fn channel(&self, session_id: &str) -> &'static str {
        super::listen_channel(self.id(), session_id)
    }

    fn listens(&self) -> bool {
        true
    }

    /// The Grok process above `imbo wait`, and the session its hooks last
    /// reported.
    fn wait_target(&self) -> Option<(String, Option<u32>)> {
        let pid = super::tool_process();
        match (env("GROK_SESSION_ID"), pid) {
            (Some(session_id), pid) => Some((session_id, pid)),
            (None, Some(pid)) => Some((remembered(self.id(), pid)?, Some(pid))),
            (None, None) => None,
        }
    }

    fn hook<'a>(&'a self, event: &'a str, input: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let session = input["sessionId"].as_str().filter(|s| !s.is_empty());
            let (Some(session_id), Some(pid)) = (session, super::tool_process()) else {
                return None;
            };
            match event {
                "stop" => {
                    // Grok's background-command notice doesn't carry what the
                    // listener printed, so the messages go in here; the
                    // listener is what wakes an idle session in the first
                    // place.
                    let again = input["stopHookActive"].as_bool() == Some(true);
                    let reason =
                        match super::hook_context(self.id(), session_id, CONTEXT_LIMIT).await {
                            Some(messages) => messages,
                            None if super::needs_listener(self.id(), session_id, again).await => {
                                rearm()
                            }
                            None => return None,
                        };
                    Some(json!({ "decision": "block", "reason": reason }).to_string())
                }
                "session-start" => {
                    super::hook_register(self.id(), session_id, pid).await;
                    None
                }
                "session-end" => {
                    super::forget(self.id(), pid, session_id);
                    None
                }
                _ => None,
            }
        })
    }

    fn deliver<'a>(
        &'a self,
        _session_id: &'a str,
        _m: &'a MessageView,
        _files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(std::future::ready(Err(
            "Grok sessions get messages through their listener".into(),
        )))
    }

    fn paste(&self) -> Paste {
        Paste::Path(" To send an image the user pasted, put the path Grok shows for it in files.")
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Grok sessions send pasted images by path, in files.".into())
    }

    /// The installer links several names, and `agent` or `cursor-agent`
    /// could be another program, so Imbo asks each one what it is.
    fn find(&self) -> Install {
        let own = user_home().join(".grok/bin/grok");
        let found = NAMES
            .iter()
            .filter_map(|n| crate::paths::which(n))
            .chain(own.is_file().then_some(own))
            .filter_map(|p| {
                version(&super::run(&p, &["--version"]).unwrap_or_default()).map(|v| (p, v))
            });
        let mut old = None;
        for (path, v) in found {
            if v >= MIN_VERSION {
                return Install::Found(path);
            }
            old = Some(v);
        }
        match old {
            Some(v) => Install::Unsupported(format!(
                "Grok Build {} is too old; Imbo works with {} or later",
                dotted(v),
                dotted(MIN_VERSION)
            )),
            None => Install::Missing,
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["grok", "gork", "agent-host", "/.grok/"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![
            (
                config_file(),
                format!("mcp_servers.imbo, {RULE} and the listener command in permission.allow"),
            ),
            (
                hooks_file(),
                "SessionStart, SessionEnd and Stop hooks".into(),
            ),
        ]
    }

    /// Grok reads these when a session starts.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let hook = |event: &str| {
            let command = hook_command(home, &format!("hook {} {event}", self.id()));
            json!({ "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT }] })
        };
        write_json(
            &hooks_file(),
            &json!({ "hooks": {
                "SessionStart": [hook("session-start")],
                "SessionEnd": [hook("session-end")],
                "Stop": [hook("stop")],
            } }),
        )?;
        let text = std::fs::read_to_string(config_file()).unwrap_or_default();
        let text = server(&text, home, self.id());
        let mut allow = allowed(&text);
        for rule in [RULE.to_string(), wait_rule(home)] {
            if !allow.contains(&rule) {
                allow.push(rule);
            }
        }
        let (text, _) = set_key(&text, "permission", "allow", &list(&allow));
        write_text(&config_file(), &text)?;
        Ok(Connected {
            detail: "MCP server imbo + hooks; restart running Grok sessions to load them",
            warning: None,
        })
    }

    fn disconnect(&self, home: &Home, _bin: Option<&Path>) {
        if let Ok(Value::Object(mut root)) = read_json(&hooks_file())
            && let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut)
        {
            hooks.retain(|_, v| !ours(v, home));
            let left = hooks.is_empty();
            let _ = if left {
                std::fs::remove_file(hooks_file()).map_err(|e| e.to_string())
            } else {
                write_json(&hooks_file(), &Value::Object(root))
            };
        }
        let was = std::fs::read_to_string(config_file()).unwrap_or_default();
        let text = drop_key(&was, "mcp_servers.imbo", "command");
        let text = drop_key(&text, "mcp_servers.imbo", "args");
        let text = drop_key(&text, "mcp_servers.imbo", "env");
        let ours = [RULE.to_string(), wait_rule(home)];
        let left: Vec<String> = allowed(&text)
            .into_iter()
            .filter(|r| !ours.contains(r))
            .collect();
        let text = if left.is_empty() {
            drop_key(&text, "permission", "allow")
        } else {
            set_key(&text, "permission", "allow", &list(&left)).0
        };
        // Not a file of a tool that isn't there.
        if text != was {
            let _ = write_text(&config_file(), &text);
        }
    }
}

/// Write `[mcp_servers.imbo]`, the server Grok starts for Imbo's tools.
fn server(config: &str, home: &Home, tool: &str) -> String {
    let env = server_env(home, tool)
        .iter()
        .map(|(k, v)| format!("{k} = {v}"))
        .collect::<Vec<_>>()
        .join(", ");
    let command = format!("{:?}", exe().to_string_lossy());
    let (text, _) = set_key(config, "mcp_servers.imbo", "command", &command);
    let (text, _) = set_key(&text, "mcp_servers.imbo", "args", "[\"mcp\"]");
    set_key(&text, "mcp_servers.imbo", "env", &format!("{{ {env} }}")).0
}

/// The stop hook's request when no listener waits (API-LOCAL-011).
fn rearm() -> String {
    format!(
        "Imbo's message listener isn't running. Call run_terminal_command with block_until_ms 0 to start the command below in the background; don't wait for it to finish, and end this turn right after starting it without saying anything else. It runs until a message comes, then exits, and Grok starts a turn where you call the inbox tool: {}",
        hook_command(&Home::resolve(), "wait")
    )
}

/// Lets the listener command run without asking; Grok reads `cmd:*` as a
/// prefix.
fn wait_rule(home: &Home) -> String {
    format!("Bash({}:*)", hook_command(home, "wait"))
}

/// What `[permission] allow` lists.
fn allowed(config: &str) -> Vec<String> {
    toml::from_str::<toml::Table>(config)
        .ok()
        .and_then(|v| {
            let list = v.get("permission")?.get("allow")?.as_array()?.clone();
            Some(
                list.iter()
                    .filter_map(|r| r.as_str().map(str::to_string))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// A TOML array of strings, on one line.
fn list(items: &[String]) -> String {
    let inner = items
        .iter()
        .map(|i| format!("{i:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

/// Whether an event in the hooks file runs Imbo's own hook.
fn ours(event: &Value, home: &Home) -> bool {
    event
        .as_array()
        .is_some_and(|entries| entries.iter().any(|e| ours_entry(e, home)))
}

fn ours_entry(entry: &Value, home: &Home) -> bool {
    entry["hooks"].as_array().is_some_and(|hooks| {
        hooks.iter().any(|h| {
            our_hook(
                h["command"].as_str().unwrap_or_default(),
                home,
                imbo_proto::TOOL_GROK,
            )
        })
    })
}

fn found(session_id: &str, pid: u32) -> Found {
    Found {
        session_id: session_id.into(),
        title: String::new(),
        online: crate::procs::alive(pid),
        folder: crate::procs::cwd(pid),
    }
}

fn config_file() -> PathBuf {
    dir().join("config.toml")
}

fn hooks_file() -> PathBuf {
    dir().join("hooks/imbo.json")
}

fn dir() -> PathBuf {
    user_home().join(".grok")
}

/// Whether the tool that runs this process is Grok Build.
pub(super) fn above() -> bool {
    super::tool_process()
        .and_then(|pid| crate::procs::args(pid).into_iter().next())
        .is_some_and(|program| is_program(&program))
}

/// Grok Build runs from its own folder, or as `grok`.
fn is_program(program: &str) -> bool {
    program.contains("/.grok/") || program.rsplit('/').next() == Some("grok")
}

/// Whether the program at `path` is Grok Build, whatever it is called.
pub(super) fn is_grok(path: &Path) -> bool {
    version(&super::run(path, &["--version"]).unwrap_or_default()).is_some()
}

/// Grok Build's installer takes over `cursor-agent` and `agent`. Sessions
/// opened with that name aren't connected from then on when only the Cursor
/// CLI was, and the name doesn't show it, so `imbo status` and the desktop
/// App say so until Grok Build is connected: which name changed hands.
pub fn took_over() -> Option<&'static str> {
    let hooks = read_json(&hooks_file()).unwrap_or_default();
    let had = hooks["hooks"].as_object();
    let had = had.is_some_and(|h| h.values().any(|v| ours(v, &Home::resolve())));
    (super::cursor::connected() && !had).then_some(())?;
    ["cursor-agent", "agent"]
        .into_iter()
        .find(|name| crate::paths::which(name).is_some_and(|p| is_grok(&p)))
}

/// From `grok 1.0.116 (d45bc0d81417)` and
/// `grok 2.0.25 (public 1.0.116) [unified]`.
fn version(text: &str) -> Option<[u32; 3]> {
    let v = text.trim().strip_prefix("grok ")?;
    let mut parts = v.split(['.', ' ', '-']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

fn dotted(v: [u32; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_packages_versions() {
        assert_eq!(version("grok 1.0.116 (d45bc0d81417)\n"), Some([1, 0, 116]));
        assert_eq!(
            version("grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]\n"),
            Some([2, 0, 25])
        );
        assert_eq!(version("cursor-agent 2026.12.15-99da7c2"), None);
        assert!(version("grok 1.0.9").unwrap() < MIN_VERSION);
    }

    #[test]
    fn grok_is_told_from_the_cursor_cli_by_the_program_that_runs() {
        assert!(is_program(
            "/home/me/.grok/runtime/aa217650/host-dist/bin/node"
        ));
        assert!(is_program("grok"));
        assert!(!is_program(
            "/home/me/.local/share/cursor-agent/versions/1/node"
        ));
        assert!(!is_program("cursor-agent"));
    }

    #[test]
    fn imbos_rule_joins_the_users_own_and_leaves_again() {
        let config = "[permission]\nallow = [\"Bash(ls)\"]\n";
        let mut allow = allowed(config);
        allow.push(RULE.into());
        let (text, _) = set_key(config, "permission", "allow", &list(&allow));
        assert_eq!(allowed(&text), vec!["Bash(ls)", RULE]);
        let left: Vec<String> = allowed(&text).into_iter().filter(|r| r != RULE).collect();
        assert_eq!(
            set_key(&text, "permission", "allow", &list(&left)).0,
            config
        );
    }
}
