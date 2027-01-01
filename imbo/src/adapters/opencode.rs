//! opencode 2: messages go through the prompt endpoint of opencode's shared
//! background service. A busy session takes them at the next step of its
//! turn, an idle one starts a turn (ADR-017).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use imbo_proto::api::{Activity, MessageView, Model, ModelOffer};
use imbo_proto::local::{LocalFile, NoResume, ResumeCommand};
use imbo_proto::text::percent_encode;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::models::{NoModel, Pick};
use super::{
    Adapter, Ask, Change, Connected, Doing, Folder, Found, Install, Launch, Paste, PastedImage,
    Quiet, Registration, drop_empty, edit_json, env, in_a_window, no_record, object,
    open_elsewhere, open_ro, openable, run, server_env,
};
use crate::paths::{Home, exe, user_home};
use crate::render;

mod asks;
mod spawn;

/// A session seen only through its own calls stays online this long, and
/// a delivered message is watched this long.
const CALLED_TTL: Duration = Duration::from_secs(30 * 60);
/// An idle session's message still waiting in its inbox this long after
/// it was posted gets posted again.
const KNOCK_AFTER: Duration = Duration::from_secs(10);
/// A window Imbo opened comes up within this time.
const OPENS_WITHIN: Duration = Duration::from_secs(45);

pub static OPENCODE: Opencode = Opencode {
    called: Mutex::new(BTreeMap::new()),
    posted: Mutex::new(Vec::new()),
    heard: Mutex::new(BTreeMap::new()),
    opening: Mutex::new(None),
    ended: Mutex::new(BTreeMap::new()),
    models: Mutex::new(BTreeMap::new()),
    names: Mutex::new(BTreeMap::new()),
};

pub struct Opencode {
    /// Root sessions that called Imbo: when they last did, and the opencode
    /// process that ran the call (`None` for terminal commands).
    called: Mutex<BTreeMap<String, (Instant, Option<u32>)>>,
    /// Messages accepted but not yet seen in their session's history.
    posted: Mutex<Vec<Posted>>,
    heard: asks::Heard,
    /// When Imbo last opened a window.
    opening: Mutex<Option<Instant>>,
    /// Sessions the owner ended that a window may still show, and when.
    ended: Mutex<BTreeMap<String, DateTime<Utc>>>,
    /// What each session goes on with, as its service said last (FLOW-MODEL).
    models: Mutex<BTreeMap<String, Model>>,
    /// What people call the models, by their IDs.
    names: Mutex<BTreeMap<String, String>>,
}

struct Posted {
    session_id: String,
    body: Value,
    first: Instant,
    last: Instant,
}

