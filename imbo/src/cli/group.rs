//! `imbo group …` (FLOW-GROUP).

use clap::Subcommand;
use imbo_proto::MAX_NOTE_CHARS;
use imbo_proto::api::{
    AcceptResponse, AgentRef, AgentsResponse, AvatarResponse, Chat, GroupResponse,
    GroupSearchResponse, GroupView, GroupsResponse, MySessionsResponse, RequestResponse,
    RequestsResponse,
};
use imbo_proto::text::{percent_encode, validate_group_name, visible};
use serde_json::json;
use uuid::Uuid;

use super::{Reported, api, api_as, group_id, only_you, pad, report, tool_name};
use crate::local::{Local, env_actor};
use crate::look::{self, Look};
use crate::paths::Home;
use crate::ui;

#[derive(Subcommand)]
pub enum GroupCmd {
    /// Groups you're in, and your huddles; name one to list its channels and open topics.
    List {
        group: Option<String>,
        /// Archived channels and closed topics too.
        #[arg(long, requires = "group")]
        closed: bool,
    },
    /// Create a group.
    Create {
        name: String,
        /// Your sessions that get its messages (short IDs, comma-separated).
        #[arg(long, value_delimiter = ',')]
        sessions: Option<Vec<String>>,
    },
    /// Invite a contact to a group.
    Invite { group: String, account_id: i32 },
    /// Accept a group invite (request ID, group name or #ID).
    Join {
        invite: String,
        #[arg(long, value_delimiter = ',')]
        sessions: Option<Vec<String>>,
    },
    /// Choose which of your sessions get a group's messages.
    Sessions {
        group: String,
        #[arg(long, value_delimiter = ',')]
        sessions: Option<Vec<String>>,
    },
    /// Leave a group. The owner transfers or dissolves it instead.
    Leave {
        group: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove a member from a group you own or are an admin of; nobody removes the owner.
    Remove {
        group: String,
        account_id: i32,
        #[arg(long, short)]
        yes: bool,
    },
    #[command(hide = true)]
    Transfer {
        group: String,
        account_id: i32,
        #[arg(long, short)]
        yes: bool,
    },
    #[command(hide = true)]
    Dissolve {
        group: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Change the picture of a group you own or are an admin of (JPEG or PNG, up to 5 MB).
    Avatar {
        group: String,
        #[arg(required_unless_present = "remove", conflicts_with = "remove")]
        picture: Option<std::path::PathBuf>,
        /// Remove the picture instead.
        #[arg(long)]
        remove: bool,
    },
    /// Rename a group you own or are an admin of. Members see the new name next time they look.
    Rename { group: String, name: String },
    /// Find groups anyone can find, by name or #ID.
    Search { query: String },
    /// Ask to join a group you found; its owner or an admin answers.
    Apply {
        /// The group's ID, as `imbo group search` shows it.
        group: String,
        /// A short note only its owner and admins see (up to 200 characters).
        #[arg(long)]
        note: Option<String>,
    },
    /// Make a member an admin of a group you own or are an admin of.
    Admin {
        group: String,
        account_id: i32,
        /// Make them an ordinary member again instead.
        #[arg(long)]
        remove: bool,
    },
    /// Let anyone find a group you own or are an admin of and ask to join it, or stop that.
    Discoverable {
        group: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
}

/// Ask once, no by default; `--yes` or no terminal skips the question (PAGE-GROUP).
fn confirmed(yes: bool, question: String) -> anyhow::Result<bool> {
    if yes || !ui::is_interactive() {
        return Ok(true);
    }
    Ok(cliclack::confirm(question)
        .initial_value(false)
        .interact()?)
}

pub async fn run(cmd: GroupCmd) -> anyhow::Result<()> {
    match cmd {
        GroupCmd::List {
            group: Some(group),
            closed,
        } => rooms(group, closed).await,
        GroupCmd::List { .. } => list().await,
        GroupCmd::Create { name, sessions } => create(name, sessions).await,
        GroupCmd::Invite { group, account_id } => {
            let gid = group_id(&group).await?;
            let r: RequestResponse = api_as(
                "POST",
                &format!("/v1/groups/{gid}/invites"),
                Some(json!({ "account_id": account_id })),
            )
            .await?;
            ui::ok_line(&format!(
                "Invited {} {}  {}",
                ui::name(r.request.to.as_ref().map_or("", |t| t.name.as_str())),
                ui::dim(format!("({account_id})")),
                ui::dim("they join once they accept")
            ));
            Ok(())
        }
        GroupCmd::Join { invite, sessions } => join(invite, sessions).await,
        GroupCmd::Sessions { group, sessions } => set_sessions(group, sessions).await,
        GroupCmd::Leave { group, yes } => {
            let gid = group_id(&group).await?;
            if !confirmed(
                yes,
                format!(
                    "Leave {group}? Its messages to your sessions that haven't arrived are canceled."
                ),
            )? {
                return Ok(());
            }
            api("DELETE", &format!("/v1/groups/{gid}/members/me"), None).await?;
            ui::ok_line(&format!("Left {}", ui::name(&group)));
            Ok(())
        }
        GroupCmd::Remove {
            group,
            account_id,
            yes,
        } => {
            let gid = group_id(&group).await?;
            if !confirmed(
                yes,
                format!(
                    "Remove {account_id} from {group}? Only its owner and admins can invite them back."
                ),
            )? {
                return Ok(());
            }
            api(
                "DELETE",
                &format!("/v1/groups/{gid}/members/{account_id}"),
                None,
            )
            .await?;
            ui::ok_line(&format!(
                "Removed {} from {}",
                ui::heading(account_id.to_string()),
                ui::name(&group)
            ));
            Ok(())
        }
        GroupCmd::Transfer {
            group,
            account_id,
            yes,
        } => {
            only_you("hand a group to someone else").await?;
            let gid = group_id(&group).await?;
            if !confirmed(
                yes,
                format!("Make {account_id} the owner of {group}? You stay in it as a member."),
            )? {
                return Ok(());
            }
            let r: GroupResponse = api_as(
                "PUT",
                &format!("/v1/groups/{gid}/owner"),
                Some(json!({ "account_id": account_id })),
            )
            .await?;
            let owner = r.group.owner.as_ref().map_or(String::new(), |o| {
                format!("{} {}", visible(&o.name), ui::dim(format!("({})", o.id)))
            });
            ui::ok_line(&format!(
                "{} now owns {}",
                ui::name(&owner),
                ui::name(&r.group.name)
            ));
            Ok(())
        }
        GroupCmd::Dissolve { group, yes } => {
            only_you("dissolve a group").await?;
            let gid = group_id(&group).await?;
            if !confirmed(
                yes,
                format!("Dissolve {group}? Everyone leaves it and it can't be used again."),
            )? {
                return Ok(());
            }
            api("DELETE", &format!("/v1/groups/{gid}"), None).await?;
            ui::ok_line(&format!("Dissolved {}", ui::name(&group)));
            Ok(())
        }
        GroupCmd::Avatar {
            group,
            picture,
            remove,
        } => avatar(group, picture, remove).await,
        GroupCmd::Rename { group, name } => rename(group, name).await,
        GroupCmd::Search { query } => search(query).await,
        GroupCmd::Apply { group, note } => apply(group, note).await,
        GroupCmd::Admin {
            group,
            account_id,
            remove,
        } => admin(group, account_id, remove).await,
        GroupCmd::Discoverable { group, state } => discoverable(group, state == "on").await,
    }
}

/// API-087: one line a group.
async fn search(query: String) -> anyhow::Result<()> {
    let r: GroupSearchResponse = api_as(
        "GET",
        &format!("/v1/groups/search?q={}", percent_encode(query.trim())),
        None,
    )
    .await?;
    if r.groups.is_empty() {
        println!(
            "{}",
            ui::dim("No group found. A group shows up here once its owner lets anyone find it.")
        );
        return Ok(());
    }
    for g in &r.groups {
        let mark = if g.joined {
            "joined"
        } else if g.applied {
            "applied"
        } else {
            ""
        };
        println!(
            "{}  {}  {}  {}  {}",
            ui::s(ui::text(), format!("#{}", g.id)),
            ui::name(&g.name),
            ui::dim(match g.member_count {
                1 => "1 member".into(),
                n => format!("{n} members"),
            }),
            ui::dim(format!("owner {}", visible(&g.owner.name))),
            ui::s(ui::warn(), mark)
        );
    }
    if r.groups.iter().any(|g| !g.joined && !g.applied) {
        eprintln!("  {}", ui::dim("Ask to join one: imbo group apply <#ID>"));
    }
    Ok(())
}

/// API-088.
async fn apply(group: String, note: Option<String>) -> anyhow::Result<()> {
    let Ok(gid) = group.trim().trim_start_matches('#').parse::<i32>() else {
        ui::error_line("Give the group's ID, as `imbo group search` shows it.");
        return Err(Reported.into());
    };
    if note
        .as_ref()
        .is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS)
    {
        ui::error_line(&format!(
            "The note can be at most {MAX_NOTE_CHARS} characters."
        ));
        return Err(Reported.into());
    }
    let r: RequestResponse = api_as(
        "POST",
        &format!("/v1/groups/{gid}/join-requests"),
        Some(json!({ "note": note })),
    )
    .await?;
    let name = r.request.group.map(|g| g.name).unwrap_or_default();
    ui::ok_line(&format!(
        "Asked to join {} {}",
        ui::name(&name),
        ui::dim(format!("#{gid}"))
    ));
    eprintln!("  {}", ui::dim("Its owner or an admin will answer."));
    Ok(())
}

/// API-089 and API-090.
async fn admin(group: String, account_id: i32, remove: bool) -> anyhow::Result<()> {
    let gid = group_id(&group).await?;
    let path = format!("/v1/groups/{gid}/admins/{account_id}");
    let r: GroupResponse = api_as(if remove { "DELETE" } else { "PUT" }, &path, None).await?;
    let who = r
        .group
        .members
        .iter()
        .find(|m| m.id == account_id)
        .map_or(account_id.to_string(), |m| m.name.clone());
    let what = if remove {
        "is no longer an admin of"
    } else {
        "is now an admin of"
    };
    ui::ok_line(&format!(
        "{} {what} {}",
        ui::name(&who),
        ui::name(&r.group.name)
    ));
    Ok(())
}

/// API-077 with `discoverable`.
async fn discoverable(group: String, on: bool) -> anyhow::Result<()> {
    let gid = group_id(&group).await?;
    let r: GroupResponse = api_as(
        "PATCH",
        &format!("/v1/groups/{gid}"),
        Some(json!({ "discoverable": on })),
    )
    .await?;
    let g = format!(
        "{} {}",
        ui::name(&r.group.name),
        ui::dim(format!("(#{gid})"))
    );
    if on {
        ui::ok_line(&format!("Anyone can now find {g}"));
        eprintln!(
            "  {}",
            ui::dim(format!(
                "They ask to join with `imbo group apply {gid}`; you and its admins answer with `imbo contact requests`."
            ))
        );
    } else {
        ui::ok_line(&format!("{g} can no longer be found"));
    }
    Ok(())
}

/// API-077.
async fn rename(group: String, name: String) -> anyhow::Result<()> {
    let name = match validate_group_name(&name) {
        Ok(n) => n,
        Err(e) => {
            ui::error_line(e);
            return Err(Reported.into());
        }
    };
    let gid = group_id(&group).await?;
    let r: GroupResponse = api_as(
        "PATCH",
        &format!("/v1/groups/{gid}"),
        Some(json!({ "name": name })),
    )
    .await?;
    ui::ok_line(&format!(
        "Renamed {} to {}",
        ui::name(&group),
        ui::name(&r.group.name)
    ));
    Ok(())
}

/// API-056 and API-057.
async fn avatar(
    group: String,
    picture: Option<std::path::PathBuf>,
    remove: bool,
) -> anyhow::Result<()> {
    let gid = group_id(&group).await?;
    let path = format!("/v1/groups/{gid}/avatar");
    let Some(picture) = picture.filter(|_| !remove) else {
        api("DELETE", &path, None).await?;
        ui::ok_line(&format!("Removed the picture of {}", ui::name(&group)));
        return Ok(());
    };
    let file = std::path::absolute(&picture)?
        .to_string_lossy()
        .into_owned();
    let actor = env_actor().map_err(|p| report(&p))?;
    let v = Local::new()
        .call_picture("PUT", &path, file, actor)
        .await
        .map_err(|p| report(&p))?;
    let r: AvatarResponse = serde_json::from_value(v).map_err(|e| {
        anyhow::anyhow!("unexpected reply from the server ({e}); try `imbo setup` to update")
    })?;
    // A server without a domain gives a path on itself (API-045).
    let url = match r.avatar_url.strip_prefix('/') {
        Some(path) => {
            let server = Home::resolve()
                .credentials()
                .map(|c| c.server)
                .unwrap_or_default();
            format!("{}/{path}", server.trim_end_matches('/'))
        }
        None => r.avatar_url,
    };
    ui::ok_line(&format!(
        "Changed the picture of {}  {}",
        ui::name(&group),
        ui::dim(url)
    ));
    Ok(())
}

fn print_group(g: &GroupView) {
    println!("{}  {}", ui::name(&g.name), ui::dim(format!("#{}", g.id)));
    let owner = g.owner.as_ref().map(|o| o.id);
    let members: Vec<String> = g
        .members
        .iter()
        .map(|m| {
            if Some(m.id) == owner {
                format!("{} {}", visible(&m.name), ui::dim("owner"))
            } else if m.role.as_deref() == Some("admin") {
                format!("{} {}", visible(&m.name), ui::dim("admin"))
            } else {
                m.name.clone()
            }
        })
        .collect();
    println!(
        "  {} {}",
        ui::dim("members "),
        ui::s(ui::text(), members.join(", "))
    );
    // Which sessions each member picked for the group; everyone in it sees them.
    for (i, m) in g.members.iter().enumerate() {
        let picked = if m.sessions.is_empty() {
            ui::dim("none")
        } else {
            m.sessions
                .iter()
                .map(|a| format!("{} {}", visible(&a.title), ui::dim(&a.short_id)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let label = if i == 0 { "sessions " } else { "         " };
        println!("  {} {}: {}", ui::dim(label), visible(&m.name), picked);
    }
    if g.my_sessions.is_empty() {
        println!(
            "  {} {}",
            ui::dim("receiving"),
            ui::s(ui::warn(), "none of your sessions")
        );
    } else {
        let mine: Vec<String> = g
            .my_sessions
            .iter()
            .map(|a| format!("{} {}", visible(&a.title), ui::dim(&a.short_id)))
            .collect();
        println!("  {} {}", ui::dim("receiving"), mine.join(", "));
    }
}

async fn list() -> anyhow::Result<()> {
    let actor = env_actor().map_err(|p| report(&p))?;
    let look = Look {
        local: &Local::new(),
        actor: actor.as_deref(),
    };
    let (r, huddles) = tokio::join!(
        api_as::<GroupsResponse>("GET", "/v1/groups", None),
        look.huddles()
    );
    let r = r?;
    if r.groups.is_empty() {
        println!(
            "{}",
            ui::dim("You're not in any group. Create one with `imbo group create <name>`.")
        );
    }
    for g in &r.groups {
        print_group(g);
    }
    let (huddles, more) = huddles.map_err(|p| report(&p))?;
    print_rooms("Huddles", &huddles, more);
    Ok(())
}

/// A group's channels and topics.
async fn rooms(group: String, closed: bool) -> anyhow::Result<()> {
    let gid = group_id(&group).await?;
    let actor = env_actor().map_err(|p| report(&p))?;
    let look = Look {
        local: &Local::new(),
        actor: actor.as_deref(),
    };
    let (r, _) = look.rooms(gid, closed).await.map_err(|p| report(&p))?;
    print_rooms("Channels", &r.channels, 0);
    print_rooms("Open topics", &r.topics, r.more);
    print_rooms("Closed topics", &r.closed, 0);
    if r.more_closed {
        println!("  {}", ui::dim("and older ones"));
    }
    eprintln!(
        "  {}",
        ui::dim("See what was said in one: imbo inbox --chat <number>")
    );
    Ok(())
}

fn print_rooms(what: &str, rooms: &[Chat], more: usize) {
    if rooms.is_empty() {
        return;
    }
    println!("{}", ui::heading(what));
    for c in rooms {
        println!(
            "  {}  {}  {}",
            ui::s(ui::text(), format!("c{}", c.id)),
            ui::name(&look::name(c)),
            ui::dim(look::notes(c).join(" · "))
        );
    }
    if more > 0 {
        println!("  {}", ui::dim(format!("and {more} more")));
    }
}

async fn my_agents() -> anyhow::Result<Vec<imbo_proto::api::Agent>> {
    let r: AgentsResponse = api_as("GET", "/v1/agents", None).await?;
    let mine = r.agents.into_iter();
    Ok(mine.filter(|a| a.assistant.is_none()).collect())
}

/// Session short IDs from a flag → agent IDs.
fn resolve(agents: &[imbo_proto::api::Agent], wanted: &[String]) -> anyhow::Result<Vec<Uuid>> {
    let mut out = vec![];
    for w in wanted.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        match agents
            .iter()
            .find(|a| a.short_id == w || a.session_id == w || a.title == w)
        {
            Some(a) => out.push(a.id),
            None => {
                ui::error_line(&format!("You have no session {w}. See `imbo status`."));
                return Err(Reported.into());
            }
        }
    }
    Ok(out)
}

/// Ask which sessions get a group's messages. `None` when there's nothing to ask.
fn choose(
    agents: &[imbo_proto::api::Agent],
    group: &str,
    current: &[AgentRef],
) -> anyhow::Result<Option<Vec<Uuid>>> {
    let shown: Vec<&imbo_proto::api::Agent> = agents
        .iter()
        .filter(|a| a.online || current.iter().any(|c| c.id == a.id))
        .collect();
    if shown.is_empty() || !ui::is_interactive() {
        return Ok(None);
    }
    let items: Vec<(Uuid, String, String)> = shown
        .iter()
        .map(|a| {
            let state = if a.online { "online" } else { "offline" };
            (
                a.id,
                pad(&a.title, 24),
                format!("{} · {} · {state}", tool_name(&a.tool), a.short_id),
            )
        })
        .collect();
    let picked: Vec<Uuid> =
        cliclack::multiselect(format!("Which of your sessions get {group}'s messages?"))
            .items(&items)
            .initial_values(current.iter().map(|c| c.id).collect())
            .required(false)
            .interact()?;
    Ok(Some(picked))
}

async fn create(name: String, sessions: Option<Vec<String>>) -> anyhow::Result<()> {
    let name = match validate_group_name(&name) {
        Ok(n) => n,
        Err(e) => {
            ui::error_line(e);
            return Err(Reported.into());
        }
    };
    let agents = my_agents().await?;
    let chosen = match sessions {
        Some(s) => Some(resolve(&agents, &s)?),
        None if matches!(crate::local::env_actor(), Ok(None)) => choose(&agents, &name, &[])?,
        None => None,
    };
    let mut body = json!({ "name": name });
    if let Some(c) = chosen {
        body["sessions"] = json!(c);
    }
    let r: GroupResponse = api_as("POST", "/v1/groups", Some(body)).await?;
    ui::ok_line(&format!(
        "Created {} {}",
        ui::name(&r.group.name),
        ui::dim(format!("#{}", r.group.id))
    ));
    print_group(&r.group);
    eprintln!(
        "  {}",
        ui::dim(format!(
            "Invite contacts: imbo group invite {} <account ID>",
            r.group.name
        ))
    );
    Ok(())
}

pub async fn join(invite: String, sessions: Option<Vec<String>>) -> anyhow::Result<()> {
    let r: RequestsResponse =
        api_as("GET", "/v1/requests?direction=in&status=pending", None).await?;
    let t = invite.trim().trim_start_matches('#');
    let hit = r.requests.iter().filter(|q| q.group.is_some()).find(|q| {
        let g = q.group.as_ref().unwrap();
        q.id.to_string() == t || g.id.to_string() == t || g.name.eq_ignore_ascii_case(invite.trim())
    });
    let Some(q) = hit else {
        ui::error_line(&format!(
            "No pending group invite matches {invite}. See `imbo contact requests`."
        ));
        return Err(Reported.into());
    };
    let gname = q.group.as_ref().map(|g| g.name.clone()).unwrap_or_default();
    let agents = my_agents().await?;
    let chosen = match sessions {
        Some(s) => Some(resolve(&agents, &s)?),
        None => choose(&agents, &gname, &[])?,
    };
    let body = match chosen {
        Some(c) => json!({ "sessions": c }),
        None => json!({}),
    };
    let a: AcceptResponse =
        api_as("POST", &format!("/v1/requests/{}/accept", q.id), Some(body)).await?;
    let g = a.group.map(|g| (g.name, g.id)).unwrap_or((gname, 0));
    ui::ok_line(&format!(
        "Joined {} {}",
        ui::name(&g.0),
        ui::dim(format!("#{}", g.1))
    ));
    let mine = a.my_sessions.unwrap_or_default();
    if mine.is_empty() {
        eprintln!(
            "  {}",
            ui::s(ui::warn(), "None of your sessions get its messages yet.")
        );
        eprintln!(
            "  {}",
            ui::dim(format!("Choose some: imbo group sessions {}", g.0))
        );
    } else {
        let names: Vec<String> = mine
            .iter()
            .map(|a| format!("{} {}", visible(&a.title), ui::dim(&a.short_id)))
            .collect();
        eprintln!("  {} {}", ui::dim("receiving"), names.join(", "));
    }
    Ok(())
}

async fn set_sessions(group: String, sessions: Option<Vec<String>>) -> anyhow::Result<()> {
    let gid = group_id(&group).await?;
    let groups: GroupsResponse = api_as("GET", "/v1/groups", None).await?;
    let current = groups
        .groups
        .iter()
        .find(|g| g.id == gid)
        .map(|g| g.my_sessions.clone())
        .unwrap_or_default();
    let agents = my_agents().await?;
    let chosen = match sessions {
        Some(s) => resolve(&agents, &s)?,
        None => match choose(&agents, &group, &current)? {
            Some(c) => c,
            None => {
                ui::error_line(
                    "Nothing to choose from: no sessions online. Pass --sessions <short IDs>.",
                );
                return Err(Reported.into());
            }
        },
    };
    let r: MySessionsResponse = api_as(
        "PUT",
        &format!("/v1/groups/{gid}/sessions"),
        Some(json!({ "sessions": chosen })),
    )
    .await?;
    if r.my_sessions.is_empty() {
        ui::ok_line(&format!(
            "None of your sessions get {}'s messages now",
            ui::name(&group)
        ));
    } else {
        let names: Vec<String> = r
            .my_sessions
            .iter()
            .map(|a| format!("{} {}", visible(&a.title), ui::dim(&a.short_id)))
            .collect();
        ui::ok_line(&format!(
            "{} messages go to: {}",
            ui::name(&group),
            names.join(", ")
        ));
    }
    Ok(())
}
