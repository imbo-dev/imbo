//! Claude Code: the session's MCP process registers its messaging socket and
//! token with the daemon; the daemon writes an auth line and a user line.
//! The socket format is not in Claude Code's public docs (risk in DESIGN §28).

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;
use base64::Engine;
use futures::future::BoxFuture;
use imbo_proto::api::{
    Activity, AskContent, DRAFT_OTHER, DRAFT_QUOTA, DRAFT_SIGNED_OUT, DoneResponse, MessageView,
    Model, ModelOffer,
};
use imbo_proto::local::{LocalFile, LocalRequest, NoResume, ResumeCommand};
use imbo_proto::socket;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use super::homes::{self, Homes, Row};
use super::models::{NoModel, Pick, claude_name};
use super::mods::{self, Mods, marketplace_name};
use super::{
    Adapter, CONNECTED, Change, Connected, Doing, Drafter, Folder, Found, Install, Launch, NoDraft,
    Paste, PastedImage, Quiet, REFUSED, Registration, changed, clean_argv, command, complaint, env,
    hook_command, in_a_window, new_enough, no_record, open_elsewhere, other, run_in, server_env,
};
use crate::local::Local;
use crate::paths::{Home, exe, tilde, user_home};
use crate::procs::alive;
use crate::{render, ui};

mod model;
mod turn;

/// 2.1.247 connects, but what is sent to its socket never shows up in the
/// session, and Imbo can't tell.
const MIN_VERSION: [u32; 3] = [2, 1, 248];

pub static CLAUDE: Claude = Claude {
    sessions: Mutex::new(BTreeMap::new()),
    moved: Mutex::new(BTreeMap::new()),
    turns: Mutex::new(BTreeMap::new()),
    mods: Mods::new(model::choices),
    lists: model::Lists::new(),
};

/// Inserts that may fail in a row before a session falls back to the
/// prompt hook (FLOW-DELIVER).
const MAX_INJECT_FAILURES: u32 = 3;

pub struct Claude {
    /// Sessions the daemon knows of, by session ID; one per Claude Code
    /// process.
    sessions: Mutex<BTreeMap<String, Session>>,
    /// Session IDs windows switched away from with /resume, /clear or
    /// /branch, to the one each has open now: the window's tool process
    /// keeps the ID it started with.
    moved: Mutex<BTreeMap<String, String>>,
    turns: Mutex<BTreeMap<String, turn::Turn>>,
    mods: Mods,
    lists: model::Lists,
}

/// What the session's tool process registered: its Claude Code process,
/// the config directory it keeps its files in, and the messaging socket to
/// insert through.
struct Session {
    pid: u32,
    dir: PathBuf,
    socket: Option<String>,
    token: Option<String>,
    failures: u32,
    /// Not listed yet, see [`is_spare`].
    spare: bool,
}

/// Liveness and title of a session's Claude Code process.
fn found(session_id: &str, pid: u32, dir: &Path) -> Found {
    let online = alive(pid);
    let title = if online {
        title(pid, dir).unwrap_or_default()
    } else {
        String::new()
    };
    Found {
        session_id: session_id.into(),
        title,
        online,
        folder: crate::procs::cwd(pid),
    }
}

impl Claude {
    /// The process and the config directory of an open session.
    fn at(&self, session_id: &str) -> Option<(u32, PathBuf)> {
        let map = self.sessions.lock().unwrap();
        map.get(session_id).map(|s| (s.pid, s.dir.clone()))
    }
}

