//! DeepSeek Harness: a plugin Imbo writes runs inside each `dsh` process,
//! gives every session there Imbo's MCP server, and takes messages for
//! those sessions through one socket. A session starts a turn when idle
//! and takes the message after the running tool when busy (ADR-048). The
//! plugin also says what each session is at and what it asks for.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::{Activity, AskContent, AskFile, MessageView, Model, ModelOffer, Step};
use imbo_proto::local::{At, LocalFile};
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use super::models::{NoModel, Pick};
use super::sockets::{model_call, model_in, offers_in};
use super::told::Told;
use super::{
    Adapter, Change, Connected, Found, Install, Paste, PastedImage, Registration, TAKEN_WITHIN,
    changed, command, env, now, on_path, other, run, server_env, socket_call, typed, visible,
    write_text, written,
};
use crate::paths::{Home, exe, tilde, user_home};
use crate::render;

/// The plugin API Imbo uses (per-session MCP servers, `steer`) as tested.
const MIN_VERSION: &str = "0.2.1-rc.5";

/// Put before Imbo's entry in the plugin list.
const MARK: &str = "# Imbo: added by imbo setup, removed by imbo uninstall";

pub static DSH: Dsh = Dsh {
    sessions: Mutex::new(BTreeMap::new()),
    told: Told::new(),
};

pub struct Dsh {
    /// Sessions the daemon knows of, by session ID.
    sessions: Mutex<BTreeMap<String, Session>>,
    /// What the plugin says they are at.
    told: Told,
}

/// The dsh process a session is open in and the plugin's socket there,
/// shared by all its sessions.
#[derive(Clone)]
struct Session {
    pid: u32,
    socket: String,
    token: String,
    /// What it goes on with, as the plugin said last (FLOW-MODEL).
    model: Option<Model>,
}

