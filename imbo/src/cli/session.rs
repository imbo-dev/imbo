//! `imbo session …`: my own sessions, on every computer.

use clap::Subcommand;
use imbo_proto::text::visible;

use super::{pad, report, tool_name};
use crate::local::{Local, env_actor};
use crate::sessions::{Sessions, address, nobody, place, state};
use crate::ui;

#[derive(Subcommand)]
pub enum SessionCmd {
    /// Your sessions on all your computers, and what to write to send to each.
    List {
        /// Only those with these words in their name, short ID, tool, computer or folder.
        find: Vec<String>,
    },
    /// Give one of your sessions a name, for everyone who sees it.
    Rename {
        /// Its short ID or name; `this` for the session you run it in.
        session: String,
        /// The new name; "" brings back the tool's own title.
        name: String,
    },
}

pub async fn run(cmd: Option<SessionCmd>) -> anyhow::Result<()> {
    let actor = env_actor().map_err(|p| report(&p))?;
    let sessions = Sessions {
        local: &Local::new(),
        actor: actor.as_deref(),
    };
    match cmd {
        None => list(&sessions, "").await,
        Some(SessionCmd::List { find }) => list(&sessions, &find.join(" ")).await,
        Some(SessionCmd::Rename { session, name }) => {
            let r = sessions.rename(session.trim(), &name).await;
            let (a, _) = r.map_err(|p| report(&p))?;
            let title = ui::name(&a.title);
            ui::ok_line(&if name.trim().is_empty() {
                format!("{} has its tool's own title again: {title}", a.short_id)
            } else {
                format!("{} is called {title} now", a.short_id)
            });
            Ok(())
        }
    }
}

async fn list(sessions: &Sessions<'_>, find: &str) -> anyhow::Result<()> {
    let (l, _) = sessions.list(find).await.map_err(|p| report(&p))?;
    let this = l.this.iter().map(|a| (a, "this session".to_string()));
    let others = l.others.iter().map(|a| (a, state(a)));
    for (a, now) in this.chain(others) {
        let about = [tool_name(&a.tool).to_string(), place(a), now];
        let about: Vec<String> = about.into_iter().filter(|s| !s.is_empty()).collect();
        println!(
            "{} {}  {}  {}",
            ui::dot(a.online || a.assistant.as_ref().is_some_and(|x| x.ready)),
            ui::s(ui::text(), pad(&visible(&address(&l.me, a)), 18)),
            pad(&visible(&a.title), 24),
            ui::dim(about.join(" · "))
        );
    }
    if l.more > 0 {
        println!(
            "{}",
            ui::dim(format!(
                "{} more offline. Narrow them down with `imbo session list <words>`.",
                l.more
            ))
        );
    }
    if l.others.is_empty() {
        println!("{}", ui::dim(nobody(l.this.is_some(), find)));
    }
    Ok(())
}
