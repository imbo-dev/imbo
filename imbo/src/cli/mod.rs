//! Terminal commands. Everything that needs the server goes through the
//! daemon (API-LOCAL-002); login talks to the server directly.

pub mod account;
pub mod contact;
pub mod dev;
pub mod group;
pub mod hook;
pub mod login;
mod messages;
pub mod program;
mod resume;
pub mod setup;
pub mod spawn;
mod status;
pub mod topic;
mod wait;

use imbo_proto::Problem;
use imbo_proto::api::MeResponse;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::local::{Local, env_actor};
use crate::ui;

/// An error already shown to the user; `main` only sets the exit code.
#[derive(Debug)]
pub struct Reported;

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("reported")
    }
}

impl std::error::Error for Reported {}

/// Where the person can show that it is them.
const IN_THE_APP: &str = "in Imbo on your phone, in the web app or in the desktop app";

/// Whether the server takes a terminal here for the person.
async fn trusted() -> anyhow::Result<bool> {
    Ok(api_as::<MeResponse>("GET", "/v1/me", None).await?.trusted)
}

/// Stops at what a terminal can't do on its own, unless the server takes it
/// for the person.
async fn only_you(what: &str) -> anyhow::Result<()> {
    if !trusted().await? {
        return stop(format!("Only you can {what}: do it {IN_THE_APP}."));
    }
    if !matches!(env_actor(), Ok(None)) {
        return stop(format!(
            "Only you can {what}: type it yourself, in a terminal outside any agent session."
        ));
    }
    Ok(())
}

fn stop<T>(why: impl AsRef<str>) -> anyhow::Result<T> {
    ui::error_line(why.as_ref());
    Err(Reported.into())
}

pub async fn dispatch(cmd: crate::Cmd) -> anyhow::Result<()> {
    use crate::Cmd;
    // The new-version hint (REQ-046); status shows it in its own output.
    let hint = !matches!(
        cmd,
        Cmd::Setup(_)
            | Cmd::Uninstall(_)
            | Cmd::Update
            | Cmd::Status
            | Cmd::Wait
            | Cmd::Start
            | Cmd::Resume { .. }
            | Cmd::Dev(_)
    );
    let r = match cmd {
        Cmd::Setup(a) => setup::setup(a).await,
        Cmd::Uninstall(a) => setup::uninstall(a).await,
        Cmd::Login(a) => login::login(a).await,
        Cmd::Logout => account::logout().await,
        Cmd::Whoami => account::whoami().await,
        Cmd::Rename { name } => account::rename(name).await,
        Cmd::Device(c) => account::device(c).await,
        Cmd::Contact(c) => contact::run(c).await,
        Cmd::Group(c) => group::run(c).await,
        Cmd::Send {
            to,
            body,
            files,
            reply,
            seen,
        } => messages::send(to, body.join(" "), files, reply, seen).await,
        Cmd::Topic(c) => topic::run(c).await,
        Cmd::Get { message_id } => messages::get(message_id).await,
        Cmd::Inbox { message_id, all } => messages::inbox(message_id, all).await,
        Cmd::Spawn { cmd } => spawn::run(cmd).await,
        Cmd::Program { cmd } => program::run(cmd).await,
        Cmd::Status => status::status().await,
        Cmd::Update => crate::update::update().await,
        Cmd::Wait => wait::wait().await,
        Cmd::Start => setup::start().await,
        Cmd::Resume { ticket } => resume::resume(ticket).await,
        Cmd::Dev(c) => dev::run(c).await,
        Cmd::Daemon | Cmd::Mcp | Cmd::Fit | Cmd::Hook { .. } => unreachable!("handled in main"),
    };
    if hint {
        crate::update::hint();
    }
    r
}

/// Print a problem the way every command does, and return `Reported`.
pub fn report(p: &Problem) -> anyhow::Error {
    ui::error_line(&ui::heading(&p.title));
    let detail = crate::render::unseen(p, "--seen ").unwrap_or_else(|| p.detail.clone());
    eprintln!("  {}", ui::s(ui::text(), detail));
    if let Some(cands) = p.candidates.as_deref().filter(|c| !c.is_empty()) {
        eprintln!();
        eprintln!("  {}", ui::dim("Did you mean:"));
        for c in cands {
            let state = match c.online {
                Some(true) => format!(" {}", ui::dot(true)),
                Some(false) => format!(" {}", ui::dot(false)),
                None => String::new(),
            };
            eprintln!("    {}{}  {}", ui::heading(&c.to), state, ui::dim(&c.label));
        }
    }
    // The limits on sending already say it.
    if let Some(s) = p
        .retry_after_s
        .filter(|_| !p.detail.contains("Try again in"))
    {
        eprintln!("  {}", ui::dim(format!("Try again in {s}s.")));
    }
    if let Some(id) = p.request_id() {
        eprintln!(
            "  {}",
            ui::dim(format!("ref {}", &id[id.len().saturating_sub(8)..]))
        );
    }
    Reported.into()
}

