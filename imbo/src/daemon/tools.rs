//! The tools on this computer, for the desktop App to show and to connect
//! one at a time.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use imbo_proto::local::{
    LocalTool, MoreChange, ToolChange, ToolConnected, ToolDisconnected, ToolHome, ToolLeft,
};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use tracing::{info, warn};

use super::D;
use crate::adapters::homes::{self, Homes, Row};
use crate::adapters::{self, Adapter, Change, Install, More};
use crate::paths::{Home, tilde, untilde};

/// The IDs of the sessions of each tool Imbo knows to be open.
type Open = HashMap<String, Vec<String>>;

/// One tool is connected or disconnected at a time: some of them change the
/// same file.
static ONE: Mutex<()> = Mutex::const_new(());

/// Windows that load Imbo by themselves were seen to in 1.7 to 3 s.
const LOADED_WITHIN: Duration = Duration::from_secs(5);

/// `quick` looks only in the folders known so far.
pub async fn find(d: &D, quick: bool) -> Vec<LocalTool> {
    let (home, open) = (d.home.clone(), known(d));
    let found = spawn_blocking(move || {
        let login = match quick {
            true => vec![],
            false => learn_folders(&home),
        };
        installed(&home, &open, &login)
    });
    found.await.unwrap_or_default()
}

/// Connect `a`, in the folder `at` of its. `more` is the person's answer to
/// its [`More`], `None` before they were asked.
pub async fn connect(
    d: &D,
    a: &'static dyn Adapter,
    at: Option<String>,
    more: Option<bool>,
) -> ToolConnected {
    let _one = ONE.lock().await;
    let (home, me) = (d.home.clone(), d.clone());
    let how = spawn_blocking(move || {
        let dirs = match (a.homes(), at) {
            (Some(h), Some(at)) => {
                let dir = untilde(&at);
                match row_of(h, &dir) {
                    Some(row) => row.dirs(),
                    None if h.is_one(&dir) => vec![dir],
                    None => {
                        return ToolConnected::Failed {
                            why: format!("{at} has no settings of {}", a.name()),
                        };
                    }
                }
            }
            _ => vec![],
        };
        let mut how = connect_one(&home, a, &dirs, more);
        if let ToolConnected::Connected { reopen, .. } = &mut how {
            homes::chose(&home, a.id());
            let still = || unseen(a, dirs.first(), known(&me).get(a.id()));
            let end = Instant::now() + LOADED_WITHIN;
            *reopen = still();
            while *reopen && a.loads_itself() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(200));
                *reopen = still();
            }
        }
        how
    })
    .await;
    let how = how.unwrap_or_else(|e| ToolConnected::Failed { why: e.to_string() });
    match &how {
        ToolConnected::Failed { why } => warn!(tool = a.id(), %why, "couldn't connect"),
        ToolConnected::Connected { warning, .. } => {
            info!(tool = a.id(), ?warning, "connected");
            tell(d);
        }
        _ => {}
    }
    how
}

/// Take Imbo out of `a`: of the folders `at` of its, or of all there are.
pub async fn disconnect(
    d: &D,
    a: &'static dyn Adapter,
    at: Option<Vec<String>>,
) -> ToolDisconnected {
    let _one = ONE.lock().await;
    let home = d.home.clone();
    let how = spawn_blocking(move || {
        let bin = match a.find() {
            Install::Found(bin) => Some(bin),
            _ => None,
        };
        let Some(h) = a.homes() else {
            a.disconnect(&home, bin.as_deref());
            let left = a.left(&home);
            if left.is_empty() {
                homes::cut(&home, a, &[], true);
                home.remove_tool(a.id());
            }
            return ToolDisconnected {
                connected: !left.is_empty(),
                left: left.into_iter().map(|c| still(c, None)).collect(),
            };
        };
        let mut rows = homes::find(h, &[]);
        if let Some(at) = at {
            let files = at.iter().map(|at| homes::settings_of(h, &untilde(at)));
            let files: Vec<PathBuf> = files.collect();
            rows.retain(|row| files.contains(&homes::settings_of(h, &row.dir)));
            let dirs: Vec<PathBuf> = rows.iter().flat_map(Row::dirs).collect();
            h.disconnect_in(&home, bin.as_deref(), &dirs);
        } else {
            a.disconnect(&home, bin.as_deref());
        }
        for row in rows.iter().filter(|row| !h.has_imbo(&home, &row.dir)) {
            homes::cut(&home, a, &row.dirs(), true);
        }
        let mut left = vec![];
        for change in a.left(&home) {
            let file = crate::paths::canonical(&change.0).unwrap_or_default();
            let row = rows.iter().find(|r| homes::settings_of(h, &r.dir) == file);
            left.extend(row.map(|row| still(change, Some(tilde(&row.dir)))));
        }
        let all = homes::find(h, &[]);
        let connected = all.iter().any(|row| h.has_imbo(&home, &row.dir));
        if !connected {
            home.remove_tool(a.id());
        }
        homes::chose(&home, a.id());
        ToolDisconnected { connected, left }
    })
    .await
    .unwrap_or_default();
    d.sessions.lock().unwrap().cut_off(a.id());
    d.flush_presence();
    match how.left.is_empty() {
        true => info!(tool = a.id(), still = how.connected, "disconnected"),
        false => warn!(tool = a.id(), left = ?how.left, "couldn't disconnect all of it"),
    }
    if !how.connected {
        tell(d);
    }
    how
}

