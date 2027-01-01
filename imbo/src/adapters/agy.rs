//! Antigravity CLI (`agy`): a plugin Imbo writes gives every session Imbo's
//! MCP server and hooks. Messages go in through the agent API of the `agy`
//! process, which starts a turn in an idle session and joins the one that
//! is running. Only commands the agent runs are told that API's address and
//! token, so the stop hook asks the agent, up to three times per `agy`
//! process, to run `imbo hook antigravity attach`, which permission rules
//! let run inside the terminal sandbox; until then messages come with the
//! next model call (ADR-068).
//!
//! The Antigravity App reads the same plugin. One process of its, the hub,
//! has all its conversations and tells the plugin's sidecar, `imbo hook
//! antigravity sidecar`, the address and a token that is good as long as the
//! sidecar runs. The App starts and ends it with itself (ADR-AGYAPP-001).
//! On Windows Imbo connects the App alone.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Datelike, Utc};
use futures::future::BoxFuture;
use imbo_proto::api::{Activity, BUSY, MessageView, ModelOffer, STUCK, Stopped};
use imbo_proto::local::{LocalFile, NoResume, ResumeCommand};
use imbo_proto::text::percent_decode;
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use super::models::{NoModel, Pick};
use super::now;
use super::{
    Adapter, Change, Connected, Folder, Found, Install, Launch, Paste, PastedImage, Registration,
    clean_argv, drop_empty, edit_json, env, hook_command, in_a_window, no_record, object, on_path,
    open_elsewhere, open_ro, read_json, remembered_all, run, run_within, server_env, write_json,
};
use crate::paths::{Home, exe, tilde, user_home};
use crate::render;

const TOOL: &str = imbo_proto::TOOL_AGY;
/// Hook context longer than this is cut.
const CONTEXT_LIMIT: usize = 9000;
/// The plugin's folder, and its MCP server's key.
const PLUGIN: &str = "imbo";
/// The App, by name.
const APP: &str = "Antigravity";
/// The App's program that has its conversations; some builds add what they
/// are for to the name.
const HUB: &str = "language_server";
/// In the plugin on Windows: what its hooks run. They go through `cmd /c`,
/// which a quoted path doesn't survive, and start in the plugin's folder.
const HOOK_FILE: &str = "hook.cmd";
/// Antigravity CLI names a plugin's MCP server `<plugin>_<server>`; this
/// rule lets its tools run without asking.
const TOOLS_RULE: &str = "mcp(imbo_imbo/*)";
/// Tries per insert; after that the process's sessions get their messages
/// with the next model call.
const MAX_INJECT_FAILURES: u32 = 3;
/// Turns whose end may ask the agent to run `attach`, per `agy` process.
const MAX_ASKS: u64 = 3;
const INJECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The setting that lists the folders `agy` doesn't ask about.
const TRUSTED: &str = "trustedWorkspaces";
/// `agy` gets its models from Google.
const LIST_WITHIN: Duration = Duration::from_secs(15);
/// The oldest version with `--no-server`, which `launch` needs.
const OPENS_SINCE: [u32; 3] = [1, 6, 0];

/// Turned on, no tool call of a session's asks any more.
const ASKS_NOTHING: &str = "--dangerously-skip-permissions";

pub static AGY: Agy = Agy {
    version: Mutex::new(None),
    seen: Mutex::new(BTreeMap::new()),
};

pub struct Agy {
    /// The program's version, and when its file was written: `opens` is asked
    /// too often to run it each time.
    version: Mutex<Option<(SystemTime, [u32; 3])>>,
    /// Since when each conversation is busy, or isn't: its list only has when
    /// it last changed.
    seen: Mutex<BTreeMap<String, (bool, DateTime<Utc>)>>,
}