impl Adapter for Claude {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_CLAUDE
    }

    fn name(&self) -> &'static str {
        "Claude Code"
    }

    /// Claude Code gives its MCP processes and shell commands the session
    /// in the environment.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        env("CLAUDE_CODE_SESSION_ID")
    }

    fn owns_mcp(&self, _client: &str) -> bool {
        self.session(&[]).is_some()
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &["CLAUDE_CONFIG_DIR"]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_MESSAGING_SOCKET",
            "CLAUDE_CODE_MESSAGING_TOKEN",
        ]
    }

    fn announce(&self) -> Option<Registration> {
        if one_off() {
            return None;
        }
        Some(registration(self.session(&[])?))
    }

    /// A one-off run only becomes a session when it uses Imbo (API-LOCAL-001).
    fn announce_call(&self, session_id: &str) -> Option<Registration> {
        if one_off() {
            Some(registration(session_id.into()))
        } else {
            None
        }
    }

    /// Failures in a row are kept while the same process re-registers the
    /// same socket.
    fn register(&self, mut r: Registration) -> Option<Found> {
        let dir = r
            .config_dir
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(config_dir);
        let mut map = self.sessions.lock().unwrap();
        if let Some(now) = current(r.pid, &dir).filter(|now| *now != r.session_id) {
            switch(
                &mut map,
                &mut self.moved.lock().unwrap(),
                &r.session_id,
                &now,
            );
            r.session_id = now;
        }
        // Its hooks aren't given the socket its tool process has.
        if r.messaging_socket.is_none()
            && let Some(s) = map.get(&r.session_id).filter(|s| s.pid == r.pid)
        {
            r.messaging_socket = s.socket.clone();
            r.messaging_token = s.token.clone();
        }
        let failures = match map.get(&r.session_id) {
            Some(s)
                if s.pid == r.pid
                    && s.socket == r.messaging_socket
                    && s.token == r.messaging_token =>
            {
                s.failures
            }
            _ => 0,
        };
        let known = map.get(&r.session_id).is_some_and(|s| !s.spare);
        let session = Session {
            pid: r.pid,
            spare: !known && is_spare(&r.session_id, r.pid, &dir),
            dir,
            socket: r.messaging_socket,
            token: r.messaging_token,
            failures,
        };
        let f = (!session.spare).then(|| found(&r.session_id, session.pid, &session.dir));
        if map.get(&r.session_id).map(|s| &s.dir) != Some(&session.dir) {
            super::remember_dir(DIRS, &r.session_id, &session.dir);
        }
        map.insert(r.session_id, session);
        f
    }

    /// A terminal command inside a session that hasn't registered: found
    /// through `~/.claude/sessions`, with no socket to insert through.
    fn adopt(&self, session_id: &str) -> Option<Found> {
        let mut map = self.sessions.lock().unwrap();
        if !map.contains_key(session_id) {
            let pid = pid_for(session_id)?;
            match map
                .iter()
                .find(|(_, s)| s.pid == pid)
                .map(|(id, _)| id.clone())
            {
                Some(before) => switch(
                    &mut map,
                    &mut self.moved.lock().unwrap(),
                    &before,
                    session_id,
                ),
                None => {
                    let session = Session {
                        pid,
                        dir: config_dir(),
                        socket: None,
                        token: None,
                        failures: 0,
                        spare: false,
                    };
                    map.insert(session_id.into(), session);
                }
            }
        }
        let s = map.get_mut(session_id)?;
        s.spare = false;
        Some(found(session_id, s.pid, &s.dir))
    }

    fn poll_every(&self) -> Duration {
        Duration::from_millis(2500)
    }

    /// Re-check the registered processes and titles; closed ones are
    /// forgotten.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        let mut map = self.sessions.lock().unwrap();
        map.retain(|_, s| alive(s.pid));
        let switched: Vec<(String, String)> = map
            .iter()
            .filter_map(|(id, s)| {
                Some((id.clone(), current(s.pid, &s.dir).filter(|now| now != id)?))
            })
            .collect();
        for (before, now) in switched {
            switch(&mut map, &mut self.moved.lock().unwrap(), &before, &now);
        }
        for (id, s) in map.iter_mut().filter(|(_, s)| s.spare) {
            s.spare = is_spare(id, s.pid, &s.dir);
        }
        let open = map.iter().filter(|(_, s)| !s.spare);
        let list = open.map(|(id, s)| found(id, s.pid, &s.dir)).collect();
        Box::pin(std::future::ready(Ok(list)))
    }

    fn current_id(&self, session_id: &str) -> Option<String> {
        self.moved.lock().unwrap().get(session_id).cloned()
    }

    fn channel(&self, session_id: &str) -> &'static str {
        match self.sessions.lock().unwrap().get(session_id) {
            Some(Session {
                socket: Some(_),
                token: Some(_),
                failures,
                ..
            }) if *failures < MAX_INJECT_FAILURES => "inject",
            _ => "prompt_hook",
        }
    }

    /// Without a working socket the session gets its messages through the
    /// prompt hook (API-LOCAL-003).
    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        match self.channel(session_id) {
            "inject" => Ok(()),
            _ => Err("prompt-hook-fallback"),
        }
    }

    /// Tried 3 times; after that the session falls back to the prompt hook.
    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let channel = {
                let map = self.sessions.lock().unwrap();
                map.get(session_id)
                    .and_then(|s| Some((s.socket.clone()?, s.token.clone()?)))
            };
            let Some((sock, tok)) = channel else {
                return Err("no messaging socket".into());
            };
            let text = render::for_claude(m, files);
            let mut last_err = String::new();
            let mut done = false;
            for attempt in 0..MAX_INJECT_FAILURES {
                match inject(&sock, &tok, &text).await {
                    Ok(()) => {
                        done = true;
                        break;
                    }
                    Err(e) => {
                        warn!(msg = m.id, session = %session_id, attempt = attempt + 1, error = %e, "claude insert failed");
                        last_err = e;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                }
            }
            if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
                s.failures = if done { 0 } else { MAX_INJECT_FAILURES };
            }
            if done {
                info!(msg = m.id, session = %session_id, "inserted into Claude Code session");
                Ok(())
            } else {
                warn!(session = %session_id, "insert failed 3 times; this session now gets messages through the prompt hook");
                Err(last_err)
            }
        })
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let channel = {
                let map = self.sessions.lock().unwrap();
                map.get(session_id)
                    .and_then(|s| Some((s.socket.clone()?, s.token.clone()?)))
            };
            let Some((sock, tok)) = channel else {
                return Err("no messaging socket".into());
            };
            let text = format!(
                "<cross-session-message from=\"did:imbo:imbo\" from-name=\"Imbo\">\n{text}\n</cross-session-message>"
            );
            inject(&sock, &tok, &text).await
        })
    }

    fn opens(&self) -> bool {
        true
    }

    fn folders(&self) -> Vec<Folder> {
        trusted_folders()
    }

    /// Trust covers the folders below. In a Git repository Claude Code only
    /// ever asks about, and notes down, its root.
    fn trusted(&self, path: &Path) -> Option<Folder> {
        covered(&trusted_folders(), path)
    }

    fn trust<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Folder, String>> {
        Box::pin(async move {
            let path = path.to_path_buf();
            let done = tokio::task::spawn_blocking(move || {
                let folders = trusted_folders();
                if let Some(f) = covered(&folders, &path) {
                    return Ok(f);
                }
                let near = super::nearest(&folders, &path);
                let config = near.map_or_else(default_dir, |f| f.config.clone());
                trust_in(&config, &path)?;
                Ok(Folder { path, config })
            });
            done.await.map_err(|e| e.to_string())?
        })
    }

    fn opens_free(&self) -> bool {
        true
    }

    fn launch(
        &self,
        folder: &Folder,
        _first: &str,
        pick: Option<&Pick>,
        _free: bool,
    ) -> Option<Launch> {
        let claude = claude_bin()?.to_string_lossy().into_owned();
        let id = uuid::Uuid::new_v4().to_string();
        let more = [plugin_args(), model::args(pick)].concat();
        let mut argv = vec![claude.as_str(), "--session-id", &id];
        argv.extend(more.iter().map(String::as_str));
        let argv = if folder.config == default_dir() {
            clean_argv(&[], &["CLAUDE_CONFIG_DIR"], &argv)
        } else {
            clean_argv(&[("CLAUDE_CONFIG_DIR", &folder.config)], &[], &argv)
        };
        Some(Launch {
            argv,
            session_id: Some(id),
            said: false,
        })
    }

    /// `claude --bg` picks the session's ID itself and prints its start.
    fn launch_quiet<'a>(
        &'a self,
        folder: &'a Folder,
        key: &'a str,
        pick: Option<&'a Pick>,
    ) -> BoxFuture<'a, Result<Quiet, String>> {
        Box::pin(async move {
            let (f, key) = (folder.clone(), key.to_string());
            let args = [plugin_args(), model::args(pick)].concat();
            let text =
                tokio::task::spawn_blocking(move || background(&f.config, &f.path, &args, &key))
                    .await
                    .map_err(|e| format!("Imbo couldn't open it: {e}"))??;
            let short =
                opened(&text).ok_or("Claude Code opened it but didn't say which session it is.")?;
            Ok(Quiet {
                session_id: short.into(),
                attach: format!("claude attach {short}"),
            })
        })
    }

    /// `claude --bg` goes on without the daemon that ran it, and says which
    /// session it is in its output file.
    fn half_open<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let log = output(key);
            let until = std::time::Instant::now() + OPENS_WITHIN;
            let short = loop {
                let text = std::fs::read_to_string(&log).ok()?;
                let short = opened(&text).map(String::from);
                if short.is_some() || std::time::Instant::now() > until {
                    break short;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            };
            let _ = std::fs::remove_file(&log);
            short
        })
    }

    fn opens_quietly(&self) -> bool {
        true
    }

    /// Without the plugin's helper, the transcript says what it ran on last.
    fn model(&self, session_id: &str) -> Option<Model> {
        let (pid, dir) = self.at(session_id)?;
        if self.mods.attended(pid) {
            return self.mods.model(pid);
        }
        if model::settling() {
            return None;
        }
        let file = read(&dir.join("sessions").join(format!("{pid}.json")))?;
        let fixed = model::fixed(&file, model::installed())?;
        let mut turns = self.turns.lock().unwrap();
        let (id, effort) = turns.get_mut(session_id)?.answered()?.clone();
        Some(Model {
            name: claude_name(&id),
            id: Some(id),
            effort,
            fixed: Some(fixed.into()),
        })
    }

    fn models<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let (pid, _) = self.at(session_id).ok_or(NoModel("closed", None))?;
            self.mods.models(pid).await
        })
    }

    fn set_model<'a>(
        &'a self,
        session_id: &'a str,
        pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(async move {
            let (pid, _) = self.at(session_id).ok_or(NoModel("closed", None))?;
            self.mods.set(pid, pick).await
        })
    }

    fn picks(&self) -> bool {
        true
    }

    fn models_for_new<'a>(
        &'a self,
        folder: Option<&'a Folder>,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(model::of_new(&self.lists, folder))
    }

    fn mods(&self) -> Option<&Mods> {
        Some(&self.mods)
    }

    fn hook<'a>(&'a self, event: &'a str, input: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(mods::hook(&model::OURS, event, input))
    }

    fn loads_itself(&self) -> bool {
        true
    }

    /// Told to stop, Claude Code tidies up and prints how to come back.
    fn end<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), Option<String>>> {
        Box::pin(async move {
            let (pid, dir) = {
                let map = self.sessions.lock().unwrap();
                let s = map.get(session_id).ok_or(None)?;
                (s.pid, s.dir.clone())
            };
            let f = read(&dir.join("sessions").join(format!("{pid}.json"))).ok_or(None)?;
            if f.session_id.as_deref() != Some(session_id) || !alive(pid) {
                return Err(None);
            }
            if f.job_id.is_some() {
                let folder = Folder {
                    path: PathBuf::new(),
                    config: dir,
                };
                return Ok(self.close(&folder, session_id).await?);
            }
            if !crate::procs::ask_to_end(pid) {
                return Err(None);
            }
            for _ in 0..100 {
                if !alive(pid) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(Some("Claude Code didn't close within 10 seconds.".into()))
        })
    }

    fn close<'a>(
        &'a self,
        folder: &'a Folder,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let claude =
                claude_bin().ok_or("Claude Code isn't installed where Imbo can find it.")?;
            let mut cmd = std::process::Command::new(claude);
            // It is known by the start of its ID.
            cmd.args(["stop", session_id.get(..8).unwrap_or(session_id)])
                .stdin(std::process::Stdio::null());
            in_dir(&mut cmd, &folder.config);
            let mut cmd = tokio::process::Command::from(cmd);
            let out =
                tokio::time::timeout(Duration::from_secs(10), cmd.kill_on_drop(true).output())
                    .await
                    .map_err(|_| "Claude Code didn't close within 10 seconds.".to_string())?
                    .map_err(|e| e.to_string())?;
            if out.status.success() {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
            }
        })
    }

    fn closed(&self, session_id: &str) -> Result<Folder, NoResume> {
        claude_bin().ok_or_else(no_program)?;
        closed_in(record_dirs(session_id), session_id)
    }

    fn resume(&self, folder: &Folder, session_id: &str) -> Result<ResumeCommand, NoResume> {
        let claude = claude_bin().ok_or_else(no_program)?;
        let dirs = record_dirs(session_id);
        // Directories that share their records each list their own windows.
        if dirs.iter().any(|d| open_in(d, session_id)) {
            return Err(open_elsewhere());
        }
        let mode = find_in(dirs, session_id).and_then(|(_, t)| started(&t)?.mode);
        let known = background_id(&folder.config, session_id);
        let args = resuming(session_id, mode, known, plugin_args());
        let claude = claude.to_string_lossy();
        let argv: Vec<&str> = std::iter::once(&*claude)
            .chain(args.iter().map(String::as_str))
            .collect();
        Ok(if folder.config == default_dir() {
            in_a_window(folder, &[], &["CLAUDE_CONFIG_DIR"], &argv)
        } else {
            let set = [("CLAUDE_CONFIG_DIR", folder.config.as_path())];
            in_a_window(folder, &set, &[], &argv)
        })
    }

    /// From the session's own file, and for what it waits for, the file of
    /// the background service. Neither format is in Claude Code's public
    /// docs (risk in DESIGN §28).
    fn doing<'a>(
        &'a self,
        _folder: &'a Folder,
        session_id: &'a str,
    ) -> BoxFuture<'a, Option<Doing>> {
        let at = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|s| (s.pid, s.dir.clone()));
        Box::pin(std::future::ready(
            at.and_then(|(pid, dir)| doing(pid, &dir)),
        ))
    }

    fn activity(&self, session_id: &str) -> Option<Activity> {
        let (pid, dir) = {
            let map = self.sessions.lock().unwrap();
            let s = map.get(session_id)?;
            self.turns
                .lock()
                .unwrap()
                .retain(|id, _| map.contains_key(id));
            (s.pid, s.dir.clone())
        };
        let f = read(&dir.join("sessions").join(format!("{pid}.json")))
            .filter(|f| f.session_id.as_deref() == Some(session_id))?;
        let mut turns = self.turns.lock().unwrap();
        let turn = turns.entry(session_id.into()).or_default();
        turn.activity(&f, session_id, &dir)
    }

    fn asks_imbo(&self, session_id: &str) -> bool {
        self.at(session_id).is_some()
    }

    fn compacts(&self, session_id: &str) -> bool {
        let at = self.at(session_id);
        at.is_some_and(|(pid, _)| self.mods.compacts(pid))
    }

    fn compact<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), DoneResponse>> {
        Box::pin(async move {
            let closed = || DoneResponse::no("closed", None);
            let (pid, _) = self.at(session_id).ok_or_else(closed)?;
            self.mods.compact(pid).await
        })
    }

    fn asked(
        &self,
        name: &str,
        input: &Value,
        folder: Option<&Path>,
    ) -> Option<(&'static str, AskContent)> {
        asked(name, input, folder)
    }

    fn opened_in(&self, transcript: &Path) -> Option<PathBuf> {
        let file = std::fs::File::open(transcript).ok()?;
        std::io::BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .filter(|l| l.contains("\"cwd\""))
            .find_map(|l| {
                let v: Value = serde_json::from_str(&l).ok()?;
                v["cwd"].as_str().map(PathBuf::from)
            })
    }

    fn refused(&self, transcript: &Path, name: &str, input: &Value) -> bool {
        refused(transcript, name, input)
    }

    fn endpoints(&self, folder: &Folder) -> Vec<String> {
        const BASE: &str = "ANTHROPIC_BASE_URL";
        let mine = folder.path.join(".claude");
        [
            folder.config.join("settings.json"),
            mine.join("settings.json"),
            mine.join("settings.local.json"),
        ]
        .iter()
        .filter_map(|p| serde_json::from_slice::<Value>(&std::fs::read(p).ok()?).ok())
        .filter_map(|v| v["env"][BASE].as_str().map(String::from))
        .chain(env(BASE))
        .collect()
    }

    fn drafter(&self) -> Option<&dyn Drafter> {
        Some(self)
    }

    fn paste(&self) -> Paste {
        Paste::Numbered(
            " Images the user pasted in this session ([Image #N]): put the numbers in images to send them as attachments.",
        )
    }

    fn pasted_image(&self, session_id: &str, n: u32) -> Result<PastedImage, String> {
        transcript_image(session_id, n).ok_or_else(|| {
            format!("Couldn't find the pasted image [Image #{n}] in the session log; ask the user to paste it again, then send.")
        })
    }

    fn find(&self) -> Install {
        program().map_or(Install::Missing, |b| {
            new_enough(Adapter::name(self), b, MIN_VERSION)
        })
    }

    fn app(&self) -> Option<&'static str> {
        let on_path = crate::paths::which("claude").is_some();
        let bin = in_apps(&user_home()).filter(|_| !on_path)?;
        let editor = EDITORS
            .iter()
            .find(|(dir, _)| bin.starts_with(user_home().join(dir)));
        Some(editor.map_or("Claude", |(_, name)| name))
    }

    fn processes(&self) -> &'static [&'static str] {
        &["claude", "/@anthropic-ai/claude-code/", "/claude/versions/"]
    }

    fn changes(&self) -> Vec<Change> {
        self.changes_in(&config_dir())
    }

    fn connect(&self, home: &Home, bin: &Path) -> Result<Connected, String> {
        self.connect_in(home, bin, &[config_dir()])
    }

    fn disconnect(&self, home: &Home, bin: Option<&Path>) {
        self.disconnect_in(home, bin, &imbo_dirs(home));
    }

    fn left(&self, home: &Home) -> Vec<Change> {
        let market = marketplace_name(home);
        // The mark of a file goes once it could be edited.
        let inbound = if inbound_marker(home).exists() {
            format!(", \"{INBOUND}\"")
        } else {
            String::new()
        };
        let what = format!(
            "\"imbo@{market}\", \"{market}\" under {}, \"{CLAUDE_RULE}\"{inbound}",
            PLUGIN_KEYS[1]
        );
        let has = |file: &PathBuf| {
            let text = std::fs::read_to_string(file).unwrap_or_default();
            without_imbo(&text, &market, false)
                .map_or_else(|_| text.contains(CLAUDE_RULE), |new| new.is_some())
        };
        let files = imbo_dirs(home).into_iter().map(|d| d.join(SETTINGS));
        files.filter(has).map(|f| (f, what.clone())).collect()
    }

    fn homes(&self) -> Option<&dyn Homes> {
        Some(self)
    }
}