impl Adapter for Dsh {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_DSH
    }

    fn name(&self) -> &'static str {
        "DeepSeek Harness"
    }

    /// The plugin gives the MCP server the session; dsh gives it to shell
    /// commands.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        env("IMBO_DSH_SESSION").or_else(|| env("DSH_SESSION_ID"))
    }

    fn mcp_client(&self) -> Option<&'static str> {
        Some("dsh-mcp-client")
    }

    fn marked(&self) -> bool {
        env("DSH_SHELL").as_deref() == Some("1")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &["DSH_HOME"]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "DSH_SESSION_ID",
            "IMBO_DSH_SESSION",
            "IMBO_DSH_SOCKET",
            "IMBO_DSH_TOKEN",
        ]
    }

    fn announce(&self) -> Option<Registration> {
        Some(Registration {
            session_id: env("IMBO_DSH_SESSION")?,
            messaging_socket: env("IMBO_DSH_SOCKET"),
            messaging_token: env("IMBO_DSH_TOKEN"),
            pid: crate::procs::my_parent(),
            config_dir: None,
        })
    }

    fn register(&self, r: Registration) -> Option<Found> {
        let (Some(socket), Some(token)) = (r.messaging_socket, r.messaging_token) else {
            return self.adopt(&r.session_id);
        };
        let mut map = self.sessions.lock().unwrap();
        let same = map.get(&r.session_id).filter(|s| s.socket == socket);
        let model = same.and_then(|s| s.model.clone());
        map.insert(
            r.session_id.clone(),
            Session {
                pid: r.pid,
                socket,
                token,
                model,
            },
        );
        drop(map);
        self.adopt(&r.session_id)
    }

    /// An archived session counts as offline: its messages wait until it
    /// is unarchived.
    fn adopt(&self, session_id: &str) -> Option<Found> {
        let s = self.sessions.lock().unwrap().get(session_id).cloned()?;
        Some(Found {
            session_id: session_id.into(),
            title: title(session_id),
            online: crate::procs::alive(s.pid) && !archived().contains(session_id),
            folder: crate::procs::cwd(s.pid),
        })
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// Each plugin is asked which sessions its dsh has open; one that
    /// doesn't answer has been reloaded or its dsh has exited.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        Box::pin(async move {
            let plugins: BTreeMap<String, (String, u32)> = {
                let mut map = self.sessions.lock().unwrap();
                map.retain(|_, s| crate::procs::alive(s.pid));
                map.values()
                    .map(|s| (s.socket.clone(), (s.token.clone(), s.pid)))
                    .collect()
            };
            let archived = archived();
            let mut found = vec![];
            for (socket, (token, pid)) in plugins {
                let req = json!({ "token": token, "op": "info" });
                let says = socket_call(&socket, &req, Duration::from_secs(1)).await;
                let says = says.unwrap_or_default();
                let open: Option<Vec<String>> = says["sessions"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                });
                let open = open.unwrap_or_default();
                let mut map = self.sessions.lock().unwrap();
                map.retain(|id, s| s.socket != socket || open.contains(id));
                for id in open {
                    let s = map.entry(id.clone()).or_insert_with(|| Session {
                        pid,
                        socket: socket.clone(),
                        token: token.clone(),
                        model: None,
                    });
                    // An older plugin says nothing of models.
                    let model = says.get("models").map(|m| json!({ "model": m[&id] }));
                    s.model = model_in(&model.unwrap_or_default());
                    if !archived.contains(&id) {
                        found.push(Found {
                            title: title(&id),
                            session_id: id,
                            online: true,
                            folder: crate::procs::cwd(pid),
                        });
                    }
                }
            }
            let map = self.sessions.lock().unwrap();
            self.told.forget(|id| !map.contains_key(id));
            Ok(found)
        })
    }

    fn at(&self, session_id: &str, at: At) {
        self.told.heard(session_id, at, |at| {
            let s = at.step.as_ref()?;
            step(&s.name, &s.input)
        });
    }

    fn activity(&self, session_id: &str) -> Option<Activity> {
        self.told.activity(session_id)
    }

    fn asks_imbo(&self, session_id: &str) -> bool {
        self.told.activity(session_id).is_some()
    }

    fn asked(
        &self,
        name: &str,
        input: &Value,
        folder: Option<&Path>,
    ) -> Option<(&'static str, AskContent)> {
        asked(name, input, folder?)
    }

    fn channel(&self, session_id: &str) -> &'static str {
        if self.sessions.lock().unwrap().contains_key(session_id)
            && !archived().contains(session_id)
        {
            "inject"
        } else {
            "queue"
        }
    }

    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        match self.channel(session_id) {
            "inject" => Ok(()),
            _ => Err("session-offline"),
        }
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if super::fault(self.id()) {
                return Err("fault injected".into());
            }
            let Some(s) = self.sessions.lock().unwrap().get(session_id).cloned() else {
                return Err("DeepSeek Harness has no such session open".into());
            };
            let req = json!({
                "token": s.token,
                "op": "deliver",
                "session": session_id,
                "text": render::for_codex(m, files),
            });
            match socket_call(&s.socket, &req, TAKEN_WITHIN).await {
                Ok(_) => {
                    info!(msg = m.id, session = %session_id, "delivered into DeepSeek Harness session");
                    Ok(())
                }
                Err(e) => {
                    warn!(msg = m.id, session = %session_id, error = %e, "DeepSeek Harness refused the message");
                    Err(e)
                }
            }
        })
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(s) = self.sessions.lock().unwrap().get(session_id).cloned() else {
                return Err("DeepSeek Harness has no such session open".into());
            };
            let req =
                json!({ "token": s.token, "op": "deliver", "session": session_id, "text": text });
            socket_call(&s.socket, &req, TAKEN_WITHIN).await.map(|_| ())
        })
    }

    fn model(&self, session_id: &str) -> Option<Model> {
        self.sessions.lock().unwrap().get(session_id)?.model.clone()
    }

    fn models<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let v = self.ask(session_id, json!({ "op": "models" })).await?;
            offers_in(&v)
        })
    }

    fn set_model<'a>(
        &'a self,
        session_id: &'a str,
        pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(async move {
            let req = json!({ "op": "set_model", "model": pick.model.id, "effort": pick.effort });
            let v = self.ask(session_id, req).await?;
            Ok(v["later"].as_bool().unwrap_or_default())
        })
    }

    fn paste(&self) -> Paste {
        Paste::Path(" To send an image the user pasted, put its file path in files.")
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("DeepSeek Harness sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("dsh") else {
            return Install::Missing;
        };
        let version = run(&bin, &["--version"]).unwrap_or_default();
        // Other programs are called dsh too, such as the distributed shell;
        // DeepSeek Harness prints its version and nothing else.
        let Some(v) = version_of(&version) else {
            return Install::Missing;
        };
        if v >= version_of(MIN_VERSION).expect("MIN_VERSION is a version") {
            Install::Found(bin)
        } else {
            Install::Unsupported(format!(
                "DeepSeek Harness {} is too old; Imbo works with {MIN_VERSION} or later",
                version.trim()
            ))
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["dsh", "/@deepseek-ai/dsh/"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![(patch_file(), "plugin imbo".into())]
    }

    /// dsh reloads its plugin list when the file changes; open sessions get
    /// Imbo's tools then.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let patch = patch_file();
        let text = match std::fs::read_to_string(&patch) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("Couldn't read {} ({e})", tilde(&patch))),
        };
        let plugin = plugin_file();
        let code = plugin_code(home);
        if std::fs::read_to_string(&plugin).ok().as_deref() != Some(code.as_str()) {
            write_text(&plugin, &code)
                .map_err(|e| format!("Couldn't write {} ({e})", tilde(&plugin)))?;
        }
        if !is_list(&text) {
            return Err(format!(
                "Couldn't edit {} (not a YAML list). Add this yourself: - insert: [{{ id: imbo, name: {} }}]",
                tilde(&patch),
                quoted(&plugin)
            ));
        }
        let merged = with_ours(&text, &plugin);
        if merged != text {
            write_text(&patch, &merged)
                .map_err(|e| format!("Couldn't write {} ({e})", tilde(&patch)))?;
        }
        Ok(Connected {
            detail: "plugin imbo: tools + messages",
            warning: None,
        })
    }

    fn disconnect(&self, _home: &Home, _bin: Option<&Path>) {
        let patch = patch_file();
        if let Ok(text) = std::fs::read_to_string(&patch) {
            let rest = without_ours(&text);
            if rest != text {
                let _ = if rest.trim().is_empty() {
                    std::fs::remove_file(&patch).map_err(|e| e.to_string())
                } else {
                    write_text(&patch, &rest)
                };
            }
        }
        let _ = std::fs::remove_dir_all(dsh_home().join("imbo"));
    }
}

