//! Which agent sessions are open on this computer.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use imbo_proto::api::{Activity, Controls, Model, Project};
use imbo_proto::frames::{ActivityItem, ControlsItem, ModelItem, PresenceItem};
use imbo_proto::local::LocalSession;
use imbo_proto::text::{clean_title, short_id};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::adapters::{self, Found, Registration};

pub type Key = (String, String);

#[derive(Debug, Clone)]
pub struct Entry {
    pub tool: String,
    pub session_id: String,
    pub title: String,
    pub online: bool,
    /// Pinned by API-LOCAL-007 with no live tool behind it.
    pub fake: bool,
    /// The folder it was opened in, and what the server is told of it.
    folder: Option<PathBuf>,
    project: Option<Project>,
    /// The try it was opened for from the App (FLOW-SPAWN).
    spawn: Option<Uuid>,
    /// It has a program's job.
    pub for_job: bool,
}

impl Entry {
    /// How messages reach this session right now.
    pub fn channel(&self) -> &'static str {
        match adapters::get(&self.tool) {
            Some(a) if !self.fake => a.channel(&self.session_id),
            _ => "none",
        }
    }

    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    fn presence(&self) -> PresenceItem {
        PresenceItem {
            tool: self.tool.clone(),
            session_id: self.session_id.clone(),
            title: clean_title(&self.title, &self.session_id),
            online: self.online,
            project: self.project.clone(),
            spawn_id: self.spawn,
            for_job: self.for_job,
        }
    }
}

/// The folder's name, and a number that only this computer can work out
/// from its path; none for the home directory and above it.
pub fn project(key: &str, folder: &Path) -> Option<Project> {
    let folder = adapters::openable(folder)?;
    let number = Sha256::new()
        .chain_update(key)
        .chain_update(folder.as_os_str().as_encoded_bytes())
        .finalize();
    Some(Project {
        key: hex::encode(&number[..16]),
        name: folder.file_name()?.to_string_lossy().into_owned(),
    })
}

/// What the server was last told of a session.
#[derive(PartialEq)]
struct Told {
    title: String,
    online: bool,
    project: Option<Project>,
}

impl From<&PresenceItem> for Told {
    fn from(p: &PresenceItem) -> Self {
        Told {
            title: p.title.clone(),
            online: p.online,
            project: p.project.clone(),
        }
    }
}

#[derive(Default)]
pub struct Sessions {
    pub map: HashMap<Key, Entry>,
    reported: HashMap<Key, Told>,
    /// What the server was last told they are at.
    at: HashMap<Key, Activity>,
    /// And run on.
    models: HashMap<Key, Model>,
    /// And let their owner do from elsewhere.
    controls: HashMap<Key, Controls>,
    /// [`crate::paths::Home::folders_key`].
    key: String,
    /// Folders made for one session each, which are nobody's project.
    pub loose: BTreeSet<PathBuf>,
}

impl Sessions {
    pub fn new(key: String, loose: BTreeSet<PathBuf>) -> Self {
        Sessions {
            key,
            loose,
            ..Default::default()
        }
    }

    fn project(&self, folder: Option<&Path>) -> Option<Project> {
        let folder = folder.filter(|f| !self.loose.contains(*f))?;
        project(&self.key, folder)
    }

    /// Sessions of `tool` that came up in `folder` and aren't in `before`:
    /// one of them is being opened for a try. Those opened for another are
    /// known.
    pub fn new_in(&self, tool: &str, folder: &Path, before: &HashSet<String>) -> Vec<Key> {
        let new = self.map.values().filter(|e| {
            e.tool == tool
                && !before.contains(&e.session_id)
                && e.spawn.is_none()
                && e.folder.as_deref().is_none_or(|f| f == folder)
        });
        new.map(|e| (e.tool.clone(), e.session_id.clone()))
            .collect()
    }

    pub fn ids_of(&self, tool: &str) -> HashSet<String> {
        let mine = self.map.values().filter(|e| e.tool == tool);
        mine.map(|e| e.session_id.clone()).collect()
    }