impl Homes for Claude {
    fn var(&self) -> &'static str {
        "CLAUDE_CONFIG_DIR"
    }

    fn name(&self) -> &'static str {
        ".claude"
    }

    fn settings(&self) -> &'static str {
        SETTINGS
    }

    fn own(&self) -> PathBuf {
        config_dir()
    }

    fn known(&self) -> Vec<(String, PathBuf)> {
        super::dirs_by_session(DIRS)
    }

    /// `~/.claude` keeps `.claude.json` beside it, and other programs keep
    /// a `settings.json` too.
    fn is_one(&self, dir: &Path) -> bool {
        let has = |name: &str| dir.join(name).symlink_metadata().is_ok();
        has(".claude.json")
            || has("projects") && (has("history.jsonl") || has("sessions"))
            || has(SETTINGS)
                && ["projects", "plugins", "history.jsonl"]
                    .into_iter()
                    .any(has)
    }

    fn switchers(&self) -> &'static [&'static str] {
        &[".ccs/instances"]
    }

    fn has_imbo(&self, home: &Home, dir: &Path) -> bool {
        let text = std::fs::read_to_string(dir.join(SETTINGS)).unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        v[PLUGIN_KEYS[0]][format!("imbo@{}", marketplace_name(home))] == true
    }

    fn changes_in(&self, dir: &Path) -> Vec<Change> {
        vec![
            (dir.join("plugins"), "plugin imbo".into()),
            (
                dir.join(SETTINGS),
                format!("{CLAUDE_RULE} in permissions.allow; {INBOUND}: accept unless you set it"),
            ),
        ]
    }

    /// The plugin brings the MCP server and the hooks; the allow rule
    /// lets its tools run without asking (ADR-013), and `crossSessionInbound`
    /// lets Imbo's messages in without asking (ADR-055).
    fn connect_in(&self, home: &Home, bin: &Path, dirs: &[PathBuf]) -> Result<Connected, String> {
        // The same settings file, though each can have plugins of its own.
        for dir in each_plugins(dirs) {
            super::remember_dir(DIRS, CONNECTED, dir);
            add_plugin(home, bin, dir)?;
        }
        let settings = dirs[0].join(SETTINGS);
        let set = edit_settings(&settings, edit_allow);
        let set = set.and_then(|_| accept_inbound(home, &settings));
        let warning = set.err().map(|e| {
            format!(
                "Couldn't edit {} ({e})  {}",
                tilde(&settings),
                ui::dim(format!(
                    "add \"{CLAUDE_RULE}\" to permissions.allow and set \"{INBOUND}\": \"accept\" there, or Claude Code asks before each Imbo tool and may hold Imbo's messages"
                ))
            )
        });
        Ok(Connected {
            detail: "plugin imbo: tools + prompt and permission hooks",
            warning,
        })
    }

    /// Every directory's settings go first: a session opened in one that
    /// still has the plugin on installs it again.
    fn disconnect_in(&self, home: &Home, bin: Option<&Path>, dirs: &[PathBuf]) {
        let of = |dir: &PathBuf| homes::settings_of(self, dir);
        let going: HashSet<PathBuf> = dirs.iter().map(of).collect();
        let stays = imbo_dirs(home)
            .into_iter()
            .filter(|d| !going.contains(&of(d)) && self.has_imbo(home, d));
        let used: HashSet<PathBuf> = stays.filter_map(|d| plugins_of(&d)).collect();
        for dir in dirs {
            if let Err(e) = take_out(home, dir) {
                warn!(dir = %dir.display(), error = %e, "couldn't edit the settings");
            }
        }
        // One too old to connect can still take Imbo out.
        let Some(bin) = bin.map(Path::to_path_buf).or_else(program) else {
            return;
        };
        for dir in each_plugins(dirs) {
            if plugins_of(dir).is_some_and(|p| !used.contains(&p)) {
                remove_plugin(home, &bin, dir);
            }
        }
    }
}

/// The folder with the plugins of `dir`, by its real path: profile switchers
/// link it to `~/.claude`'s.
fn plugins_of(dir: &Path) -> Option<PathBuf> {
    crate::paths::canonical(dir.join("plugins")).ok()
}

/// Those of `dirs` that have plugins of their own, or none yet.
fn each_plugins(dirs: &[PathBuf]) -> impl Iterator<Item = &PathBuf> {
    let mut seen = HashSet::new();
    dirs.iter()
        .filter(move |d| plugins_of(d).is_none_or(|p| seen.insert(p)))
}

impl Drafter for Claude {
    fn folder(&self, session_id: &str) -> Option<Folder> {
        let open = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .map(|s| (s.pid, s.dir.clone()));
        let (dir, transcript) = find_transcript(session_id).unzip();
        let (pid, open_dir) = open.unzip();
        Some(Folder {
            path: transcript
                .and_then(|t| self.opened_in(&t))
                .or_else(|| crate::procs::cwd(pid?))?,
            config: open_dir.or(dir)?,
        })
    }

    /// Safe mode leaves the sign-in and the model of the settings, and none
    /// of the hooks, plugins, MCP servers and instructions.
    fn command(
        &self,
        folder: &Folder,
        rules: &str,
        scratch: &Path,
    ) -> Result<std::process::Command, String> {
        let claude = claude_bin().ok_or("Claude Code isn't installed where Imbo can find it.")?;
        let mut cmd = std::process::Command::new(claude);
        cmd.args([
            "-p",
            "--safe-mode",
            "--tools",
            "",
            "--no-session-persistence",
        ])
        .args(["--output-format", "json", "--system-prompt", rules]);
        let own = own_model(&folder.path);
        if !own.is_empty() {
            let at = scratch.join("settings.json");
            crate::paths::write_private(&at, Value::Object(own).to_string().as_bytes())
                .map_err(|e| e.to_string())?;
            cmd.arg("--settings").arg(at);
        }
        in_dir(&mut cmd, &folder.config);
        cmd.env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env("DISABLE_AUTOUPDATER", "1");
        Ok(cmd)
    }

    fn read(&self, out: &std::process::Output) -> Result<String, NoDraft> {
        let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
            return Err(NoDraft(DRAFT_OTHER, complaint(out)));
        };
        let text = v["result"].as_str().unwrap_or_default();
        if v["is_error"] == true {
            let reason = failed(v["api_error_status"].as_i64(), text);
            return Err(NoDraft(reason, text.into()));
        }
        Ok(text.into())
    }
}

/// Whose model a folder's own settings use, which Claude Code would only
/// read there: another sign-in than elsewhere may be the one that pays.
fn own_model(folder: &Path) -> Map<String, Value> {
    let (mut own, mut vars) = (Map::new(), Map::new());
    for name in ["settings.json", "settings.local.json"] {
        let Some(mut v) = std::fs::read(folder.join(".claude").join(name))
            .ok()
            .and_then(|b| serde_json::from_slice::<Map<String, Value>>(&b).ok())
        else {
            continue;
        };
        if let Some(Value::Object(more)) = v.remove("env") {
            vars.extend(more);
        }
        for key in ["model", "apiKeyHelper"] {
            own.extend(v.remove(key).map(|it| (key.to_string(), it)));
        }
    }
    if !vars.is_empty() {
        own.insert("env".into(), Value::Object(vars));
    }
    own
}

/// Why a run failed, from Claude Code's words for it, which are not in its
/// public docs (risk in DESIGN §28).
fn failed(status: Option<i64>, text: &str) -> &'static str {
    const SIGNED_OUT: [&str; 3] = ["/login", "invalid api key", "failed to authenticate"];
    const QUOTA: [&str; 6] = [
        "you've hit your",
        "usage limit reached",
        "out of extra usage",
        "out of usage",
        "credit balance is too low",
        "spend limit",
    ];
    let text = text.to_lowercase().replace('’', "'");
    let says = |any: &[&str]| any.iter().any(|t| text.contains(t));
    match status {
        _ if says(&QUOTA) => DRAFT_QUOTA,
        Some(401) => DRAFT_SIGNED_OUT,
        _ if says(&SIGNED_OUT) => DRAFT_SIGNED_OUT,
        _ => DRAFT_OTHER,
    }
}

/// Directory holding the Claude Code state we read (`~/.claude`).
fn config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".claude"))
}

async fn inject(socket: &str, token: &str, text: &str) -> Result<(), String> {
    if super::fault(imbo_proto::TOOL_CLAUDE) {
        return Err("fault injected".into());
    }
    let path = socket.strip_prefix("uds:").unwrap_or(socket);
    let mut s = tokio::time::timeout(Duration::from_secs(2), socket::connect(path))
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|e| format!("connect {path}: {e}"))?;
    let auth = serde_json::json!({ "type": "auth", "token": token });
    let user =
        serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } });
    let mut buf = serde_json::to_vec(&auth).unwrap_or_default();
    buf.push(b'\n');
    buf.extend(serde_json::to_vec(&user).unwrap_or_default());
    buf.push(b'\n');
    tokio::time::timeout(Duration::from_secs(2), async {
        s.write_all(&buf).await?;
        s.flush().await?;
        s.shutdown().await
    })
    .await
    .map_err(|_| "write timed out".to_string())?
    .map_err(|e| format!("write: {e}"))?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionFile {
    pid: Option<u32>,
    session_id: Option<String>,
    name: Option<String>,
    /// `busy`, `idle` or `waiting`.
    status: Option<String>,
    waiting_for: Option<String>,
    /// When `status` last changed, in milliseconds.
    status_updated_at: Option<i64>,
    /// What started it: `cli`, `claude-desktop…`, `sdk-…`.
    entrypoint: Option<String>,
    version: Option<String>,
    /// In milliseconds.
    started_at: Option<i64>,
    /// When its person last said something.
    prompted_at: Option<i64>,
    /// The background service's name for the session.
    job_id: Option<String>,
}

fn doing(pid: u32, dir: &Path) -> Option<Doing> {
    let f = read(&dir.join("sessions").join(format!("{pid}.json")))?;
    Some(match f.status.as_deref()? {
        "idle" => Doing::Idle,
        "waiting" => {
            let needs = f.job_id.and_then(|id| {
                let state = std::fs::read(dir.join("jobs").join(id).join("state.json")).ok()?;
                let v: Value = serde_json::from_slice(&state).ok()?;
                v["needs"].as_str().map(String::from)
            });
            Doing::Waiting(needs.or(f.waiting_for).unwrap_or_default())
        }
        _ => Doing::Working,
    })
}

fn sessions_dir() -> PathBuf {
    config_dir().join("sessions")
}

fn read(path: &std::path::Path) -> Option<SessionFile> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Session title for a running Claude Code process, from its config
/// directory `dir`. A background session has its job's ID for a name until
/// Claude Code names it.
fn title(pid: u32, dir: &Path) -> Option<String> {
    let f = read(&dir.join("sessions").join(format!("{pid}.json")))?;
    f.name
        .filter(|n| !n.trim().is_empty() && f.job_id.as_ref() != Some(n))
}

/// The session a Claude Code process has open now, from its session file:
/// /resume, /clear and /branch change it without restarting the process or
/// its tool process.
fn current(pid: u32, dir: &Path) -> Option<String> {
    read(&dir.join("sessions").join(format!("{pid}.json")))?
        .session_id
        .filter(|s| !s.is_empty())
}

/// The window behind session `before` now has `now` open: its entry,
/// with the socket to insert through, goes to `now`, and `before` is
/// left out of discovery so it goes offline. Calls still made as `before`
/// or as an ID switched away from earlier stand for `now`.
fn switch(
    map: &mut BTreeMap<String, Session>,
    moved: &mut BTreeMap<String, String>,
    before: &str,
    now: &str,
) {
    if let Some(s) = map.remove(before)
        && !map
            .get(now)
            .is_some_and(|n| n.socket.is_some() && s.socket.is_none())
    {
        map.insert(now.into(), s);
    }
    for to in moved.values_mut().filter(|to| *to == before) {
        *to = now.into();
    }
    moved.remove(now);
    // The tool process re-registers as `before` every heartbeat.
    if moved.insert(before.into(), now.into()).as_deref() != Some(now) {
        info!(before, now, "the window switched sessions");
    }
}

/// Process ID of a running session, found from `~/.claude/sessions/*.json`.
fn pid_for(session_id: &str) -> Option<u32> {
    let dir = std::fs::read_dir(sessions_dir()).ok()?;
    dir.filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read(&e.path()))
        .find(|f| f.session_id.as_deref() == Some(session_id))
        .and_then(|f| f.pid)
        .filter(|pid| alive(*pid))
}

/// The config directory each session registered from, and those Imbo was
/// connected in.
const DIRS: &str = "claude-dirs";

/// `~/.claude`, where Claude Code keeps its files when `CLAUDE_CONFIG_DIR`
/// isn't set.
fn default_dir() -> PathBuf {
    user_home().join(".claude")
}

