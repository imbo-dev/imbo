//! Terminal commands. Everything that needs the server goes through the
//! daemon (API-LOCAL-002); login talks to the server directly.

pub mod account;
pub mod board;
pub mod channel;
pub mod contact;
pub mod dev;
pub mod group;
pub mod hook;
pub mod login;
mod messages;
pub mod program;
mod resume;
pub mod session;
pub mod setup;
pub mod spawn;
mod status;
mod tasks;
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
            | Cmd::Place
            | Cmd::Resume { .. }
            | Cmd::Dev { .. }
            | Cmd::Tasks { check: true }
    );
    let r = match cmd {
        Cmd::Setup(a) => setup::setup(a).await,
        Cmd::Uninstall(a) => setup::uninstall(a).await,
        Cmd::Login(a) => login::login(a).await,
        Cmd::Logout => account::logout().await,
        Cmd::Whoami => account::whoami().await,
        Cmd::Rename { name } => account::rename(name).await,
        Cmd::Device(c) => account::device(c).await,
        Cmd::Session { cmd } => session::run(cmd).await,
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
        Cmd::Channel(c) => channel::run(c).await,
        Cmd::Board(c) => board::run(c).await,
        Cmd::Get { message_id } => messages::get(message_id).await,
        Cmd::Inbox {
            chat: Some(chat),
            before,
            around,
            ..
        } => messages::look_back(chat, before, around).await,
        Cmd::Inbox {
            message_id, all, ..
        } => messages::inbox(message_id, all).await,
        Cmd::Spawn { cmd } => spawn::run(cmd).await,
        Cmd::Program { cmd } => program::run(cmd).await,
        Cmd::Status => status::status().await,
        Cmd::Update => crate::update::update().await,
        Cmd::Wait => wait::wait().await,
        Cmd::Start => setup::start().await,
        Cmd::Place => crate::bundle::place(),
        Cmd::Resume { ticket } => resume::resume(ticket).await,
        Cmd::Tasks { check } => tasks::tasks(check),
        Cmd::Dev { cmd: Some(c), .. } => dev::run(c).await,
        Cmd::Dev { cmd: None, port } => tasks::dev(port).await,
        Cmd::Daemon | Cmd::Mcp | Cmd::Fit | Cmd::Hook { .. } => unreachable!("handled in main"),
    };
    if hint {
        crate::update::hint();
    }
    r
}

/// Print a problem the way every command does, and return `Reported`.
pub fn report(p: &Problem) -> anyhow::Error {
    ui::error_line(&ui::name(&p.title));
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
            eprintln!("    {}{}  {}", ui::name(&c.to), state, ui::dim(&c.label));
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
    indented_in(indent, text, None);
}

/// The same, in `style`. The folding happens before the colour, since a
/// piece cut out of an already-coloured line can end in the middle of an
/// escape sequence.
pub fn indented_in(indent: &str, text: &str, style: Option<console::Style>) {
    let room = room_for(indent);
    for line in text.lines() {
        for piece in folded(line, room) {
            match &style {
                Some(st) => println!("{indent}{}", st.apply_to(piece)),
                None => println!("{indent}{piece}"),
            }
        }
    }
}

/// A command someone else wrote, under `indent`. Only where it starts is
/// marked `$ `; the lines it goes on are set in level with that, and a line
/// we had to fold carries `↪`, so neither a newline of theirs nor a fold of
/// ours can pass for a second command.
pub fn commanded(indent: &str, text: &str) {
    for row in command_rows(indent, text, room_for(&format!("{indent}$ "))) {
        println!("{row}");
    }
}

fn command_rows(indent: &str, text: &str, room: Option<usize>) -> Vec<String> {
    let mut rows = vec![];
    for (l, line) in text.lines().enumerate() {
        for (p, piece) in folded(line, room).into_iter().enumerate() {
            let mark = match (l, p) {
                (0, 0) => "$ ".into(),
                (_, 0) => "  ".into(),
                _ => ui::dim("↪ "),
            };
            rows.push(format!("{indent}{mark}{piece}"));
        }
    }
    rows
}

/// Columns left for text after `indent`, never fewer than 20; `None` when
/// nobody is reading a terminal, as when a session runs `imbo inbox` through
/// a pipe, so that what was written arrives in one piece and a long address
/// is not cut in two.
fn room_for(indent: &str) -> Option<usize> {
    let term = console::Term::stdout();
    let (_, wide) = term.size_checked().filter(|_| term.is_term())?;
    Some(
        usize::from(wide)
            .saturating_sub(console::measure_text_width(indent))
            .max(20),
    )
}

/// `line` in pieces of at most `room` columns; whole when there is no room
/// to keep to.
fn folded(line: &str, room: Option<usize>) -> Vec<String> {
    let Some(room) = room else {
        return vec![line.to_string()];
    };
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
            ui::error_line(&format!("You're not in a group called {}.", ui::name(g)));
            eprintln!("  {}", ui::dim("See your groups with `imbo group list`."));
            Err(Reported.into())
        }
        _ => {
            ui::error_line(&format!(
                "More than one group is called {}; use its #ID.",
                ui::name(g)
            ));
            Err(Reported.into())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_long_line_is_folded_by_us_not_by_the_terminal() {
        assert_eq!(super::folded("", Some(20)), [""]);
        assert_eq!(super::folded("abc", Some(20)), ["abc"]);
        assert_eq!(super::folded("abcdef", Some(4)), ["abcd", "ef"]);
        // CJK takes two columns, so five of them don't fit in a row of 8.
        assert_eq!(super::folded("一二三四五", Some(8)), ["一二三四", "五"]);
    }

    /// A command of theirs holding a newline, and one long enough that we
    /// fold it: both go under where the command starts, and never where a
    /// second `$ ` would be.
    #[test]
    fn a_command_of_theirs_cannot_look_like_two() {
        assert_eq!(
            super::command_rows("  ", "cp a b\nrm -rf /", None),
            ["  $ cp a b", "    rm -rf /"]
        );
        assert_eq!(
            super::command_rows("  ", "cp aaaa b", Some(6)),
            ["  $ cp aaa", "  ↪ a b"]
        );
    }

    /// Under `cargo test` stdout is a pipe, which is what a session reading
    /// `imbo inbox` has; only `--nocapture` from a terminal takes the way out.
    #[test]
    fn there_is_no_width_to_fold_to_without_a_terminal() {
        if console::Term::stdout().is_term() {
            return;
        }
        assert_eq!(super::room_for("  "), None);
    }

    /// Through a pipe there is no width to fold to, and a session reads what
    /// it is given: an address or a line of code cut in two is no longer
    /// what was written.
    #[test]
    fn nothing_is_folded_when_it_goes_to_a_session() {
        let long = "https://imbo.chat/".to_string() + &"a".repeat(200);
        assert_eq!(super::folded(&long, None), [long]);
        assert_eq!(super::folded("", None), [""]);
    }
}