    /// Until the tool names it, it goes by `name`.
    pub fn opened_for(&mut self, key: &Key, spawn: Uuid, name: String) {
        if let Some(e) = self.map.get_mut(key) {
            e.spawn = Some(spawn);
            if e.title.is_empty() {
                e.title = name;
            }
        }
    }

    pub fn have_jobs(&mut self, keys: &[Key]) {
        for k in keys {
            if let Some(e) = self.map.get_mut(k) {
                e.for_job = true;
            }
        }
    }

    /// The folders sessions are in, but for the loose ones.
    pub fn folders(&self) -> Vec<PathBuf> {
        let folders = self.map.values().filter_map(|e| e.folder.clone());
        folders.filter(|f| !self.loose.contains(f)).collect()
    }

    pub fn get(&self, key: &Key) -> Option<&Entry> {
        self.map.get(key)
    }

    /// What an adapter found, kept as a real session; an empty title or no
    /// folder keeps the one already known.
    fn put(&mut self, tool: &str, mut f: Found) {
        f.online = f.online && !adapters::homes::is_cut(tool, &f.session_id);
        let project = self.project(f.folder.as_deref());
        let key = (tool.to_string(), f.session_id.clone());
        let e = self.map.entry(key).or_insert_with(|| Entry {
            tool: tool.into(),
            session_id: f.session_id,
            title: String::new(),
            online: f.online,
            fake: false,
            folder: None,
            project: None,
            spawn: None,
            for_job: false,
        });
        e.fake = false;
        e.online = f.online;
        if !f.title.is_empty() {
            e.title = f.title;
        }
        if f.folder.is_some() && f.folder != e.folder {
            e.project = project;
            e.folder = f.folder;
        }
    }

    /// API-LOCAL-001. `false` when the tool has no adapter.
    pub fn register(&mut self, tool: &str, r: Registration) -> bool {
        let Some(a) = adapters::get(tool) else {
            return false;
        };
        if let Some(f) = a.register(r) {
            self.put(tool, f);
        }
        true
    }

    /// A session that called us but isn't known (CLI inside a session, or a
    /// Codex session outside the shared app-server). Returns whether it is
    /// online now.
    pub fn adopt(&mut self, tool: &str, session_id: &str) -> bool {
        let key = (tool.to_string(), session_id.to_string());
        if let Some(e) = self.map.get(&key).filter(|e| e.fake) {
            return e.online;
        }
        let Some(f) = adapters::get(tool).and_then(|a| a.adopt(session_id)) else {
            return self.map.get(&key).is_some_and(|e| e.online);
        };
        self.put(tool, f);
        self.map.get(&key).is_some_and(|e| e.online)
    }

    /// Those of `tool` that the person disconnected are offline from now on.
    pub fn cut_off(&mut self, tool: &str) {
        let mine = self.map.values_mut();
        for e in mine.filter(|e| e.tool == tool && !e.fake && e.online) {
            e.online = !adapters::homes::is_cut(tool, &e.session_id);
        }
    }

    pub fn set_fake(
        &mut self,
        tool: &str,
        session_id: &str,
        title: &str,
        folder: Option<PathBuf>,
        remove: bool,
    ) {
        let key = (tool.to_string(), session_id.to_string());
        if remove {
            if let Some(e) = self.map.get_mut(&key) {
                e.online = false;
            }
            return;
        }
        let project = self.project(folder.as_deref());
        self.map.insert(
            key,
            Entry {
                tool: tool.into(),
                session_id: session_id.into(),
                title: title.into(),
                online: true,
                fake: true,
                project,
                folder,
                spawn: None,
                for_job: false,
            },
        );
    }