/// Where to look for a session's record: the directory it registered from
/// first, since several config directories can share one `projects` folder
/// (profile switchers link theirs to `~/.claude`'s); then the default, the
/// daemon's own, and the others sessions registered from.
fn search_dirs(session_id: &str, known: &str, default: PathBuf, own: PathBuf) -> Vec<PathBuf> {
    let known: Vec<_> = known.lines().filter_map(|l| l.split_once(' ')).collect();
    let mut dirs: Vec<PathBuf> = known
        .iter()
        .rev()
        .find(|(s, _)| *s == session_id)
        .map(|(_, d)| PathBuf::from(d))
        .into_iter()
        .collect();
    dirs.extend([default, own]);
    dirs.extend(known.iter().map(|(_, d)| PathBuf::from(d)));
    dirs
}

/// `search_dirs` here.
fn record_dirs(session_id: &str) -> Vec<PathBuf> {
    let known = super::remembered_dirs(DIRS);
    search_dirs(session_id, &known, default_dir(), config_dir())
}

/// The directories Imbo can be in, each once by its real path: every one
/// there is, and what is noted of those it was connected in.
fn imbo_dirs(home: &Home) -> Vec<PathBuf> {
    let mut dirs = record_dirs(CONNECTED);
    dirs.extend(homes::find(&CLAUDE, &[]).iter().flat_map(Row::dirs));
    // Older versions noted only these when they connected.
    let noted = std::fs::read_to_string(inbound_marker(home)).unwrap_or_default();
    dirs.extend(
        noted
            .lines()
            .filter_map(|f| Some(Path::new(f).parent()?.into())),
    );
    let mut seen = HashSet::new();
    dirs.retain(|d| crate::paths::canonical(d).is_ok_and(|real| seen.insert(real)));
    dirs
}

/// The config directory and transcript of a session, closed or not.
fn find_transcript(session_id: &str) -> Option<(PathBuf, PathBuf)> {
    find_in(record_dirs(session_id), session_id)
}

fn find_in(dirs: Vec<PathBuf>, session_id: &str) -> Option<(PathBuf, PathBuf)> {
    let name = format!("{session_id}.jsonl");
    let mut seen = HashSet::new();
    for dir in dirs {
        let projects = dir.join("projects");
        let Ok(real) = crate::paths::canonical(&projects) else {
            continue;
        };
        if !seen.insert(real) {
            continue;
        }
        let Ok(projects) = std::fs::read_dir(projects) else {
            continue;
        };
        for p in projects.filter_map(|e| e.ok()) {
            let path = p.path().join(&name);
            if path.is_file() {
                return Some((dir, path));
            }
        }
    }
    None
}

/// What it takes to go on with a session, from its transcript.
struct Started {
    /// The folder it started in: the first `cwd`.
    cwd: String,
    /// Its permission mode: the last one.
    mode: Option<String>,
    /// What it is called now.
    name: Option<String>,
}

fn started(path: &Path) -> Option<Started> {
    let file = std::fs::File::open(path).ok()?;
    let (mut cwd, mut mode, mut name) = (None, None, None);
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let wanted = (cwd.is_none() && line.contains("\"cwd\""))
            || line.contains("\"permissionMode\"")
            || line.contains("\"agent-name\"");
        if !wanted {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if cwd.is_none() {
            cwd = v.get("cwd").and_then(Value::as_str).map(String::from);
        }
        if let Some(m) = v.get("permissionMode").and_then(Value::as_str) {
            mode = Some(m.to_string());
        }
        if v["type"] == "agent-name" {
            name = v["agentName"].as_str().map(String::from);
        }
    }
    Some(Started {
        cwd: cwd?,
        mode,
        name: name.filter(|n| !n.trim().is_empty()),
    })
}

/// `Adapter::closed`, with the session's record in one of `dirs`.
fn closed_in(dirs: Vec<PathBuf>, session_id: &str) -> Result<Folder, NoResume> {
    let (config, transcript) = find_in(dirs, session_id).ok_or_else(no_record)?;
    let path = CLAUDE.opened_in(&transcript).ok_or_else(no_record)?;
    if open_in(&config, session_id) {
        return Err(open_elsewhere());
    }
    Ok(Folder { path, config })
}

fn no_program() -> NoResume {
    NoResume::new(
        "program",
        "Claude Code isn't installed where Imbo can find it.",
    )
}

/// The arguments that go on with a session in a window. One its background
/// service keeps, as `known`, is shown from there: `--resume` takes it only
/// once it is stopped, and with flags opens a copy.
fn resuming(
    session_id: &str,
    mode: Option<String>,
    known: Option<String>,
    plugin: Vec<String>,
) -> Vec<String> {
    if let Some(short) = known {
        return vec!["attach".into(), short];
    }
    let mut args = vec!["--resume".into(), session_id.into()];
    args.extend(plugin);
    if let Some(m) = mode {
        args.extend(["--permission-mode".into(), m]);
    }
    args
}

/// Whether a running Claude Code process in `dir` has the session open.
fn open_in(dir: &Path, session_id: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir.join("sessions")) else {
        return false;
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read(&e.path()))
        .any(|f| f.session_id.as_deref() == Some(session_id) && f.pid.is_some_and(alive))
}

/// The one on PATH, else what an App brought along.
fn program() -> Option<PathBuf> {
    crate::paths::which("claude").or_else(|| in_apps(&user_home()))
}

fn claude_bin() -> Option<PathBuf> {
    crate::paths::which("claude").or_else(|| {
        let home = user_home();
        [
            home.join(".local/bin/claude"),
            PathBuf::from("/opt/homebrew/bin/claude"),
            PathBuf::from("/usr/local/bin/claude"),
            home.join(".claude/local/claude"),
        ]
        .into_iter()
        .map(|p| p.with_file_name(CLAUDE_FILE))
        .find(|p| p.is_file())
        .or_else(|| in_apps(&home))
    })
}

/// Where Claude's App keeps the Claude Code it downloads, by whether its
/// person is signed in, and the editors that take the VS Code extension.
const APPS: [&str; 6] = [
    "Library/Application Support/Claude",
    "Library/Application Support/Claude-3p",
    ".config/Claude",
    ".config/Claude-3p",
    "AppData/Roaming/Claude",
    "AppData/Roaming/Claude-3p",
];
/// The program's file.
const CLAUDE_FILE: &str = if cfg!(windows) {
    "claude.exe"
} else {
    "claude"
};
const EDITORS: [(&str, &str); 4] = [
    (".vscode", "VS Code"),
    (".vscode-insiders", "VS Code"),
    (".cursor", "Cursor"),
    (".windsurf", "Windsurf"),
];

/// The newest Claude Code that Apps bring along. An update puts it in
/// another folder and takes the old one away, so the path isn't kept.
fn in_apps(home: &Path) -> Option<PathBuf> {
    let inside = |dir: PathBuf| {
        let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
        all.map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
    };
    let version = |s: &str| -> Option<Vec<u32>> {
        let numbers = s.split('-').next()?.split('.');
        numbers.map(|n| n.parse().ok()).collect()
    };
    let mut all = vec![];
    for app in APPS {
        for (name, dir) in inside(home.join(app).join("claude-code")) {
            let Some(v) = version(&name) else { continue };
            // An older App has no folder between.
            let dirs = inside(dir.clone()).map(|(_, d)| d).chain([dir]);
            for d in dirs.filter(|d| d.join(".verified").exists()) {
                all.push((v.clone(), d.join("claude.app/Contents/MacOS/claude")));
                all.push((v.clone(), d.join(CLAUDE_FILE)));
            }
        }
    }
    for (editor, _) in EDITORS {
        for (name, dir) in inside(home.join(editor).join("extensions")) {
            let of = name.strip_prefix("anthropic.claude-code-");
            if let Some(v) = of.and_then(version) {
                all.push((v, dir.join("resources/native-binary").join(CLAUDE_FILE)));
            }
        }
    }
    all.retain(|(_, p)| crate::paths::runs(p));
    all.into_iter().max().map(|(_, p)| p)
}

/// Whether the session is one Claude's App started ahead of time and nobody
/// has said anything in yet: it becomes the next one the person begins, or
/// goes away again.
fn is_spare(session_id: &str, pid: u32, dir: &Path) -> bool {
    let Some(f) = read(&dir.join("sessions").join(format!("{pid}.json"))) else {
        return false;
    };
    let app = f
        .entrypoint
        .is_some_and(|e| e.starts_with("claude-desktop"));
    app && f.prompted_at.is_none() && !is_begun(dir, session_id)
}

/// Whether the person's words are in the session's transcript.
fn is_begun(dir: &Path, session_id: &str) -> bool {
    let file = find_in(vec![dir.into()], session_id).and_then(|(_, p)| std::fs::File::open(p).ok());
    let lines = file.map(|f| std::io::BufReader::new(f).lines());
    let mut lines = lines.into_iter().flatten().map_while(Result::ok);
    lines.any(|l| {
        let v: Value = serde_json::from_str(&l).unwrap_or_default();
        v["type"] == "user" && v["isMeta"] != true
    })
}

/// FLOW-WAKE: open a closed session in the background with `claude --bg
/// --resume`, in the folder it started in, with its config directory and
/// permission mode (ADR-049). Returns once `claude` has handed the session
/// to Claude Code's background service; the error is the reason to show.
pub fn wake(session_id: &str) -> Result<(), String> {
    const NO_RECORD: &str = "No record of this session on this computer.";
    let (dir, transcript) = find_transcript(session_id).ok_or(NO_RECORD)?;
    let Started { cwd, mode, name } = started(&transcript).ok_or(NO_RECORD)?;
    if !Path::new(&cwd).is_dir() {
        return Err(format!("Its folder {cwd} is gone."));
    }
    if open_in(&dir, session_id) {
        return Err("It's open in a window that isn't connected to Imbo.".into());
    }
    let mut args = vec!["--resume".to_string(), session_id.into()];
    // Flags on a session that has run in the background before make Claude
    // Code open a copy of it; it keeps the ones it started with.
    if background_id(&dir, session_id).is_none() {
        args.extend(plugin_args());
        if let Some(m) = mode {
            args.extend(["--permission-mode".into(), m]);
        }
        // Without it the background service calls the session by its ID,
        // then by a name of its own making.
        args.extend(name.map(|n| format!("--name={n}")));
    }
    background(&dir, Path::new(&cwd), &args, session_id).map(|_| ())
}

/// What Claude Code's background service calls the session, when it keeps
/// it, running or stopped.
fn background_id(dir: &Path, session_id: &str) -> Option<String> {
    let mut cmd = std::process::Command::new(claude_bin()?);
    cmd.args(["agents", "--json", "--all"])
        .stdin(std::process::Stdio::null());
    in_dir(&mut cmd, dir);
    let list: Value = cmd
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default();
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["sessionId"] == session_id)
        .find_map(|a| a["id"].as_str().map(String::from))
}

/// Test sessions load the plugin from a folder rather than the installed one.
fn plugin_args() -> Vec<String> {
    env("IMBO_WAKE_PLUGIN_DIR")
        .map(|p| vec!["--plugin-dir".into(), p])
        .unwrap_or_default()
}