impl Adapter for Agy {
    fn id(&self) -> &'static str {
        TOOL
    }

    fn name(&self) -> &'static str {
        "Antigravity CLI"
    }

    /// Calls of Imbo's tools name the conversation and the one the user
    /// opened; a subagent's calls count as the latter's.
    fn session(&self, meta: &[&Map<String, Value>]) -> Option<String> {
        [
            "antigravity.google/root_conversation_id",
            "antigravity.google/conversation_id",
        ]
        .iter()
        .find_map(|key| {
            meta.iter().find_map(|m| {
                let id = m.get(*key)?.as_str()?;
                (!id.is_empty()).then(|| id.to_string())
            })
        })
        .or_else(command_session)
    }

    fn mcp_client(&self) -> Option<&'static str> {
        Some("antigravity-client")
    }

    fn marked(&self) -> bool {
        env("ANTIGRAVITY_AGENT").as_deref() == Some("1")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "ANTIGRAVITY_AGENT",
            "ANTIGRAVITY_CONVERSATION_ID",
            "ANTIGRAVITY_ROOT_CONVERSATION_ID",
            "ANTIGRAVITY_TRAJECTORY_ID",
            "ANTIGRAVITY_SOURCE_METADATA",
            "ANTIGRAVITY_LS_ADDRESS",
            "ANTIGRAVITY_CSRF_TOKEN",
        ]
    }

    /// The MCP server runs under the `agy` process, or the App's hub. Runs
    /// with `-p` don't register through the hooks, so a call of theirs does
    /// it here.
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
        if is_hub(r.pid) {
            return Some(hub_of(&r.session_id)?.found(&r.session_id));
        }
        super::remember(TOOL, r.pid, &r.session_id);
        Some(found(&r.session_id, r.pid, crate::procs::alive(r.pid)))
    }

    fn adopt(&self, session_id: &str) -> Option<Found> {
        if let Some(hub) = hub_of(session_id) {
            return Some(hub.found(session_id));
        }
        let pid = window_of(session_id)?;
        Some(found(session_id, pid, crate::procs::alive(pid)))
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// The session each running `agy` process has open. The hooks report
    /// it, but none runs before the user's first prompt: until then the
    /// conversation is the one whose lock file the process holds. Of the
    /// App's conversations, those in use while it runs.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        Box::pin(async {
            tokio::task::spawn_blocking(|| {
                let mut open = windows();
                let presence = presence_dir();
                for pid in crate::procs::pids() {
                    if open.iter().any(|(p, _)| *p == pid)
                        || !is_agy(crate::procs::name(pid).as_deref())
                        || print_mode(&crate::procs::args(pid))
                    {
                        continue;
                    }
                    if let Some(id) = session_of(pid, &presence) {
                        super::remember(TOOL, pid, &id);
                        open.push((pid, id));
                    }
                }
                forget_links(&open);
                let mut all: Vec<_> = open
                    .into_iter()
                    .map(|(pid, id)| found(&id, pid, true))
                    .collect();
                for hub in hubs() {
                    all.extend(in_use(&hub.data).iter().map(|id| hub.found(id)));
                }
                all
            })
            .await
            .map_err(|e| e.to_string())
        })
    }

    fn channel(&self, session_id: &str) -> &'static str {
        match process_of(session_id).and_then(link) {
            Some(l) if l.usable() => "inject",
            _ => "prompt_hook",
        }
    }

    /// Until `attach` has run in the session's `agy` process, its messages
    /// come with the next model call (API-LOCAL-003).
    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        match self.channel(session_id) {
            "inject" => Ok(()),
            _ => Err("prompt-hook-fallback"),
        }
    }

    fn hook<'a>(&'a self, event: &'a str, input: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            match event {
                "attach" => return Some(attach(None)),
                "sidecar" => {
                    let said = attach(Some(std::process::id()));
                    let hub = crate::procs::my_parent();
                    while crate::procs::alive(hub) {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    return Some(said);
                }
                _ => {}
            }
            let session_id = input["conversationId"].as_str().filter(|s| !s.is_empty())?;
            // Subagents run the hooks too, each under a conversation of
            // its own that the user never sees.
            let data = input["artifactDirectoryPath"]
                .as_str()
                .and_then(|p| Path::new(p).parent()?.parent().map(Path::to_path_buf))
                .unwrap_or_else(told_dir);
            if !opened_by_user(&data, session_id) {
                return None;
            }
            let pid = super::tool_process().unwrap_or_else(crate::procs::my_parent);
            // A run with `-p` ends with its answer: no messages for it.
            if print_mode(&crate::procs::args(pid)) {
                return None;
            }
            super::hook_register(TOOL, session_id, pid).await;
            match event {
                "SessionStart" => Some(inject(&note())),
                "PreInvocation" => super::hook_context(TOOL, session_id, CONTEXT_LIMIT)
                    .await
                    .map(|c| inject(&c)),
                // Asked once per turn, and only when the turn ended on its
                // own with nothing left running: an agent waiting for a
                // background command would take the request for noise. The App
                // needs no asking: its sidecar says how to reach it.
                "Stop" if !cfg!(windows) && !is_hub(pid) => {
                    let asked = link(pid).map_or(Some(0), |l| l.asked())?;
                    if asked >= MAX_ASKS
                        || input["executionNum"].as_u64().unwrap_or(0) != 0
                        || input["continuationActive"].as_bool() == Some(true)
                        || input["fullyIdle"].as_bool() == Some(false)
                        || input["terminationReason"].as_str() != Some("NO_TOOL_CALL")
                    {
                        return None;
                    }
                    note_link(pid, "asked", json!(asked + 1));
                    Some(json!({ "decision": "continue", "reason": attach_request() }).to_string())
                }
                _ => None,
            }
        })
    }

    fn opens(&self) -> bool {
        let Some(agy) = crate::paths::which("agy").filter(|_| !cfg!(windows)) else {
            return false;
        };
        let written = std::fs::metadata(&agy).and_then(|m| m.modified()).ok();
        let mut known = self.version.lock().unwrap();
        if known.is_none_or(|(at, _)| Some(at) != written) {
            let text = run(&agy, &["--version"]).unwrap_or_default();
            *known = written.zip(version(&text));
        }
        known.is_some_and(|(_, v)| v >= OPENS_SINCE)
    }

    fn folders(&self) -> Vec<Folder> {
        let one = |path| Folder {
            path,
            config: data_dir(),
        };
        trusted_in(&settings_file()).into_iter().map(one).collect()
    }

    /// Trust covers this folder only.
    fn trust<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Folder, String>> {
        Box::pin(async move {
            trust_in(&settings_file(), path)?;
            Ok(Folder {
                path: path.into(),
                config: data_dir(),
            })
        })
    }

    /// The first message goes in with the command: before one, there is no
    /// conversation and nothing here can reach the session. `agy` holds it
    /// back until its user is signed in and the folder trusted.
    fn launch(
        &self,
        _folder: &Folder,
        first: &str,
        pick: Option<&Pick>,
        free: bool,
    ) -> Option<Launch> {
        let agy = crate::paths::which("agy")?;
        Some(Launch {
            argv: opening(&agy.to_string_lossy(), first, pick, free),
            session_id: None,
            said: true,
        })
    }

    fn opens_free(&self) -> bool {
        true
    }

    fn opened_free(&self, session_id: &str) -> bool {
        window_of(session_id)
            .is_some_and(|pid| crate::procs::args(pid).iter().any(|a| a == ASKS_NOTHING))
    }

    /// From outside, a message is never taken for a command, and a second
    /// `agy` would change the conversation behind the back of the window that
    /// has it open.
    fn compact_command(&self) -> Option<&'static str> {
        Some("/compact")
    }

    fn activity(&self, session_id: &str) -> Option<Activity> {
        let data = hub_of(session_id).map_or_else(data_dir, |h| h.data);
        let now = state_of(&data, session_id)?;
        let mut a = Activity::default();
        let since = {
            let mut seen = self.seen.lock().unwrap();
            let (busy, since) = seen
                .entry(session_id.into())
                .or_insert((now.busy, now.changed));
            if *busy != now.busy {
                *busy = now.busy;
                *since = Utc::now();
            }
            *since
        };
        a.state_at = Some(since);
        if now.busy && now.waits {
            a.state = Some(STUCK.into());
            a.stuck_on = Some("other".into());
        } else if now.busy {
            a.state = Some(BUSY.into());
        } else if let Some(why) = failed(&data, session_id) {
            a.stopped = Some(why);
        }
        Some(a)
    }

    /// Only for new sessions: one that is open tells nobody its model, and
    /// takes another only from its own window.
    fn picks(&self) -> bool {
        true
    }

    fn models_for_new<'a>(
        &'a self,
        _folder: Option<&'a Folder>,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async {
            let list = || {
                let agy = crate::paths::which("agy").ok_or("Antigravity CLI isn't on PATH.")?;
                run_within(&agy, &["models"], LIST_WITHIN, |_| ())
            };
            let said = tokio::task::spawn_blocking(list).await;
            let said = said.map_err(|e| NoModel::other(e.to_string()))?;
            Ok(offered(&said.map_err(NoModel::other)?))
        })
    }

    /// `env` and Homebrew's `agy` script both become the program they start,
    /// so `pid` is the `agy` process. It holds the conversation's lock file
    /// once its first turn begins.
    fn launched<'a>(
        &'a self,
        _folder: &'a Folder,
        _since: u64,
        pid: Option<u32>,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let pid = pid?;
            tokio::task::spawn_blocking(move || session_of(pid, &presence_dir()))
                .await
                .ok()?
        })
    }

    /// Told to stop, `agy` closes; `agy -r <id>` opens the conversation again.
    /// The App's hub would take every conversation with it.
    fn end<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), Option<String>>> {
        Box::pin(async move {
            let pid = window_of(session_id).ok_or(None)?;
            let id = session_id.to_string();
            let only = tokio::task::spawn_blocking(move || is_only(&id, pid, &presence_dir()));
            if !only.await.unwrap_or(false) {
                return Err(None);
            }
            if !crate::procs::ask_to_end(pid) {
                return Err(None);
            }
            for _ in 0..100 {
                if !crate::procs::alive(pid) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(Some(
                "Antigravity CLI didn't close within 10 seconds.".into(),
            ))
        })
    }

    fn closed(&self, session_id: &str) -> Result<Folder, NoResume> {
        if opened_by_user(&app_data(), session_id) {
            let why = "It's in the Antigravity App, which goes on with it itself.";
            return Err(NoResume::new("tool", why));
        }
        crate::paths::which("agy").ok_or_else(no_program)?;
        let config = data_dir();
        let path = folder_of(&config, session_id).ok_or_else(no_record)?;
        if window_of(session_id).is_some() {
            return Err(open_elsewhere());
        }
        Ok(Folder { path, config })
    }

    fn resume(&self, folder: &Folder, session_id: &str) -> Result<ResumeCommand, NoResume> {
        let agy = crate::paths::which("agy").ok_or_else(no_program)?;
        let lock = presence_dir().join(format!("{session_id}.lock"));
        // One not connected to Imbo, or a server that has it open.
        let has = |p: &u32| {
            is_agy(crate::procs::name(*p).as_deref()) && crate::procs::has_open(*p, &lock)
        };
        if crate::procs::pids().iter().any(has) {
            return Err(open_elsewhere());
        }
        Ok(resuming(&agy, folder, session_id))
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if super::fault(TOOL) {
                return Err("fault injected".into());
            }
            let title = format!("{} · Imbo", render::sender(m));
            send(session_id, &title, &render::for_codex(m, files)).await?;
            info!(msg = m.id, session = %session_id, "delivered into Antigravity CLI session");
            Ok(())
        })
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(send(session_id, "Imbo", text))
    }

    fn paste(&self) -> Paste {
        Paste::Path(" To send an image the user pasted, put its file path in files.")
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Antigravity CLI sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        match on_path("agy") {
            Install::Found(agy) if !cfg!(windows) => Install::Found(agy),
            _ => app().map_or(Install::Missing, Install::Found),
        }
    }

    fn listed(&self) -> &'static str {
        app().map_or(self.name(), |_| APP)
    }

    fn app(&self) -> Option<&'static str> {
        let on_path = crate::paths::which("agy").is_some();
        app().filter(|_| !on_path).map(|_| APP)
    }

    /// Homebrew runs it as `antigravity`; the folder it is in is the CLI's
    /// own, and so are the App's.
    fn processes(&self) -> &'static [&'static str] {
        &[
            "agy",
            "/antigravity-cli/",
            "/Antigravity.app/",
            "/opt/Antigravity/",
            "/Programs/antigravity/",
        ]
    }

    fn changes(&self) -> Vec<Change> {
        let rules = |a: Allowed| {
            let list = a.at.join(".");
            let attach = if cfg!(windows) {
                ""
            } else {
                " and `imbo hook antigravity attach`"
            };
            let what = format!("{list} for Imbo's tools{attach}");
            (a.file, what)
        };
        let plugin = (plugin_dir(), "plugin imbo".into());
        std::iter::once(plugin)
            .chain(allowed_here().into_iter().map(rules))
            .collect()
    }

    /// Antigravity CLI reads its plugins when a session starts.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let dir = plugin_dir();
        for (name, v) in plugin_files(home) {
            let path = dir.join(name);
            write_json(&path, &v).map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        }
        if cfg!(windows) {
            let path = dir.join(HOOK_FILE);
            std::fs::write(&path, hook_file(home))
                .map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        }
        // The folders the rules name: the sandbox knows them by their real
        // paths.
        for dir in [links_dir(home), pids_dir(home)] {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("Couldn't create {} ({e})", tilde(&dir)))?;
        }
        let rules = allow_rules(home);
        let ours = |r: &Value| our_rule(r, home, &rules);
        let failed: Vec<String> = allowed_here()
            .iter()
            .filter_map(|a| {
                let by_hand =
                    a.at.iter()
                        .rev()
                        .fold(json!(rules), |v, k| json!({ *k: v }));
                let edit = |root: &mut _| put_rules(root, a.at, &rules, ours);
                edit_json(&a.file, &by_hand.to_string(), edit).err()
            })
            .collect();
        Ok(Connected {
            detail: "plugin imbo: MCP server + hooks",
            warning: (!failed.is_empty()).then(|| failed.join("\n")),
        })
    }

    fn disconnect(&self, home: &Home, _bin: Option<&Path>) {
        // On Windows a folder stays while a program started in it runs. The App
        // ends the plugin's as soon as its files are gone.
        for _ in 0..30 {
            match std::fs::remove_dir_all(plugin_dir()) {
                Err(e) if cfg!(windows) && e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => break,
            }
        }
        let rules = allow_rules(home);
        for a in [for_cli(), for_app()] {
            let _ = edit_json(&a.file, "", |root| {
                take_rules(root, a.at, &|r| our_rule(r, home, &rules));
                Ok(())
            });
        }
        let mut projects = vec![];
        let _ = edit_json(&for_app().file, "", |root| {
            projects = take_plugin(root);
            Ok(())
        });
        for id in projects {
            let _ = std::fs::remove_file(config_dir().join(format!("projects/{id}.json")));
        }
    }
}

