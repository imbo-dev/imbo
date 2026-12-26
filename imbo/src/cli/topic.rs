//! `imbo topic …`: a side talk opened from a channel's message.

use clap::Subcommand;
use imbo_proto::api::Chat;

use super::{Reported, report};
use crate::local::{Local, env_actor};
use crate::topic::{Open, Topics, number, roster};
use crate::ui;

#[derive(Subcommand)]
pub enum TopicCmd {
    /// Open a topic from a message in a channel and say the first thing there.
    Open {
        /// The message it is about: its number, as in #512.
        message_id: String,
        /// What it is about, in a few words.
        title: String,
        /// The first message in it.
        #[arg(required = true)]
        body: Vec<String>,
        /// Who to bring in: name/session, or a name for the person (comma-separated).
        #[arg(long, value_delimiter = ',', value_name = "WHO")]
        with: Vec<String>,
        /// The newest message there you have read, when the message has a topic already.
        #[arg(long, value_name = "MESSAGE_ID")]
        seen: Option<i64>,
    },
    /// Bring sessions or people of the group into a topic.
    Bring {
        /// The topic's number, like c914.
        topic: String,
        /// name/session, or a name for the person.
        #[arg(required = true)]
        who: Vec<String>,
    },
    /// Close a topic with what came of it, which is posted in its channel.
    Close {
        /// The topic's number, like c914.
        topic: String,
        /// What came of it.
        #[arg(required = true)]
        outcome: Vec<String>,
        /// The newest message there you have read; when something newer came in, it is shown and the topic stays open.
        #[arg(long, value_name = "MESSAGE_ID")]
        seen: Option<i64>,
    },
    /// Take a closed topic up again.
    Reopen {
        /// The topic's number, like c914.
        topic: String,
    },
}

pub async fn run(cmd: TopicCmd) -> anyhow::Result<()> {
    let actor = env_actor().map_err(|p| report(&p))?;
    let local = Local::new();
    let topics = Topics {
        local: &local,
        actor: actor.as_deref(),
    };
    match cmd {
        TopicCmd::Open {
            message_id,
            title,
            body,
            with,
            seen,
        } => {
            let message = id(message_id.trim_start_matches('#'))?;
            let body = body.join(" ");
            let o = Open {
                message,
                title,
                body,
                with,
                seen,
            };
            let (r, _) = topics.open(o).await.map_err(|p| report(&p))?;
            let did = if r.created {
                format!("Opened {}", label(&r.conversation))
            } else {
                format!("#{message} already had {}", label(&r.conversation))
            };
            ui::ok_line(&format!(
                "{did}  {}",
                ui::dim(format!(
                    "message #{} there, {} receiving session(s)",
                    r.message_id, r.recipients
                ))
            ));
            println!("  {}", ui::dim(roster(&r.conversation)));
        }
        TopicCmd::Bring { topic, who } => {
            let r = topics.bring(id(&topic)?, &who).await;
            let (r, _) = r.map_err(|p| report(&p))?;
            ui::ok_line(&format!("In {}", label(&r.conversation)));
            println!("  {}", ui::dim(roster(&r.conversation)));
        }
        TopicCmd::Close {
            topic,
            outcome,
            seen,
        } => {
            let r = topics.close(id(&topic)?, outcome.join(" "), seen).await;
            let (r, _) = r.map_err(|p| report(&p))?;
            ui::ok_line(&format!(
                "Closed {}  {}",
                label(&r.conversation),
                ui::dim(format!(
                    "what came of it is #{} in its channel",
                    r.message_id
                ))
            ));
        }
        TopicCmd::Reopen { topic } => {
            let (r, _) = topics.reopen(id(&topic)?).await.map_err(|p| report(&p))?;
            ui::ok_line(&format!("Reopened {}", label(&r.conversation)));
        }
    }
    Ok(())
}

pub(super) fn id(s: &str) -> anyhow::Result<i64> {
    number(s).ok_or_else(|| {
        ui::error_line(&format!("{} isn't a number like c914.", ui::heading(s)));
        Reported.into()
    })
}

fn label(c: &Chat) -> String {
    format!(
        "{} {}",
        ui::name(c.title.as_deref().unwrap_or_default()),
        ui::dim(format!("c{}", c.id))
    )
}