/// Run `cmd` with the config directory `dir`, as no session.
fn in_dir(cmd: &mut std::process::Command, dir: &Path) {
    cmd.env("PATH", crate::paths::path());
    if dir == default_dir() {
        cmd.env_remove("CLAUDE_CONFIG_DIR");
    } else {
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
    for k in [
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_MESSAGING_TOKEN",
    ] {
        cmd.env_remove(k);
    }
}

/// Folders Claude Code's trust question was answered yes for, in every
/// config directory sessions registered from, each with the directory whose
/// record of it changed last. The format of `.claude.json` is not in Claude
/// Code's public docs (risk in DESIGN §28).
fn trusted_folders() -> Vec<Folder> {
    let known = super::remembered_dirs(DIRS);
    let mut found: BTreeMap<PathBuf, (std::time::SystemTime, PathBuf)> = BTreeMap::new();
    let mut seen = HashSet::new();
    for dir in search_dirs("", &known, default_dir(), config_dir())
        .into_iter()
        .filter(|d| seen.insert(d.clone()))
    {
        for path in trusted_in(&dir) {
            let used = std::fs::metadata(dir.join("projects").join(project_dir(&path)))
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            let newest = found.get(&path).is_none_or(|(at, _)| used > *at);
            if newest {
                found.insert(path, (used, dir.clone()));
            }
        }
    }
    let mut list: Vec<_> = found.into_iter().collect();
    list.sort_by_key(|(_, (used, _))| std::cmp::Reverse(*used));
    list.into_iter()
        .map(|(path, (_, config))| Folder { path, config })
        .collect()
}

/// `path`, when it is one of `folders` or below one, with the config
/// directory of the nearest.
fn covered(folders: &[Folder], path: &Path) -> Option<Folder> {
    let near = super::nearest(folders, path).filter(|f| path.starts_with(&f.path))?;
    Some(Folder {
        path: path.into(),
        config: near.config.clone(),
    })
}

/// Where Claude Code keeps what it knows of folders, for the config
/// directory `dir`.
fn folders_file(dir: &Path) -> PathBuf {
    if dir == default_dir() {
        user_home().join(".claude.json")
    } else {
        dir.join(".claude.json")
    }
}

/// Note the yes to Claude Code's question about `path`, as Claude Code does:
/// under its lock, a directory that whoever holds it renews every few
/// seconds, and with the whole file replaced at once.
fn trust_in(dir: &Path, path: &Path) -> Result<(), String> {
    const STALE: Duration = Duration::from_secs(10);
    let file = folders_file(dir);
    // Several config directories can share one file through links.
    let file = crate::paths::canonical(&file).unwrap_or(file);
    let no = |e: String| format!("Imbo couldn't write to {}: {e}", tilde(&file));
    let lock = PathBuf::from(format!("{}.lock", file.display()));
    let start = std::time::Instant::now();
    while let Err(e) = std::fs::create_dir(&lock) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(no(e.to_string()));
        }
        let made = std::fs::metadata(&lock).and_then(|m| m.modified());
        if made.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > STALE)) {
            let _ = std::fs::remove_dir(&lock);
        } else if start.elapsed() > STALE {
            return Err(no("another program is writing to it".into()));
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let done = (|| {
        let mut v = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(e) => return Err(e.into()),
        };
        let v: &mut serde_json::Map<String, Value> =
            v.as_object_mut().context("it isn't an object")?;
        let folders = v.entry("projects").or_insert_with(|| json!({}));
        let folders = folders
            .as_object_mut()
            .context("projects isn't an object")?;
        let one = folders
            .entry(path.to_string_lossy())
            .or_insert_with(|| json!({}));
        one["hasTrustDialogAccepted"] = true.into();
        crate::paths::write_private(&file, &serde_json::to_vec_pretty(v)?)
    })();
    let _ = std::fs::remove_dir(&lock);
    done.map_err(|e: anyhow::Error| no(format!("{e:#}")))
}

fn trusted_in(dir: &Path) -> Vec<PathBuf> {
    let v: Value = std::fs::read(folders_file(dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    v["projects"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, p)| p["hasTrustDialogAccepted"] == true)
        .filter_map(|(path, _)| super::openable(path))
        .collect()
}

/// The folder under `projects` Claude Code keeps a folder's sessions in.
fn project_dir(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// `claude --bg` hands a session to the background service within this time.
const OPENS_WITHIN: Duration = Duration::from_secs(20);

/// The output file of the `claude --bg` called `label`.
fn output(label: &str) -> PathBuf {
    crate::paths::Home::resolve()
        .state()
        .join(format!("wake-{label}.log"))
}

/// The start of the ID of the session `claude --bg` said it opened.
fn opened(text: &str) -> Option<&str> {
    let said = text.lines().find_map(|l| l.strip_prefix("backgrounded · "));
    said?.split_whitespace().next()
}

/// Run `claude --bg` with `args` in `cwd` and return what it printed, once it
/// has handed the session to Claude Code's background service. `label` names
/// its output file.
fn background(dir: &Path, cwd: &Path, args: &[String], label: &str) -> Result<String, String> {
    let claude = claude_bin().ok_or("Claude Code isn't installed where Imbo can find it.")?;
    let log = output(label);
    let out = std::fs::File::create(&log).map_err(|e| format!("Imbo couldn't open it: {e}"))?;
    let err = out
        .try_clone()
        .map_err(|e| format!("Imbo couldn't open it: {e}"))?;
    let mut cmd = std::process::Command::new(claude);
    cmd.arg("--bg")
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    in_dir(&mut cmd, dir);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Claude Code couldn't open it: {e}"))?;
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < OPENS_WITHIN => {
                std::thread::sleep(Duration::from_millis(200))
            }
            _ => {
                let _ = child.kill();
                let _ = std::fs::remove_file(&log);
                return Err(
                    "Claude Code couldn't open it: claude didn't finish within 20 seconds.".into(),
                );
            }
        }
    };
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    info!(
        cwd = %cwd.display(),
        ?args,
        ok = status.success(),
        "claude --bg"
    );
    if status.success() {
        return Ok(text);
    }
    if text.to_lowercase().contains("not trusted") {
        return Err(format!(
            "Claude Code doesn't trust the folder {} yet; open Claude Code there once.",
            cwd.display()
        ));
    }
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("it exited with an error");
    Err(format!("Claude Code couldn't open it: {first}"))
}

/// Image `n` pasted into the session, read from its transcript
/// `~/.claude/projects/<dir>/<session>.jsonl`. The transcript format is not
/// in Claude Code's public docs (risk in DESIGN §28).
fn transcript_image(session_id: &str, n: u32) -> Option<PastedImage> {
    let name = format!("{session_id}.jsonl");
    let path = std::fs::read_dir(config_dir().join("projects"))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join(&name))
        .find(|p| p.is_file())?;
    latest_image(&path, n)
}

/// Numbers get reused within a session, so the last prompt carrying `n` wins.
fn latest_image(transcript: &Path, n: u32) -> Option<PastedImage> {
    let file = std::fs::File::open(transcript).ok()?;
    let mut found = None;
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        if !line.contains("imagePasteIds") {
            continue;
        }
        if let Some(img) = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|v| image_in(&v, n))
        {
            found = Some(img);
        }
    }
    found
}

/// A prompt keeps its pasted images in `message.content`, a prompt queued
/// mid-turn in `attachment.prompt`; `imagePasteIds` numbers the image blocks
/// in order.
fn image_in(v: &Value, n: u32) -> Option<PastedImage> {
    let (ids, blocks) = match v["type"].as_str()? {
        "user" => (&v["imagePasteIds"], &v["message"]["content"]),
        "attachment" => (
            &v["attachment"]["imagePasteIds"],
            &v["attachment"]["prompt"],
        ),
        _ => return None,
    };
    let pos = ids
        .as_array()?
        .iter()
        .position(|i| i.as_u64() == Some(u64::from(n)))?;
    let source = &blocks
        .as_array()?
        .iter()
        .filter(|b| b["type"] == "image")
        .nth(pos)?["source"];
    if source["type"] != "base64" {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(source["data"].as_str()?)
        .ok()?;
    Some(PastedImage {
        media_type: source["media_type"].as_str().unwrap_or("image/png").into(),
        bytes,
    })
}

/// Where `imbo setup` keeps the plugin marketplace it registers.
fn plugin_dir(home: &Home) -> PathBuf {
    home.dir.join("claude-plugin")
}

/// Write a Claude Code plugin (MCP server + prompt hook) at `root`.
pub fn write_plugin(home: &Home, root: &Path) -> anyhow::Result<()> {
    mods::manifest(root)?;
    let exe = exe().to_string_lossy().into_owned();
    let server = json!({
        "command": exe,
        "args": ["mcp"],
        "env": server_env(home, imbo_proto::TOOL_CLAUDE),
    });
    let mcp = json!({ "mcpServers": { "imbo": server } });
    std::fs::write(root.join(".mcp.json"), serde_json::to_string_pretty(&mcp)?)?;
    let hooks = json!({
        "hooks": {
            "UserPromptSubmit": [ { "hooks": [ hook_of(home, "prompt", 10) ] } ],
            // As long as its own prompt may stay open.
            "PermissionRequest": [ { "matcher": "*", "hooks": [ hook_of(home, "ask", 86400) ] } ]
        },
        "modules": ["./register.ts"]
    });
    std::fs::write(
        root.join("hooks/hooks.json"),
        serde_json::to_string_pretty(&hooks)?,
    )?;
    let module = mods::module(home, imbo_proto::TOOL_CLAUDE);
    std::fs::write(root.join("hooks/register.ts"), module)?;
    Ok(())
}

/// The hook for `event` in the plugin.
fn hook_of(home: &Home, event: &str, timeout: u32) -> Value {
    if !cfg!(windows) {
        let command = hook_command(home, &format!("hook {event}"));
        return json!({ "type": "command", "command": command, "timeout": timeout });
    }
    // With `args` no shell is in between. Which one it would be depends on
    // whether Git is installed, and PowerShell only prints a quoted path.
    let mut args = vec!["hook".to_string(), event.into()];
    if !home.is_primary() {
        args.push(format!("IMBO_HOME={}", home.dir.display()));
    }
    json!({ "type": "command", "command": exe(), "args": args, "timeout": timeout })
}

fn add_plugin(home: &Home, claude: &Path, dir: &Path) -> Result<(), String> {
    let from = plugin_dir(home);
    mods::marketplace(home, &from, |root| write_plugin(home, root)).map_err(|e| e.to_string())?;
    let market = marketplace_name(home);
    let run = |args: &[&str]| run_in(claude, args, |cmd| in_dir(cmd, dir));
    let _ = run(&["plugin", "marketplace", "remove", &market]);
    run(&["plugin", "marketplace", "add", &from.to_string_lossy()])?;
    let plugin = format!("imbo@{market}");
    run(&["plugin", "install", &plugin, "--scope", "user"])?;
    Ok(())
}

/// Take the plugin out of the `plugins` folder of `dir`.
fn remove_plugin(home: &Home, claude: &Path, dir: &Path) {
    let market = marketplace_name(home);
    let plugin = format!("imbo@{market}");
    let settings = dir.join(SETTINGS);
    let was = std::fs::read(&settings).ok();
    for args in [
        &["plugin", "uninstall", &plugin, "--scope", "user"][..],
        &["plugin", "marketplace", "remove", &market],
    ] {
        let _ = run_in(claude, args, |cmd| in_dir(cmd, dir));
    }
    if std::fs::read(&settings).ok() != was {
        // It leaves the keys the plugin and its marketplace were under.
        let _ = edit_settings(&settings, |text| {
            edit_json(text, |root| {
                drop_empty(root);
                Ok(())
            })
        });
    }
    // The files stay: a session that is open runs its hooks from there, and
    // shows an error at every prompt without them.
}

/// Claude Code permission rule covering every tool of the imbo plugin's MCP server.
const CLAUDE_RULE: &str = "mcp__plugin_imbo_imbo";

/// The settings file in a config directory.
const SETTINGS: &str = "settings.json";

/// Claude Code settings text with `CLAUDE_RULE` added to `permissions.allow`,
/// everything else kept; `None` when it's there already.
fn edit_allow(text: &str) -> Result<Option<String>, String> {
    edit_json(text, |root| {
        let allow = root
            .entry("permissions")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("`permissions` isn't an object")?
            .entry("allow")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("`permissions.allow` isn't a list")?;
        if !allow.iter().any(|r| r == CLAUDE_RULE) {
            allow.push(json!(CLAUDE_RULE));
        }
        Ok(())
    })
}

/// Settings text with `edit` done to it; `None` when that changes nothing.
fn edit_json(
    text: &str,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let was: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?
    };
    let mut v = was.clone();
    edit(v.as_object_mut().ok_or("not a JSON object")?)?;
    if v == was {
        return Ok(None);
    }
    let mut out = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(Some(out))
}

/// Rewrites the settings file at `path` with `edit`; true when it changed.
/// A link stays one: what it points to is written.
fn edit_settings(
    path: &Path,
    edit: impl FnOnce(&str) -> Result<Option<String>, String>,
) -> Result<bool, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let Some(new) = edit(&text)? else {
        return Ok(false);
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, new).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Where Claude Code's settings have the plugins that are on, and the
/// marketplaces they come from.
const PLUGIN_KEYS: [&str; 2] = ["enabledPlugins", "extraKnownMarketplaces"];