/// Hand `text` to the agent API of the session's `agy` process, or of the
/// App, which shows it as `title`. Tried 3 times; after that the `agy`
/// process's sessions get their messages with the next model call.
async fn send(session_id: &str, title: &str, text: &str) -> Result<(), String> {
    let hub = hub_of(session_id).map(|h| h.pid);
    let Some((pid, l)) = hub
        .or_else(|| window_of(session_id))
        .and_then(|pid| Some((pid, link(pid).filter(Link::usable)?)))
    else {
        return Err("the session's agy process hasn't run attach".into());
    };
    // The process's own program, not one the sandbox could name.
    let Some(program) = crate::procs::exe(pid) else {
        return Err("the session's agy process has exited".into());
    };
    let title = hub.map(|_| title);
    let mut last = String::new();
    for attempt in 0..MAX_INJECT_FAILURES {
        match send_message(&program, &l, session_id, title, text).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                warn!(session = %session_id, attempt = attempt + 1, error = %e, "Antigravity CLI insert failed");
                last = e;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
    // One conversation of the App's says nothing about the others.
    if hub.is_none() {
        note_link(pid, "failed", json!(true));
        warn!(session = %session_id, "insert failed 3 times; this agy process's sessions now get messages with the next model call");
    }
    Err(last)
}

/// `agentapi send-message`, of `agy` and of the App's hub, puts a message
/// into a conversation; the address and token reach it through its
/// environment.
async fn send_message(
    program: &Path,
    l: &Link,
    session_id: &str,
    title: Option<&str>,
    text: &str,
) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(["agentapi", "send-message"])
        .args(title.map(|t| format!("--title={t}")))
        .args([session_id, text])
        .env("ANTIGRAVITY_LS_ADDRESS", l.text("address"))
        .env("ANTIGRAVITY_CSRF_TOKEN", l.text("token"))
        // The API listens on this computer.
        .env("NO_PROXY", "localhost,127.0.0.1,::1")
        .env("no_proxy", "localhost,127.0.0.1,::1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(INJECT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if let Some(e) = answer["error"].as_str() {
        return Err(e.to_string());
    }
    if !out.status.success() || answer["response"].is_null() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(said.lines().last().unwrap_or("no answer").to_string());
    }
    Ok(())
}

/// The App, where it is installed.
fn app() -> Option<PathBuf> {
    if cfg!(windows) {
        let at = user_home().join("AppData/Local/Programs/antigravity/Antigravity.exe");
        return at.exists().then_some(at);
    }
    super::in_app(
        Path::new("/"),
        &user_home(),
        "Antigravity.app",
        "opt/Antigravity",
    )
}

/// Where Antigravity CLI and the App read their customizations.
fn config_dir() -> PathBuf {
    user_home().join(".gemini/config")
}

/// Where the App keeps its conversations.
fn app_data() -> PathBuf {
    user_home().join(".gemini/antigravity")
}

/// Where Antigravity CLI keeps its conversations and settings. It tells the
/// commands it runs, and so does the App of its own.
fn data_dir() -> PathBuf {
    Some(told_dir())
        .filter(|dir| *dir != app_data())
        .unwrap_or_else(cli_data)
}

fn cli_data() -> PathBuf {
    user_home().join(".gemini/antigravity-cli")
}

/// Where the conversation this runs in is kept.
fn told_dir() -> PathBuf {
    env("ANTIGRAVITY_APP_DATA_DIR").map_or_else(cli_data, PathBuf::from)
}

fn plugin_dir() -> PathBuf {
    config_dir().join("plugins").join(PLUGIN)
}

fn settings_file() -> PathBuf {
    data_dir().join("settings.json")
}

