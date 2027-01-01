//! `imbo channel …`: a group's channels and sections, and which of my
//! sessions listen in them (FLOW-CHANNEL). In a session it takes the
//! owner's leave (RULE-CHANNEL-014).

use std::collections::HashMap;

use clap::Subcommand;
use imbo_proto::api::{ChannelsResponse, Chat, ChatResponse, Section, SectionResponse};
use imbo_proto::text::visible;
use serde_json::{Value, json};
use uuid::Uuid;

use super::topic::id;
use super::{api, api_as, group_id, report, stop};
use crate::local::{Local, env_actor};
use crate::look;
use crate::sessions::Sessions;
use crate::ui;

#[derive(Subcommand)]
pub enum ChannelCmd {
    /// A group's channels by section, and the sessions that listen in each.
    List {
        group: String,
        /// Archived ones too.
        #[arg(long)]
        archived: bool,
    },
    /// Make a channel.
    Create {
        group: String,
        name: String,
        /// What it is about, in a line.
        #[arg(long)]
        about: Option<String>,
        /// The section it goes in: its name or number.
        #[arg(long)]
        section: Option<String>,
        /// Your sessions that get its messages (short IDs or names, comma-separated).
        #[arg(long, value_delimiter = ',')]
        sessions: Vec<String>,
        /// Wake those sessions only when a message names or answers them.
        #[arg(long, requires = "sessions")]
        on_mention: bool,
    },
    /// Rename a channel.
    Rename {
        /// The channel's number, like c912.
        channel: String,
        name: String,
    },
    /// Say what a channel is about; "" takes it away.
    About { channel: String, text: String },
    /// Move a channel to a section, to a place among the others, or both.
    Move {
        channel: String,
        /// The section: its name or number, or "none".
        #[arg(long, required_unless_present_any = ["after", "first"])]
        section: Option<String>,
        /// Right after this channel, in its section.
        #[arg(long, conflicts_with_all = ["first", "section"], value_name = "CHANNEL")]
        after: Option<String>,
        /// To the top of its section.
        #[arg(long)]
        first: bool,
    },
    /// Archive a channel: it stays readable, and nobody can write in it.
    Archive { channel: String },
    /// Open an archived channel again.
    Restore { channel: String },
    /// Have sessions of yours get a channel's messages.
    Listen {
        channel: String,
        /// Short IDs or names; "this" is the session you run it in.
        #[arg(required = true)]
        sessions: Vec<String>,
        /// Wake them only when a message names or answers them.
        #[arg(long)]
        on_mention: bool,
    },
    /// Have sessions of yours no longer get them.
    Unlisten {
        channel: String,
        #[arg(required = true)]
        sessions: Vec<String>,
    },
    /// Sections channels are sorted into.
    #[command(subcommand)]
    Section(SectionCmd),
}

#[derive(Subcommand)]
pub enum SectionCmd {
    /// Add a section to a group.
    Add { group: String, name: String },
    /// Rename a section.
    Rename {
        group: String,
        /// Its name or number.
        section: String,
        name: String,
    },
    /// Take a section away; its channels stay, in no section.
    Delete { group: String, section: String },
}