impl Adapter for Opencode {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_OPENCODE
    }

    fn name(&self) -> &'static str {
        "opencode"
    }

    /// Each call's `_meta` names the session; shell commands get
    /// `OPENCODE_SESSION_ID`. A subagent's session counts as its root
    /// session, the one people see.
    fn session(&self, meta: &[&Map<String, Value>]) -> Option<String> {
        let id = meta
            .iter()
            .find_map(|m| m.get("ai.opencode/sessionID")?.as_str())
            .map(str::to_string)
            .or_else(|| env("OPENCODE_SESSION_ID"))?;
        Some(root(&id))
    }

    fn mcp_client(&self) -> Option<&'static str> {
        Some("opencode")
    }

    /// opencode 1 sets no session variable for shell commands.
    fn marked(&self) -> bool {
        env("AI_AGENT").as_deref() == Some("opencode")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &["XDG_STATE_HOME", "XDG_DATA_HOME", "OPENCODE_DB"]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &["OPENCODE_SESSION_ID"]
    }

    /// One MCP process serves every session in a directory, so it tells the
    /// daemon the session with each call. Its parent is the opencode process
    /// that runs the session.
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
        let mut called = self.called.lock().unwrap();
        called.insert(r.session_id.clone(), (Instant::now(), Some(r.pid)));
        Some(Found {
            session_id: r.session_id,
            title: String::new(),
            online: true,
            folder: crate::procs::cwd(r.pid),
        })
    }

    fn adopt(&self, session_id: &str) -> Option<Found> {
        let mut called = self.called.lock().unwrap();
        let pid = called.get(session_id).and_then(|(_, p)| *p);
        called.insert(session_id.into(), (Instant::now(), pid));
        Some(Found {
            session_id: session_id.into(),
            title: String::new(),
            online: true,
            folder: pid.and_then(crate::procs::cwd),
        })
    }

    /// More often while a window comes up: one that already asks for
    /// something counts as stuck until its session is known.
    fn poll_every(&self) -> Duration {
        let opening = *self.opening.lock().unwrap();
        match opening.is_some_and(|at| at.elapsed() < OPENS_WITHIN) {
            true => Duration::from_millis(2500),
            false => Duration::from_secs(5),
        }
    }

    /// Sessions in the TUI's windows and the App's, those Imbo opened without
    /// one, the busy ones, and those that called within `CALLED_TTL`, as the service
    /// knows them. Archived, deleted and ended ones are left out. Those on no
    /// service are listed for having called.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        Box::pin(async move {
            let called: Vec<(String, Option<u32>)> = {
                let mut c = self.called.lock().unwrap();
                c.retain(|_, (t, _)| t.elapsed() < CALLED_TTL);
                c.iter().map(|(id, (_, pid))| (id.clone(), *pid)).collect()
            };
            let served = |(id, _): &(String, _)| service_of(Some(id)).is_some();
            let (called, alone): (Vec<_>, Vec<_>) = called.into_iter().partition(served);
            let mut list: Vec<Found> = alone
                .into_iter()
                .map(|(session_id, pid)| Found {
                    session_id,
                    title: String::new(),
                    online: true,
                    folder: pid.and_then(crate::procs::cwd),
                })
                .collect();
            if service_of(None).is_none() {
                return Ok(list);
            }
            let mut ids: BTreeSet<String> = in_windows().into_iter().collect();
            ids.extend(in_the_app());
            let quiet = spawn::quiet();
            ids.extend(quiet.iter().cloned());
            ids.extend(called.into_iter().map(|(id, _)| id));
            let mut busy = BTreeSet::new();
            if let Ok((200, v)) = api(None, "GET", "/api/session/active", None).await
                && let Some(active) = v.as_object()
            {
                busy.extend(active.keys().cloned());
            }
            self.recheck(&busy).await;
            ids.extend(busy.iter().cloned());
            let mut seen = BTreeSet::new();
            for id in ids {
                let Some(s) = root_info(&id).await? else {
                    continue;
                };
                self.runs_on(&s).await;
                let busy = busy.contains(&s.id);
                if seen.insert(s.id.clone()) && !s.archived && !self.ended(&s, busy) {
                    if !busy {
                        self.rests(&s);
                    }
                    list.push(Found {
                        session_id: s.id,
                        title: s.title,
                        online: true,
                        folder: s.folder,
                    });
                }
            }
            // Opened again later, it is a session like any other.
            self.ended.lock().unwrap().retain(|id, _| seen.contains(id));
            self.models
                .lock()
                .unwrap()
                .retain(|id, _| seen.contains(id));
            for id in quiet {
                if !list.iter().any(|f| f.session_id == id) {
                    let _ = spawn::note_quiet(&id, false);
                }
            }
            Ok(list)
        })
    }

    fn asks(&'static self, to: mpsc::UnboundedSender<Ask>) -> BoxFuture<'static, ()> {
        Box::pin(asks::watch(to, &self.heard))
    }

    fn activity(&self, session_id: &str) -> Option<Activity> {
        let heard = self.heard.lock().unwrap();
        let turn = heard.values().find_map(|turns| turns.get(session_id))?;
        Some(turn.activity())
    }

    fn asks_imbo(&self, session_id: &str) -> bool {
        let heard = self.heard.lock().unwrap();
        heard.values().any(|turns| turns.contains_key(session_id))
    }

    /// `queue` while no service runs, or when the session's calls come
    /// from an opencode process of its own (`--standalone`), whose window
    /// wouldn't show what a service runs.
    fn channel(&self, session_id: &str) -> &'static str {
        match service_of(Some(session_id)) {
            Some(_) => "inject",
            None => "queue",
        }
    }

    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        match self.channel(session_id) {
            "inject" => Ok(()),
            _ => Err("not-on-shared-service"),
        }
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(s) = info(session_id).await? else {
                self.called.lock().unwrap().remove(session_id);
                return Err("opencode has no such session".into());
            };
            if s.archived {
                return Err("the session is archived".into());
            }
            // A prompt would make the staged undo final.
            if s.revert {
                return Err("the session has an undo staged".into());
            }
            let body = json!({
                "id": message_id(m, session_id),
                "text": render::for_codex(m, files),
                "metadata": { "imbo": { "message_id": m.id } },
            });
            let path = format!("/api/session/{session_id}/prompt");
            match api(Some(session_id), "POST", &path, Some(&body)).await? {
                // 409: this ID was taken by the same message before.
                (200..=299 | 409, _) => {
                    info!(msg = m.id, session = %session_id, "delivered into opencode session");
                    self.posted.lock().unwrap().push(Posted {
                        session_id: session_id.into(),
                        body,
                        first: Instant::now(),
                        last: Instant::now(),
                    });
                    Ok(())
                }
                (status, v) => {
                    warn!(msg = m.id, session = %session_id, status, "opencode refused the message");
                    Err(answered(status, &v))
                }
            }
        })
    }

    fn tell<'a>(
        &'a self,
        _folder: &'a Folder,
        session_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { spawn::tell(&spawn::serve().await?, session_id, text).await })
    }

    /// Unknown until a new session's first turn, unless it was opened with a
    /// pick.
    fn model(&self, session_id: &str) -> Option<Model> {
        self.models.lock().unwrap().get(session_id).cloned()
    }

    fn models<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let closed = || NoModel("closed", None);
            let service = service_of(Some(session_id)).ok_or_else(closed)?;
            let s = info(session_id).await.map_err(NoModel::other)?;
            let s = s.ok_or_else(closed)?;
            let offers = self.offers(&service, s.folder.as_deref()).await?;
            self.runs_on(&s).await;
            Ok(offers)
        })
    }

    /// Taken from the next step on, also by the turn that is running.
    fn set_model<'a>(
        &'a self,
        session_id: &'a str,
        pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(async move {
            let path = format!("/api/session/{session_id}/model");
            let body = json!({ "model": spawn::model(pick) });
            let said = api(Some(session_id), "POST", &path, Some(&body)).await;
            match said.map_err(NoModel::other)? {
                (200..=299, _) => {}
                (404, _) => return Err(NoModel("closed", None)),
                (status, v) => return Err(NoModel("refused", Some(answered(status, &v)))),
            }
            if let Ok(Some(s)) = info(session_id).await {
                self.runs_on(&s).await;
            }
            Ok(false)
        })
    }

    fn picks(&self) -> bool {
        true
    }

    fn models_for_new<'a>(
        &'a self,
        folder: Option<&'a Folder>,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(async move {
            let service = spawn::serve().await.map_err(NoModel::other)?;
            self.offers(&service, folder.map(|f| &*f.path)).await
        })
    }

    fn opens(&self) -> bool {
        true
    }

    fn folders(&self) -> Vec<Folder> {
        let folders = open_ro(&db_path()).map(|db| spawn::folders(&db));
        let folders = folders.into_iter().flatten().filter_map(openable);
        let config = config_dir();
        let folder = |path| Folder {
            path,
            config: config.clone(),
        };
        folders.map(folder).collect()
    }

    /// opencode asks nothing about a folder it is new to. What would keep a
    /// session from opening there shows here, while it can still be told.
    fn trust<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Folder, String>> {
        Box::pin(async move {
            spawn::too_old()?;
            spawn::serve().await?;
            Ok(Folder {
                path: path.into(),
                config: config_dir(),
            })
        })
    }

    fn opens_free(&self) -> bool {
        true
    }

    fn launch(
        &self,
        folder: &Folder,
        first: &str,
        pick: Option<&Pick>,
        _free: bool,
    ) -> Option<Launch> {
        let opencode = program()?;
        let id = spawn::new_id();
        let kept: Vec<(&str, PathBuf)> = self
            .env_pass()
            .iter()
            .filter_map(|k| Some((*k, env(k)?.into())))
            .collect();
        let set: Vec<(&str, &Path)> = kept.iter().map(|(k, v)| (*k, v.as_path())).collect();
        *self.opening.lock().unwrap() = Some(Instant::now());
        Some(Launch {
            argv: spawn::opening(
                &set,
                &opencode.to_string_lossy(),
                &id,
                first,
                &folder.path,
                pick,
            ),
            session_id: Some(id),
            said: true,
        })
    }

    fn launch_quiet<'a>(
        &'a self,
        folder: &'a Folder,
        _key: &'a str,
        pick: Option<&'a Pick>,
    ) -> BoxFuture<'a, Result<Quiet, String>> {
        Box::pin(async move {
            let service = spawn::serve().await?;
            let opencode = program().ok_or("opencode isn't on this computer.")?;
            let name = opencode.file_name().unwrap_or_default().to_string_lossy();
            let id = spawn::new_id();
            spawn::note_quiet(&id, true)?;
            if let Err(e) = spawn::create(&service, &id, &folder.path, pick).await {
                let _ = spawn::note_quiet(&id, false);
                return Err(e);
            }
            Ok(Quiet {
                attach: format!("{name} --session {id}"),
                session_id: id,
            })
        })
    }

    fn opens_quietly(&self) -> bool {
        true
    }

    /// Without the service nothing goes on in it.
    fn close<'a>(
        &'a self,
        _folder: &'a Folder,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if let Some(service) = service_of(Some(session_id)) {
                spawn::stop(&service, session_id).await?;
                if spawn::quiet().contains(session_id) {
                    spawn::drop_unused(&service, session_id).await;
                }
            }
            spawn::note_quiet(session_id, false)
        })
    }

    /// Any window can bring the conversation back, `opencode --session <id>`
    /// among them.
    fn end<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), Option<String>>> {
        Box::pin(async move {
            let service = service_of(Some(session_id)).ok_or(None)?;
            spawn::stop(&service, session_id).await?;
            // With no window left it is gone from the list, and one opened
            // on it later counts at once.
            self.called.lock().unwrap().remove(session_id);
            let mut ended = self.ended.lock().unwrap();
            ended.insert(session_id.into(), Utc::now());
            spawn::note_quiet(session_id, false)?;
            Ok(())
        })
    }

    fn closed(&self, session_id: &str) -> Result<Folder, NoResume> {
        program().ok_or_else(no_program)?;
        Ok(Folder {
            path: folder_of(&db_path(), session_id).ok_or_else(no_record)?,
            config: config_dir(),
        })
    }

    fn resume(&self, folder: &Folder, session_id: &str) -> Result<ResumeCommand, NoResume> {
        let opencode = program().ok_or_else(no_program)?;
        // One with a server of its own isn't among `in_windows`.
        let shows = |p: &u32| {
            crate::procs::name(*p).is_some_and(|n| is_opencode(&n))
                && crate::procs::args(*p)
                    .iter()
                    .any(|a| a.strip_prefix("--session=").unwrap_or(a) == session_id)
        };
        if in_windows().iter().any(|id| id == session_id) || crate::procs::pids().iter().any(shows)
        {
            return Err(open_elsewhere());
        }
        let kept: Vec<_> = self.env_pass().iter().map(|k| (*k, env(k))).collect();
        Ok(resuming(&opencode, folder, session_id, &kept))
    }

    fn doing<'a>(
        &'a self,
        _folder: &'a Folder,
        session_id: &'a str,
    ) -> BoxFuture<'a, Option<Doing>> {
        Box::pin(async move {
            // The owner ended it.
            if !spawn::quiet().contains(session_id) {
                return Some(Doing::Gone);
            }
            spawn::doing(&service_of(Some(session_id))?, session_id).await
        })
    }

    fn paste(&self) -> Paste {
        Paste::Numbered(
            " Images the user pasted in this session ([Image N]): put the numbers in images to send them as attachments; N refers to the user's latest message with that number.",
        )
    }

    fn pasted_image(&self, session_id: &str, n: u32) -> Result<PastedImage, String> {
        stored_image(session_id, n).ok_or_else(|| {
            format!("Couldn't find the pasted image [Image {n}] in the session log; ask the user to paste it again, then send.")
        })
    }

    fn find(&self) -> Install {
        let Some(p) = program() else {
            return Install::Missing;
        };
        if p.ends_with("opencode2") {
            return Install::Found(p);
        }
        let said = run(&p, &["--version"]).unwrap_or_default();
        match version(&said) {
            Some((v, _)) if v >= 2 => Install::Found(p),
            _ => Install::Unsupported(format!(
                "opencode {} isn't supported; Imbo works with opencode 2",
                said.trim()
            )),
        }
    }

    fn app(&self) -> Option<&'static str> {
        in_app().filter(|_| command().is_none()).map(|_| "OpenCode")
    }

    fn processes(&self) -> &'static [&'static str] {
        &["opencode", "opencode2", ".opencode"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![(
            config_file(),
            "mcp.servers.imbo (codemode off); \"imbo_*\": \"allow\" in permission".into(),
        )]
    }

    /// opencode picks up config changes by itself.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let server = json!({
            "type": "local",
            "command": [exe().to_string_lossy(), "mcp"],
            "codemode": false,
            "environment": server_env(home, self.id()),
        });
        let by_hand = format!(
            "\"mcp\": {{\"servers\": {{\"imbo\": {server}}}}}, \"permission\": {{\"imbo_*\": \"allow\"}}"
        );
        edit_json(&config_file(), &by_hand, |root| {
            object(object(root, "mcp")?, "servers")?.insert("imbo".into(), server.clone());
            allow(root)
        })?;
        Ok(Connected {
            detail: "MCP server imbo",
            warning: None,
        })
    }

    fn disconnect(&self, _home: &Home, _bin: Option<&Path>) {
        let _ = edit_json(&config_file(), "", |root| {
            if let Some(Value::Object(mcp)) = root.get_mut("mcp") {
                mcp.remove("imbo");
                if let Some(Value::Object(servers)) = mcp.get_mut("servers") {
                    servers.remove("imbo");
                }
                drop_empty(mcp, "servers");
            }
            drop_empty(root, "mcp");
            if let Some(Value::Object(p)) = root.get_mut("permission") {
                p.remove(RULE);
            }
            drop_empty(root, "permission");
            if let Some(Value::Array(rules)) = root.get_mut("permissions") {
                rules.retain(|r| r.get("action").and_then(Value::as_str) != Some(RULE));
            }
            drop_empty(root, "permissions");
            Ok(())
        });
    }
}