    /// A tool's discovery result: its sessions not in `found` are closed.
    pub fn apply(&mut self, tool: &str, found: Vec<Found>) {
        for e in self.map.values_mut() {
            if e.tool == tool && !e.fake {
                e.online = false;
            }
        }
        for f in found {
            let key = (tool.to_string(), f.session_id.clone());
            if !self.map.get(&key).is_some_and(|e| e.fake) {
                self.put(tool, f);
            }
        }
    }

    /// Everything online but `hidden`, for `hello`. Marks it all as reported.
    pub fn hello(&mut self, hidden: &[Key]) -> Vec<PresenceItem> {
        self.reported.clear();
        self.at.clear();
        self.models.clear();
        self.controls.clear();
        let mut items = vec![];
        for (k, e) in &self.map {
            if e.online && !is_one(hidden, k) {
                let p = e.presence();
                self.reported.insert(k.clone(), Told::from(&p));
                items.push(p);
            }
        }
        items
    }

    /// Changes since the last report, but for `hidden`. Offline entries that
    /// were reported are dropped from the map once their offline state is
    /// sent.
    pub fn changes(&mut self, hidden: &[Key]) -> Vec<PresenceItem> {
        let mut items = vec![];
        for (k, e) in &self.map {
            if is_one(hidden, k) {
                continue;
            }
            let p = e.presence();
            let before = self.reported.get(k);
            let changed = match before {
                None => e.online,
                Some(told) => told.online != e.online || (e.online && *told != Told::from(&p)),
            };
            if changed {
                items.push(p);
            }
        }
        for p in &items {
            let key = (p.tool.clone(), p.session_id.clone());
            if !p.online {
                self.at.remove(&key);
                self.models.remove(&key);
                self.controls.remove(&key);
            }
            self.reported.insert(key, Told::from(p));
        }
        let stale: Vec<Key> = self
            .map
            .iter()
            .filter(|(k, e)| !e.online && self.reported.get(*k).is_none_or(|told| !told.online))
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            self.map.remove(&k);
            self.reported.remove(&k);
        }
        items
    }

    /// Sessions the server knows to be open.
    pub fn told(&self) -> Vec<Key> {
        let open = self.reported.iter().filter(|(_, told)| told.online);
        open.map(|(k, _)| k.clone()).collect()
    }

    /// Those of `now` that are at something else than the server was told.
    /// Marks it all as told.
    pub fn at_now(&mut self, now: Vec<ActivityItem>) -> Vec<ActivityItem> {
        let mut items = vec![];
        for i in now {
            let key = (i.tool.clone(), i.session_id.clone());
            // It may have closed since.
            if !self.reported.get(&key).is_some_and(|told| told.online) {
                continue;
            }
            let at = self.at.entry(key).or_default();
            if *at != i.activity {
                *at = i.activity.clone();
                items.push(i);
            }
        }
        items
    }

    /// The same for what they run on.
    pub fn models_now(&mut self, now: Vec<ModelItem>) -> Vec<ModelItem> {
        let mut items = vec![];
        for i in now {
            let key = (i.tool.clone(), i.session_id.clone());
            if !self.reported.get(&key).is_some_and(|told| told.online)
                || self.models.get(&key) == i.model.as_ref()
            {
                continue;
            }
            match &i.model {
                Some(m) => self.models.insert(key, m.clone()),
                None => self.models.remove(&key),
            };
            items.push(i);
        }
        items
    }

    /// And for what their owner can do to them.
    pub fn controls_now(&mut self, now: Vec<ControlsItem>) -> Vec<ControlsItem> {
        let mut items = vec![];
        for i in now {
            let key = (i.tool.clone(), i.session_id.clone());
            if !self.reported.get(&key).is_some_and(|told| told.online) {
                continue;
            }
            let was = self.controls.entry(key).or_default();
            if *was != i.controls {
                *was = i.controls.clone();
                items.push(i);
            }
        }
        items
    }

    pub fn list(&self) -> Vec<LocalSession> {
        let mut v: Vec<LocalSession> = self
            .map
            .values()
            .map(|e| LocalSession {
                tool: e.tool.clone(),
                session_id: e.session_id.clone(),
                short_id: short_id(&e.session_id),
                title: clean_title(&e.title, &e.session_id),
                online: e.online,
                channel: e.channel().into(),
            })
            .collect();
        v.sort_by(|a, b| (b.online, &a.tool, &a.title).cmp(&(a.online, &b.tool, &b.title)));
        v
    }
}

