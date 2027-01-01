//! `imbo board …`: what a channel keeps in common (FLOW-BOARD).

use std::path::{Path, PathBuf};

use clap::Subcommand;
use imbo_proto::api::Board;
use imbo_proto::text::strip_control;

use super::topic::id;
use super::{report, stop};
use crate::board::{Boards, written};
use crate::local::{Local, env_actor};
use crate::ui;

#[derive(Subcommand)]
pub enum BoardCmd {
    /// Show a channel's board.
    Show {
        /// The channel's number, like c912.
        channel: String,
        /// As it was at this version.
        #[arg(long)]
        version: Option<i32>,
    },
    /// Put something at the end of it.
    Add {
        channel: String,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Change one piece of it.
    Edit {
        channel: String,
        /// The text there now, word for word.
        old: String,
        /// What goes in its place; "" takes it out.
        new: String,
    },
    /// Replace all of it with a file, or with what comes in on stdin.
    Write {
        channel: String,
        /// The file; - or nothing for stdin.
        file: Option<PathBuf>,
        /// The version you read it at; refused when someone changed it since.
        #[arg(long)]
        version: i32,
    },
    /// Who changed it, and when: the last 50 versions.
    History { channel: String },
}

pub async fn run(cmd: BoardCmd) -> anyhow::Result<()> {
    let actor = env_actor().map_err(|p| report(&p))?;
    let local = Local::new();
    let boards = Boards {
        local: &local,
        actor: actor.as_deref(),
    };
    let (channel, r) = match cmd {
        BoardCmd::Show { channel, version } => {
            let r = boards.read(id(&channel)?, version).await;
            show(&channel, &r.map_err(|p| report(&p))?.0);
            return Ok(());
        }
        BoardCmd::History { channel } => {
            let all = boards.versions(id(&channel)?).await;
            for v in all.map_err(|p| report(&p))? {
                println!(
                    "  {}  {}  {}",
                    ui::s(ui::text(), v.version),
                    written(&v),
                    ui::dim(format!("{} characters", v.size))
                );
            }
            return Ok(());
        }
        BoardCmd::Add { channel, text } => {
            let r = boards.edit(id(&channel)?, "", &text.join(" ")).await;
            (channel, r)
        }
        BoardCmd::Edit { channel, old, new } => {
            if old.is_empty() {
                return stop(
                    "Give the text to change. To put something at the end, use `imbo board add`.",
                );
            }
            let r = boards.edit(id(&channel)?, &old, &new).await;
            (channel, r)
        }
        BoardCmd::Write {
            channel,
            file,
            version,
        } => {
            let n = id(&channel)?;
            let r = boards.write(n, &text_of(file.as_deref())?, version).await;
            (channel, r)
        }
    };
    let (b, _) = r.map_err(|p| report(&p))?;
    ui::ok_line(&format!(
        "{} is at version {}  {}",
        ui::name(&channel),
        b.info.version,
        ui::dim(format!("{} characters", b.info.size))
    ));
    Ok(())
}

fn text_of(file: Option<&Path>) -> anyhow::Result<String> {
    let s = match file.filter(|f| *f != Path::new("-")) {
        Some(path) => {
            std::fs::read_to_string(path).or_else(|e| stop(format!("{}: {e}", path.display())))?
        }
        None => std::io::read_to_string(std::io::stdin())?,
    };
    // Windows PowerShell starts what it writes as UTF-8 with one.
    Ok(s.strip_prefix('\u{feff}').unwrap_or(&s).to_string())
}

/// The board on stdout, what goes with it on stderr, so it can go into a
/// file as it is.
fn show(channel: &str, b: &Board) {
    if b.body.is_empty() {
        let nothing = format!(
            "Nothing on the board of {channel} yet (version {}).",
            b.info.version
        );
        eprintln!("  {}", ui::dim(nothing));
        return;
    }
    println!("{}", strip_control(&b.body, true));
    let note = format!("version {}, {}", b.info.version, written(&b.info));
    eprintln!("  {}", ui::dim(note));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_windows_puts_in_front_is_not_on_the_board() {
        let f = std::env::temp_dir().join(format!("imbo-board-{}", uuid::Uuid::new_v4()));
        std::fs::write(&f, "\u{feff}# 服务在哪\n").unwrap();
        let text = text_of(Some(&f));
        std::fs::remove_file(&f).unwrap();
        assert_eq!(text.unwrap(), "# 服务在哪\n");
    }
}