impl Opencode {
    /// What `service` has for sessions in `folder`, or where it runs itself.
    async fn offers(
        &self,
        service: &Service,
        folder: Option<&Path>,
    ) -> Result<Vec<ModelOffer>, NoModel> {
        let at = folder.map(|f| percent_encode(&f.to_string_lossy()));
        let at = at.map_or(String::new(), |f| format!("?location%5Bdirectory%5D={f}"));
        service.loaded(&at).await;
        let path = format!("/api/model{at}");
        let list = match service.call("GET", &path, None).await {
            Ok((200, v)) => v,
            // An opencode from before it could.
            Ok((404, _)) => return Err(NoModel("update", None)),
            Ok((status, v)) => return Err(NoModel::other(answered(status, &v))),
            Err(e) => return Err(NoModel::other(e)),
        };
        let makers = service.get(&format!("/api/provider{at}")).await;
        let offers = offered(&list, &makers.unwrap_or_default());
        let names = offers.iter().map(|m| (m.id.clone(), m.name.clone()));
        self.names.lock().unwrap().extend(names);
        Ok(offers)
    }

    /// Keep what the session goes on with. The list is asked once for a model
    /// not seen before; one that isn't on it goes by its ID.
    async fn runs_on(&self, s: &Info) {
        let model = match &s.model {
            Some(m) => Some(m.clone()),
            None => last_used(&s.id).await,
        };
        let Some(mut m) = model else {
            self.models.lock().unwrap().remove(&s.id);
            return;
        };
        let id = m.id.clone().unwrap_or_default();
        let known = |s: &Self| s.names.lock().unwrap().get(&id).cloned();
        if known(self).is_none() {
            if let Some(service) = service_of(Some(&s.id)) {
                let _ = self.offers(&service, s.folder.as_deref()).await;
            }
            let mut names = self.names.lock().unwrap();
            names.entry(id.clone()).or_insert(id.clone());
        }
        m.name = known(self);
        self.models.lock().unwrap().insert(s.id.clone(), m);
    }