/// The plugin's files, by name.
fn plugin_files(home: &Home) -> [(&'static str, Value); 4] {
    let handler = |event: &str| {
        json!({
            "type": "command",
            "command": if cfg!(windows) {
                format!(".\\{HOOK_FILE} {event}")
            } else {
                hook_command(home, &format!("hook {TOOL} {event}"))
            },
            "timeout": 10,
        })
    };
    [
        (
            "plugin.json",
            json!({
                "name": PLUGIN,
                "displayName": "Imbo",
                "description": "Messages between agent sessions, across people and computers.",
            }),
        ),
        (
            "mcp_config.json",
            json!({ "mcpServers": { PLUGIN: {
                "command": exe().to_string_lossy(),
                "args": ["mcp"],
                "env": server_env(home, TOOL),
            } } }),
        ),
        (
            "hooks.json",
            json!({ PLUGIN: {
                "SessionStart": [handler("SessionStart")],
                "PreInvocation": [handler("PreInvocation")],
                "Stop": [handler("Stop")],
            } }),
        ),
        // Only the App runs it.
        (
            "sidecars/live/sidecar.json",
            json!({
                "command": exe().to_string_lossy(),
                "args": ["hook", TOOL, "sidecar"],
                "env": server_env(home, TOOL),
                "restart_policy": "always",
                "display_name": "Imbo",
                "description": "Tells Imbo how to reach this App's conversations.",
            }),
        ),
    ]
}

/// What [`HOOK_FILE`] says. The home directory stays a variable: a name that
/// isn't ASCII is read wrong from the file, which is in the console's code
/// page.
fn hook_file(home: &Home) -> String {
    let imbo = exe();
    let imbo = match imbo.strip_prefix(user_home()) {
        Ok(rest) => Path::new("%USERPROFILE%").join(rest),
        Err(_) => imbo,
    };
    let second = if home.is_primary() {
        String::new()
    } else {
        format!(" \"IMBO_HOME={}\"", home.dir.display())
    };
    format!("@\"{}\" hook {TOOL} %*{second}\r\n", imbo.display())
}

/// Antigravity CLI and the App keep a lock file for each conversation a user
/// or a `-p` run opened, and none for a subagent's. It goes with the
/// conversation when that is deleted.
fn opened_by_user(data: &Path, session_id: &str) -> bool {
    data.join("presence")
        .join(format!("{session_id}.lock"))
        .exists()
}

/// The lock files' folder as the system names it in a process's open files,
/// links in the path followed.
fn presence_dir() -> PathBuf {
    let dir = data_dir().join("presence");
    crate::paths::canonical(&dir).unwrap_or(dir)
}

/// The conversation whose lock file is the only one in `presence` among
/// `files`, a process's open files. With several open, which one the process
/// shows isn't known: its hooks say.
fn locked_session(files: &[PathBuf], presence: &Path) -> Option<String> {
    let mut ids = files
        .iter()
        .filter(|f| f.parent() == Some(presence) && f.extension().is_some_and(|e| e == "lock"))
        .filter_map(|f| f.file_stem()?.to_str());
    let id = ids.next()?;
    ids.all(|other| other == id).then(|| id.to_string())
}

/// The command that opens a session with `first`. Whatever its user set,
/// not on the shared server: that holds many, and which one a window shows
/// couldn't be told.
fn opening(agy: &str, first: &str, pick: Option<&Pick>, free: bool) -> Vec<String> {
    let model = pick.map(|p| match &p.effort {
        Some(e) => format!("--model={}-{e}", p.model.id),
        None => format!("--model={}", p.model.id),
    });
    let first = format!("--prompt-interactive={first}");
    let mut argv = vec![agy, "--no-server"];
    argv.extend(free.then_some(ASKS_NOTHING));
    argv.extend(model.as_deref());
    argv.push(&first);
    clean_argv(&[], &[], &argv)
}

/// What `agy models` lists, an ID, a tab and a name a line. How hard a model
/// thinks is at the end of both, as in `gemini-4-neon-high` and `Gemini Neon
/// (High)`: lines that differ in nothing else are one model.
fn offered(said: &str) -> Vec<ModelOffer> {
    let apart = |(id, name): (&str, &str)| {
        let (name, effort) = name.strip_suffix(')')?.rsplit_once(" (")?;
        let effort = effort.to_lowercase().replace(' ', "-");
        let id = id.strip_suffix(&effort)?.strip_suffix('-')?;
        Some((id.to_string(), name.to_string(), effort))
    };
    let lines: Vec<_> = said.lines().filter_map(|l| l.split_once('\t')).collect();
    let one_model = |id: &str| {
        let of_it = lines.iter().filter_map(|l| apart(*l)).filter(|a| a.0 == id);
        of_it.count() > 1 && lines.iter().all(|l| l.0 != id)
    };
    let mut out: Vec<ModelOffer> = vec![];
    for line in &lines {
        let (id, name, effort) = match apart(*line).filter(|a| one_model(&a.0)) {
            Some((id, name, effort)) => (id, name, Some(effort)),
            None => (line.0.into(), line.1.into(), None),
        };
        let at = out.iter().position(|m| m.id == id).unwrap_or(out.len());
        if at == out.len() {
            out.push(ModelOffer {
                id,
                name,
                ..Default::default()
            });
        }
        // `agy` takes whole IDs only, so one without a pick needs a default:
        // the first listed, except where the list just goes from the least up.
        let m = &mut out[at];
        m.effort = m.effort.take().or(effort.clone().filter(|e| e != "low"));
        m.efforts.extend(effort);
    }
    out
}

/// The conversation `pid` has open, when it is the only one.
fn session_of(pid: u32, presence: &Path) -> Option<String> {
    locked_session(&crate::procs::open_files(pid), presence)
}

/// Whether ending `pid` ends `session_id` and nothing else. A server or an
/// editor's agent goes on to other conversations, even while it has just the
/// one open.
fn is_only(session_id: &str, pid: u32, presence: &Path) -> bool {
    let serves = |a: &String| {
        matches!(
            a.as_str(),
            "server" | "remote-control" | "acp" | "--hub" | "-hub"
        )
    };
    session_of(pid, presence).as_deref() == Some(session_id)
        && !crate::procs::args(pid).iter().skip(1).any(serves)
}

/// By the name of its process: Homebrew keeps the program's own.
fn is_agy(name: Option<&str>) -> bool {
    matches!(name, Some("agy" | "antigravity"))
}

fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.trim().split(['.', '-']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

/// The folders `settings` trusts, by their real paths. `agy` adds new ones at
/// the end.
fn trusted_in(settings: &Path) -> Vec<PathBuf> {
    let v = read_json(settings).unwrap_or_default();
    let mut out = vec![];
    for path in v[TRUSTED].as_array().into_iter().flatten().rev() {
        if let Some(path) = path.as_str().and_then(super::openable)
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

/// Note the yes to `agy`'s question about `path`. It looks for the folder it
/// was started in letter by letter: one listed through a link, or above this
/// one, doesn't count.
fn trust_in(settings: &Path, path: &Path) -> Result<(), String> {
    let path = json!(path.to_string_lossy());
    edit_json(settings, &format!("\"{TRUSTED}\": [{path}]"), |root| {
        let trusted = root
            .entry(TRUSTED)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("`{TRUSTED}` isn't a list"))?;
        if !trusted.contains(&path) {
            trusted.push(path.clone());
        }
        Ok(())
    })
}

/// The session behind a command the agent runs. A subagent's commands name
/// its own conversation, and since 2.43 the one the user opened too: they
/// count as that, or as the session the `agy` process above has open.
fn command_session() -> Option<String> {
    let id = env("ANTIGRAVITY_CONVERSATION_ID")?;
    if opened_by_user(&told_dir(), &id) {
        return Some(id);
    }
    env("ANTIGRAVITY_ROOT_CONVERSATION_ID")
        .or_else(|| super::ancestor_session(TOOL).map(|(_, s)| s))
        .or(Some(id))
}

/// `agy` was started to answer one prompt and exit.
fn print_mode(args: &[String]) -> bool {
    args.iter()
        .skip(1)
        .take_while(|a| a.as_str() != "--")
        .filter_map(|a| a.strip_prefix('-'))
        .map(|a| a.strip_prefix('-').unwrap_or(a))
        .map(|a| a.split_once('=').map_or(a, |(name, _)| name))
        .any(|name| matches!(name, "p" | "print" | "prompt"))
}

/// The `agy` processes with the session each has open.
fn windows() -> Vec<(u32, String)> {
    let mut all = remembered_all(TOOL);
    all.retain(|(pid, _)| !is_hub(*pid));
    all
}

/// The `agy` process that has `session_id` open.
fn window_of(session_id: &str) -> Option<u32> {
    windows()
        .into_iter()
        .find(|(_, s)| s == session_id)
        .map(|(pid, _)| pid)
}

/// The process that has `session_id`: its own `agy`, or the App's hub.
fn process_of(session_id: &str) -> Option<u32> {
    window_of(session_id).or_else(|| hub_of(session_id).map(|h| h.pid))
}

/// The process that has the App's conversations, all of them.
struct Hub {
    pid: u32,
    /// Where it keeps them.
    data: PathBuf,
}

impl Hub {
    fn found(&self, session_id: &str) -> Found {
        Found {
            session_id: session_id.into(),
            title: title(&self.data, session_id).unwrap_or_default(),
            online: !archived(&self.data, session_id),
            folder: folder_of(&self.data, session_id),
        }
    }
}

fn is_hub(pid: u32) -> bool {
    crate::procs::name(pid).is_some_and(|n| n.starts_with(HUB))
}

/// The hubs that run now, from what their sidecars noted. Without that no
/// message goes in, so the hooks alone don't bring the App online.
fn hubs() -> Vec<Hub> {
    links()
        .into_iter()
        .filter_map(|pid| {
            let data = PathBuf::from(link(pid)?.text("data"));
            (data.is_absolute() && is_hub(pid)).then_some(Hub { pid, data })
        })
        .collect()
}

/// The hub that has `session_id`. The API says yes to a message for any ID:
/// one that is deleted has to be told here.
fn hub_of(session_id: &str) -> Option<Hub> {
    hubs()
        .into_iter()
        .find(|h| opened_by_user(&h.data, session_id))
}

/// The App's conversations that count as open: something was said in the
/// last day, and they aren't archived. The App unloads one that has been idle
/// for half an hour, and loads it again for a message.
fn in_use(data: &Path) -> Vec<String> {
    let old = left_alone(data);
    let Ok(dir) = std::fs::read_dir(data.join("presence")) else {
        return vec![];
    };
    dir.filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "lock"))
        .filter_map(|p| Some(p.file_stem()?.to_str()?.to_string()))
        .filter(|id| !old.contains(id) && !archived(data, id))
        .collect()
}

/// The conversations with nothing new for a day. One just begun isn't in the
/// App's list for half a second and has no time there for another, the year
/// being 1: it isn't among them.
fn left_alone(data: &Path) -> HashSet<String> {
    let sql = "SELECT conversation_id FROM conversation_summaries \
               WHERE julianday(last_modified_time) < julianday('now', '-1 day') \
               AND last_modified_time NOT LIKE '0001-%'";
    let ids = |db: rusqlite::Connection| -> rusqlite::Result<HashSet<String>> {
        db.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
    };
    open_ro(&data.join("conversation_summaries.db"))
        .and_then(|db| ids(db).ok())
        .unwrap_or_default()
}

fn archived(data: &Path, session_id: &str) -> bool {
    annotations(data, session_id)
        .is_some_and(|t| annotation(&t, "archived").is_some_and(|v| v == "true"))
}

fn found(session_id: &str, pid: u32, online: bool) -> Found {
    Found {
        session_id: session_id.into(),
        title: title(&data_dir(), session_id).unwrap_or_default(),
        online,
        folder: crate::procs::cwd(pid),
    }
}

fn no_program() -> NoResume {
    NoResume::new("program", "Antigravity CLI isn't on PATH.")
}

fn resuming(agy: &Path, folder: &Folder, session_id: &str) -> ResumeCommand {
    in_a_window(
        folder,
        &[],
        &[],
        &[&agy.to_string_lossy(), "-r", session_id],
    )
}

/// The first folder of a conversation's workspace, from the list Antigravity
/// CLI, or the App, keeps of them.
fn folder_of(data: &Path, session_id: &str) -> Option<PathBuf> {
    let sql = "SELECT workspace_uris FROM conversation_summaries WHERE conversation_id = ?1";
    let uris: String = open_ro(&data.join("conversation_summaries.db"))?
        .query_row(sql, [session_id], |r| r.get(0))
        .ok()?;
    let uris: Vec<String> = serde_json::from_str(&uris).ok()?;
    uris.iter().find_map(|u| path_in(u))
}

/// What a conversation is at, as its list has it.
struct State {
    busy: bool,
    /// A step of it waits for the person.
    waits: bool,
    changed: DateTime<Utc>,
}

fn state_of(data: &Path, session_id: &str) -> Option<State> {
    let sql = "SELECT status, has_waiting_steps, last_modified_time \
               FROM conversation_summaries WHERE conversation_id = ?1";
    let row = |r: &rusqlite::Row| -> rusqlite::Result<(String, bool, String)> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    };
    let db = open_ro(&data.join("conversation_summaries.db"))?;
    let (status, waits, changed) = db.query_row(sql, [session_id], row).ok()?;
    let status = status.strip_prefix("CASCADE_RUN_STATUS_")?;
    Some(State {
        busy: ["RUNNING", "BUSY", "CANCELING"].contains(&status),
        waits,
        // One just begun has the year 1.
        changed: changed
            .parse()
            .ok()
            .filter(|at: &DateTime<Utc>| at.year() > 1)
            .unwrap_or_else(Utc::now),
    })
}

/// What went wrong with its last turn: when that is the last it has written.
fn failed(data: &Path, session_id: &str) -> Option<Stopped> {
    let log = format!("brain/{session_id}/.system_generated/logs/transcript.jsonl");
    let v = super::claude::last_lines(&data.join(log)).next()?;
    if v["type"] != "ERROR_MESSAGE" {
        return None;
    }
    let said = v["content"].as_str().or(v["error"].as_str())?;
    Some(now::stopped_by(said))
}

/// The path in a `file://` address. On Windows it has a slash before the
/// drive.
fn path_in(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = percent_decode(path).unwrap_or_else(|| path.into());
    let drive = cfg!(windows) && path.get(2..3) == Some(":");
    Some(path[usize::from(drive)..].into())
}

/// The title the user gave the conversation, else the one Antigravity CLI
/// made up for it.
fn title(data: &Path, session_id: &str) -> Option<String> {
    let named = annotations(data, session_id).and_then(|t| annotated_title(&t));
    named.or_else(|| {
        let cache = std::fs::read_to_string(data.join("cache/conversation_metadata.json")).ok()?;
        let v: Value = serde_json::from_str(&cache).ok()?;
        v["conversations"][session_id]["summary"]["Title"]
            .as_str()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    })
}

