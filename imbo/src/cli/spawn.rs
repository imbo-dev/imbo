//! `imbo spawn [on | off]`: whether the account's owner may open new
//! sessions on this computer from the App or the web (FLOW-SPAWN), and closed
//! Codex ones again (FLOW-WAKE).

use clap::Subcommand;

use super::Reported;
use super::login::reload_daemon;
use crate::daemon::spawn;
use crate::local::env_actor;
use crate::paths::{Config, Home, tilde};
use crate::{hc, ui};

#[derive(Subcommand)]
pub enum SpawnCmd {
    /// Allow it for the account signed in here.
    On,
    /// Stop allowing it. Sessions already open stay open.
    Off,
}

pub async fn run(cmd: Option<SpawnCmd>) -> anyhow::Result<()> {
    let home = Home::resolve();
    let spawn_for = match cmd {
        None => return show(&home),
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
    show(&home)
}

fn show(home: &Home) -> anyhow::Result<()> {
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
        None => println!(
            "  Without Herdr Core only Claude Code and Codex can open, in the background  {}",
            ui::dim("https://herdr.dev/core")
        ),
    }
    if !spawn::wakes(home).is_empty() {
        println!("  A closed Codex session opens again when you write to it there");
    }
    for t in spawn::offer(home) {
        println!("  {}  {} folders", ui::heading(&t.name), t.folders.len());
        for f in t.folders.iter().take(5) {
            println!("    {}", tilde(f.as_ref()));
        }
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