/// Tell the server which tools are connected now, and which can be opened from
/// elsewhere. Offline, the next hello says it.
pub(super) fn tell(d: &D) {
    d.send_frame(super::link::offers(d));
}

fn still((path, what): Change, home: Option<String>) -> ToolLeft {
    let why = homes::trouble(&path).filter(|_| path.is_file());
    ToolLeft {
        home,
        path: tilde(&path),
        what,
        why: why.unwrap_or_else(|| format!("Couldn't edit {} (it can't be deleted)", tilde(&path))),
    }
}

/// The folder the person says `a` keeps its settings in, as it's listed.
pub async fn check_home(d: &D, a: &'static dyn Adapter, path: String) -> Option<ToolHome> {
    let (home, open) = (d.home.clone(), known(d));
    let row = spawn_blocking(move || {
        let (h, dir) = (a.homes()?, untilde(&path));
        let row = row_of(h, &dir).or_else(|| {
            h.is_one(&dir).then(|| Row {
                dir: dir.clone(),
                same: vec![],
            })
        })?;
        let ids = open.get(a.id()).map_or(&[][..], Vec::as_slice);
        let open = sessions_in(h, &adapters::windows(), a, ids);
        homes::listed(&home, a, h, &[row], &open, false).pop()
    });
    row.await.ok().flatten()
}

/// The one of the tool's folders that `dir` is, by whatever path.
fn row_of(h: &dyn Homes, dir: &std::path::Path) -> Option<Row> {
    let file = homes::settings_of(h, dir);
    homes::find(h, &[])
        .into_iter()
        .find(|row| row.dir == dir || homes::settings_of(h, &row.dir) == file)
}

/// Windows of `a` are open, in its folder `dir` when it has several, that
/// Imbo doesn't know: `known` are the sessions it does.
fn unseen(a: &dyn Adapter, dir: Option<&PathBuf>, known: Option<&Vec<String>>) -> bool {
    let known = known.map_or(&[][..], Vec::as_slice);
    let windows = pids(&adapters::windows(), a);
    match a.homes().zip(dir) {
        Some((h, dir)) => {
            let file = homes::settings_of(h, dir);
            homes::windows(h, &windows).get(&file) > homes::known_open(h, known).get(&file)
        }
        None => windows.len() > known.len(),
    }
}

