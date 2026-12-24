//! The tools on this computer, for the desktop App to show and to connect
//! one at a time.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use imbo_proto::frames::ClientFrame;
use imbo_proto::local::{LocalTool, MoreChange, ToolChange, ToolConnected};
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;
use tracing::{info, warn};

use super::D;
use crate::adapters::{self, Adapter, Change, Install, More};
use crate::paths::{Home, tilde};

/// `quick` looks only in the folders known so far.
pub async fn find(d: &D, quick: bool) -> Vec<LocalTool> {
    let (home, open) = (d.home.clone(), known(d));
    let found = spawn_blocking(move || {
        if !quick {
            learn_folders(&home);
        }
        installed(&home, &open)
    });
    found.await.unwrap_or_default()
}

/// Connect `a`. `more` is the person's answer to its [`More`], `None` before
/// they were asked.
pub async fn connect(d: &D, a: &'static dyn Adapter, more: Option<bool>) -> ToolConnected {
    // Some of them change the same file.
    static ONE: Mutex<()> = Mutex::const_new(());
    let _one = ONE.lock().await;
    let (home, open) = (d.home.clone(), known(d));
    let how = spawn_blocking(move || {
        let mut how = connect_one(&home, a, more);
        if let ToolConnected::Connected { reopen, .. } = &mut how {
            *reopen = adapters::windows().get(a.id()) > open.get(a.id());
        }
        how
    })
    .await;
    let how = how.unwrap_or_else(|e| ToolConnected::Failed { why: e.to_string() });
    match &how {
        ToolConnected::Failed { why } => warn!(tool = a.id(), %why, "couldn't connect"),
        ToolConnected::Connected { warning, .. } => {
            info!(tool = a.id(), ?warning, "connected");
            d.send_frame(ClientFrame::Tools {
                tools: super::link::tools(d),
            });
        }
        _ => {}
    }
    how
}

/// How many sessions of each tool Imbo knows to be open.
fn known(d: &D) -> HashMap<String, u32> {
    let mut open = HashMap::new();
    let sessions = d.sessions.lock().unwrap().list();
    for s in sessions.into_iter().filter(|s| s.online) {
        *open.entry(s.tool).or_default() += 1;
    }
    open
}

/// The tools installed here, `open` being the sessions Imbo knows of. All are
/// looked for at once: many are run to tell their version.
fn installed(home: &Home, open: &HashMap<String, u32>) -> Vec<LocalTool> {
    let had = home.tools();
    let windows = adapters::windows();
    let look = |a: &'static dyn Adapter| {
        let unsupported = match a.find() {
            Install::Found(_) => None,
            Install::Missing => return None,
            Install::Unsupported(why) => Some(why),
        };
        // Until it is connected, only some tools say what is open.
        let known = open.get(a.id()).copied().unwrap_or(0);
        let seen = windows.get(a.id()).copied().unwrap_or(0);
        Some(LocalTool {
            tool: a.id().into(),
            name: a.name().into(),
            sessions: known.max(seen),
            connected: had.iter().any(|t| t == a.id()),
            unsupported,
            changes: a.changes().into_iter().map(shown).collect(),
        })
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
fn connect_one(home: &Home, a: &dyn Adapter, more: Option<bool>) -> ToolConnected {
    let bin = match a.find() {
        Install::Found(bin) => bin,
        Install::Missing => return ToolConnected::Missing,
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
    let mut warning = match adapters::connect(home, a, &bin) {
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

/// Keep the folders the person's own terminal finds commands in and this
/// process doesn't: a tool installed after Imbo often comes with one.
fn learn_folders(home: &Home) {
    let env = crate::bundle::login_env().unwrap_or_default();
    let Some((_, login)) = env.into_iter().find(|(k, _)| k == "PATH") else {
        return;
    };
    let known = crate::paths::path();
    let mut known: Vec<PathBuf> = std::env::split_paths(&known).collect();
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.more_path());
    let Ok(mut file) = file else { return };
    for dir in std::env::split_paths(&login) {
        if dir.is_absolute() && dir.is_dir() && !known.contains(&dir) {
            info!(folder = %dir.display(), "looking for tools here too");
            let _ = writeln!(file, "{}", dir.display());
            known.push(dir);
        }
    }
}