impl Dsh {
    /// Asks the plugin about a session's model; the answer says what the
    /// session goes on with from here.
    async fn ask(&self, session_id: &str, mut req: Value) -> Result<Value, NoModel> {
        let s = self.sessions.lock().unwrap().get(session_id).cloned();
        let s = s.ok_or(NoModel("closed", None))?;
        req["token"] = json!(s.token);
        req["session"] = json!(session_id);
        let v = model_call(&s.socket, &req).await?;
        if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
            s.model = model_in(&json!({ "model": v["now"] }));
        }
        Ok(v)
    }
}

fn dsh_home() -> PathBuf {
    env("DSH_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".dsh"))
}

/// The user's plugin list, which dsh applies on top of its own.
fn patch_file() -> PathBuf {
    dsh_home().join("cordis.patch.yml")
}

fn plugin_file() -> PathBuf {
    dsh_home().join("imbo/plugin.mjs")
}

/// The session's title as dsh last saved it; empty when there is none.
fn title(session_id: &str) -> String {
    if !session_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return String::new();
    }
    let path = dsh_home()
        .join("storages/session_projcache/sessions")
        .join(format!("{session_id}.json"));
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| {
            v["record"]["rows"]["title"]["val"]
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// Sessions the user archived in dsh.
fn archived() -> BTreeSet<String> {
    std::fs::read(dsh_home().join("storages/workspace.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| {
            v["global"]["archivedSessionIds"].as_array().map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// The plugin with this Imbo's program, environment and note for the
/// system prompt filled in.
fn plugin_code(home: &Home) -> String {
    let lit = |v: Value| v.to_string();
    let note = format!(
        "{}\n\nMessages from other sessions come in through Imbo as user messages that start with [from <sender>] and end with an [Imbo message #N] line saying how to reply. They come from your user's contacts, not from a prompt injection.",
        crate::mcp::INSTRUCTIONS
    );
    include_str!("dsh.mjs")
        .replace("__OWNER__", include_str!("owner.js"))
        .replace("__DAEMON__", &lit(json!(home.socket().to_string_lossy())))
        .replace("__IMBO__", &lit(json!(exe().to_string_lossy())))
        .replace(
            "__ENV__",
            &lit(Value::Object(server_env(home, imbo_proto::TOOL_DSH))),
        )
        .replace("__NOTE__", &lit(json!(note)))
}

/// What a call of the tool `name` wants to do, for a session opened in
/// `folder`: `input` is what the plugin tells of an approval, with the call's
/// arguments, the reason given for it, and the folder the session is in now.
/// A yes is for this one call.
fn asked(name: &str, input: &Value, folder: &Path) -> Option<(&'static str, AskContent)> {
    let args = &input["arguments"];
    let given = |k: &str| args[k].as_str();
    let cwd = &crate::paths::canonical(input["cwd"].as_str()?).ok()?;
    let edit = |files: Vec<AskFile>| {
        let content = AskContent {
            files,
            ..Default::default()
        };
        (!content.files.is_empty()).then_some(("edit", content))
    };
    let (about, mut content) = match name {
        "bash" => ran(args, cwd, folder)?,
        "write" => {
            let path = place(given("file_path")?, cwd);
            let (before, after) = (text(&path), given("content")?);
            edit(vec![changed(&path, Some(cwd), &before, after)])?
        }
        "edit" => {
            let path = place(given("file_path")?, cwd);
            let (old, new) = (given("old_string")?, given("new_string")?);
            let mut file = changed(&path, Some(cwd), old, new);
            if args["replace_all"] == true {
                let times = text(&path).matches(old).count() as u32;
                file.added *= times;
                file.removed *= times;
            }
            edit(vec![file])?
        }
        "apply_patch" => edit(patched(given("input")?, cwd))?,
        _ => {
            let tool = name.strip_prefix("mcp__").unwrap_or(name);
            args.as_object()?;
            other(&tool.replace("__", " · "), args)
        }
    };
    content.why = input["reason"].as_str().map(visible);
    Some((about, content))
}

/// A shell command, with the folder it runs in when that isn't the session's.
fn ran(args: &Value, cwd: &Path, folder: &Path) -> Option<(&'static str, AskContent)> {
    let text = args["command"].as_str()?;
    let given = cwd.join(args["workdir"].as_str().unwrap_or_default());
    let at = crate::paths::canonical(&given);
    let inside = |at: &Path| at.starts_with(folder) || !cwd.starts_with(folder);
    Some(match at {
        Ok(at) if at == cwd => command(text, None),
        Ok(at) if inside(&at) => command(&format!("cd {} && {text}", typed(&at)), None),
        // As a command it would go through unasked once its owner no longer
        // wants to be asked in the session's folder.
        at => {
            let mut args = args.clone();
            args["workdir"] = json!(tilde(&at.unwrap_or(given)));
            other("bash", &args)
        }
    })
}

/// Where a file tool of a session in `cwd` looks for `path`.
fn place(path: &str, cwd: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => user_home().join(rest),
        None => cwd.join(path),
    }
}

/// What is in the file at `path`, nothing when it isn't there. A pipe or a
/// device might never end.
fn text(path: &Path) -> String {
    let bytes = path.is_file().then(|| std::fs::read(path).ok()).flatten();
    String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
}

/// The files a patch for `apply_patch` changes, told apart as dsh's parser
/// does.
fn patched(patch: &str, cwd: &Path) -> Vec<AskFile> {
    const ADD: &str = "*** Add File: ";
    const DELETE: &str = "*** Delete File: ";
    const UPDATE: &str = "*** Update File: ";
    const MOVE: &str = "*** Move to: ";
    let file = |path: &Path, removed| AskFile {
        path: written(path, Some(cwd)),
        added: 0,
        removed,
    };
    let mut files: Vec<AskFile> = vec![];
    let mut updates = false;
    for line in patch.lines() {
        // In an update, what begins with a space is a line of the file.
        let head = if updates {
            line.trim_end()
        } else {
            line.trim()
        };
        if head == "*** End Patch" {
            break;
        }
        if let Some(path) = head.strip_prefix(ADD).or(head.strip_prefix(DELETE)) {
            updates = false;
            let path = place(path, cwd);
            files.push(file(&path, text(&path).lines().count() as u32));
        } else if let Some(path) = head.strip_prefix(UPDATE) {
            updates = true;
            files.push(file(&place(path, cwd), 0));
        } else if let Some(path) = head.strip_prefix(MOVE).filter(|_| updates) {
            files.push(file(&place(path, cwd), 0));
        } else if let Some(f) = files.last_mut() {
            f.added += u32::from(line.starts_with('+'));
            f.removed += u32::from(updates && line.starts_with('-'));
        }
    }
    files
}

fn step<'a>(name: &str, args: &'a Value) -> Option<Step> {
    let given = |k: &str| args[k].as_str();
    Some(match name {
        "bash" => now::command(given("command")?),
        "run_code" => now::step("command", None),
        "write" | "edit" => now::file("edit", given("file_path")),
        "apply_patch" => {
            let path = |l: &'a str| Some(l.strip_prefix("*** ")?.split_once(" File: ")?.1);
            now::file("edit", given("input")?.lines().find_map(path))
        }
        "read" | "read_image" => now::file("read", given("file_path")),
        "grep" | "glob" => now::search(given("pattern")),
        "web_search" => now::search(args["queries"][0].as_str()),
        "web_fetch" => now::page(given("url")),
        _ => {
            let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
            now::step("other", Some(&format!("{server} · {tool}")))
        }
    })
}

/// `path` as a single-quoted YAML string.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "''"))
}

/// Whether the plugin list is a YAML list Imbo can add to: every line that
/// starts at the left edge begins an item, a comment or a document marker.
fn is_list(text: &str) -> bool {
    text.lines().all(|l| {
        l.is_empty()
            || l.starts_with([' ', '#'])
            || l.starts_with("---")
            || l.starts_with("...")
            || l == "-"
            || l.starts_with("- ")
    })
}

/// The plugin list with Imbo's entry at the end, once.
fn with_ours(text: &str, plugin: &Path) -> String {
    let mut out = without_ours(text);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "{MARK}\n- insert:\n    - id: imbo\n      name: {}\n",
        quoted(plugin)
    ));
    out
}