fn pids(windows: &[(&'static str, u32)], a: &dyn Adapter) -> Vec<u32> {
    let of = windows.iter().filter(|(tool, _)| *tool == a.id());
    of.map(|(_, pid)| *pid).collect()
}

/// How many sessions are open by settings file. Until Imbo is connected only
/// some tools say what is open, so windows in terminals count too.
fn sessions_in(
    h: &dyn Homes,
    windows: &[(&'static str, u32)],
    a: &dyn Adapter,
    known: &[String],
) -> HashMap<PathBuf, u32> {
    let mut open = homes::known_open(h, known);
    for (file, n) in homes::windows(h, &pids(windows, a)) {
        let had = open.entry(file).or_default();
        *had = n.max(*had);
    }
    open
}

fn known(d: &D) -> Open {
    let mut open = Open::new();
    let sessions = d.sessions.lock().unwrap().list();
    for s in sessions.into_iter().filter(|s| s.online) {
        open.entry(s.tool).or_default().push(s.session_id);
    }
    open
}

/// The tools installed here, `open` being the sessions Imbo knows of and
/// `login` the environment of the person's own terminal. All are looked for
/// at once: many are run to tell their version.
fn installed(home: &Home, open: &Open, login: &[(String, String)]) -> Vec<LocalTool> {
    let had = home.tools();
    let windows = adapters::windows();
    let look = |a: &'static dyn Adapter| {
        let (mut name, mut unsupported, mut needs_cli) = (a.listed(), None, None);
        match a.find() {
            Install::Found(_) => {}
            Install::Missing => return None,
            Install::Unsupported(why) => unsupported = Some(why),
            Install::NeedsCli { app, cli } => (name, needs_cli) = (app, Some(cli.into())),
        }
        let app = a.app().or(needs_cli.as_ref().map(|_| name));
        let had = had.iter().any(|t| t == a.id());
        let known = open.get(a.id()).map_or(&[][..], Vec::as_slice);
        let mut tool = LocalTool {
            tool: a.id().into(),
            name: name.into(),
            // Until it is connected, only some tools say what is open.
            sessions: known.len().max(pids(&windows, a).len()) as u32,
            connected: had,
            unsupported,
            changes: a.changes().into_iter().map(shown).collect(),
            app_only: app.is_some(),
            app: app.map(Into::into),
            needs_cli,
            replaces: (a.id() == imbo_proto::TOOL_GROK)
                .then(adapters::grok::took_over)
                .flatten()
                .map(|_| imbo_proto::TOOL_CURSOR.into()),
            homes: vec![],
        };
        if let Some(h) = a.homes() {
            let rows = homes::find(h, login);
            let open = sessions_in(h, &windows, a, known);
            tool.homes = homes::listed(home, a, h, &rows, &open, had);
            tool.connected = had && tool.homes.iter().any(|x| x.connected);
            tool.sessions = tool
                .sessions
                .max(tool.homes.iter().map(|x| x.sessions).sum());
            let changes = h.changes_in(&rows[0].dir);
            tool.changes = changes.into_iter().map(shown).collect();
        }
        Some(tool)
    };
    std::thread::scope(|s| {
        let all: Vec<_> = adapters::all()
            .iter()
            .map(|a| s.spawn(|| look(*a)))
            .collect();
        all.into_iter()
            .filter_map(|t| t.join().ok().flatten())
            .collect()
    })
}

/// A tool that can do without its [`More`] is connected first and asked
/// about after.
fn connect_one(
    home: &Home,
    a: &dyn Adapter,
    dirs: &[PathBuf],
    more: Option<bool>,
) -> ToolConnected {
    let bin = match a.find() {
        Install::Found(bin) => bin,
        Install::Missing | Install::NeedsCli { .. } => return ToolConnected::Missing,
        Install::Unsupported(why) => return ToolConnected::Unsupported { why },
    };
    let ask = a.more(home);
    if let Some(m) = ask.as_ref().filter(|m| !m.optional) {
        match more {
            None => return ToolConnected::Asks { more: told(m) },
            Some(false) => return ToolConnected::Skipped,
            Some(true) => {}
        }
    }
    let mut warning = match adapters::connect(home, a, &bin, dirs) {
        Ok(done) => done.warning,
        Err(why) => return ToolConnected::Failed { why },
    };
    home.add_tool(a.id());
    let ask = ask.filter(|m| m.optional);
    if ask.is_some()
        && more == Some(true)
        && let Err(e) = a.set_more(home)
    {
        warning = Some(e);
    }
    ToolConnected::Connected {
        warning,
        more: ask.filter(|_| more.is_none()).as_ref().map(told),
        reopen: false,
        restart: a.restart(dirs).map(String::from),
        allow_in: a.allow_in(),
    }
}

fn told(m: &More) -> MoreChange {
    let ToolChange { path, what } = shown(m.change.clone());
    MoreChange {
        path,
        line: what,
        optional: m.optional,
    }
}

fn shown((path, what): Change) -> ToolChange {
    ToolChange {
        path: tilde(&path),
        what,
    }
}

/// Keep the folders the person's own terminal finds commands in, in its
/// order: a tool installed after Imbo often comes with one, before that of
/// the copy it replaces. What that terminal has of the variables tools go by.
fn learn_folders(home: &Home) -> Vec<(String, String)> {
    let env = crate::bundle::login_env().unwrap_or_default();
    let Some((_, login)) = env.iter().find(|(k, _)| k == "PATH") else {
        return env;
    };
    let known = crate::paths::path();
    let known: Vec<PathBuf> = std::env::split_paths(&known).collect();
    let kept = std::fs::read_to_string(home.login_path()).unwrap_or_default();
    let mut dirs: Vec<PathBuf> = vec![];
    // Those it no longer names go last.
    for dir in std::env::split_paths(login).chain(kept.lines().map(PathBuf::from)) {
        if dir.is_absolute() && dir.is_dir() && !dirs.contains(&dir) {
            if !known.contains(&dir) {
                info!(folder = %dir.display(), "looking for tools here too");
            }
            dirs.push(dir);
        }
    }
    let text: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
    if text != kept
        && let Err(e) = crate::paths::write_private(&home.login_path(), text.as_bytes())
    {
        warn!(error = %e, "can't note the folders of the login shell");
    }
    env
}
