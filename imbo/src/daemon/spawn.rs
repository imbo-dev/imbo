//! FLOW-SPAWN on the computer: the account's owner opens a new session here
//! from the App or the web. Off until `imbo spawn on`; the switch is kept on
//! this computer, so nothing the server sends can turn it on. It also decides
//! whether closed Codex sessions open again (FLOW-WAKE).

use std::io::Write;
use std::time::Duration;

use imbo_proto::api::SpawnTool;
use imbo_proto::frames::ClientFrame;
use tracing::{info, warn};
use uuid::Uuid;

use super::D;
use crate::adapters::{self, Adapter, Folder};
use crate::hc;
use crate::paths::Home;

pub const OFF: &str = "Opening sessions is off on this computer.";
/// A new session has this long to come online.
const ONLINE_WITHIN: Duration = Duration::from_secs(45);
/// Folders offered per tool, the latest used first.
const MAX_FOLDERS: usize = 50;

/// Whether the owner of the account signed in here turned it on.
pub fn allowed(home: &Home) -> bool {
    home.credentials()
        .is_some_and(|c| home.config().spawn_for == Some(c.account_id))
}

/// What the App and the web may ask this computer to open; empty while it
/// is off.
pub fn offer(home: &Home) -> Vec<SpawnTool> {
    if !allowed(home) {
        return vec![];
    }
    adapters::all()
        .iter()
        .filter(|a| matches!(a.find(), adapters::Install::Found(_)))
        .filter_map(|a| {
            let mut folders: Vec<String> = a
                .folders()
                .iter()
                .map(|f| f.path.to_string_lossy().into_owned())
                .collect();
            folders.truncate(MAX_FOLDERS);
            (!folders.is_empty()).then(|| SpawnTool {
                tool: a.id().into(),
                name: a.name().into(),
                folders,
            })
        })
        .collect()
}

/// Tools besides Claude Code whose closed sessions the owner can open again
/// here; empty while it is off.
pub fn wakes(home: &Home) -> Vec<String> {
    let codex = &adapters::codex::CODEX;
    if allowed(home) && matches!(codex.find(), adapters::Install::Found(_)) {
        vec![codex.id().into()]
    } else {
        vec![]
    }
}

pub fn log_path(home: &Home) -> std::path::PathBuf {
    home.logs().join("spawn.log")
}

pub fn begin(d: D, spawn_id: Uuid, tool: String, folder: String, by: String) {
    tokio::spawn(async move {
        let done = open(&d, spawn_id, &tool, &folder).await;
        let result = match &done {
            Ok((session, attach)) => format!("opened {session} ({attach})"),
            Err(e) => format!("failed: {e}"),
        };
        info!(%spawn_id, result, "spawn");
        let at = chrono::Utc::now().format("%FT%TZ");
        let line = format!("{at}  {by}  {tool}  {folder}  {result}\n");
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path(&d.home))
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = log {
            warn!(error = %e, "spawn.log");
        }
        let (session_id, attach, error) = match done {
            Ok((s, a)) => (Some(s), Some(a), None),
            Err(e) => (None, None, Some(e)),
        };
        // The server looks the session up by this presence.
        d.flush_presence();
        d.send_frame(ClientFrame::Spawned {
            spawn_id,
            session_id,
            attach,
            error,
        });
    });
}

/// The new session and the command that joins it in a terminal.
async fn open(d: &D, spawn_id: Uuid, tool: &str, folder: &str) -> Result<(String, String), String> {
    if !allowed(&d.home) {
        return Err(OFF.into());
    }
    let a = adapters::get(tool).ok_or("Imbo doesn't know this tool.")?;
    let folder = a
        .folders()
        .into_iter()
        .find(|f| f.path.to_string_lossy() == folder)
        .ok_or_else(|| {
            format!(
                "{} hasn't been used in that folder on this computer.",
                a.name()
            )
        })?;
    if hc::find().is_none() {
        let q = a.launch_quiet(&folder).await?;
        let session = online(d, a, &q.session_id)
            .await
            .ok_or("It opened but didn't come online within 45 seconds.")?;
        return Ok((session, q.attach));
    }
    let name = format!("imbo-{}", &spawn_id.simple().to_string()[24..]);
    let launch = a
        .launch(&folder)
        .ok_or_else(|| format!("Imbo can't open {} yet.", a.name()))?;
    let since = chrono::Utc::now().timestamp_millis() as u64;
    let t = hc::run(&launch.argv, &folder.path.to_string_lossy(), &name).await?;
    match in_terminal(d, a, &folder, launch.session_id, since, &t).await {
        Ok(session) => Ok((session, format!("hc attach {}", t.name))),
        Err(e) => {
            hc::kill(&t).await;
            Err(e)
        }
    }
}

/// Wait for the session in `t`; an answer the tool waits for at the
/// computer, or its end, is an error with what the screen says.
async fn in_terminal(
    d: &D,
    a: &'static dyn Adapter,
    folder: &Folder,
    mut session: Option<String>,
    since: u64,
    t: &hc::Terminal,
) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + ONLINE_WITHIN;
    let mut blocked = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if session.is_none() {
            session = a.launched(folder, since).await;
        }
        if let Some(s) = session.as_deref().and_then(|s| known(d, a, s)) {
            return Ok(s);
        }
        let why = match hc::state(t).await? {
            hc::State::Ended => "ended right away",
            hc::State::Blocked if blocked == 1 => "waits for an answer at the computer",
            hc::State::Blocked => {
                blocked += 1;
                continue;
            }
            hc::State::Running if tokio::time::Instant::now() > deadline => {
                "didn't come online within 45 seconds"
            }
            hc::State::Running => continue,
        };
        return Err(format!("{} {why}: {}", a.name(), hc::screen(t).await));
    }
}

/// The online session of `a` whose ID is or starts with `id`.
fn known(d: &D, a: &'static dyn Adapter, id: &str) -> Option<String> {
    let s = d.sessions.lock().unwrap();
    s.map
        .values()
        .find(|e| e.online && e.tool == a.id() && e.session_id.starts_with(id))
        .map(|e| e.session_id.clone())
}

pub(super) async fn online(d: &D, a: &'static dyn Adapter, id: &str) -> Option<String> {
    let deadline = tokio::time::Instant::now() + ONLINE_WITHIN;
    while tokio::time::Instant::now() < deadline {
        if let Some(s) = known(d, a, id) {
            return Some(s);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    None
}