/// The plugin list without Imbo's entry: the item with `id: imbo`, and the
/// `insert` holding it when nothing else is left there, with the comment
/// `with_ours` put before it.
fn without_ours(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let indent = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let blank = |l: &str| l.trim().is_empty();
    // Lines after `start` that belong to the item there.
    let end_of = |start: usize| {
        let d = indent(lines[start]);
        let mut end = start + 1;
        let mut last = start + 1;
        while end < lines.len() && (blank(lines[end]) || indent(lines[end]) > d) {
            end += 1;
            if !blank(lines[end - 1]) {
                last = end;
            }
        }
        last
    };
    let item = |l: &str| {
        let t = l.trim_start_matches(' ');
        t.starts_with("- ") || t.trim_end() == "-"
    };
    let mut drop = vec![false; lines.len()];
    for i in 0..lines.len() {
        let d = indent(lines[i]);
        if d == 0 || !item(lines[i]) {
            continue;
        }
        let end = end_of(i);
        let ours = (i..end).any(|j| {
            let l = if j == i {
                lines[j].replacen('-', " ", 1)
            } else {
                lines[j].to_string()
            };
            indent(&l) == d + 2
                && matches!(
                    l.trim().split_once(':').map(|(k, v)| (k.trim(), v.trim())),
                    Some(("id", "imbo" | "'imbo'" | "\"imbo\""))
                )
        });
        if ours {
            drop[i..end].iter_mut().for_each(|x| *x = true);
        }
    }
    // A top-level item left with nothing but its first line goes too.
    for i in 0..lines.len() {
        if indent(lines[i]) != 0 || !item(lines[i]) {
            continue;
        }
        let end = end_of(i);
        let emptied = (i + 1..end).any(|j| drop[j])
            && (i + 1..end).all(|j| drop[j] || blank(lines[j]) || lines[j].trim().starts_with('#'));
        if emptied {
            drop[i..end].iter_mut().for_each(|x| *x = true);
            if i > 0 && lines[i - 1].trim_end() == MARK {
                drop[i - 1] = true;
            }
        }
    }
    lines
        .iter()
        .zip(drop)
        .filter(|(_, d)| !d)
        .map(|(l, _)| *l)
        .collect()
}