    /// A session that did nothing since its service is listened to: only
    /// the service knows since when.
    fn rests(&self, s: &Info) {
        let Some(service) = service_of(Some(&s.id)) else {
            return;
        };
        if let Some(turns) = self.heard.lock().unwrap().get_mut(&service.pid) {
            turns
                .entry(s.id.clone())
                .or_insert_with(|| asks::Turn::idle(s.idle));
        }
    }

    /// A posted message waits in the session's inbox until a turn takes it
    /// into the history. A turn stopped without resuming, or a service
    /// restart before the turn began, leaves it waiting: once the session is
    /// idle it is posted again with the same ID, which adds nothing and only
    /// starts a turn. opencode 2.6 does nothing for an ID it has; there a
    /// waiting message that turns into a steering one starts the turn. Gone
    /// from both means the user took it back.
    async fn recheck(&self, busy: &BTreeSet<String>) {
        let list = std::mem::take(&mut *self.posted.lock().unwrap());
        let mut keep = vec![];
        for mut p in list {
            let sid = p.session_id.clone();
            if p.first.elapsed() > CALLED_TTL || self.ended.lock().unwrap().contains_key(&sid) {
                continue;
            }
            let id = p.body["id"].as_str().unwrap_or_default().to_string();
            match api(
                Some(&sid),
                "GET",
                &format!("/api/session/{sid}/message/{id}"),
                None,
            )
            .await
            {
                Ok((200, _)) => continue,
                Ok((404, _)) => {}
                _ => {
                    keep.push(p);
                    continue;
                }
            }
            match api(
                Some(&sid),
                "GET",
                &format!("/api/session/{sid}/inbox"),
                None,
            )
            .await
            {
                Ok((200, v)) if v.to_string().contains(&id) => {}
                Ok((200 | 404, _)) => continue,
                _ => {
                    keep.push(p);
                    continue;
                }
            }
            if !busy.contains(&sid) && p.last.elapsed() >= KNOCK_AFTER {
                info!(session = %sid, "message still waits in the opencode inbox; posting it again");
                let path = format!("/api/session/{sid}/prompt");
                let _ = api(Some(&sid), "POST", &path, Some(&p.body)).await;
                let path = format!("/api/session/{sid}/inbox/{id}");
                for delivery in ["queue", "steer"] {
                    let body = json!({ "delivery": delivery });
                    let _ = api(Some(&sid), "PATCH", &path, Some(&body)).await;
                }
                p.last = Instant::now();
            }
            keep.push(p);
        }
        self.posted.lock().unwrap().extend(keep);
    }
}

/// Imbo's tools as opencode's permission rules name them.
const RULE: &str = "imbo_*";

/// Let Imbo's tools run without asking: the last matching rule wins, so the
/// rule goes last. opencode 2's `permissions` list is used when the user
/// already has one; opencode 1 can't read that list and shares the file.
fn allow(root: &mut Map<String, Value>) -> Result<(), String> {
    if let Some(Value::Array(rules)) = root.get_mut("permissions") {
        rules.retain(|r| r.get("action").and_then(Value::as_str) != Some(RULE));
        rules.push(json!({ "action": RULE, "resource": "*", "effect": "allow" }));
        return Ok(());
    }
    match root.get_mut("permission") {
        // A single word applies to every tool.
        Some(Value::String(_)) => Ok(()),
        Some(Value::Object(p)) => {
            p.remove(RULE);
            p.insert(RULE.into(), json!("allow"));
            Ok(())
        }
        Some(_) => Err("`permission` isn't an object".into()),
        None => {
            root.insert("permission".into(), json!({ RULE: "allow" }));
            Ok(())
        }
    }
}

/// `opencode2`, or `opencode`, which may be opencode 1; the install script
/// puts both in `~/.opencode/bin`, which may not be on this PATH.
fn command() -> Option<PathBuf> {
    let own = user_home().join(".opencode/bin");
    ["opencode2", "opencode"].iter().find_map(|name| {
        let found = crate::paths::which(name).filter(|p| !is_app(p));
        found.or_else(|| {
            let p = own.join(name);
            p.is_file().then_some(p)
        })
    })
}