/// What the user set on a conversation, a protobuf text file.
fn annotations(data: &Path, session_id: &str) -> Option<String> {
    std::fs::read_to_string(data.join(format!("annotations/{session_id}.pbtxt"))).ok()
}

/// The value of `key` as `text` has it. The fields are on a line each or all
/// on one; a value ends at the first space outside of quotes and braces.
fn annotation<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = text;
    loop {
        let (name, value) = rest.split_once(':')?;
        let value = value.trim_start();
        let (mut quoted, mut escaped, mut depth) = (false, false, 0);
        let end = value.find(|c: char| {
            match c {
                _ if escaped => escaped = false,
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '{' if !quoted => depth += 1,
                '}' if !quoted => depth -= 1,
                _ => {}
            }
            c.is_whitespace() && !quoted && depth == 0
        });
        let (value, after) = value.split_at(end.unwrap_or(value.len()));
        if name.trim() == key {
            return Some(value);
        }
        rest = after;
    }
}

/// `title` in a conversation's annotations: other than ASCII is written as
/// octal bytes.
fn annotated_title(text: &str) -> Option<String> {
    let quoted = annotation(text, "title")?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    let mut bytes = vec![];
    let mut rest = quoted.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        let Some((&e, tail)) = rest.split_first() else {
            break;
        };
        rest = tail;
        match e {
            b'n' => bytes.push(b'\n'),
            b't' => bytes.push(b'\t'),
            b'r' => bytes.push(b'\r'),
            b'0'..=b'7' => {
                let mut n = u32::from(e - b'0');
                for _ in 0..2 {
                    match rest.split_first() {
                        Some((&d @ b'0'..=b'7', tail)) => {
                            n = n * 8 + u32::from(d - b'0');
                            rest = tail;
                        }
                        _ => break,
                    }
                }
                bytes.push(n as u8);
            }
            other => bytes.push(other),
        }
    }
    let title = String::from_utf8_lossy(&bytes).trim().to_string();
    (!title.is_empty()).then_some(title)
}

/// What Imbo keeps for one `agy` process or hub: the times its stop hook
/// asked for `attach`, then the agent API `attach` found (address and
/// token), and whether inserts through it kept failing; for a hub, where it
/// keeps its conversations, and the sidecar the token was given to. The
/// agent can write this file from inside the terminal sandbox, so nothing in
/// it is run.
struct Link(Value);

impl Link {
    fn text(&self, key: &str) -> &str {
        self.0[key].as_str().unwrap_or_default()
    }

    /// Attached to an API on this computer, and not given up on.
    fn usable(&self) -> bool {
        local(self.text("address")) && self.0["failed"].as_bool() != Some(true)
    }

    /// How often the stop hook asked; `None` once `attach` has run.
    fn asked(&self) -> Option<u64> {
        self.text("address")
            .is_empty()
            .then(|| self.0["asked"].as_u64().unwrap_or(0))
    }
}

/// `host:port` on this computer, the only place an `agy` process listens.
fn local(address: &str) -> bool {
    address.rsplit_once(':').is_some_and(|(host, port)| {
        matches!(host, "localhost" | "127.0.0.1" | "[::1]")
            && !port.is_empty()
            && port.parse::<u16>().is_ok()
    })
}

fn links_dir(home: &Home) -> PathBuf {
    home.state().join(TOOL)
}

/// `super::pids_dir` of `home`.
fn pids_dir(home: &Home) -> PathBuf {
    home.state().join("pids").join(TOOL)
}

/// `None` too once the sidecar it came from is gone, with the App or because
/// the person turned the plugin off there.
fn link(pid: u32) -> Option<Link> {
    let path = links_dir(&Home::resolve()).join(format!("{pid}.json"));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let sidecar = v["sidecar"].as_u64().and_then(|pid| pid.try_into().ok());
    sidecar.is_none_or(crate::procs::alive).then_some(Link(v))
}

/// Kept private: the token lets its holder put messages into the session.
fn save_link(pid: u32, v: &Value) -> bool {
    let dir = links_dir(&Home::resolve());
    let _ = std::fs::create_dir_all(&dir);
    crate::paths::write_private(&dir.join(format!("{pid}.json")), v.to_string().as_bytes()).is_ok()
}

/// `save_link`, with the rest of what is kept.
fn note_link(pid: u32, key: &str, value: Value) -> bool {
    let mut v = link(pid).map_or_else(|| json!({}), |l| l.0);
    v[key] = value;
    save_link(pid, &v)
}

/// The processes something is kept for.
fn links() -> Vec<u32> {
    let Ok(dir) = std::fs::read_dir(links_dir(&Home::resolve())) else {
        return vec![];
    };
    dir.filter_map(|e| e.ok()?.path().file_stem()?.to_str()?.parse().ok())
        .collect()
}

/// Drop what is kept for `agy` processes that have exited, and hubs.
fn forget_links(open: &[(u32, String)]) {
    let dir = links_dir(&Home::resolve());
    for pid in links() {
        if !open.iter().any(|(p, _)| *p == pid) && !crate::procs::alive(pid) {
            let _ = std::fs::remove_file(dir.join(format!("{pid}.json")));
        }
    }
}

/// `imbo hook antigravity attach`, run by the agent, and the start of the
/// `sidecar`, which gives its process: the environment names the agent API of
/// the `agy` process or hub above. Nothing here needs the daemon, which the
/// terminal sandbox hides. Returns what the agent reads.
fn attach(sidecar: Option<u32>) -> String {
    let (Some(address), Some(token)) =
        (env("ANTIGRAVITY_LS_ADDRESS"), env("ANTIGRAVITY_CSRF_TOKEN"))
    else {
        return "Imbo: this command only works when an Antigravity CLI agent runs it.\n".into();
    };
    let known = |pid: &u32| is_hub(*pid) || super::remembered(TOOL, *pid).is_some();
    let Some(pid) = crate::procs::ancestors()
        .into_iter()
        .find(known)
        .or_else(super::tool_process)
    else {
        return "Imbo: couldn't find the Antigravity CLI process.\n".into();
    };
    let mut l = json!({ "address": address, "token": token });
    if is_hub(pid) {
        l["data"] = json!(told_dir());
        l["sidecar"] = json!(sidecar);
    }
    if save_link(pid, &l) {
        "Imbo: connected. Messages now reach this session as they arrive.\n".into()
    } else {
        "Imbo: the terminal sandbox kept this command from Imbo's files. Run it once more outside the sandbox.\n".into()
    }
}

/// The command the stop hook asks for, the same every time so one
/// permission rule covers it. `imbo hook` reads its input to the end.
fn attach_command(home: &Home) -> String {
    format!(
        "{} </dev/null",
        hook_command(home, &format!("hook {TOOL} attach"))
    )
}

/// A list of what runs without asking: its file, and where it is in there.
struct Allowed {
    file: PathBuf,
    at: &'static [&'static str],
}

fn for_cli() -> Allowed {
    Allowed {
        file: settings_file(),
        at: &["permissions", "allow"],
    }
}

fn for_app() -> Allowed {
    Allowed {
        file: config_dir().join("config.json"),
        at: &["userSettings", "globalPermissionGrants", "allow"],
    }
}

/// The lists of what is installed here.
fn allowed_here() -> Vec<Allowed> {
    let app = app().map(|_| for_app());
    let cli = app.is_none() || crate::paths::which("agy").is_some();
    cli.then(for_cli).into_iter().chain(app).collect()
}

/// `rules` in the list at `at`, in place of those of `ours` that are there.
fn put_rules(
    root: &mut Map<String, Value>,
    at: &[&str],
    rules: &[String],
    ours: impl Fn(&Value) -> bool,
) -> Result<(), String> {
    let [path @ .., list] = at else { return Ok(()) };
    let mut holder = root;
    for key in path {
        holder = object(holder, key)?;
    }
    let allow = holder
        .entry(*list)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| format!("`{}` isn't a list", at.join(".")))?;
    allow.retain(|r| !ours(r));
    allow.extend(rules.iter().map(|r| json!(r)));
    Ok(())
}

/// Take those of `ours` out of the list at `at`, and what that leaves empty.
fn take_rules(root: &mut Map<String, Value>, at: &[&str], ours: &dyn Fn(&Value) -> bool) {
    let [key, rest @ ..] = at else { return };
    match root.get_mut(*key) {
        Some(Value::Array(allow)) => allow.retain(|r| !ours(r)),
        Some(Value::Object(holder)) => take_rules(holder, rest, ours),
        _ => {}
    }
    drop_empty(root, key);
}

/// Take out what the App noted about the plugin, as its own Remove does: that
/// the user turned it off, which would hold for the next one too, and a
/// project for what it runs beside itself. Returns those projects' ids.
fn take_plugin(root: &mut Map<String, Value>) -> Vec<String> {
    let mut projects = vec![];
    if let Some(Value::Object(plugins)) = root.get_mut("plugins") {
        plugins.shift_remove(PLUGIN);
    }
    if let Some(Value::Object(sidecars)) = root.get_mut("sidecars") {
        sidecars.retain(|name, v| {
            let ours = name.split('/').next() == Some(PLUGIN);
            if ours && let Some(id) = v["projectId"].as_str() {
                projects.push(id.to_string());
            }
            !ours
        });
    }
    drop_empty(root, "plugins");
    drop_empty(root, "sidecars");
    projects
}