/// Claude Code settings text without what connecting put there: the plugin,
/// its marketplace `market`, the allow rule, and with `inbound`
/// `crossSessionInbound` while it's still `accept`. What that leaves empty
/// goes too; `None` when nothing changes.
fn without_imbo(text: &str, market: &str, inbound: bool) -> Result<Option<String>, String> {
    edit_json(text, |root| {
        let plugin = format!("imbo@{market}");
        let mut found = false;
        for (key, name) in PLUGIN_KEYS.into_iter().zip([plugin.as_str(), market]) {
            if let Some(Value::Object(of)) = root.get_mut(key) {
                found |= of.shift_remove(name).is_some();
            }
        }
        // The plugin of another Imbo home goes by the same rule.
        let other = root
            .get(PLUGIN_KEYS[0])
            .and_then(Value::as_object)
            .is_some_and(|on| on.keys().any(|k| k.starts_with("imbo@")));
        if !other
            && let Some(Value::Object(perms)) = root.get_mut("permissions")
            && let Some(Value::Array(allow)) = perms.get_mut("allow")
            && allow.iter().any(|r| r == CLAUDE_RULE)
        {
            found = true;
            allow.retain(|r| r != CLAUDE_RULE);
            if allow.is_empty() {
                perms.shift_remove("allow");
            }
            if perms.is_empty() {
                root.shift_remove("permissions");
            }
        }
        if inbound && root.get(INBOUND).is_some_and(|x| x == "accept") {
            found = true;
            root.shift_remove(INBOUND);
        }
        if found {
            drop_empty(root);
        }
        Ok(())
    })
}

/// Take out those of `PLUGIN_KEYS` that have nothing in them.
fn drop_empty(root: &mut Map<String, Value>) {
    for key in PLUGIN_KEYS {
        if root.get(key).is_some_and(|v| *v == json!({})) {
            root.shift_remove(key);
        }
    }
}

/// Claude Code setting for messages from other sessions. Imbo's daemon isn't
/// a child of the session, so a session that bypasses permission prompts
/// holds its messages for approval unless this is `accept` (ADR-055).
const INBOUND: &str = "crossSessionInbound";

/// Claude Code settings text with `crossSessionInbound` set to `accept` when
/// it's unset; `None` when it's set.
fn edit_inbound(text: &str) -> Result<Option<String>, String> {
    edit_json(text, |root| {
        root.entry(INBOUND).or_insert_with(|| json!("accept"));
        Ok(())
    })
}

/// Settings files where Imbo set `crossSessionInbound` itself, one path a
/// line, so uninstall takes back only those.
fn inbound_marker(home: &Home) -> PathBuf {
    home.state().join("claude-inbound")
}