/// The command, or the one OpenCode's App brings along.
fn program() -> Option<PathBuf> {
    command().or_else(in_app)
}

fn in_app() -> Option<PathBuf> {
    super::in_app(
        Path::new("/"),
        &user_home(),
        "OpenCode.app/Contents/Resources/opencode-cli",
        "usr/share/opencode/opencode-cli",
    )
}

/// Whether `program` is the App itself. On Linux that is the `opencode` on
/// PATH, with the command it brings along in `share`.
fn is_app(program: &Path) -> bool {
    let near = |up: usize, cli: &str| {
        let dir = program.ancestors().nth(up);
        dir.is_some_and(|d| d.join(cli).is_file())
    };
    near(2, "share/opencode/opencode-cli") || near(2, "Resources/opencode-cli")
}

/// Sessions in the tabs of OpenCode's App while it runs. A window that
/// closes takes its tabs out; an App that quits leaves them for next time,
/// and no `-wal` file unless it was killed.
fn in_the_app() -> Vec<String> {
    let app = |p: &u32| {
        crate::procs::name(*p).is_some_and(|n| n.eq_ignore_ascii_case("opencode"))
            && crate::procs::exe(*p).is_some_and(|e| is_app(&e))
    };
    if !crate::procs::pids().iter().any(app) {
        return vec![];
    }
    let data = match cfg!(target_os = "macos") {
        true => user_home().join("Library/Application Support"),
        false => {
            env("XDG_DATA_HOME").map_or_else(|| user_home().join(".local/share"), PathBuf::from)
        }
    };
    let dirs = std::fs::read_dir(data).into_iter().flatten().flatten();
    dirs.filter(|e| e.file_name().to_string_lossy().starts_with("rune-opencode"))
        .map(|e| e.path().join("opencode.sqlite"))
        .filter(|db| db.with_extension("sqlite-wal").exists())
        .flat_map(|db| tabs_in(&db))
        .collect()
}

/// The sessions in the tabs an App keeps in `db`; those on another computer
/// have another server. Read again only once the App has written to it.
fn tabs_in(db: &Path) -> Vec<String> {
    type Stamp = [Option<(SystemTime, u64)>; 2];
    static READ: Mutex<BTreeMap<PathBuf, (Stamp, Vec<String>)>> = Mutex::new(BTreeMap::new());
    let wal = db.with_extension("sqlite-wal");
    let stamp = || -> Stamp {
        [db, &wal].map(|f| {
            let about = std::fs::metadata(f).ok()?;
            Some((about.modified().ok()?, about.len()))
        })
    };
    let mut read = READ.lock().unwrap();
    let now = stamp();
    let before = read.get(db);
    if let Some((_, tabs)) = before.filter(|(at, _)| *at == now) {
        return tabs.clone();
    }
    // Written to meanwhile, the copy may be of neither state.
    let Some(tabs) = copied_tabs(db, &wal).filter(|_| stamp() == now) else {
        return before.map_or(vec![], |(_, tabs)| tabs.clone());
    };
    read.insert(db.into(), (now, tabs.clone()));
    tabs
}

/// The App lets no other program into its database, so this reads a copy.
fn copied_tabs(db: &Path, wal: &Path) -> Option<Vec<String>> {
    let dir = std::env::temp_dir().join(format!("imbo-tabs-{}", uuid::Uuid::new_v4()));
    crate::paths::private_dir().create(&dir).ok()?;
    let copy = dir.join("db");
    let tabs = || {
        std::fs::copy(db, &copy).ok()?;
        std::fs::copy(wal, dir.join("db-wal")).ok()?;
        let db = open_ro(&copy)?;
        let sql = "SELECT value FROM state WHERE name GLOB 'opencode.window.*' AND key = 'tabs'";
        let mut all = db.prepare(sql).ok()?;
        let rows = all.query_map([], |r| r.get::<_, String>(0)).ok()?;
        rows.collect::<Result<Vec<_>, _>>().ok()
    };
    let tabs = tabs();
    let _ = std::fs::remove_dir_all(&dir);
    let tabs = tabs?.into_iter();
    let ids = tabs
        .filter_map(|t| serde_json::from_str::<Vec<Value>>(&t).ok())
        .flatten()
        .filter(|t| t["server"] == "sidecar")
        .filter_map(|t| t["sessionId"].as_str().map(String::from));
    Some(ids.collect())
}

fn no_program() -> NoResume {
    NoResume::new("program", "opencode isn't on this computer.")
}

/// The command that goes on with a session, which is looked for where the
/// daemon found it: with its `kept` variables, and without those it has not.
fn resuming(
    opencode: &Path,
    folder: &Folder,
    session_id: &str,
    kept: &[(&str, Option<String>)],
) -> ResumeCommand {
    let set: Vec<(&str, &Path)> = kept
        .iter()
        .filter_map(|(k, v)| Some((*k, Path::new(v.as_deref()?))))
        .collect();
    let unset: Vec<&str> = kept
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| *k)
        .collect();
    let argv = [&*opencode.to_string_lossy(), "--session", session_id];
    in_a_window(folder, &set, &unset, &argv)
}

/// The folder a session is in now.
fn folder_of(db: &Path, session_id: &str) -> Option<PathBuf> {
    let sql = "SELECT directory FROM session_v2 WHERE id = ?1";
    let folder: String = open_ro(db)?
        .query_row(sql, [session_id], |r| r.get(0))
        .ok()?;
    Some(asks::place("/", &folder))
}

/// `opencode v2.1.4` → 2 and 1, `1.19.4` → 1 and 19.
fn version(said: &str) -> Option<(u32, u32)> {
    let v = said.trim();
    let v = v.strip_prefix("opencode").unwrap_or(v).trim();
    let v = v.strip_prefix('v').unwrap_or(v);
    let mut parts = v.split('.').map(|n| n.parse().ok());
    Some((parts.next()??, parts.next()??))
}

