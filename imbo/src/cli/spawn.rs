//! `imbo spawn [on | off]`: whether the account's owner may open new
//! sessions on this computer from the App or the web (FLOW-SPAWN), and closed
//! Codex ones again (FLOW-WAKE).

use clap::Subcommand;

use imbo_proto::local::{FolderAsk, LocalRequest};

use super::Reported;
use super::login::reload_daemon;
use super::setup::{and_list, daemon_status};
use crate::adapters;
use crate::daemon::spawn;
use crate::local::{Local, env_actor};
use crate::paths::{Config, Home, tilde};
use crate::{hc, ui};

#[derive(Subcommand)]
pub enum SpawnCmd {
    /// Allow it for the account signed in here.
    On,
    /// Stop allowing it. Sessions already open stay open.
    Off,
    /// Let a new session open in a folder nobody has used here before.
    Allow {
        /// Which one, when several wait: the start of its number.
        id: Option<String>,
    },
    /// Don't let it.
    Deny { id: Option<String> },
}

pub async fn run(cmd: Option<SpawnCmd>) -> anyhow::Result<()> {
    let home = Home::resolve();
    let spawn_for = match cmd {
        None => return show(&home).await,
        Some(SpawnCmd::Allow { id }) => return answer(id, true).await,
        Some(SpawnCmd::Deny { id }) => return answer(id, false).await,
        Some(SpawnCmd::Off) => None,
        Some(SpawnCmd::On) => {
            if !matches!(env_actor(), Ok(None)) {
                ui::error_line(
                    "Only you can turn this on, from a terminal outside any agent session.",
                );
                return Err(Reported.into());
            }
            let Some(c) = home.credentials() else {
                ui::error_line("Sign in first: `imbo login`.");
                return Err(Reported.into());
            };
            Some(c.account_id)
        }
    };
    home.save_config(&Config {
        spawn_for,
        ..home.config()
    })?;
    reload_daemon().await;
    show(&home).await
}

/// New sessions that wait for someone here to allow their folder.
async fn waiting() -> Vec<FolderAsk> {
    daemon_status().await.unwrap_or_default().folder_asks
}

async fn answer(id: Option<String>, allow: bool) -> anyhow::Result<()> {
    let mut asks = waiting().await;
    if let Some(id) = &id {
        asks.retain(|a| number(a).starts_with(id.as_str()));
    }
    let ask = match asks.as_slice() {
        [] => {
            ui::error_line("No new session waits for that.");
            return Err(Reported.into());
        }
        [ask] => ask,
        _ => {
            ui::error_line("Several wait; say which.");
            list(&asks);
            return Err(Reported.into());
        }
    };
    let req = LocalRequest::AnswerFolder { id: ask.id, allow };
    if let Err(p) = Local::new().send(&req).await.and_then(|r| match r.problem {
        Some(p) => Err(p),
        None => Ok(()),
    }) {
        ui::error_line(&p.detail);
        return Err(Reported.into());
    }
    let said = if allow { "opens" } else { "won't open" };
    ui::ok_line(&format!("A new session {said} in {}", ask.path));
    Ok(())
}

/// The end of its ID: IDs made at about the same time start alike.
fn number(a: &FolderAsk) -> String {
    a.id.simple().to_string()[24..].into()
}

fn list(asks: &[FolderAsk]) {
    for a in asks {
        let tool = adapters::get(&a.tool).map_or(a.tool.as_str(), |t| t.name());
        println!("  {}  {tool} in {}", number(a), ui::heading(&a.path));
        let first = a.first.lines().next().unwrap_or_default();
        println!("    {}", ui::dim(first));
    }
}

async fn show(home: &Home) -> anyhow::Result<()> {
    if !spawn::allowed(home) {
        println!(
            "{} New sessions can't be opened here from the App or the web.  {}",
            ui::dot(false),
            ui::dim("imbo spawn on")
        );
        return Ok(());
    }
    println!(
        "{} You can open new sessions here from the App and the web.  {}",
        ui::dot(true),
        ui::dim("imbo spawn off")
    );
    match hc::find() {
        Some(p) => println!(
            "  They open in Herdr Core terminals  {}",
            ui::dim(tilde(&p))
        ),
        None => {
            let quiet = adapters::all().iter().filter(|a| a.opens_quietly());
            let quiet: Vec<&str> = quiet.map(|a| a.name()).collect();
            println!(
                "  Without Herdr Core only {} can open, in the background  {}",
                and_list(&quiet),
                ui::dim("https://herdr.dev/core")
            )
        }
    }
    if !spawn::wakes(home).is_empty() {
        println!("  A closed Codex session opens again when you write to it there");
    }
    for t in spawn::offer(home) {
        let folders = adapters::get(&t.tool).map_or(vec![], |a| a.folders());
        println!(
            "  {}  {} folders used before",
            ui::heading(&t.name),
            folders.len()
        );
        for f in folders.iter().take(5) {
            println!("    {}", tilde(&f.path));
        }
    }
    let asks = waiting().await;
    if !asks.is_empty() {
        println!(
            "{}  {}",
            ui::heading("Waiting for you to allow a new folder"),
            ui::dim("imbo spawn allow, or imbo spawn deny")
        );
        list(&asks);
    }
    let log = std::fs::read_to_string(spawn::log_path(home)).unwrap_or_default();
    let lines: Vec<&str> = log.lines().collect();
    if !lines.is_empty() {
        println!("{}", ui::heading("Last opened"));
        for l in lines.iter().rev().take(5) {
            println!("  {l}");
        }
    }
    Ok(())
}