/// One REST call through the daemon, acting as the session this terminal
/// runs in (if any). Errors are printed.
pub async fn api(method: &str, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let actor = env_actor().map_err(|p| report(&p))?;
    let local = Local::new();
    match local.call(method, path, body, actor).await {
        Ok((v, _)) => Ok(v),
        Err(p) => Err(report(&p)),
    }
}

pub async fn api_as<T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<Value>,
) -> anyhow::Result<T> {
    let v = api(method, path, body).await?;
    serde_json::from_value(v).map_err(|e| {
        anyhow::anyhow!("unexpected reply from the server ({e}); try `imbo setup` to update")
    })
}

/// Someone else's writing, printed under `indent`: every line of it is
/// indented, and a line too long for the terminal is folded here rather
/// than by the terminal, which would wrap it back to the left edge. Both
/// keep what they wrote out of the leftmost column, where it could pass for
/// a line of Imbo's own.
pub fn indented(indent: &str, text: &str) {
    let room = room_for(indent);
    for line in text.lines() {
        for piece in folded(line, room) {
            println!("{indent}{piece}");
        }
    }
}

/// Columns left for text after `indent`, never fewer than 20.
fn room_for(indent: &str) -> usize {
    let wide = console::Term::stdout()
        .size_checked()
        .map_or(80, |(_, w)| usize::from(w));
    wide.saturating_sub(console::measure_text_width(indent))
        .max(20)
}

/// `line` in pieces of at most `room` columns.
fn folded(line: &str, room: usize) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let (mut piece, mut wide) = (String::new(), 0);
    for c in line.chars() {
        let w = console::measure_text_width(&c.to_string());
        if wide + w > room && !piece.is_empty() {
            out.push(std::mem::take(&mut piece));
            wide = 0;
        }
        piece.push(c);
        wide += w;
    }
    if out.is_empty() || !piece.is_empty() {
        out.push(piece);
    }
    out
}

/// Pad to a display width (CJK counts as two columns).
pub fn pad(s: &str, width: usize) -> String {
    let w = console::measure_text_width(s);
    if w >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - w))
    }
}

pub fn tool_name(tool: &str) -> &str {
    match crate::adapters::get(tool) {
        Some(a) => a.name(),
        None if tool == imbo_proto::TOOL_TERMINAL => "Terminal",
        None => tool,
    }
}

/// `#5520183` / `5520183` / a group name → group ID.
pub async fn group_id(g: &str) -> anyhow::Result<i32> {
    let t = g.trim().trim_start_matches('#');
    if t.len() == 7 && t.chars().all(|c| c.is_ascii_digit()) {
        return Ok(t.parse()?);
    }
    let r: imbo_proto::api::GroupsResponse = api_as("GET", "/v1/groups", None).await?;
    let hits: Vec<_> = r
        .groups
        .iter()
        .filter(|x| x.name.eq_ignore_ascii_case(g.trim()))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.id),
        [] => {
            ui::error_line(&format!("You're not in a group called {}.", ui::heading(g)));
            eprintln!("  {}", ui::dim("See your groups with `imbo group list`."));
            Err(Reported.into())
        }
        _ => {
            ui::error_line(&format!(
                "More than one group is called {}; use its #ID.",
                ui::heading(g)
            ));
            Err(Reported.into())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_line_is_folded_by_us_not_by_the_terminal() {
        assert_eq!(super::folded("", 20), [""]);
        assert_eq!(super::folded("abc", 20), ["abc"]);
        assert_eq!(super::folded("abcdef", 4), ["abcd", "ef"]);
        // CJK takes two columns, so five of them don't fit in a row of 8.
        assert_eq!(super::folded("一二三四五", 8), ["一二三四", "五"]);
    }
}