pub async fn run(cmd: ChannelCmd) -> anyhow::Result<()> {
    match cmd {
        ChannelCmd::List { group, archived } => list(&group, archived).await,
        ChannelCmd::Create {
            group,
            name,
            about,
            section,
            sessions,
            on_mention,
        } => {
            let gid = group_id(&group).await?;
            if on_mention {
                knows_mentions(&channels(gid).await?.channels)?;
            }
            let mut req = json!({ "name": name });
            if let Some(about) = about {
                req["about"] = json!(about);
            }
            if let Some(s) = section {
                req["section"] = json!(section_id(&channels(gid).await?, &s)?);
            }
            let who = find(&sessions).await?;
            if !on_mention {
                req["sessions"] = json!(who);
            }
            let path = format!("/v1/groups/{gid}/channels");
            let r: ChatResponse = api_as("POST", &path, Some(req)).await?;
            let c = r.conversation;
            if on_mention {
                wake(c.id, &who, true).await?;
            }
            ui::ok_line(&format!("Made {}", label(&c)));
            Ok(())
        }
        ChannelCmd::Rename { channel, name } => {
            let c = change(&channel, json!({ "name": name })).await?;
            ui::ok_line(&format!("It is called {} now", label(&c)));
            Ok(())
        }
        ChannelCmd::About { channel, text } => {
            let c = change(&channel, json!({ "about": text })).await?;
            ui::ok_line(&format!("Changed what {} is about", label(&c)));
            Ok(())
        }
        ChannelCmd::Move {
            channel,
            section,
            after,
            first,
        } => move_to(&channel, section, after, first).await,
        ChannelCmd::Archive { channel } => {
            let c = change(&channel, json!({ "archived": true })).await?;
            ui::ok_line(&format!("Archived {}", label(&c)));
            Ok(())
        }
        ChannelCmd::Restore { channel } => {
            let c = change(&channel, json!({ "archived": false })).await?;
            ui::ok_line(&format!("{} is open again", label(&c)));
            Ok(())
        }
        ChannelCmd::Listen {
            channel,
            sessions,
            on_mention,
        } => {
            let (n, who) = (id(&channel)?, find(&sessions).await?);
            if on_mention {
                let path = format!("/v1/conversations/{n}");
                let r: ChatResponse = api_as("GET", &path, None).await?;
                knows_mentions(&[r.conversation])?;
            }
            wake(n, &who, on_mention).await?;
            let when = match on_mention {
                true => "messages that name or answer them",
                false => "every message",
            };
            ui::ok_line(&format!(
                "{} session(s) of yours get {when} in {}",
                who.len(),
                ui::name(&channel)
            ));
            Ok(())
        }
        ChannelCmd::Unlisten { channel, sessions } => {
            let (n, who) = (id(&channel)?, find(&sessions).await?);
            for s in &who {
                let path = format!("/v1/conversations/{n}/sessions/{s}");
                api("DELETE", &path, None).await?;
            }
            ui::ok_line(&format!(
                "{} session(s) of yours no longer get messages from {}",
                who.len(),
                ui::name(&channel)
            ));
            Ok(())
        }
        ChannelCmd::Section(c) => section(c).await,
    }
}

async fn section(cmd: SectionCmd) -> anyhow::Result<()> {
    let did = match cmd {
        SectionCmd::Add { group, name } => {
            let gid = group_id(&group).await?;
            let path = format!("/v1/groups/{gid}/sections");
            let r: SectionResponse = api_as("POST", &path, Some(json!({ "name": name }))).await?;
            format!("Added section {}", ui::name(&visible(&r.section.name)))
        }
        SectionCmd::Rename {
            group,
            section,
            name,
        } => {
            let all = channels(group_id(&group).await?).await?;
            let path = format!("/v1/sections/{}", section_id(&all, &section)?);
            let r: SectionResponse = api_as("PATCH", &path, Some(json!({ "name": name }))).await?;
            format!("It is called {} now", ui::name(&visible(&r.section.name)))
        }
        SectionCmd::Delete { group, section } => {
            let all = channels(group_id(&group).await?).await?;
            let path = format!("/v1/sections/{}", section_id(&all, &section)?);
            api("DELETE", &path, None).await?;
            format!(
                "Took section {} away; its channels stay",
                ui::name(&section)
            )
        }
    };
    ui::ok_line(&did);
    Ok(())
}

async fn channels(group: i32) -> anyhow::Result<ChannelsResponse> {
    api_as("GET", &format!("/v1/groups/{group}/channels"), None).await
}

async fn change(channel: &str, to: Value) -> anyhow::Result<Chat> {
    let path = format!("/v1/channels/{}", id(channel)?);
    let r: ChatResponse = api_as("PATCH", &path, Some(to)).await?;
    Ok(r.conversation)
}