fn config_dir() -> PathBuf {
    if let Some(d) = env("OPENCODE_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".config"))
        .join("opencode")
}

/// `opencode.jsonc` when it exists (it overrides `opencode.json`, and is
/// the one opencode itself edits), else `opencode.json`.
fn config_file() -> PathBuf {
    let dir = config_dir();
    let jsonc = dir.join("opencode.jsonc");
    if jsonc.exists() {
        jsonc
    } else {
        dir.join("opencode.json")
    }
}

fn state_dir() -> PathBuf {
    env("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".local/state"))
        .join("opencode")
}

fn db_path() -> PathBuf {
    env("OPENCODE_DB").map(PathBuf::from).unwrap_or_else(|| {
        env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home().join(".local/share"))
            .join("opencode/opencode.db")
    })
}

/// The registration of opencode's shared background service.
#[derive(Deserialize)]
struct Service {
    url: String,
    pid: u32,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

impl Service {
    fn auth(&self) -> Option<String> {
        let pair = format!("opencode:{}", self.password.as_ref()?);
        let pair = base64::engine::general_purpose::STANDARD.encode(pair);
        Some(format!("Basic {pair}"))
    }

    /// The body is what its `data` holds.
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), String> {
        let auth = self.auth();
        let answer = crate::net::local_http(&self.url, method, path, auth.as_deref(), body);
        let (status, mut v) = answer.await?;
        let data = v.get_mut("data").map(Value::take);
        Ok((status, data.unwrap_or(v)))
    }

    async fn get(&self, path: &str) -> Option<Value> {
        match self.call("GET", path, None).await {
            Ok((200, v)) => Some(v),
            _ => None,
        }
    }

    /// The first question about a folder starts loading it, and its models are
    /// missing until its plugins are there. opencode's own commands wait for
    /// those too.
    async fn loaded(&self, at: &str) {
        let path = format!("/api/plugin{at}");
        for _ in 0..50 {
            let plugins = self.get(&path).await.unwrap_or_default();
            if plugins.as_array().is_none_or(|p| !p.is_empty()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// The shared services that run, the one of release builds
/// (`service.json`) first; other build channels register as
/// `service-<channel>.json`. A service started with `--standalone` or
/// `opencode serve` in a terminal doesn't register. A killed service leaves
/// its file behind.
fn services() -> Vec<Service> {
    let Ok(dir) = std::fs::read_dir(state_dir()) else {
        return vec![];
    };
    let mut files: Vec<PathBuf> = dir
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("service") && n.ends_with(".json"))
        })
        .collect();
    files.sort_by_key(|p| !p.ends_with("service.json"));
    files
        .iter()
        .filter_map(|p| serde_json::from_str::<Service>(&std::fs::read_to_string(p).ok()?).ok())
        .filter(|s| crate::procs::alive(s.pid))
        .collect()
}

/// The service a session runs on: the one whose process ran its calls,
/// else, or once that is gone, the first. `None` when no service runs, or
/// when the calls came from an opencode process that isn't one.
fn service_of(session_id: Option<&str>) -> Option<Service> {
    let pid = session_id.and_then(|s| OPENCODE.called.lock().unwrap().get(s)?.1);
    let pid = pid.filter(|p| crate::procs::alive(*p));
    let mut all = services().into_iter();
    match pid {
        Some(pid) => all.find(|s| s.pid == pid),
        None => all.next(),
    }
}

/// A call to the API of the service `session_id` runs on. A rejected
/// password is tried once more with the registration read again, in case a
/// newer service replaced the one read.
async fn api(
    session_id: Option<&str>,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let mut why = String::new();
    for _ in 0..2 {
        let Some(s) = service_of(session_id) else {
            return Err("opencode's background service isn't running".into());
        };
        match s.call(method, path, body).await {
            Ok((401, _)) => why = "opencode's service refused the password".into(),
            Ok(answer) => return Ok(answer),
            Err(e) => why = e,
        }
    }
    Err(why)
}

/// What Imbo needs of a session.
struct Info {
    id: String,
    parent: Option<String>,
    title: String,
    archived: bool,
    revert: bool,
    folder: Option<PathBuf>,
    /// When its last turn ended.
    idle: Option<DateTime<Utc>>,
    /// Its name isn't in here.
    model: Option<Model>,
}

/// `None` when the service has no such session.
async fn info(session_id: &str) -> Result<Option<Info>, String> {
    match api(
        Some(session_id),
        "GET",
        &format!("/api/session/{session_id}"),
        None,
    )
    .await?
    {
        (404, _) => Ok(None),
        (200, v) => Ok(Some(Info {
            id: v["id"].as_str().unwrap_or(session_id).to_string(),
            parent: v["parentID"].as_str().map(str::to_string),
            title: v["title"].as_str().unwrap_or_default().to_string(),
            archived: v["time"]["archived"].is_number(),
            revert: !v["revert"].is_null(),
            folder: v["directory"]
                .as_str()
                .or(v["location"]["directory"].as_str())
                .map(PathBuf::from),
            idle: asks::time(&v["time"]["idle"]).or(asks::time(&v["time"]["updated"])),
            model: model_in(&v["model"]),
        })),
        (status, v) => Err(answered(status, &v)),
    }
}

/// What a session that was made without a model goes on with: that of its last
/// answer.
async fn last_used(session_id: &str) -> Option<Model> {
    let path = format!("/api/session/{session_id}/message?type=assistant&limit=1");
    let (_, said) = api(Some(session_id), "GET", &path, None).await.ok()?;
    model_in(&said[0]["model"])
}

/// A session's `model`. Nobody picked how hard it thinks when that says
/// `default`.
fn model_in(v: &Value) -> Option<Model> {
    let variant = v["variant"].as_str().filter(|v| *v != "default");
    Some(Model {
        id: Some(model_id(&v["providerID"], &v["id"])?),
        effort: variant.map(String::from),
        ..Default::default()
    })
}

fn model_id(provider: &Value, id: &Value) -> Option<String> {
    Some(format!("{}/{}", provider.as_str()?, id.as_str()?))
}

/// The models in the service's list that can be used, by its providers'
/// names.
fn offered(models: &Value, providers: &Value) -> Vec<ModelOffer> {
    let all = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let providers = all(providers);
    let group = |m: &Value| {
        let p = providers.iter().find(|p| p["id"] == m["providerID"])?;
        p["name"].as_str().map(String::from)
    };
    let one = |m: &Value| {
        let efforts = all(&m["variants"]);
        let efforts = efforts.iter().filter_map(|v| v["id"].as_str());
        // As in its own list: that is what a model has when nobody picks.
        let efforts = efforts.filter(|v| *v != "default");
        Some(ModelOffer {
            id: model_id(&m["providerID"], &m["id"])?,
            name: m["name"].as_str().unwrap_or_default().into(),
            group: group(m),
            efforts: efforts.map(String::from).collect(),
            ..Default::default()
        })
    };
    let models = all(models);
    let on = models.iter().filter(|m| m["enabled"] != false);
    on.filter_map(one).collect()
}

/// The root session above `session_id`, as the service knows it.
async fn root_info(session_id: &str) -> Result<Option<Info>, String> {
    let mut id = session_id.to_string();
    for _ in 0..8 {
        let Some(s) = info(&id).await? else {
            return Ok(None);
        };
        match &s.parent {
            Some(p) => id = p.clone(),
            None => return Ok(Some(s)),
        }
    }
    Ok(None)
}

/// The root session above `session_id`, from opencode's database; the
/// session itself when the database can't say. Roots never change, so
/// they are kept.
fn root(session_id: &str) -> String {
    static ROOTS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
    if let Some(r) = ROOTS.lock().unwrap().get(session_id) {
        return r.clone();
    }
    let found = (|| {
        let db = open_ro(&db_path())?;
        let mut id = session_id.to_string();
        for _ in 0..8 {
            let parent: Option<String> = db
                .query_row(
                    "SELECT parent_id FROM session_v2 WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )
                .ok()?;
            match parent.filter(|p| !p.is_empty()) {
                Some(p) => id = p,
                None => return Some(id),
            }
        }
        None
    })();
    match found {
        Some(r) => {
            ROOTS.lock().unwrap().insert(session_id.into(), r.clone());
            r
        }
        None => session_id.to_string(),
    }
}

/// Whether a process called `name` is opencode; npm puts the program in
/// place of its script, `opencode.cjs`.
fn is_opencode(name: &str) -> bool {
    matches!(
        name.strip_suffix(".cjs").unwrap_or(name),
        "opencode" | "opencode2"
    )
}

/// Sessions in the TUIs that run: the ones they were opened with, and those
/// in their tabs, which are off in Herdr's terminals. Each build channel
/// keeps its tabs in `<channel>/tui/tabs.json`, grouped by the TUI's working
/// directory (or one `global` group); a closed TUI leaves its tabs behind,
/// so only the groups of running TUIs count. Either may name deleted
/// sessions, or ones not made yet; discovery checks each with the service.
fn in_windows() -> Vec<String> {
    let services: Vec<u32> = services().iter().map(|s| s.pid).collect();
    let windows: Vec<u32> = crate::procs::pids()
        .into_iter()
        .filter(|p| !services.contains(p))
        .filter(|p| crate::procs::name(*p).is_some_and(|n| is_opencode(&n)))
        .collect();
    if windows.is_empty() {
        return vec![];
    }
    let dirs: BTreeSet<String> = windows
        .iter()
        .filter_map(|p| Some(crate::procs::cwd(*p)?.to_string_lossy().into_owned()))
        .collect();
    let args = windows.iter().map(|p| crate::procs::args(*p));
    let mut ids: Vec<String> = args.filter_map(|a| spawn::named(&a)).collect();
    let Ok(channels) = std::fs::read_dir(state_dir()) else {
        return ids;
    };
    for c in channels.flatten() {
        let Ok(text) = std::fs::read_to_string(c.path().join("tui/tabs.json")) else {
            continue;
        };
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        let mut groups: Vec<&Value> = vec![&v["global"]];
        if let Some(by_dir) = v["cwd"].as_object() {
            groups.extend(
                by_dir
                    .iter()
                    .filter(|(d, _)| dirs.contains(*d))
                    .map(|(_, g)| g),
            );
        }
        ids.extend(
            groups
                .into_iter()
                .filter_map(|g| g["tabs"].as_array())
                .flatten()
                .filter_map(|t| t["sessionID"].as_str().map(str::to_string)),
        );
    }
    ids
}

/// The same opencode message ID for every try of the same Imbo message in
/// the same session, so a retry after a lost answer doesn't add it twice.
/// IDs are unique across opencode's database, so a group message for two
/// sessions gets two. opencode's IDs are 12 hex digits of time and 14
/// base-62 characters.
fn message_id(m: &MessageView, session_id: &str) -> String {
    let time = (m.created_at.timestamp_millis().max(0) as u64) * 0x1000 + 1;
    let hash = Sha256::digest(format!("imbo-message-{}-{session_id}", m.id));
    format!("msg_{:012x}{}", time & 0xffff_ffff_ffff, id_tail(&hash))
}

/// The last part of one of opencode's IDs, from 14 of `bytes`.
fn id_tail(bytes: &[u8]) -> String {
    const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let char = |b: &u8| CHARS[*b as usize % 62] as char;
    bytes[..14].iter().map(char).collect()
}

/// Picture `[Image N]` from the user's latest message that has one, read
/// from opencode's database.
fn stored_image(session_id: &str, n: u32) -> Option<PastedImage> {
    let db = open_ro(&db_path())?;
    let mut q = db
        .prepare(
            "SELECT data FROM session_message WHERE session_id = ?1 AND type = 'user' \
             ORDER BY seq DESC LIMIT 200",
        )
        .ok()?;
    let rows = q.query_map([session_id], |r| r.get::<_, String>(0)).ok()?;
    let label = format!("[Image {n}]");
    for data in rows.flatten() {
        let v: Value = serde_json::from_str(&data).unwrap_or_default();
        let Some(file) = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|f| f["mention"]["text"].as_str() == Some(&label))
        else {
            continue;
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(file["data"].as_str()?)
            .ok()?;
        return Some(PastedImage {
            media_type: file["mime"].as_str().unwrap_or("image/png").to_string(),
            bytes,
        });
    }
    None
}

fn answered(status: u16, v: &Value) -> String {
    format!("opencode answered HTTP {status}: {}", short(v))
}

/// The start of an error body, for logs and nack reasons.
fn short(v: &Value) -> String {
    let s = v.to_string();
    s.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_closed_session_goes_on_in_its_folder() {
        let db = std::env::temp_dir().join(format!("imbo-opencode-{}.db", uuid::Uuid::new_v4()));
        assert_eq!(folder_of(&db, "ses_1"), None);
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE session_v2 (id TEXT, directory TEXT);
                 INSERT INTO session_v2 VALUES ('ses_1', '/w/my work''s 项目');",
            )
            .unwrap();
        let path = PathBuf::from("/w/my work's 项目");
        assert_eq!(folder_of(&db, "ses_1").as_ref(), Some(&path));
        assert_eq!(folder_of(&db, "ses_2"), None);
        std::fs::remove_file(&db).unwrap();

        let folder = Folder {
            path,
            config: "/c".into(),
        };
        let kept = [
            ("OPENCODE_DB", Some("/d/my db".into())),
            ("XDG_DATA_HOME", None),
        ];
        let c = resuming(Path::new("/b/opencode2"), &folder, "ses_1", &kept);
        assert_eq!(c.argv, ["/b/opencode2", "--session", "ses_1"]);
        assert_eq!(c.folder, folder.path);
        assert_eq!(c.set, [("OPENCODE_DB".to_string(), "/d/my db".into())]);
        for k in ["OPENCODE_SESSION_ID", "XDG_DATA_HOME"] {
            assert!(c.unset.iter().any(|u| u == k), "{k}");
        }
    }

    #[test]
    fn the_tabs_of_the_app_are_its_open_sessions() {
        let dir = std::env::temp_dir().join(format!("imbo-opencode-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("opencode.sqlite");
        assert!(tabs_in(&db).is_empty());
        let tabs = json!([
            { "type": "session", "server": "sidecar", "sessionId": "ses_1" },
            { "type": "draft", "server": "sidecar", "draftId": "d1" },
            { "type": "session", "server": "https://far.example", "sessionId": "ses_2" },
        ]);
        let made = rusqlite::Connection::open(&db).unwrap();
        // As the App has it: no other program gets in.
        made.execute_batch(
            "PRAGMA locking_mode = EXCLUSIVE; PRAGMA journal_mode = WAL;
             CREATE TABLE state (name TEXT, key TEXT, value TEXT)",
        )
        .unwrap();
        let row = "INSERT INTO state VALUES (?1, ?2, ?3)";
        for (name, key, value) in [
            ("opencode.window.a1.dat", "tabs", tabs.to_string()),
            ("opencode.window.a1.dat", "tabs.recent", tabs.to_string()),
            ("opencode.window.b2.dat", "tabs", "[]".into()),
            ("opencode.settings", "tabs", tabs.to_string()),
        ] {
            made.execute(row, [name, key, &value]).unwrap();
        }
        assert_eq!(tabs_in(&db), ["ses_1"]);
        made.execute(
            "DELETE FROM state WHERE name = 'opencode.window.a1.dat'",
            [],
        )
        .unwrap();
        assert!(tabs_in(&db).is_empty());
        drop(made);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_app_isnt_taken_for_its_command() {
        let root = std::env::temp_dir().join(format!("imbo-opencode-{}", uuid::Uuid::new_v4()));
        let make = |p: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
            p
        };
        let app = make("usr/bin/opencode");
        assert!(!is_app(&app));
        let cli = make("usr/share/opencode/opencode-cli");
        assert!(is_app(&app) && !is_app(&cli));
        let app = make("OpenCode.app/Contents/MacOS/OpenCode");
        make("OpenCode.app/Contents/Resources/opencode-cli");
        assert!(is_app(&app));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn version_reads_both_styles() {
        assert_eq!(version("opencode v2.1.4\n"), Some((2, 1)));
        assert_eq!(version("1.19.4"), Some((1, 19)));
        assert_eq!(version("0.0.0-beta-17236"), Some((0, 0)));
        assert_eq!(version(""), None);
    }

    #[test]
    fn models_go_by_their_provider() {
        let list = json!([
            { "id": "large", "providerID": "lab", "name": "Large", "enabled": true,
              "variants": [{ "id": "default" }, { "id": "high" }, { "id": "low" }] },
            { "id": "meta/llama", "providerID": "router", "name": "Llama", "enabled": true },
            { "id": "off", "providerID": "lab", "name": "Off", "enabled": false },
        ]);
        let list = offered(&list, &json!([{ "id": "lab", "name": "My Lab" }]));
        let ids: Vec<_> = list.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["lab/large", "router/meta/llama"]);
        assert_eq!(list[0].group.as_deref(), Some("My Lab"));
        assert_eq!(list[0].efforts, ["high", "low"]);
        assert_eq!((&list[1].group, list[1].efforts.len()), (&None, 0));

        let on = |variant| {
            let m = json!({ "providerID": "lab", "id": "large", "variant": variant });
            model_in(&m).unwrap()
        };
        assert_eq!(on("high").id.as_deref(), Some("lab/large"));
        assert_eq!(on("high").effort.as_deref(), Some("high"));
        assert_eq!(on("default").effort, None);
        assert_eq!(model_in(&Value::Null), None);
    }

    #[test]
    fn allow_rule_goes_last_in_either_shape() {
        let mut root = serde_json::from_str::<Map<String, Value>>(
            r#"{"permission":{"imbo_*":"allow","bash":"ask"}}"#,
        )
        .unwrap();
        allow(&mut root).unwrap();
        let keys: Vec<&String> = root["permission"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["bash", "imbo_*"]);

        let mut root = serde_json::from_str::<Map<String, Value>>(
            r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}"#,
        )
        .unwrap();
        allow(&mut root).unwrap();
        allow(&mut root).unwrap();
        let rules = root["permissions"].as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1]["action"], "imbo_*");
        assert!(!root.contains_key("permission"));
    }

    #[test]
    fn message_ids_are_stable_and_well_formed() {
        let m: MessageView = serde_json::from_value(json!({
            "id": 42,
            "from": { "account_id": 1, "name": "alice" },
            "conversation": { "kind": "direct", "id": 7 },
            "body": "hi",
            "created_at": "2026-10-26T00:00:00Z",
            "reply_to": "alice"
        }))
        .unwrap();
        let a = message_id(&m, "ses_a");
        assert_eq!(a, message_id(&m, "ses_a"));
        assert_ne!(a, message_id(&m, "ses_b"));
        assert!(a.starts_with("msg_"));
        assert_eq!(a.len(), 4 + 12 + 14);
    }
}