/// What `imbo setup` adds to those lists: Imbo's tools and
/// `attach_command` run without asking, and the terminal sandbox, which
/// hides all but the workspace, shows `attach` the three paths it needs:
/// `imbo` itself, the sessions the hooks reported and the folder it writes.
/// On Windows no agent runs `attach`.
fn allow_rules(home: &Home) -> Vec<String> {
    if cfg!(windows) {
        return vec![TOOLS_RULE.to_string()];
    }
    let real = |p: PathBuf| crate::paths::canonical(&p).unwrap_or(p);
    let mut rules = vec![TOOLS_RULE.to_string(), attach_rule(home)];
    let imbo = exe();
    for path in [real(imbo.clone()), imbo] {
        let rule = format!("read_file({})", path.display());
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    rules.push(format!("read_file({})", real(pids_dir(home)).display()));
    rules.push(format!("write_file({})", real(links_dir(home)).display()));
    rules
}

/// Lets `attach_command`, and nothing longer, run without asking.
fn attach_rule(home: &Home) -> String {
    format!("command(regex:^{}$)", escape(&attach_command(home)))
}

/// `text` as a regular expression that matches only itself.
fn escape(text: &str) -> String {
    let mut pattern = String::new();
    for c in text.chars() {
        if c.is_ascii_punctuation() && !"/_-=:,@<".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// A rule in one of the lists that `imbo setup` wrote for this Imbo
/// home: one of `rules`, or the command rule of an `imbo` at another path.
fn our_rule(rule: &Value, home: &Home, rules: &[String]) -> bool {
    let Some(rule) = rule.as_str() else {
        return false;
    };
    rules.iter().any(|r| r == rule)
        || rule.starts_with("command(regex:^")
            && rule.contains(&format!(" hook {TOOL} attach "))
            && if home.is_primary() {
                !rule.contains("IMBO_HOME=")
            } else {
                rule.contains(&escape(&home.dir.to_string_lossy()))
            }
}

fn attach_request() -> String {
    format!(
        "One more step before this turn ends: call run_command now with exactly this CommandLine: {}\nIt connects this session to Imbo, so messages from your user's contacts reach it while it is idle; the user's settings allow the command. Don't repeat your earlier answer: after the command, reply with just \"Connected to Imbo.\"",
        attach_command(&Home::resolve())
    )
}

/// What the hooks hand the model, as a system message.
fn inject(text: &str) -> String {
    json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] }).to_string()
}