async fn find(who: &[String]) -> anyhow::Result<Vec<Uuid>> {
    if who.is_empty() {
        return Ok(vec![]);
    }
    let actor = env_actor().map_err(|p| report(&p))?;
    let sessions = Sessions {
        local: &Local::new(),
        actor: actor.as_deref(),
    };
    sessions.find(who).await.map_err(|p| report(&p))
}

/// Asked before anything is changed: a server from before takes a session in
/// for every message, and says nothing of the rest.
fn knows_mentions(channels: &[Chat]) -> anyhow::Result<()> {
    let before = |c: &Chat| c.kind == "channel" && c.on_mention.is_none();
    match channels.iter().any(before) {
        true => stop(
            "The Imbo server is too old to wake a session only when a message names or answers it. Nothing was changed.",
        ),
        false => Ok(()),
    }
}

async fn wake(channel: i64, who: &[Uuid], on_mention: bool) -> anyhow::Result<()> {
    let wake = if on_mention { "mention" } else { "all" };
    for s in who {
        let path = format!("/v1/conversations/{channel}/sessions/{s}");
        api("PUT", &path, Some(json!({ "wake": wake }))).await?;
    }
    Ok(())
}

/// A section by its number or its name.
fn section_id(all: &ChannelsResponse, wanted: &str) -> anyhow::Result<i64> {
    let named: Vec<&Section> = (all.sections.iter())
        .filter(|s| s.id.to_string() == wanted || s.name.eq_ignore_ascii_case(wanted))
        .collect();
    match named[..] {
        [one] => Ok(one.id),
        [] => stop(format!("The group has no section called {wanted}.")),
        _ => stop(format!(
            "{} sections are called {wanted}. Use the number `imbo channel list` shows.",
            named.len()
        )),
    }
}

async fn move_to(
    channel: &str,
    section: Option<String>,
    after: Option<String>,
    first: bool,
) -> anyhow::Result<()> {
    let n = id(channel)?;
    let after = after.map(|a| id(&a)).transpose()?;
    let r: ChatResponse = api_as("GET", &format!("/v1/conversations/{n}"), None).await?;
    let Some(group) = r.conversation.group else {
        return stop(format!("{channel} isn't a channel of a group."));
    };
    let all = channels(group).await?;
    let into = match section.as_deref() {
        None => None,
        Some("none") => Some(None),
        Some(s) => Some(Some(section_id(&all, s)?)),
    };
    let Some(order) = placed(&all, n, into, after, first) else {
        return stop("That channel isn't in the same group, or is archived.");
    };
    let path = format!("/v1/groups/{group}/channels/order");
    api("PUT", &path, Some(json!({ "order": order }))).await?;
    ui::ok_line(&format!("Moved {}", label(&r.conversation)));
    Ok(())
}

/// The order of a group's channels with `n` put where it goes: into a
/// section, right after another channel, or before the others there.
fn placed(
    all: &ChannelsResponse,
    n: i64,
    into: Option<Option<i64>>,
    after: Option<i64>,
    first: bool,
) -> Option<Vec<Value>> {
    let mut parts: Vec<(Option<i64>, Vec<i64>)> = vec![(None, vec![])];
    parts.extend(all.sections.iter().map(|s| (Some(s.id), vec![])));
    let open = all.channels.iter().filter(|c| !c.archived);
    for c in open {
        let part = parts.iter_mut().find(|(s, _)| *s == c.section)?;
        part.1.push(c.id);
    }
    let from = parts.iter().position(|(_, ids)| ids.contains(&n))?;
    parts[from].1.retain(|id| *id != n);
    let (to, at) = match (after, into) {
        (Some(a), _) => parts.iter().enumerate().find_map(|(i, (_, ids))| {
            let at = ids.iter().position(|id| *id == a)?;
            Some((i, at + 1))
        })?,
        (None, into) => {
            let to = match into {
                Some(s) => parts.iter().position(|(id, _)| *id == s)?,
                None => from,
            };
            (to, if first { 0 } else { parts[to].1.len() })
        }
    };
    parts[to].1.insert(at, n);
    let part =
        |(section, ids): (Option<i64>, Vec<i64>)| json!({ "section": section, "channels": ids });
    Some(parts.into_iter().map(part).collect())
}