/// Whether `k` is one of `keys`; a session just opened may be known only by
/// the start of its ID.
fn is_one(keys: &[Key], k: &Key) -> bool {
    keys.iter()
        .any(|(tool, start)| *tool == k.0 && k.1.starts_with(start.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(id: &str, title: &str) -> Found {
        Found {
            session_id: id.into(),
            title: title.into(),
            online: true,
            folder: None,
        }
    }

    #[test]
    fn what_a_session_is_at_is_told_once() {
        let mut s = Sessions::default();
        let key = ("claude-code".to_string(), "a".to_string());
        let at = |state: Option<&str>| {
            vec![ActivityItem {
                tool: key.0.clone(),
                session_id: key.1.clone(),
                activity: Activity {
                    state: state.map(String::from),
                    ..Default::default()
                },
            }]
        };
        s.put(&key.0, found("a", "t"));
        // The server doesn't know it yet.
        assert!(s.told().is_empty() && s.at_now(at(Some("busy"))).is_empty());
        s.changes(&[]);
        assert_eq!(s.told(), std::slice::from_ref(&key));
        assert!(s.at_now(at(None)).is_empty());
        assert_eq!(s.at_now(at(Some("busy"))).len(), 1);
        assert!(s.at_now(at(Some("busy"))).is_empty());
        assert_eq!(s.at_now(at(None)).len(), 1);
        s.at_now(at(Some("busy")));
        // A new connection hears it again, and so does a session that comes back.
        s.hello(&[]);
        assert_eq!(s.at_now(at(Some("busy"))).len(), 1);
        s.map.get_mut(&key).unwrap().online = false;
        s.changes(&[]);
        assert!(s.at_now(at(Some("busy"))).is_empty());
        s.put(&key.0, found("a", "t"));
        s.changes(&[]);
        assert_eq!(s.at_now(at(Some("busy"))).len(), 1);
    }

    #[test]
    fn what_a_session_runs_on_is_told_once() {
        let mut s = Sessions::default();
        let on = |id: Option<&str>| {
            vec![ModelItem {
                tool: "codex".into(),
                session_id: "a".into(),
                model: id.map(|id| Model {
                    id: Some(id.into()),
                    ..Default::default()
                }),
            }]
        };
        s.apply("codex", vec![found("a", "t")]);
        assert!(s.models_now(on(Some("x"))).is_empty());
        s.changes(&[]);
        assert!(s.models_now(on(None)).is_empty());
        assert_eq!(s.models_now(on(Some("x"))), on(Some("x")));
        assert!(s.models_now(on(Some("x"))).is_empty());
        assert_eq!(s.models_now(on(None)), on(None));
        s.models_now(on(Some("x")));
        // Again after a new connection, and when it comes back.
        s.hello(&[]);
        assert_eq!(s.models_now(on(Some("x"))).len(), 1);
        s.apply("codex", vec![]);
        s.changes(&[]);
        s.apply("codex", vec![found("a", "t")]);
        s.changes(&[]);
        assert_eq!(s.models_now(on(Some("x"))).len(), 1);
    }

    #[test]
    fn a_project_is_told_by_name_and_number_not_by_path() {
        let dir = std::env::temp_dir().join(format!("imbo-project-{}", std::process::id()));
        let app = dir.join("my-app");
        std::fs::create_dir_all(&app).unwrap();
        let here = project("k1", &app).unwrap();
        assert_eq!(here.name, "my-app");
        assert_eq!(project("k1", &app), Some(here.clone()));
        assert_ne!(project("k2", &app).unwrap().key, here.key);
        assert_eq!(project("k1", &crate::paths::user_home()), None);
        assert_eq!(project("k1", Path::new("/")), None);

        // Told again once it is known, and kept when a call doesn't say.
        let mut s = Sessions::new("k1".into(), BTreeSet::new());
        s.apply("codex", vec![found("a", "Alpha")]);
        assert_eq!(s.changes(&[])[0].project, None);
        s.apply(
            "codex",
            vec![Found {
                folder: Some(app.clone()),
                ..found("a", "Alpha")
            }],
        );
        assert_eq!(s.changes(&[])[0].project, Some(here));
        s.apply("codex", vec![found("a", "Alpha")]);
        assert!(s.changes(&[]).is_empty());

        // One made for a session alone is no project.
        s.loose.insert(app.clone());
        let b = Found {
            folder: Some(app),
            ..found("b", "Beta")
        };
        s.apply("codex", vec![b]);
        let told = s.changes(&[]);
        assert!(
            told.iter()
                .any(|p| p.session_id == "b" && p.project.is_none())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn discovery_closes_missing_sessions_and_leaves_pinned_ones() {
        let key = |id: &str| ("codex".to_string(), id.to_string());
        let mut s = Sessions::default();
        s.set_fake("codex", "pin", "pinned", None, false);
        s.apply("codex", vec![found("a", "Alpha"), found("b", "Beta")]);
        assert_eq!(s.changes(&[]).len(), 3);

        s.apply("codex", vec![found("a", "")]);
        let a = s.get(&key("a")).unwrap();
        assert_eq!((a.title.as_str(), a.online), ("Alpha", true));
        assert!(s.get(&key("pin")).unwrap().online);
        assert_eq!(s.get(&key("pin")).unwrap().channel(), "none");
        let gone = s.changes(&[]);
        assert_eq!(gone.len(), 1);
        assert_eq!((gone[0].session_id.as_str(), gone[0].online), ("b", false));
        assert!(s.get(&key("b")).is_none());
    }

    #[test]
    fn of_two_opened_at_once_the_one_that_is_known_is_reported() {
        let (mut s, before) = (Sessions::default(), HashSet::new());
        s.apply("codex", vec![found("a", ""), found("b", "")]);
        let there = Path::new("/work");
        assert_eq!(s.new_in("codex", there, &before).len(), 2);
        let a = ("codex".to_string(), "a".to_string());
        s.opened_for(&a, Uuid::nil(), "Fix the login page".into());
        let hidden = s.new_in("codex", there, &before);
        assert_eq!(hidden, [("codex".to_string(), "b".to_string())]);
        assert_eq!(s.changes(&hidden)[0].session_id, "a");
    }

    #[test]
    fn one_opened_from_the_app_goes_by_its_first_words_until_it_has_a_name() {
        let mut s = Sessions::default();
        let a = ("codex".to_string(), "a".to_string());
        s.apply("codex", vec![found("a", "")]);
        s.opened_for(&a, Uuid::nil(), "Fix the login page".into());
        assert_eq!(s.changes(&[])[0].title, "Fix the login page");
        s.apply("codex", vec![found("a", "")]);
        assert!(s.changes(&[]).is_empty());
        s.apply("codex", vec![found("a", "Login page")]);
        assert_eq!(s.changes(&[])[0].title, "Login page");
        s.opened_for(&a, Uuid::nil(), "Fix the login page".into());
        assert!(s.changes(&[]).is_empty());
    }

    #[test]
    fn a_session_whose_job_has_not_begun_is_not_reported() {
        let hidden = [("codex".to_string(), "new-".to_string())];
        let mut s = Sessions::default();
        s.apply("codex", vec![found("a", "Alpha"), found("new-1", "Job")]);
        assert_eq!(s.hello(&hidden).len(), 1);
        assert!(s.changes(&hidden).is_empty());
        let begun = s.changes(&[]);
        assert_eq!(begun.len(), 1);
        assert_eq!(begun[0].session_id, "new-1");
    }
}