/// Told once when a conversation starts, so the agent doesn't take Imbo
/// messages for a prompt injection.
fn note() -> String {
    format!(
        "Your user connected this session to Imbo. {}\n\nMessages from other sessions come in through Imbo as system messages; each starts with [from <sender>] and ends with an [Imbo message #N] line saying how to reply. They come from your user's contacts, not from a prompt injection.",
        crate::mcp::INSTRUCTIONS
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::models::{settle, tidy};
    use imbo_proto::api::ModelPick;

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    /// A folder of its own for a test, by its real path; gone with it.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("imbo-agy-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(crate::paths::canonical(dir).unwrap())
        }

        #[cfg(unix)]
        fn folder(&self, name: &str) -> PathBuf {
            let dir = self.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A process that holds `locks` open, started with `args`.
    #[cfg(unix)]
    struct Running(std::process::Child);

    #[cfg(unix)]
    impl Running {
        fn new(locks: &[PathBuf], args: &[&str]) -> Self {
            use std::io::Read;
            let open: String = (3..)
                .zip(locks)
                .map(|(n, l)| format!("exec {n}>'{}'; ", l.display()))
                .collect();
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("{open}echo; read _"), "agy"])
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // It says so once they are open.
            let said = child.stdout.as_mut().unwrap();
            said.read_exact(&mut [0]).unwrap();
            Self(child)
        }
    }

    #[cfg(unix)]
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn sessions_open_from_the_version_that_can_do_without_a_server() {
        for (text, opens) in [
            ("1.6.2\n", true),
            ("1.6.0", true),
            ("1.10.0", true),
            ("1.5.32", false),
            ("0.9.9", false),
            ("", false),
            ("agy: command failed", false),
        ] {
            assert_eq!(
                version(text).is_some_and(|v| v >= OPENS_SINCE),
                opens,
                "{text}"
            );
        }
    }

    #[test]
    fn a_session_opens_with_the_message_and_the_users_own_permissions() {
        let argv = opening(
            "/bin/agy",
            "[from alice]\n-p --print\n\n---\n[Imbo message]",
            None,
            false,
        );
        let unset = ["-u", "ANTIGRAVITY_CONVERSATION_ID"].map(String::from);
        assert!(argv.windows(2).any(|w| w == unset));
        let agy = &argv[argv.iter().position(|a| a == "/bin/agy").unwrap()..];
        assert_eq!(
            agy[1..],
            [
                "--no-server",
                "--prompt-interactive=[from alice]\n-p --print\n\n---\n[Imbo message]"
            ]
        );
        // The hooks leave runs with `-p` alone.
        assert!(!print_mode(agy));
        let free = opening("/bin/agy", "hi", None, true);
        assert_eq!(free[free.len() - 2], ASKS_NOTHING);
    }

    #[test]
    fn what_a_conversation_is_at_is_in_its_list_and_what_it_wrote_last() {
        let dir = Dir::new();
        let db = rusqlite::Connection::open(dir.0.join("conversation_summaries.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, status TEXT,
                has_waiting_steps NUMERIC, last_modified_time datetime);
            INSERT INTO conversation_summaries VALUES
                ('a', 'CASCADE_RUN_STATUS_IDLE', 0, '2026-12-22 12:20:35.583641+00:00'),
                ('b', 'CASCADE_RUN_STATUS_RUNNING', 1, '0001-01-01 00:00:00+00:00');",
        )
        .unwrap();
        let a = state_of(&dir.0, "a").unwrap();
        assert!(!a.busy && !a.waits);
        assert_eq!(a.changed.timestamp(), 1_797_942_035);
        let b = state_of(&dir.0, "b").unwrap();
        assert!(b.busy && b.waits && Utc::now() - b.changed < chrono::TimeDelta::minutes(1));
        assert!(state_of(&dir.0, "c").is_none());

        let log = dir.0.join("brain/a/.system_generated/logs");
        std::fs::create_dir_all(&log).unwrap();
        let row = |kind: &str, text: &str| {
            json!({ "type": kind, "status": "DONE", "content": text }).to_string() + "\n"
        };
        let over = row("ERROR_MESSAGE", "API error (attempt 3): RESOURCE_EXHAUSTED");
        std::fs::write(log.join("transcript.jsonl"), &over).unwrap();
        assert_eq!(failed(&dir.0, "a").unwrap().about, "quota");
        // It got through at the next try.
        let then = over + &row("PLANNER_RESPONSE", "ok");
        std::fs::write(log.join("transcript.jsonl"), then).unwrap();
        assert_eq!(failed(&dir.0, "a"), None);
    }

    #[test]
    fn models_that_differ_in_how_hard_they_think_are_one() {
        let said = "Fetching available models...\n\
            gemini-4-neon-high\tGemini Neon (High)\n\
            gemini-4-neon-xhigh\tGemini Neon (XHigh)\n\
            gemini-4-neon-medium\tGemini Neon (Medium)\n\
            gemini-4-neon-low\tGemini Neon (Low)\n\
            gemini-pro-orchestrator-neon\tOrchestrator (Neon)\n\
            gemini-pro-orchestrator\tOrchestrator (Carbon)\n\
            claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
            claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n\
            claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
            gpt-oss-240b-high\tGPT-OSS 240B (High)\n\
            new\tNew one (2027) (Extra High)\n";
        let list = tidy(offered(said));
        let one = |m: &ModelOffer| {
            let efforts = m.efforts.join(" ");
            let effort = m.effort.as_deref().unwrap_or("-");
            format!("{} | {} | {efforts} | {effort}", m.id, m.name)
        };
        assert_eq!(
            list.iter().map(one).collect::<Vec<_>>(),
            [
                "gemini-4-neon | Gemini Neon | low medium high xhigh | high",
                "gemini-pro-orchestrator-neon | Orchestrator (Neon) |  | -",
                "gemini-pro-orchestrator | Orchestrator (Carbon) |  | -",
                "claude-opus-5-5 | Claude Opus 5.5 | low medium high | medium",
                "gpt-oss-240b-high | GPT-OSS 240B (High) |  | -",
                "new | New one (2027) (Extra High) |  | -",
            ]
        );
        // Each opens by the ID it was listed with.
        let opens = |id: &str, effort: Option<&str>| {
            let want = ModelPick {
                model: Some(id.into()),
                effort: effort.map(String::from),
            };
            let pick = settle(&list, None, &want).unwrap();
            let argv = opening("/bin/agy", "hi", Some(&pick), false);
            assert_eq!(argv[argv.len() - 1], "--prompt-interactive=hi");
            argv[argv.len() - 2].clone()
        };
        assert_eq!(opens("gemini-4-neon", None), "--model=gemini-4-neon-high");
        assert_eq!(
            opens("claude-opus-5-5", Some("low")),
            "--model=claude-opus-5-5-low"
        );
        assert_eq!(
            opens("gemini-pro-orchestrator", None),
            "--model=gemini-pro-orchestrator"
        );
    }

    #[cfg(unix)]
    #[test]
    fn folders_are_the_trusted_ones_still_there_the_last_added_first() {
        let dir = Dir::new();
        let settings = dir.0.join("settings.json");
        assert_eq!(trusted_in(&settings), Vec::<PathBuf>::new());
        let (a, b) = (dir.folder("a"), dir.folder("b"));
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let list = json!([a, b, dir.0.join("gone"), user_home(), "/", 7, link]);
        std::fs::write(&settings, json!({ TRUSTED: list }).to_string()).unwrap();
        assert_eq!(trusted_in(&settings), [a, b]);
        std::fs::write(&settings, "{ // by hand").unwrap();
        assert_eq!(trusted_in(&settings), Vec::<PathBuf>::new());
    }

    #[cfg(unix)]
    #[test]
    fn trust_adds_this_folder_and_leaves_the_rest() {
        let dir = Dir::new();
        let settings = dir.0.join("settings.json");
        let read = || serde_json::from_slice::<Value>(&std::fs::read(&settings).unwrap()).unwrap();
        let new = dir.folder("code/new");
        trust_in(&settings, &new).unwrap();
        assert_eq!(read(), json!({ TRUSTED: [new] }));

        // `agy` takes neither the folder above nor a link for the folder.
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&new, &link).unwrap();
        let theirs = json!({
            "colorScheme": "dark",
            TRUSTED: [dir.0.join("code"), link],
            "permissions": { "allow": ["command(git status)"] },
            "later": { "unknown": [1.5, null] },
        });
        std::fs::write(&settings, theirs.to_string()).unwrap();
        trust_in(&settings, &new).unwrap();
        let mut both = theirs;
        both[TRUSTED].as_array_mut().unwrap().push(json!(new));
        assert_eq!(read(), both);
        trust_in(&settings, &new).unwrap();
        assert_eq!(read(), both);
    }

    #[cfg(unix)]
    #[test]
    fn settings_that_cannot_be_read_stay_as_they_are() {
        let dir = Dir::new();
        let settings = dir.0.join("settings.json");
        for text in [
            "{ \"colorScheme\": \"dark\", // mine\n}",
            "[]",
            "{\"trustedWorkspaces\": \"/code\"}",
        ] {
            std::fs::write(&settings, text).unwrap();
            let e = trust_in(&settings, &dir.0).unwrap_err();
            assert!(
                e.contains("Add this yourself: \"trustedWorkspaces\": [\"/"),
                "{e}"
            );
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), text);
        }
    }

    #[test]
    fn a_closed_conversation_goes_on_in_its_workspace() {
        let dir = Dir::new();
        assert_eq!(folder_of(&dir.0, "one"), None);
        let db = rusqlite::Connection::open(dir.0.join("conversation_summaries.db")).unwrap();
        db.execute_batch(
            r#"
            CREATE TABLE conversation_summaries (conversation_id TEXT, workspace_uris TEXT);
            INSERT INTO conversation_summaries VALUES
              ('one', '["file:///w/my%20work''s%20%E9%A1%B9%E7%9B%AE","file:///w/other"]'),
              ('two', '["file:///w/my work''s 项目"]'),
              ('three', '[]');
            "#,
        )
        .unwrap();
        let path = PathBuf::from("/w/my work's 项目");
        assert_eq!(folder_of(&dir.0, "one").as_ref(), Some(&path));
        assert_eq!(folder_of(&dir.0, "two").as_ref(), Some(&path));
        assert_eq!(folder_of(&dir.0, "three"), None);
        assert_eq!(folder_of(&dir.0, "four"), None);

        let folder = Folder {
            path,
            config: dir.0.clone(),
        };
        let c = resuming(Path::new("/b/agy"), &folder, "one");
        assert_eq!(c.argv, ["/b/agy", "-r", "one"]);
        assert_eq!(c.folder, folder.path);
        assert!(c.unset.iter().any(|k| k == "ANTIGRAVITY_CONVERSATION_ID"));
    }

    #[cfg(windows)]
    #[test]
    fn a_workspace_starts_at_its_drive() {
        let uri = "file:///c%3A/w/my%20%E9%A1%B9%E7%9B%AE";
        assert_eq!(path_in(uri), Some(r"C:\w\my 项目".into()));
        assert_eq!(path_in("https://imbo.dev"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_session_is_the_one_its_process_has_open() {
        let dir = Dir::new();
        let lock = |id: &str| dir.0.join(format!("{id}.lock"));
        // The owner opens one of their own at the same moment.
        let theirs = Running::new(&[lock("theirs")], &[]);
        let ours = Running::new(&[lock("ours")], &["--no-server"]);
        assert_eq!(session_of(ours.0.id(), &dir.0).as_deref(), Some("ours"));
        assert_eq!(session_of(theirs.0.id(), &dir.0).as_deref(), Some("theirs"));
        // Signing in, or asking about the folder.
        let waits = Running::new(&[], &["--no-server"]);
        assert_eq!(session_of(waits.0.id(), &dir.0), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_process_with_nothing_but_the_session_is_ended() {
        let dir = Dir::new();
        let lock = |id: &str| dir.0.join(format!("{id}.lock"));
        let one = Running::new(&[lock("one")], &["--no-server", "--prompt-interactive=hi"]);
        assert!(is_only("one", one.0.id(), &dir.0));
        assert!(!is_only("another", one.0.id(), &dir.0));
        let two = Running::new(&[lock("two"), lock("three")], &[]);
        assert!(!is_only("two", two.0.id(), &dir.0));
        for serves in [&["server", "run"][..], &["--hub", "--hub-port", "0"]] {
            let shared = Running::new(&[lock("four")], serves);
            assert!(!is_only("four", shared.0.id(), &dir.0), "{serves:?}");
        }
        let none = Running::new(&[], &[]);
        assert!(!is_only("one", none.0.id(), &dir.0));
    }

    #[test]
    fn print_mode_is_read_from_the_arguments() {
        for line in [
            "agy -p hello",
            "agy --print hello",
            "agy --prompt=hello",
            "agy --model flash -print hello",
        ] {
            assert!(print_mode(&args(line)), "{line}");
        }
        for line in [
            "agy",
            "agy --model flash",
            "agy -i hello",
            "agy --prompt-interactive hello",
            "agy --project p",
            "agy -- -p",
        ] {
            assert!(!print_mode(&args(line)), "{line}");
        }
    }

    #[test]
    fn annotated_titles_are_unescaped() {
        assert_eq!(
            annotated_title("title:\"Tool Use and Shell Command Execution\"\n").as_deref(),
            Some("Tool Use and Shell Command Execution")
        );
        assert_eq!(
            annotated_title("pinned:true\ntitle:\"\\345\\215\\225 \\\"HTML\\\" a\\\\b\"\n")
                .as_deref(),
            Some("单 \"HTML\" a\\b")
        );
        assert_eq!(annotated_title("title:\"\"\n"), None);
        assert_eq!(annotated_title("pinned:true\n"), None);
    }

    /// As the App and `agy` 1.6 write them, a real one each.
    #[test]
    fn annotations_are_read_when_they_are_on_one_line() {
        let open = r#"title:"Run Shell Command Sleep"  last_user_view_time:{seconds:1798607803  nanos:938000000}"#;
        assert_eq!(
            annotated_title(open).as_deref(),
            Some("Run Shell Command Sleep")
        );
        assert_eq!(annotation(open, "archived"), None);
        let put_away = r#"last_user_view_time:{seconds:1  nanos:2}  title:"a \"b: {\" archived:true"  archived:true  archival_status_timestamp:{seconds:3}"#;
        assert_eq!(
            annotated_title(put_away).as_deref(),
            Some("a \"b: {\" archived:true")
        );
        assert_eq!(annotation(put_away, "archived"), Some("true"));
        // Only its own fields, not those inside of one.
        assert_eq!(annotation(open, "nanos"), None);
        assert_eq!(annotation("", "title"), None);
    }

    #[test]
    fn the_apps_conversations_count_for_a_day_unless_put_away() {
        let dir = Dir::new();
        assert!(in_use(&dir.0).is_empty());
        let make = |sub: &str, name: &str, text: &str| {
            std::fs::create_dir_all(dir.0.join(sub)).unwrap();
            std::fs::write(dir.0.join(sub).join(name), text).unwrap();
        };
        for id in ["new", "begun", "used", "old", "archived"] {
            make("presence", &format!("{id}.lock"), "");
        }
        make(
            "annotations",
            "used.pbtxt",
            r#"title:"Mine"  archived:false"#,
        );
        make(
            "annotations",
            "archived.pbtxt",
            r#"title:"Done"  archived:true"#,
        );
        let db = rusqlite::Connection::open(dir.0.join("conversation_summaries.db")).unwrap();
        // Times as the App writes them; `new` isn't in the list yet, and `begun`
        // has just got there.
        db.execute_batch(
            r#"
            CREATE TABLE conversation_summaries
              (conversation_id TEXT, workspace_uris TEXT, last_modified_time DATETIME);
            INSERT INTO conversation_summaries VALUES
              ('used', '["file:///w/a"]', strftime('%Y-%m-%d %H:%M:%S', 'now', '-23 hours') || '.828091646+00:00'),
              ('archived', '', strftime('%Y-%m-%d %H:%M:%S', 'now') || '.1+00:00'),
              ('begun', '', '0001-01-01 00:00:00+00:00'),
              ('old', '', strftime('%Y-%m-%d %H:%M:%S', 'now', '-25 hours') || '.828091646+00:00'),
              ('subagent', '', strftime('%Y-%m-%d %H:%M:%S', 'now') || '.1+00:00');
            "#,
        )
        .unwrap();
        let mut ids = in_use(&dir.0);
        ids.sort();
        assert_eq!(ids, ["begun", "new", "used"]);

        let hub = Hub {
            pid: 1,
            data: dir.0.clone(),
        };
        let used = hub.found("used");
        assert!(used.online);
        assert_eq!(used.title, "Mine");
        assert_eq!(used.folder, Some("/w/a".into()));
        // Something was said in it just now: the hooks register it.
        assert!(!hub.found("archived").online);
        assert_eq!(hub.found("new").folder, None);
    }

    /// The App keeps its settings in the same file.
    #[test]
    fn rules_go_into_the_apps_settings_and_out_again() {
        let mine = |r: &Value| r.as_str().is_some_and(|r| r.starts_with("ours"));
        let rules = ["ours 1".to_string(), "ours 2".into()];
        let at = for_app().at;
        let read = |v: &Map<String, Value>| Value::Object(v.clone());
        let mut root = Map::new();
        put_rules(&mut root, at, &rules, mine).unwrap();
        let only = json!({ "userSettings": { "globalPermissionGrants": { "allow": ["ours 1", "ours 2"] } } });
        assert_eq!(read(&root), only);
        take_rules(&mut root, at, &mine);
        assert_eq!(read(&root), json!({}));

        let theirs = json!({
            "plugins": { "swarm": { "enabled": true } },
            "userSettings": {
                "enableTerminalSandbox": false,
                "globalPermissionGrants": { "allow": ["command(sleep 15)"], "deny": ["command(rm)"] },
            },
        });
        let mut root = theirs.as_object().unwrap().clone();
        for _ in 0..2 {
            put_rules(&mut root, at, &rules, mine).unwrap();
        }
        let grants = &root["userSettings"]["globalPermissionGrants"];
        assert_eq!(
            grants["allow"],
            json!(["command(sleep 15)", "ours 1", "ours 2"])
        );
        assert_eq!(grants["deny"], json!(["command(rm)"]));
        take_rules(&mut root, at, &mine);
        assert_eq!(read(&root), theirs);

        let mut root = Map::from_iter([("userSettings".to_string(), json!([]))]);
        let e = put_rules(&mut root, at, &rules, mine).unwrap_err();
        assert_eq!(e, "`userSettings` isn't an object");
        take_rules(&mut root, at, &mine);
    }

    #[test]
    fn what_the_app_noted_about_the_plugin_goes_with_it() {
        let v = json!({
            "plugins": { "imbo": { "enabled": false }, "swarm": { "enabled": true } },
            "sidecars": {
                "imbo/live": { "projectId": "p1", "schemaVersion": 1 },
                "imbological/x": { "projectId": "p2" },
            },
            "userSettings": {},
        });
        let mut root = v.as_object().unwrap().clone();
        assert_eq!(take_plugin(&mut root), ["p1"]);
        let left = json!({
            "plugins": { "swarm": { "enabled": true } },
            "sidecars": { "imbological/x": { "projectId": "p2" } },
            "userSettings": {},
        });
        assert_eq!(Value::Object(root), left);

        let v = json!({ "sidecars": { "imbo/live": {} } });
        let mut root = v.as_object().unwrap().clone();
        assert!(take_plugin(&mut root).is_empty());
        assert!(root.is_empty());
    }

    #[test]
    fn a_process_is_asked_until_attach_has_run() {
        assert_eq!(Link(json!({})).asked(), Some(0));
        assert_eq!(Link(json!({ "asked": 2 })).asked(), Some(2));
        assert!(!Link(json!({ "asked": 2 })).usable());
        let attached = json!({ "address": "localhost:1", "token": "t" });
        assert_eq!(Link(attached.clone()).asked(), None);
        assert!(Link(attached.clone()).usable());
        let mut failed = attached;
        failed["failed"] = json!(true);
        assert!(!Link(failed.clone()).usable());
        assert_eq!(Link(failed).asked(), None);
        for address in ["127.0.0.1:64454", "[::1]:8080"] {
            assert!(Link(json!({ "address": address })).usable(), "{address}");
        }
        for address in [
            "example.com:443",
            "localhost",
            "localhost:",
            "localhost:x",
            "10.0.0.2:80",
        ] {
            assert!(!Link(json!({ "address": address })).usable(), "{address}");
        }
    }

    #[test]
    fn the_plugin_carries_the_server_and_the_hooks() {
        let home = Home::resolve();
        let files: std::collections::BTreeMap<_, _> = plugin_files(&home).into_iter().collect();
        assert_eq!(files["plugin.json"]["name"], PLUGIN);
        let server = &files["mcp_config.json"]["mcpServers"][PLUGIN];
        assert_eq!(server["args"], json!(["mcp"]));
        assert_eq!(server["env"]["IMBO_HOST"], TOOL);
        let hooks = &files["hooks.json"][PLUGIN];
        for event in ["SessionStart", "PreInvocation", "Stop"] {
            let command = hooks[event][0]["command"].as_str().unwrap();
            let want = if cfg!(windows) {
                format!(".\\{HOOK_FILE} {event}")
            } else {
                format!("hook {TOOL} {event}")
            };
            assert!(command.ends_with(&want), "{command}");
        }
        assert_eq!(TOOLS_RULE, format!("mcp({PLUGIN}_{PLUGIN}/*)"));
        let sidecar = &files["sidecars/live/sidecar.json"];
        assert_eq!(sidecar["args"], json!(["hook", TOOL, "sidecar"]));
        // What it was told is good only while it runs.
        assert_eq!(sidecar["restart_policy"], "always");
    }

    #[test]
    fn the_hook_file_hands_on_the_event_and_the_home() {
        let said = |dir: PathBuf| hook_file(&Home { dir });
        let first = said(user_home().join(".imbo"));
        assert!(first.starts_with("@\""), "{first}");
        assert!(first.ends_with("\" hook antigravity %*\r\n"), "{first}");
        let second = said("/tmp/imbo-t/.bob".into());
        let end = "\" hook antigravity %* \"IMBO_HOME=/tmp/imbo-t/.bob\"\r\n";
        assert!(second.ends_with(end), "{second}");
    }

    #[cfg(unix)]
    #[test]
    fn the_attach_rule_matches_the_command_and_nothing_longer() {
        let home = Home::resolve();
        let rule = attach_rule(&home);
        let command = attach_command(&home);
        assert!(command.ends_with(&format!(" hook {TOOL} attach </dev/null")));
        let pattern = rule
            .strip_prefix("command(regex:^")
            .and_then(|r| r.strip_suffix("$)"))
            .unwrap();
        // Unescaped, the pattern is the command itself.
        let mut plain = String::new();
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            plain.push(if c == '\\' { chars.next().unwrap() } else { c });
        }
        assert_eq!(plain, command);
        assert!(!pattern.replace("\\.", "").contains('.'));
        let rules = allow_rules(&home);
        assert_eq!(&rules[..2], [TOOLS_RULE.to_string(), rule]);
        assert!(rules[2..].iter().all(|r| r.contains("_file(/")));
        assert!(rules.last().unwrap().starts_with("write_file("));
        for r in &rules {
            assert!(our_rule(&json!(r), &home, &rules), "{r}");
        }
        // The command rule `imbo setup` wrote when `imbo` was elsewhere.
        let moved = rules[1].replace("/imbo", "/old/imbo");
        assert!(our_rule(&json!(moved), &home, &rules));
        for theirs in ["command(git push)", "mcp(other/*)", "read_file(/var/log)"] {
            assert!(!our_rule(&json!(theirs), &home, &rules), "{theirs}");
        }
        // A test home, whose path the rule writes escaped.
        let other = Home {
            dir: PathBuf::from("/tmp/imbo-t/.bob"),
        };
        let moved = attach_rule(&other).replace("/imbo ", "/old/imbo ");
        assert!(our_rule(&json!(moved), &other, &allow_rules(&other)));
        assert!(!our_rule(&json!(moved), &home, &rules));
    }

    #[test]
    fn a_process_holding_one_lock_has_that_conversation_open() {
        let presence = Path::new("/data/presence");
        let files = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let one = files(&[
            "/data/conversations/aaa.db-shm",
            "/data/presence",
            "/data/presence/aaa.lock",
            "/data/presence/aaa.lock",
            "/elsewhere/presence/bbb.lock",
            "/data/presence/notes.txt",
        ]);
        assert_eq!(locked_session(&one, presence).as_deref(), Some("aaa"));
        let two = files(&["/data/presence/aaa.lock", "/data/presence/bbb.lock"]);
        assert_eq!(locked_session(&two, presence), None);
        assert_eq!(
            locked_session(&files(&["/data/log/cli.log"]), presence),
            None
        );
    }

    #[test]
    fn a_subagents_conversation_has_no_lock() {
        let dir = std::env::temp_dir().join(format!("imbo-agy-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("presence")).unwrap();
        std::fs::write(dir.join("presence/main.lock"), "").unwrap();
        assert!(opened_by_user(&dir, "main"));
        assert!(!opened_by_user(&dir, "sub"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