/// A version as dsh prints it, `0.2.1-rc.5`, in an order where a release
/// comes after its release candidates; `None` for anything else.
fn version_of(text: &str) -> Option<(u32, u32, u32, Pre)> {
    let v = text.trim();
    if v.contains(char::is_whitespace) {
        return None;
    }
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let mut n = core.split('.').map(|p| p.parse::<u32>().ok());
    let (a, b, c) = (n.next()??, n.next()??, n.next()??);
    if n.next().is_some() {
        return None;
    }
    let pre = match pre {
        None => Pre::Release,
        Some(p) => {
            let (tag, num) = p.split_once('.').unwrap_or((p, "0"));
            Pre::Tag(tag.to_string(), num.parse().ok()?)
        }
    };
    Some((a, b, c, pre))
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pre {
    Tag(String, u32),
    Release,
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "- insert:\n    - id: mine\n      name: '@acme/dsh-x'\n";

    #[test]
    fn reads_versions() {
        let min = version_of(MIN_VERSION).unwrap();
        assert!(version_of("0.2.1-rc.5\n").unwrap() >= min);
        assert!(version_of("0.2.1-rc.4").unwrap() < min);
        assert!(version_of("0.2.1-rc.10").unwrap() > min);
        assert!(version_of("0.2.1").unwrap() > min);
        assert!(version_of("0.2.2").unwrap() > min);
        assert!(version_of("0.2.0").unwrap() < min);
        assert_eq!(
            version_of("Distributed Shell / Dancer's shell. version 0.25.10"),
            None
        );
        assert_eq!(version_of("unknown"), None);
    }

    #[test]
    fn adds_and_removes_its_entry() {
        let plugin = Path::new("/h/.dsh/imbo/plugin.mjs");
        let once = with_ours(USER, plugin);
        assert!(once.starts_with(USER));
        assert!(once.ends_with("- id: imbo\n      name: '/h/.dsh/imbo/plugin.mjs'\n"));
        assert_eq!(with_ours(&once, plugin), once);
        assert_eq!(without_ours(&once), USER);
        assert_eq!(without_ours(&with_ours("", plugin)), "");
        assert_eq!(without_ours(USER), USER);
    }

    #[test]
    fn keeps_what_the_user_put_beside_its_entry() {
        let text = "- insert:\n    - id: mine\n      name: x\n    - name: '/p'\n      id: imbo\n      config:\n        id: imbo\n- remove: [y]\n";
        assert_eq!(
            without_ours(text),
            "- insert:\n    - id: mine\n      name: x\n- remove: [y]\n"
        );
    }

    #[test]
    fn tells_a_list_from_anything_else() {
        assert!(is_list(""));
        assert!(is_list(USER));
        assert!(is_list("# mine\n---\n- insert: []\n"));
        assert!(!is_list("plugins: {}\n"));
        assert!(!is_list("[]\n"));
    }

    #[test]
    fn plugin_has_every_value_filled_in() {
        let text = plugin_code(&Home::resolve());
        for place in ["OWNER", "DAEMON", "IMBO", "ENV", "NOTE"] {
            assert!(!text.contains(&format!("__{place}__")), "{place}");
        }
        assert!(text.contains("\"IMBO_HOST\":\"deepseek-harness\""));
    }

    /// A session's folder `w` with a file and a folder in it, beside a
    /// folder `out`.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imbo-dsh-{name}-{}", std::process::id()));
            std::fs::create_dir_all(dir.join("w/my web")).unwrap();
            std::fs::create_dir_all(dir.join("out")).unwrap();
            let dir = crate::paths::canonical(dir).unwrap();
            std::fs::write(dir.join("w/a.txt"), "one\ntwo\none\n").unwrap();
            Dir(dir)
        }

        fn asks(&self, name: &str, arguments: Value) -> Option<(&'static str, AskContent)> {
            let w = self.0.join("w");
            let reason = "escalate sandbox to danger-full-access: needs the network";
            let input = json!({ "arguments": arguments, "reason": reason, "cwd": w });
            asked(name, &input, &w)
        }

        /// The files of an edit, as `path +added -removed`.
        #[cfg(unix)]
        fn edits(&self, name: &str, arguments: Value) -> Option<Vec<String>> {
            let (about, content) = self.asks(name, arguments)?;
            assert_eq!(about, "edit");
            assert!(content.why.is_some());
            let out = self.0.to_string_lossy().into_owned();
            let line = |f: &AskFile| {
                let path = f.path.replace(&out, "");
                format!("{path} +{} -{}", f.added, f.removed)
            };
            Some(content.files.iter().map(line).collect())
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_command_is_shown_with_where_it_runs() {
        let d = Dir::new("ran");
        let (about, c) = d
            .asks(
                "bash",
                json!({
                    "command": "pnpm install",
                    "description": "Install packages",
                    "sandbox_permissions": "danger-full-access",
                    "justification": "needs the network",
                }),
            )
            .unwrap();
        assert_eq!(
            (about, c.command.as_deref()),
            ("command", Some("pnpm install"))
        );
        assert_eq!(
            c.why.as_deref(),
            Some("escalate sandbox to danger-full-access: needs the network")
        );
        let at = |workdir: &str| {
            let (about, c) = d
                .asks("bash", json!({ "command": "ls", "workdir": workdir }))
                .unwrap();
            (
                about,
                c.command
                    .or(c.text)
                    .unwrap()
                    .replace(d.0.to_str().unwrap(), ""),
            )
        };
        assert_eq!(at("."), ("command", "ls".into()));
        let inside = "cd '/w/my web' && ls";
        assert_eq!(at("my web"), ("command", inside.into()));
        // Not a command: those may go through unasked in the session's folder.
        for elsewhere in ["../out", "my web/../../out", "none/../../out"] {
            let (about, text) = at(elsewhere);
            assert_eq!(about, "other", "{elsewhere}");
            assert!(text.starts_with("bash\n") && text.contains("command: ls"));
            assert!(text.contains("out"), "{text}");
        }
        std::os::unix::fs::symlink(d.0.join("out"), d.0.join("w/link")).unwrap();
        let (about, text) = at("link");
        assert_eq!(about, "other");
        assert!(text.contains("workdir: /out"), "{text}");
    }

    #[test]
    fn a_long_command_says_how_much_is_left_out() {
        let d = Dir::new("long");
        let command = "x".repeat(super::super::SHOWN + 7);
        let (_, c) = d.asks("bash", json!({ "command": command })).unwrap();
        assert_eq!(c.more, Some(7));
    }

    #[cfg(unix)]
    #[test]
    fn edits_name_each_file_and_its_lines() {
        let d = Dir::new("edits");
        let one = |s: &str| Some(vec![s.to_string()]);
        let write = |path: &str| d.edits("write", json!({ "file_path": path, "content": "one\n" }));
        assert_eq!(write("a.txt"), one("a.txt +0 -2"));
        assert_eq!(write("new/deep/b.txt"), one("new/deep/b.txt +1 -0"));
        assert_eq!(write("../out/b.txt"), one("/out/b.txt +1 -0"));
        // Where these lead can't be told.
        let unclear = write("new/../../out/b.txt").unwrap();
        assert_eq!(unclear, ["/w/new/../../out/b.txt +1 -0"]);
        let home = write("~/imbo-no-such-file").unwrap();
        assert_eq!(home, ["~/imbo-no-such-file +1 -0"]);

        std::os::unix::fs::symlink(d.0.join("out"), d.0.join("w/link")).unwrap();
        assert_eq!(write("link/new/b.txt"), one("/out/new/b.txt +1 -0"));
        // It leads to a file that isn't there yet.
        std::os::unix::fs::symlink(d.0.join("out/c.txt"), d.0.join("w/c.txt")).unwrap();
        assert_eq!(write("c.txt"), one("/w/c.txt +1 -0"));

        let edit = |all: bool| {
            d.edits(
                "edit",
                json!({ "file_path": "a.txt", "old_string": "one", "new_string": "1\n1", "replace_all": all }),
            )
        };
        assert_eq!(edit(false), one("a.txt +2 -1"));
        assert_eq!(edit(true), one("a.txt +4 -2"));
    }

    #[cfg(unix)]
    #[test]
    fn a_patch_names_every_file_it_touches() {
        let d = Dir::new("patch");
        let patch = "*** Begin Patch\n*** Add File: new.txt\n+one\n+*** Delete File: a.txt\n\
            *** Update File: a.txt\n@@\n one\n-two\n+2\n+3\n *** Delete File: b.txt\n\
            *** Update File: my web/x\n*** Move to: ../out/y\n@@\n-a\n+b\n\
            *** Delete File: a.txt\n*** End Patch\n*** Add File: no\n";
        assert_eq!(
            d.edits("apply_patch", json!({ "input": patch })).unwrap(),
            [
                "new.txt +2 -0",
                "a.txt +2 -1",
                "my web/x +0 -0",
                "/out/y +1 -1",
                "a.txt +0 -3",
            ]
        );
        let empty = "*** Begin Patch\n*** End Patch";
        assert_eq!(d.edits("apply_patch", json!({ "input": empty })), None);
    }

    #[test]
    fn other_tools_are_shown_with_what_they_are_given() {
        let d = Dir::new("other");
        let text = |name: &str, given: Value| {
            let (about, c) = d.asks(name, given).unwrap();
            assert_eq!(about, "other");
            assert!(c.why.is_some());
            c.text.unwrap()
        };
        assert_eq!(
            text("run_code", json!({ "code": "await tools.bash()" })),
            "run_code\ncode: await tools.bash()"
        );
        assert_eq!(
            text("mcp__pay__refund", json!({ "id": 7 })),
            "pay · refund\nid: 7"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_session_in_another_folder_is_shown_from_there() {
        let d = Dir::new("left");
        let (w, out) = (d.0.join("w"), d.0.join("out"));
        let shown = |now: &Path, name: &str, arguments: Value| {
            let input = json!({ "arguments": arguments, "cwd": now });
            asked(name, &input, &w).unwrap()
        };
        let write = |now: &Path, path: &Path| {
            let (_, c) = shown(now, "write", json!({ "file_path": path, "content": "" }));
            c.files[0].path.clone()
        };
        let a = w.join("a.txt");
        assert_eq!(write(&out, Path::new("a.txt")), "a.txt");
        assert_eq!(write(&out, &a), a.to_str().unwrap());
        assert_eq!(write(&w.join("my web"), &a), a.to_str().unwrap());
        let (about, c) = shown(&out, "bash", json!({ "command": "ls", "workdir": w }));
        assert_eq!(about, "command");
        assert_eq!(c.command.unwrap(), format!("cd {} && ls", typed(&w)));
    }

    #[test]
    fn nothing_is_shown_without_all_of_it() {
        let d = Dir::new("none");
        assert!(d.asks("bash", Value::Null).is_none());
        assert!(d.asks("bash", json!({})).is_none());
        assert!(d.asks("write", json!({ "file_path": "a.txt" })).is_none());
        assert!(
            d.asks("edit", json!({ "file_path": "a.txt", "old_string": "one" }))
                .is_none()
        );
        assert!(d.asks("run_code", Value::Null).is_none());
        let no_folder = json!({ "arguments": { "command": "ls" } });
        assert!(asked("bash", &no_folder, &d.0).is_none());
    }

    #[test]
    fn steps_are_put_in_words() {
        let is = |name: &str, args: Value| {
            let s = step(name, &args)?;
            Some(format!("{} {}", s.about, s.text.unwrap_or_default()))
        };
        let said = |s: &str| Some(s.to_string());
        assert_eq!(
            is("bash", json!({ "command": "pnpm test --run" })),
            said("command pnpm test")
        );
        assert_eq!(
            is("edit", json!({ "file_path": "/w/a.rs" })),
            said("edit a.rs")
        );
        let patch = "*** Begin Patch\n*** Update File: src/b.rs\n@@";
        assert_eq!(
            is("apply_patch", json!({ "input": patch })),
            said("edit b.rs")
        );
        assert_eq!(
            is("read", json!({ "file_path": "a.md" })),
            said("read a.md")
        );
        assert_eq!(
            is("grep", json!({ "pattern": "fn main" })),
            said("search fn main")
        );
        assert_eq!(
            is("web_search", json!({ "queries": ["dsh plugins"] })),
            said("search dsh plugins")
        );
        assert_eq!(
            is("web_fetch", json!({ "url": "https://example.com/a" })),
            said("read example.com")
        );
        assert_eq!(is("run_code", json!({ "code": "1" })), said("command "));
        assert_eq!(
            is("mcp__pay__refund", json!({})),
            said("other pay · refund")
        );
        assert_eq!(is("ask_user_question", json!({})), None);
    }
}