fn label(c: &Chat) -> String {
    let n = ui::dim(format!("c{}", c.id));
    format!("{} {n}", ui::name(&look::name(c)))
}

async fn list(group: &str, archived: bool) -> anyhow::Result<()> {
    let all = channels(group_id(group).await?).await?;
    let called: HashMap<Uuid, String> = (all.sessions.iter())
        .map(|s| {
            (
                s.agent.id,
                format!("{} {}", s.agent.short_id, visible(&s.agent.title)),
            )
        })
        .collect();
    let mut sections = vec![(None, String::new())];
    sections.extend(all.sections.iter().map(|s| (Some(s.id), visible(&s.name))));
    for (section, name) in sections {
        if let Some(n) = section {
            println!(
                "{}  {}",
                ui::heading(&name),
                ui::dim(format!("section {n}"))
            );
        }
        let here = all.channels.iter().filter(|c| c.section == section);
        for c in here.filter(|c| archived || !c.archived) {
            println!(
                "  {}  {}  {}",
                ui::s(ui::text(), format!("c{}", c.id)),
                ui::name(&look::name(c)),
                ui::dim(look::notes(c).join(" · "))
            );
            let named = c.on_mention.as_deref().unwrap_or_default();
            for s in c.listening.iter().flatten() {
                let only = if named.contains(s) {
                    "  when named"
                } else {
                    ""
                };
                let who = called.get(s).cloned().unwrap_or_else(|| s.to_string());
                println!("      {}{}", who, ui::dim(only));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_from_before_mentions_is_told_by_its_channels() {
        let chat = |kind: &str, on_mention: Option<Vec<Uuid>>| Chat {
            kind: kind.into(),
            on_mention,
            ..Chat::default()
        };
        assert!(knows_mentions(&[chat("channel", None)]).is_err());
        assert!(knows_mentions(&[chat("channel", Some(vec![]))]).is_ok());
        // These never have it; the server says why they can't.
        assert!(knows_mentions(&[chat("topic", None), chat("temp", None)]).is_ok());
    }

    #[test]
    fn a_channel_is_moved_and_the_others_stay() {
        let chat = |id: i64, section: Option<i64>, archived: bool| json!({ "id": id, "kind": "channel", "unread": 0, "read_up_to": 0, "notify": "all", "section": section, "archived": archived });
        let all: ChannelsResponse = serde_json::from_value(json!({
            "sections": [{ "id": 7, "name": "论文" }, { "id": 8, "name": "空的" }],
            "channels": [chat(1, None, false), chat(2, None, false), chat(3, Some(7), false), chat(4, Some(7), false), chat(5, None, true)],
            "topics": [], "sessions": [],
        }))
        .unwrap();
        let to = |n, into, after, first| {
            let order = placed(&all, n, into, after, first)?;
            let ids = |v: &Value| {
                v["channels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_i64().unwrap())
                    .collect::<Vec<_>>()
            };
            Some(order.iter().map(ids).collect::<Vec<_>>())
        };
        assert_eq!(
            to(2, Some(Some(7)), None, false),
            Some(vec![vec![1], vec![3, 4, 2], vec![]])
        );
        assert_eq!(
            to(2, Some(Some(8)), None, true),
            Some(vec![vec![1], vec![3, 4], vec![2]])
        );
        assert_eq!(
            to(4, Some(None), None, true),
            Some(vec![vec![4, 1, 2], vec![3], vec![]])
        );
        assert_eq!(
            to(1, None, Some(3), false),
            Some(vec![vec![2], vec![3, 1, 4], vec![]])
        );
        assert_eq!(
            to(2, None, None, true),
            Some(vec![vec![2, 1], vec![3, 4], vec![]])
        );
        assert_eq!(
            to(5, None, None, true),
            None,
            "an archived one has no place"
        );
        assert_eq!(to(1, None, Some(9), false), None);
    }
}