fn accept_inbound(home: &Home, settings: &Path) -> Result<(), String> {
    if !edit_settings(settings, edit_inbound)? {
        return Ok(());
    }
    let marker = inbound_marker(home);
    let path = settings.to_string_lossy().into_owned();
    let mut text = std::fs::read_to_string(&marker).unwrap_or_default();
    if !text.lines().any(|l| l == path) {
        text.push_str(&path);
        text.push('\n');
        std::fs::write(&marker, text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Take what connecting put in the settings in `dir` out again.
fn take_out(home: &Home, dir: &Path) -> Result<(), String> {
    let settings = dir.join(SETTINGS);
    let Ok(real) = crate::paths::canonical(&settings) else {
        return Ok(());
    };
    let marker = inbound_marker(home);
    let noted = std::fs::read_to_string(&marker).unwrap_or_default();
    let (ours, rest): (Vec<&str>, Vec<&str>) = noted
        .lines()
        .partition(|f| crate::paths::canonical(f).is_ok_and(|f| f == real));
    let market = marketplace_name(home);
    edit_settings(&settings, |text| {
        without_imbo(text, &market, !ours.is_empty())
    })?;
    if !ours.is_empty() {
        let rest: String = rest.iter().map(|f| format!("{f}\n")).collect();
        let _ = if rest.is_empty() {
            std::fs::remove_file(&marker)
        } else {
            std::fs::write(&marker, rest)
        };
    }
    Ok(())
}

fn registration(session_id: String) -> Registration {
    let pid = pid_for(&session_id).unwrap_or_else(crate::procs::my_parent);
    Registration {
        session_id,
        messaging_socket: env("CLAUDE_CODE_MESSAGING_SOCKET"),
        messaging_token: env("CLAUDE_CODE_MESSAGING_TOKEN"),
        pid,
        config_dir: Some(config_dir().to_string_lossy().into_owned()),
    }
}

/// `claude -p` and Agent SDK runs: one-off, not sessions (API-LOCAL-001).
fn one_off() -> bool {
    env("CLAUDE_CODE_ENTRYPOINT").is_some_and(|e| e.starts_with("sdk-"))
}

/// What its PermissionRequest hook is given, as the person sees it. Its
/// questions and plans take more than a yes or no.
fn asked(name: &str, input: &Value, folder: Option<&Path>) -> Option<(&'static str, AskContent)> {
    let text = |k: &str| input[k].as_str();
    let files = |path: &str, before: &str, after: &str| {
        let path = PathBuf::from(path);
        let content = AskContent {
            files: vec![changed(&path, folder, before, after)],
            ..Default::default()
        };
        Some(("edit", content))
    };
    match name {
        "AskUserQuestion" | "ExitPlanMode" => None,
        "Bash" => Some(command(text("command")?, text("description"))),
        "Edit" => files(text("file_path")?, text("old_string")?, text("new_string")?),
        "Write" => {
            let path = text("file_path")?;
            let before = std::fs::read(path).unwrap_or_default();
            files(path, &String::from_utf8_lossy(&before), text("content")?)
        }
        _ => {
            let tool = name.strip_prefix("mcp__").unwrap_or(name);
            Some(other(&tool.replace("__", " · "), input))
        }
    }
}

/// Whether the last `name` with this input in the transcript was turned
/// down at its prompt.
fn refused(transcript: &Path, name: &str, input: &Value) -> bool {
    let is_this = |b: &Value| {
        // The hook is given defaults the transcript leaves out.
        let given = b["input"].as_object();
        b["type"] == "tool_use"
            && b["name"] == name
            && given.is_some_and(|g| g.iter().all(|(k, v)| input.get(k) == Some(v)))
    };
    // Newest first, so a call's result comes before the call.
    let mut turned_down = vec![];
    for v in last_lines(transcript) {
        for b in v["message"]["content"].as_array().into_iter().flatten() {
            let how = v["toolUseResult"].as_str().unwrap_or_default();
            if b["type"] == "tool_result" && how.starts_with("User rejected") {
                turned_down.push(b["tool_use_id"].clone());
            } else if is_this(b) {
                return turned_down.contains(&b["id"]);
            }
        }
    }
    false
}

/// The last lines of a transcript, the newest first.
pub(super) fn last_lines(transcript: &Path) -> impl Iterator<Item = Value> {
    use std::io::{Seek, SeekFrom};
    const TAIL: i64 = 1024 * 1024;
    let read = || {
        let mut f = std::fs::File::open(transcript)?;
        if f.metadata()?.len() > TAIL as u64 {
            f.seek(SeekFrom::End(-TAIL))?;
        }
        let mut bytes = vec![];
        f.read_to_end(&mut bytes)?;
        std::io::Result::Ok(bytes)
    };
    let bytes = read().unwrap_or_default();
    let mut end = Some(bytes.len());
    std::iter::from_fn(move || {
        let before = end?;
        end = bytes[..before].iter().rposition(|b| *b == b'\n');
        Some(serde_json::from_slice(&bytes[end.map_or(0, |n| n + 1)..before]).ok())
    })
    .flatten()
}

/// Claude Code's own hook, `None` when another tool runs it or for a run
/// that isn't a session: what it was given.
fn hook_input() -> Option<Value> {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let input = serde_json::from_str::<Value>(&input).unwrap_or_default();
    // Cursor runs this plugin's hook too, and ZCode sets Claude Code's
    // session variable for its hooks; both have hooks of their own (ADR-018).
    if input.get("cursor_version").is_some()
        || ["CURSOR_VERSION", "ZCODE_SESSION_ID", "ZCODE_RUNTIME_ENV"]
            .iter()
            .any(|v| env(v).is_some())
    {
        return None;
    }
    (!one_off()).then_some(input)
}

/// `imbo hook prompt` and `imbo hook ask`. Never in the way: whatever fails
/// exits 0 with no output.
pub async fn hook(event: &str) -> anyhow::Result<()> {
    let Some(input) = hook_input() else {
        return Ok(());
    };
    let session_id = input["session_id"]
        .as_str()
        .map(str::to_string)
        .or_else(|| env("CLAUDE_CODE_SESSION_ID"));
    let Some(session_id) = session_id else {
        return Ok(());
    };
    match event {
        "prompt" => prompt_hook(session_id).await,
        "ask" => ask_hook(session_id, input).await,
        _ => Ok(()),
    }
}

/// Its PermissionRequest hook (FLOW-ASK): waits as long as the prompt is
/// open, and answers it when the owner does so elsewhere.
async fn ask_hook(session_id: String, mut input: Value) -> anyhow::Result<()> {
    let r = registration(session_id.clone());
    let session = LocalRequest::Register {
        tool: imbo_proto::TOOL_CLAUDE.into(),
        session_id: r.session_id,
        messaging_socket: r.messaging_socket,
        messaging_token: r.messaging_token,
        pid: r.pid,
        config_dir: r.config_dir,
    };
    let helper = input["agent_id"].as_str().map(String::from);
    let transcript = input["transcript_path"].as_str().map(PathBuf::from);
    let ask = LocalRequest::Ask {
        ask_id: uuid::Uuid::now_v7(),
        tool: imbo_proto::TOOL_CLAUDE.into(),
        name: input["tool_name"].as_str().unwrap_or_default().into(),
        input: input["tool_input"].take(),
        transcript: transcript.map(|t| match &helper {
            // A helper's record is beside the session's.
            Some(id) => t
                .with_extension("")
                .join(format!("subagents/agent-{id}.jsonl")),
            None => t,
        }),
        helper: helper.is_some(),
        session_id,
        beside: false,
        folder: None,
        now: None,
    };
    let decision = match Local::new().ask(&session, &ask).await {
        Some(true) => json!({ "behavior": "allow" }),
        Some(false) => json!({ "behavior": "deny", "message": REFUSED }),
        None => return Ok(()),
    };
    let out = json!({
        "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision }
    });
    println!("{out}");
    Ok(())
}

/// Its UserPromptSubmit hook (API-LOCAL-003): hands unread messages to the
/// session as additional context when live insertion isn't working.
async fn prompt_hook(session_id: String) -> anyhow::Result<()> {
    let req = LocalRequest::HookPrompt {
        tool: imbo_proto::TOOL_CLAUDE.into(),
        session_id,
        limit: None,
    };
    let local = Local::new();
    let Ok(Ok(res)) = tokio::time::timeout(
        Duration::from_secs(8),
        local.send_with(&req, Duration::from_secs(1)),
    )
    .await
    else {
        return Ok(());
    };
    if let Some(ctx) = res
        .body
        .get("context")
        .and_then(Value::as_str)
        .filter(|_| res.ok)
    {
        let out = json!({
            "hookSpecificOutput": { "hookEventName": "UserPromptSubmit", "additionalContext": ctx }
        });
        println!("{out}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    fn image(data: &[u8], media_type: &str) -> Value {
        json!({ "type": "image", "source": { "type": "base64", "media_type": media_type, "data": b64(data) } })
    }

    fn printed(v: Value) -> std::process::Output {
        std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: v.to_string().into_bytes(),
            stderr: vec![],
        }
    }

    #[test]
    fn a_session_the_app_keeps_ready_is_listed_once_someone_speaks() {
        let dir = std::env::temp_dir().join(format!("imbo-claude-{}", uuid::Uuid::new_v4()));
        let pid = std::process::id();
        for sub in ["sessions", "projects/-w"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let session = |more: Value| {
            let mut v = json!({ "pid": pid, "sessionId": "s1", "entrypoint": "claude-desktop-3p" });
            v.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            std::fs::write(dir.join(format!("sessions/{pid}.json")), v.to_string()).unwrap();
        };
        let says = |lines: &str| std::fs::write(dir.join("projects/-w/s1.jsonl"), lines).unwrap();
        let ready = || is_spare("s1", pid, &dir);
        assert!(!ready());
        session(json!({}));
        assert!(ready());
        says("{\"type\":\"user\",\"isMeta\":true}\n{\"type\":\"system\"}\n");
        assert!(ready());

        let c = Claude {
            sessions: Mutex::default(),
            moved: Mutex::default(),
            turns: Mutex::default(),
            mods: Mods::new(model::choices),
            lists: model::Lists::new(),
        };
        let kept = Session {
            pid,
            dir: dir.clone(),
            socket: None,
            token: None,
            failures: 0,
            spare: true,
        };
        c.sessions.lock().unwrap().insert("s1".into(), kept);
        let listed = || {
            let all = futures::executor::block_on(c.discover()).unwrap();
            all.len()
        };
        assert_eq!(listed(), 0);
        says("{\"type\":\"user\",\"message\":{}}\n");
        assert_eq!(listed(), 1);
        std::fs::remove_file(dir.join("projects/-w/s1.jsonl")).unwrap();
        // Once listed it stays, whatever is in its files.
        assert_eq!(listed(), 1);
        session(json!({ "promptedAt": 1 }));
        assert!(!ready());
        session(json!({ "entrypoint": "cli" }));
        assert!(!ready());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_newest_claude_code_of_the_apps_is_found() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("imbo-claude-{}", uuid::Uuid::new_v4()));
        let make = |p: &str, mode: u32| {
            let p = home.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        assert_eq!(in_apps(&home), None);
        // 2.1.99 is older than 2.1.358 whatever the letters say.
        let ext = |v: &str| {
            let dir = format!(".vscode/extensions/anthropic.claude-code-{v}-darwin-arm64");
            make(&format!("{dir}/resources/native-binary/claude"), 0o755)
        };
        ext("2.1.99");
        let editor = ext("2.1.358");
        assert_eq!(in_apps(&home), Some(editor.clone()));

        let app = "Library/Application Support/Claude/claude-code";
        let new = format!("{app}/2.1.360/0a1b2c3d4e5f");
        let bin = make(&format!("{new}/claude.app/Contents/MacOS/claude"), 0o755);
        // Still coming down.
        assert_eq!(in_apps(&home), Some(editor.clone()));
        make(&format!("{new}/.verified"), 0o644);
        assert_eq!(in_apps(&home), Some(bin.clone()));
        make(".config/Claude-3p/claude-code/2.1.361/.verified", 0o644);
        make(".config/Claude-3p/claude-code/2.1.361/claude", 0o644);
        assert_eq!(in_apps(&home), Some(bin));
        let old = make(".config/Claude-3p/claude-code/2.1.361/claude", 0o755);
        assert_eq!(in_apps(&home), Some(old));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_draft_is_told_from_what_stopped_it() {
        let read = |v| Drafter::read(&CLAUDE, &printed(v));
        // The words of an error are fine in a draft.
        let text = "Credit balance is too low: Bob tops it up on Friday.";
        let ok = json!({ "is_error": false, "api_error_status": null, "result": text });
        assert_eq!(read(ok), Ok(text.into()));
        for (status, text, reason) in [
            (None, "Not logged in · Please run /login", DRAFT_SIGNED_OUT),
            (
                Some(401),
                "OAuth token revoked · Please run /login",
                DRAFT_SIGNED_OUT,
            ),
            (
                Some(401),
                "Invalid API key · Fix external API key",
                DRAFT_SIGNED_OUT,
            ),
            (Some(401), "API Error: 401 bad token", DRAFT_SIGNED_OUT),
            (
                Some(429),
                "You've hit your session limit · resets 3pm",
                DRAFT_QUOTA,
            ),
            (Some(400), "Credit balance is too low", DRAFT_QUOTA),
            (
                None,
                "You're out of usage credits · /usage-credits to buy more",
                DRAFT_QUOTA,
            ),
            (
                Some(429),
                "API Error: Server is temporarily limiting requests (not your usage limit)",
                DRAFT_OTHER,
            ),
            (Some(400), "API Error: 400 no such model", DRAFT_OTHER),
        ] {
            let v = json!({ "is_error": true, "api_error_status": status, "result": text });
            assert_eq!(read(v), Err(NoDraft(reason, text.into())));
        }
        let mut old = printed(json!(""));
        old.stdout = vec![];
        old.stderr = b"error: unknown option '--safe-mode'\n".to_vec();
        let said = NoDraft(DRAFT_OTHER, "error: unknown option '--safe-mode'".into());
        assert_eq!(Drafter::read(&CLAUDE, &old), Err(said));
    }

    #[test]
    fn a_folder_with_a_sign_in_of_its_own_keeps_it() {
        let folder = std::env::temp_dir().join(format!("imbo-own-{}", uuid::Uuid::now_v7()));
        assert!(own_model(&folder).is_empty());
        let dir = folder.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        let shared = json!({
            "env": { "ANTHROPIC_BASE_URL": "https://a.test", "TEAM": "1" },
            "model": "haiku",
            "hooks": { "Stop": [] }
        });
        let mine = json!({ "env": { "ANTHROPIC_BASE_URL": "https://b.test" } });
        std::fs::write(dir.join("settings.json"), shared.to_string()).unwrap();
        std::fs::write(dir.join("settings.local.json"), mine.to_string()).unwrap();
        let own = Value::Object(own_model(&folder));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(
            own,
            json!({
                "model": "haiku",
                "env": { "ANTHROPIC_BASE_URL": "https://b.test", "TEAM": "1" }
            })
        );
    }

    fn window(socket: Option<&str>) -> Session {
        Session {
            pid: 7,
            dir: PathBuf::from("/c"),
            socket: socket.map(String::from),
            token: socket.map(String::from),
            failures: 0,
            spare: false,
        }
    }

    #[test]
    fn a_folder_is_trusted_without_losing_what_else_is_there() {
        let dir = std::env::temp_dir().join(format!("imbo-trust-{}", std::process::id()));
        let app = dir.join("app");
        std::fs::create_dir_all(&app).unwrap();
        let app = crate::paths::canonical(app).unwrap();
        // None yet.
        trust_in(&dir, &app).unwrap();
        assert_eq!(trusted_in(&dir), std::slice::from_ref(&app));

        let file = dir.join(".claude.json");
        let lock = dir.join(".claude.json.lock");
        let text = format!(
            r#"{{"b":1.5,"a":[2],"projects":{{{}:{{"lastCost":3,"hasTrustDialogAccepted":false}}}}}}"#,
            json!(app)
        );
        std::fs::write(&file, &text).unwrap();
        // Someone else writes to it a moment longer.
        std::fs::create_dir(&lock).unwrap();
        let other = lock.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::remove_dir(other).unwrap();
        });
        let start = std::time::Instant::now();
        trust_in(&dir, &app).unwrap();
        t.join().unwrap();
        assert!(start.elapsed() >= Duration::from_millis(300) && !lock.exists());
        let now = std::fs::read_to_string(&file).unwrap();
        let now: String = now.split_whitespace().collect();
        assert_eq!(now, text.replace("false", "true"));

        // One we can't read is left alone.
        std::fs::write(&file, "{ half").unwrap();
        assert!(trust_in(&dir, &app).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ half");
        assert!(!lock.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_no_at_the_prompt_is_told_from_an_earlier_one() {
        let path = std::env::temp_dir().join(format!("imbo-refused-{}", std::process::id()));
        let call = |id: &str| {
            json!({ "message": { "content": [
                { "type": "tool_use", "id": id, "name": "Edit", "input": { "file_path": "/a", "old_string": "x" } }
            ] } })
        };
        let no = |id: &str| {
            json!({ "toolUseResult": "User rejected tool use", "message": { "content": [
                { "type": "tool_result", "tool_use_id": id, "is_error": true }
            ] } })
        };
        let input = json!({ "file_path": "/a", "old_string": "x", "replace_all": false });
        let after = |lines: &[Value]| {
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            std::fs::write(&path, text).unwrap();
            refused(&path, "Edit", &input)
        };
        assert!(after(&[call("1"), no("1")]));
        assert!(!after(&[call("1"), no("1"), call("2")]));
        assert!(!after(&[call("1")]));
        assert!(!refused(Path::new("/nowhere"), "Edit", &input));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_window_that_switches_sessions_stays_one_session() {
        let (mut map, mut moved) = (BTreeMap::new(), BTreeMap::new());
        map.insert("x".to_string(), window(Some("sock")));
        switch(&mut map, &mut moved, "x", "y");
        assert_eq!(map.keys().collect::<Vec<_>>(), ["y"]);
        assert_eq!(map["y"].socket.as_deref(), Some("sock"));
        assert_eq!(moved.get("x").map(String::as_str), Some("y"));

        // Switched again: calls made as either earlier ID stand for the last.
        switch(&mut map, &mut moved, "y", "z");
        assert_eq!(map.keys().collect::<Vec<_>>(), ["z"]);
        assert_eq!(moved.get("x").map(String::as_str), Some("z"));
        assert_eq!(moved.get("y").map(String::as_str), Some("z"));

        // Back to the first: it is a session again, not a stand-in.
        switch(&mut map, &mut moved, "z", "x");
        assert_eq!(map.keys().collect::<Vec<_>>(), ["x"]);
        assert!(!moved.contains_key("x"));
        assert_eq!(moved.get("z").map(String::as_str), Some("x"));
    }

    #[test]
    fn the_prompt_hook_doesnt_take_the_socket_away() {
        let (mut map, mut moved) = (BTreeMap::new(), BTreeMap::new());
        map.insert("y".to_string(), window(Some("sock")));
        map.insert("x".to_string(), window(None));
        switch(&mut map, &mut moved, "x", "y");
        assert_eq!(map.keys().collect::<Vec<_>>(), ["y"]);
        assert_eq!(map["y"].socket.as_deref(), Some("sock"));
    }

    #[test]
    fn the_session_file_names_the_session_open_now() {
        let dir = std::env::temp_dir().join(format!("imbo-claude-current-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        let file = dir.join("sessions").join("41.json");
        std::fs::write(&file, r#"{"pid":41,"sessionId":"y","name":"Winbox"}"#).unwrap();
        assert_eq!(current(41, &dir).as_deref(), Some("y"));
        assert_eq!(current(42, &dir), None);
        std::fs::write(&file, r#"{"pid":41,"sessionId":""}"#).unwrap();
        assert_eq!(current(41, &dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn title_is_read_from_the_sessions_own_dir_by_process() {
        let dir = std::env::temp_dir().join(format!("imbo-title-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        let file = dir.join("sessions/4242.json");
        // The process moved on to another session ID after /clear.
        std::fs::write(
            &file,
            r#"{"pid":4242,"sessionId":"after-clear","name":"Dotra Akamai"}"#,
        )
        .unwrap();
        assert_eq!(title(4242, &dir).as_deref(), Some("Dotra Akamai"));
        assert_eq!(title(4242, &dir.join("other")), None);
        std::fs::write(
            &file,
            r#"{"pid":4242,"sessionId":"after-clear","name":" "}"#,
        )
        .unwrap();
        assert_eq!(title(4242, &dir), None);
        for (name, called) in [("4bd3790c", None), ("Dotra", Some("Dotra"))] {
            let session = serde_json::json!({ "name": name, "jobId": "4bd3790c" });
            std::fs::write(&file, session.to_string()).unwrap();
            assert_eq!(title(4242, &dir).as_deref(), called);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_session_goes_on_where_and_as_what_it_was() {
        let file = std::env::temp_dir().join(format!("imbo-started-{}", std::process::id()));
        let lines = [
            r#"{"type":"agent-name","agentName":"API","sessionId":"s"}"#,
            r#"{"type":"user","cwd":"/w","permissionMode":"default","agentName":"someone"}"#,
            r#"{"type":"user","cwd":"/w/sub","permissionMode":"plan","message":"\"agent-name\""}"#,
            r#"{"type":"agent-name","agentName":"API 联调","sessionId":"s"}"#,
        ];
        std::fs::write(&file, lines.join("\n")).unwrap();
        let s = started(&file).unwrap();
        let said = (s.cwd.as_str(), s.mode.as_deref(), s.name.as_deref());
        assert_eq!(said, ("/w", Some("plan"), Some("API 联调")));
        std::fs::write(&file, lines[1]).unwrap();
        assert_eq!(started(&file).unwrap().name, None);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn trust_covers_the_folders_below() {
        let dir = std::env::temp_dir().join(format!("imbo-covered-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("app/api/v2")).unwrap();
        std::fs::create_dir_all(dir.join("app-2")).unwrap();
        let at = crate::paths::canonical(&dir).unwrap();
        let home = crate::paths::canonical(user_home()).unwrap();
        // Two config directories: one knows app and the home folder, the
        // other a folder in app.
        let known = |config: &str, paths: &[PathBuf]| -> Vec<Folder> {
            let config = at.join(config);
            let yes = json!({ "hasTrustDialogAccepted": true });
            let all = paths
                .iter()
                .map(|p| (p.to_string_lossy().into_owned(), yes.clone()));
            let all: serde_json::Map<String, Value> = all.collect();
            std::fs::create_dir_all(&config).unwrap();
            let text = json!({ "projects": all }).to_string();
            std::fs::write(config.join(".claude.json"), text).unwrap();
            let found = trusted_in(&config).into_iter();
            found
                .map(|path| Folder {
                    path,
                    config: config.clone(),
                })
                .collect()
        };
        let mut folders = known("one", &[at.join("app"), home.clone(), "/".into()]);
        folders.extend(known("two", &[at.join("app/api")]));
        let config = |path: PathBuf| {
            covered(&folders, &path).map(|f| {
                assert_eq!(f.path, path);
                f.config.file_name().unwrap().to_owned()
            })
        };
        assert_eq!(config(at.join("app")), Some("one".into()));
        assert_eq!(config(at.join("app/web")), Some("one".into()));
        assert_eq!(config(at.join("app/api/v2")), Some("two".into()));
        assert_eq!(config(at.join("app-2")), None);
        assert_eq!(config(at.clone()), None);
        assert_eq!(config(home.join("elsewhere")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_session_goes_on_from_the_directory_it_registered_in() {
        let root = std::env::temp_dir().join(format!("imbo-claude-{}", uuid::Uuid::new_v4()));
        let (own, main) = (root.join("vin"), root.join("main"));
        let closed = |id: &str| {
            let dirs = vec![own.clone(), main.clone()];
            closed_in(dirs, id).map_err(|no| no.reason)
        };
        // Both keep their records in one place.
        let project = main.join("projects/-w");
        for dir in [&project, &own.join("sessions")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::os::unix::fs::symlink(main.join("projects"), own.join("projects")).unwrap();
        assert_eq!(closed("s1"), Err("record".into()));
        std::fs::write(project.join("s0.jsonl"), "{}\n").unwrap();
        assert_eq!(closed("s0"), Err("record".into()));

        let begun = Path::new("/w/my work's 项目");
        let lines = [
            json!({ "type": "summary" }),
            json!({ "cwd": begun }),
            json!({ "cwd": "/w" }),
        ];
        let lines: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(project.join("s1.jsonl"), lines).unwrap();
        let folder = closed("s1").unwrap();
        assert_eq!((&*folder.path, &folder.config), (begun, &own));

        let window = json!({ "sessionId": "s1", "pid": std::process::id() });
        std::fs::write(own.join("sessions/1.json"), window.to_string()).unwrap();
        assert_eq!(closed("s1"), Err("window".into()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_goes_on_with_the_permissions_it_had() {
        let args = |mode: Option<&str>, known: Option<&str>| {
            let plugin = vec!["--plugin-dir".into(), "/p".into()];
            resuming("s1", mode.map(Into::into), known.map(Into::into), plugin).join(" ")
        };
        assert_eq!(args(None, None), "--resume s1 --plugin-dir /p");
        assert_eq!(
            args(Some("plan"), None),
            "--resume s1 --plugin-dir /p --permission-mode plan"
        );
        assert_eq!(args(Some("plan"), Some("ab12")), "attach ab12");
    }

    #[test]
    fn a_session_is_looked_for_first_where_it_registered() {
        let known = "a /p/lai\nb /p/other dir\na /p/work\n";
        let dirs = |s| search_dirs(s, known, "/h/.claude".into(), "/h/own".into());
        let d: Vec<PathBuf> = [
            "/p/work",
            "/h/.claude",
            "/h/own",
            "/p/lai",
            "/p/other dir",
            "/p/work",
        ]
        .map(PathBuf::from)
        .into();
        assert_eq!(dirs("a"), d);
        assert_eq!(dirs("c")[0], PathBuf::from("/h/.claude"));
        assert_eq!(dirs("b")[0], PathBuf::from("/p/other dir"));
    }

    #[test]
    fn older_tool_processes_register_without_a_config_dir() {
        let line = r#"{"op":"register","tool":"claude-code","session_id":"s","messaging_socket":null,"messaging_token":null,"pid":7}"#;
        let req: LocalRequest = serde_json::from_str(line).unwrap();
        assert!(matches!(
            req,
            LocalRequest::Register {
                config_dir: None,
                ..
            }
        ));
    }

    fn json(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn claude_allow_rule_is_added_once() {
        let before =
            r#"{"model":"sonnet","permissions":{"allow":["Bash(ls:*)"],"deny":[]},"hooks":{}}"#;
        let added = edit_allow(before).unwrap().unwrap();
        let v = json(&added);
        assert_eq!(
            v["permissions"]["allow"],
            json!(["Bash(ls:*)", "mcp__plugin_imbo_imbo"])
        );
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["model", "permissions", "hooks"]);
        assert_eq!(edit_allow(&added).unwrap(), None);
        assert_eq!(
            json(&edit_allow("").unwrap().unwrap()),
            json!({ "permissions": { "allow": ["mcp__plugin_imbo_imbo"] } })
        );
        assert!(edit_allow("{ not json").is_err());
    }

    #[test]
    fn inbound_is_set_only_when_unset() {
        let added = edit_inbound(r#"{"model":"sonnet","hooks":{}}"#)
            .unwrap()
            .unwrap();
        let v = json(&added);
        assert_eq!(v["crossSessionInbound"], "accept");
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["model", "hooks", "crossSessionInbound"]);
        assert_eq!(edit_inbound(&added).unwrap(), None);
        assert_eq!(
            edit_inbound(r#"{"crossSessionInbound":"hold"}"#).unwrap(),
            None
        );
        assert_eq!(
            json(&edit_inbound("").unwrap().unwrap()),
            json!({ "crossSessionInbound": "accept" })
        );
        assert!(edit_inbound("[]").is_err());
    }

    /// What connecting makes of a settings file.
    fn connected(text: &str) -> String {
        let mut v = json(text);
        v["enabledPlugins"]["imbo@imbo"] = json!(true);
        v["extraKnownMarketplaces"]["imbo"] = json!({ "source": { "source": "directory" } });
        let text = edit_allow(&v.to_string()).unwrap().unwrap();
        edit_inbound(&text).unwrap().unwrap_or(text)
    }

    #[test]
    fn only_what_connecting_put_in_the_settings_is_taken_out() {
        let theirs = r#"{"model":"sonnet","enabledPlugins":{"mine@shop":true},
            "extraKnownMarketplaces":{"shop":{}},"permissions":{"allow":["Bash(ls:*)"]},"hooks":{}}"#;
        let out = |text: &str, inbound| without_imbo(text, "imbo", inbound).unwrap();
        for before in [theirs, "{}", r#"{"permissions":{"deny":[]}}"#] {
            let after = out(&connected(before), true).unwrap();
            assert_eq!(json(&after), json(before));
            assert_eq!(out(&after, true), None);
        }
        let v = json(&out(&connected(theirs), true).unwrap());
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys[..2], ["model", "enabledPlugins"]);

        // Their own `accept` stays, and so does one they changed since.
        let own = r#"{"crossSessionInbound":"accept"}"#;
        assert_eq!(json(&out(&connected(own), false).unwrap()), json(own));
        assert_eq!(out(r#"{"crossSessionInbound":"hold"}"#, true), None);

        // The plugin of another home still needs the rule.
        let mut both = json(&connected("{}"));
        both["enabledPlugins"]["imbo@imbo-ab12"] = json!(true);
        let v = json(&out(&both.to_string(), true).unwrap());
        assert_eq!(v["enabledPlugins"], json!({ "imbo@imbo-ab12": true }));
        assert_eq!(v["permissions"]["allow"], json!(["mcp__plugin_imbo_imbo"]));

        assert_eq!(out("", true), None);
        assert!(without_imbo("{ not json", "imbo", true).is_err());
    }

    #[test]
    fn keys_an_uninstall_left_empty_go_with_the_rest() {
        let left = json!({
            "enabledPlugins": {},
            "extraKnownMarketplaces": { "shop": {} },
            "permissions": { "allow": [CLAUDE_RULE] }
        });
        let out = |v: &Value| without_imbo(&v.to_string(), "imbo", false).unwrap();
        let v = json(&out(&left).unwrap());
        assert_eq!(v, json!({ "extraKnownMarketplaces": { "shop": {} } }));
        // Nothing of Imbo's in it: not touched.
        assert_eq!(out(&json!({ "enabledPlugins": {} })), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_settings_file_stays_a_link() {
        let at = std::env::temp_dir().join(format!("imbo-takeout-{}", std::process::id()));
        let home = Home {
            dir: at.join("imbo"),
        };
        let (own, linked, gone) = (at.join("own"), at.join("linked"), at.join("gone"));
        for d in [&home.state(), &own, &linked] {
            std::fs::create_dir_all(d).unwrap();
        }
        let file = own.join("settings.json");
        let link = linked.join("settings.json");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let market = marketplace_name(&home);
        let text = connected(r#"{"model":"sonnet"}"#).replace("@imbo", &format!("@{market}"));
        std::fs::write(&file, text).unwrap();
        let marker = inbound_marker(&home);
        let other = "/elsewhere/settings.json";
        // Connected under the one name, disconnected under the other.
        std::fs::write(&marker, format!("{}\n{other}\n", file.display())).unwrap();

        take_out(&home, &gone).unwrap();
        assert!(!gone.exists());
        take_out(&home, &linked).unwrap();
        assert!(link.is_symlink());
        let now = json(&std::fs::read_to_string(&file).unwrap());
        assert_eq!(now["crossSessionInbound"], Value::Null);
        assert_eq!(now.get("enabledPlugins"), None);
        assert_eq!(now.get("permissions"), None);
        let noted = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(noted, format!("{other}\n"));
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn finds_images_in_prompts_and_queued_messages_latest_first() {
        let lines = [
            json!({ "type": "user", "imagePasteIds": [1, 2], "message": { "role": "user", "content": [
                { "type": "text", "text": "[Image #1] [Image #2]" },
                image(b"first-1", "image/png"), image(b"first-2", "image/jpeg") ] } }),
            json!({ "type": "assistant", "message": { "content": [] } }),
            json!({ "type": "attachment", "attachment": { "type": "queued_command", "imagePasteIds": [3],
                "prompt": [ { "type": "text", "text": "[Image #3]" }, image(b"queued-3", "image/png") ] } }),
            json!({ "type": "user", "imagePasteIds": [1], "message": { "role": "user", "content": [
                { "type": "text", "text": "[Image #1]" }, image(b"second-1", "image/png") ] } }),
        ];
        let dir = std::env::temp_dir().join(format!("imbo-claude-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(&path, text.join("\n")).unwrap();

        let one = latest_image(&path, 1).unwrap();
        assert_eq!(one.bytes, b"second-1");
        let two = latest_image(&path, 2).unwrap();
        assert_eq!((two.bytes.as_slice(), two.ext()), (&b"first-2"[..], "jpg"));
        assert_eq!(latest_image(&path, 3).unwrap().bytes, b"queued-3");
        assert!(latest_image(&path, 9).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
