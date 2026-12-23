//! `imbo resume <ticket>`, run by the file that opens a terminal window for
//! a closed session (FLOW-RESUME).

use std::os::unix::process::CommandExt;
use std::process::Command;

use imbo_proto::local::{LocalRequest, ResumeCommand};
use uuid::Uuid;

use super::Reported;
use crate::daemon::resume::file;
use crate::local::Local;
use crate::ui;

/// Becomes the session's tool, or says why not. That stays until it is read:
/// some terminals close the window with its program.
pub async fn resume(ticket: Uuid) -> anyhow::Result<()> {
    let local = Local::new();
    let _ = std::fs::remove_file(file(&local.home, ticket));
    let req = LocalRequest::TakeResume {
        ticket,
        pid: std::process::id(),
    };
    let why = match local.send(&req).await {
        Ok(r) if r.ok => match serde_json::from_value::<ResumeCommand>(r.body) {
            Ok(command) => become_tool(&command),
            Err(e) => e.to_string(),
        },
        Ok(r) => r.problem.map(|p| p.detail).unwrap_or_default(),
        Err(p) => p.detail,
    };
    ui::error_line(&ui::heading("This session can't go on here."));
    eprintln!("  {why}\n\n  {}", ui::dim("Press Return to close."));
    let _ = std::io::stdin().read_line(&mut String::new());
    Err(Reported.into())
}

/// Returns only when that failed.
fn become_tool(c: &ResumeCommand) -> String {
    let Some((tool, args)) = c.argv.split_first() else {
        return String::new();
    };
    let mut cmd = Command::new(tool);
    for k in &c.unset {
        cmd.env_remove(k);
    }
    // Some tools take the folder from PWD, which is still the shell's.
    let e = cmd
        .args(args)
        .envs(c.set.iter().map(|(k, v)| (k, v)))
        .current_dir(&c.folder)
        .env("PWD", &c.folder)
        .exec();
    format!("{tool} couldn't be started in {}: {e}", c.folder.display())
}
