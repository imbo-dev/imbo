//! `imbo setup` and `imbo uninstall` (FLOW-ONBOARD, REQ-001, REQ-027).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Args;
use imbo_proto::local::{DaemonStatus, LocalRequest};
use imbo_proto::{ErrorCode, TOOL_CLAUDE, TOOL_CODEX, TOOL_CURSOR, TOOL_OPENCODE};

use super::Reported;
use super::login::{choose_server, need_terminal, reload_daemon, sign_in};
use crate::adapters::homes::{self, Homes, Row};
use crate::adapters::{self, Adapter, Install};
use crate::local::Local;
use crate::paths::{Credentials, Home, exe, tilde};
use crate::{net, service, ui};

/// How long the daemon may take to start: on a Mac at a load of 130 it took
/// longer than 5 s.
const STARTS: Duration = Duration::from_secs(20);
/// And to connect once it runs.
const CONNECTS: Duration = Duration::from_secs(10);

#[derive(Args)]
pub struct SetupArgs {
    /// Server to use (default https://api.imbo.dev).
    #[arg(long)]
    pub server: Option<String>,
    /// Connect every folder a tool keeps its settings in, not only the one
    /// this terminal uses.
    #[arg(long)]
    pub all_folders: bool,
    /// Run by `imbo update` with the new program: restart the daemon and
    /// reconnect the tools the last setup connected, without asking.
    #[arg(long, hide = true)]
    pub refresh: bool,
    /// Run by the desktop App after it replaced the program: only reconnect
    /// those tools.
    #[arg(long, hide = true)]
    pub reconnect: bool,
}

#[derive(Args)]
pub struct UninstallArgs {
    /// Don't ask for confirmation.
    #[arg(long, short)]
    pub yes: bool,
}

/// A step shown with a spinner while it runs. cliclack prints nothing of a
/// spinner, its result line included, when stderr isn't a terminal; there
/// the result is printed as a log line instead.
struct Step(Option<cliclack::ProgressBar>);

impl Step {
    fn start(msg: impl std::fmt::Display) -> Self {
        if !console::Term::stderr().is_term() {
            return Step(None);
        }
        let sp = cliclack::spinner();
        sp.start(msg);
        Step(Some(sp))
    }

    fn done(self, msg: impl std::fmt::Display) {
        match self.0 {
            Some(sp) => sp.stop(msg),
            None => {
                let _ = cliclack::log::success(msg);
            }
        }
    }

    fn fail(self, msg: impl std::fmt::Display) {
        match self.0 {
            Some(sp) => sp.error(msg),
            None => {
                let _ = cliclack::log::error(msg);
            }
        }
    }
}

pub(super) async fn daemon_status() -> Option<DaemonStatus> {
    let res = Local::new()
        .send_with(&LocalRequest::Status, Duration::from_secs(3))
        .await
        .ok()?;
    serde_json::from_value(res.body).ok()
}

/// Whether the server no longer takes this sign-in. No while it can't be asked.
async fn signed_out(c: &Credentials) -> bool {
    net::request(&c.server, "GET", "/v1/me", Some(&c.token), None, None)
        .await
        .is_err_and(|p| p.is(ErrorCode::Unauthorized))
}

pub async fn setup(a: SetupArgs) -> anyhow::Result<()> {
    let home = Home::resolve();
    home.ensure()?;
    if a.refresh {
        return refresh(&home).await;
    }
    if a.reconnect {
        reconnect(&home);
        let _ = Local::new().send(&LocalRequest::ToolsChanged).await;
        return Ok(());
    }
    // The person uses the command line themselves now: it outlives the App.
    let _ = std::fs::remove_file(home.brought_path());
    cliclack::intro(ui::heading("imbo setup"))?;
    let all_folders = a.all_folders;
    let server = choose_server(&home, a.server)?;

    // 1. Sign in, unless this computer already is (on the same server).
    // Signed out from the App, it still has its credentials.
    let kept = home.credentials().filter(|c| c.server == server);
    let out = match &kept {
        Some(c) => signed_out(c).await,
        None => false,
    };
    let creds = match kept.filter(|_| !out) {
        Some(c) => {
            cliclack::log::success(format!(
                "Signed in as {} {}  {}",
                ui::name(&c.name),
                ui::dim(format!("· {}", c.account_id)),
                ui::dim("skipping sign-in")
            ))?;
            c
        }
        None => {
            need_terminal("imbo setup")?;
            if out {
                cliclack::log::info("This computer was signed out.")?;
            }
            sign_in(&home, &server, None).await?
        }
    };

    // 2. Background daemon.
    let sp = Step::start("Starting the background daemon");
    let how = match service::install(&home) {
        Ok(h) => h,
        Err(e) => {
            sp.fail(format!("Couldn't start the daemon: {e:#}"));
            return Err(Reported.into());
        }
    };
    reload_daemon().await;
    let mut until = Instant::now() + STARTS;
    let mut runs = false;
    let st = loop {
        let st = daemon_status().await;
        if st.is_some() && !runs {
            runs = true;
            until = Instant::now() + CONNECTS;
        }
        if st.as_ref().is_some_and(|s| s.connected) || Instant::now() >= until {
            break st;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    match &st {
        Some(s) if s.connected => sp.done(format!(
            "Background daemon running  {}",
            ui::dim(format!("{how} · connected to {}", s.server))
        )),
        Some(s) => sp.done(format!(
            "{}  {}",
            ui::s(ui::warn(), "Background daemon running, not connected yet"),
            ui::dim(s.last_error.clone().unwrap_or_default())
        )),
        None => {
            sp.fail("The background daemon didn't start. See ~/.imbo/logs/daemon.log");
            return Err(Reported.into());
        }
    }
    if how == "systemd" && service::in_wsl() {
        cliclack::log::info(format!(
            "WSL shuts down about 15 seconds after you close its last window, and Imbo goes offline with it.\n{}",
            ui::dim(
                "To keep Imbo online, turn on Keep WSL running: Start menu › WSL Settings › Optional Features"
            )
        ))?;
    } else if how == "systemd" && service::ends_at_logout() {
        cliclack::log::info(format!(
            "Imbo runs while you're logged in to this computer.\n{}",
            ui::dim("To keep it running after you log out: `sudo loginctl enable-linger $USER`")
        ))?;
    }

    // 3. Tools. In a terminal the user ticks the ones they use; the list of
    // changes shown next is what they agree to (ADR-013). Otherwise every
    // installed tool is connected.
    let mut chosen: Vec<(&dyn Adapter, PathBuf)> = vec![];
    let mut missing = vec![];
    for a in adapters::all() {
        match a.find() {
            Install::Found(bin) => chosen.push((*a, bin)),
            Install::Missing => missing.push(*a),
            Install::Unsupported(why) => {
                cliclack::log::warning(format!("{} skipped  {}", a.listed(), ui::dim(why)))?
            }
            Install::NeedsCli { app, cli } => cliclack::log::info(format!(
                "{app}  {}",
                ui::dim(format!(
                    "Imbo can't connect the App yet. Install its CLI, `{cli}`, then run `imbo setup` again."
                ))
            ))?,
        }
    }
    let again = ui::dim("Install one, then run `imbo setup` again.");
    match (names_of(missing), chosen.is_empty()) {
        (None, _) => {}
        (Some(names), true) => cliclack::log::warning(format!(
            "Nothing to connect on this computer yet.\nImbo works with {names}.\n{again}"
        ))?,
        (Some(names), false) => {
            cliclack::log::info(format!("Imbo also works with {names}.\n{again}"))?
        }
    }
    if !chosen.is_empty() && console::Term::stderr().is_term() {
        let mut pick = cliclack::multiselect("Which tools do you use Imbo in?").required(false);
        for (a, _) in &chosen {
            pick = pick.item(a.id(), a.listed(), "");
        }
        let ticked = chosen.iter().map(|(a, _)| a.id()).collect();
        let picked = pick.initial_values(ticked).interact()?;
        chosen.retain(|(a, _)| picked.contains(&a.id()));
    }
    let asked = |question: &str| -> anyhow::Result<bool> {
        Ok(console::Term::stderr().is_term()
            && cliclack::confirm(question)
                .initial_value(false)
                .interact()?)
    };
    let mut agreed = vec![];
    for (a, bin) in chosen {
        let more = a.more(&home);
        if let Some(m) = more.as_ref().filter(|m| !m.optional)
            && !asked(&m.question)?
        {
            cliclack::log::warning(format!("{} skipped  {}", a.listed(), ui::dim(NEEDS_YES)))?;
            continue;
        }
        agreed.push((a, bin, more.filter(|m| m.optional)));
    }
    // With each, the folders besides this terminal's that are connected too,
    // and those left alone.
    let chosen: Vec<_> = agreed
        .into_iter()
        .map(|(a, bin, more)| {
            let (mut also, mut rest) = other_folders(&home, a);
            if all_folders {
                also.append(&mut rest);
            }
            (a, bin, more, also, rest)
        })
        .collect();
    let changes = chosen.iter().map(|(a, _, _, also, _)| changes_of(*a, also));
    let changes: Vec<String> = changes.collect();
    if !changes.is_empty() {
        cliclack::log::info(format!(
            "Changing these so Imbo's tools run without asking each time:\n{}",
            changes.join("\n")
        ))?;
    }
    let mut connected = vec![];
    for (a, bin, more, also, rest) in &chosen {
        let sp = Step::start(format!("Connecting {}", a.listed()));
        match adapters::connect(&home, *a, bin, &[]) {
            Ok(done) => {
                connected.push(a.id());
                sp.done(format!(
                    "{} connected  {}",
                    a.listed(),
                    ui::dim(done.detail)
                ));
                if let Some(w) = done.warning {
                    cliclack::log::warning(w)?;
                }
                if let Some(m) = more {
                    cliclack::log::remark(if asked(&m.question)? {
                        a.set_more(&home)
                            .map(String::from)
                            .unwrap_or_else(|e| format!("{e}  {}", ui::dim(m.unset)))
                    } else {
                        m.unset.into()
                    })?;
                }
            }
            Err(e) => sp.fail(format!("{}: {e}", a.listed())),
        }
        if !rest.is_empty() {
            let n = rest.len();
            cliclack::log::info(format!(
                "{} keeps settings in {n} more {}: {}\n{}",
                a.listed(),
                if n == 1 { "folder" } else { "folders" },
                in_line(rest),
                ui::dim(
                    "Sessions opened with those aren't connected. `imbo setup --all-folders` connects them too."
                )
            ))?;
        }
        for row in also {
            let sp = Step::start(format!("Connecting {} in {}", a.listed(), tilde(&row.dir)));
            match adapters::connect(&home, *a, bin, &row.dirs()) {
                Ok(done) => {
                    if !connected.contains(&a.id()) {
                        connected.push(a.id());
                    }
                    sp.done(format!("{} connected in {}", a.listed(), tilde(&row.dir)));
                    if let Some(w) = done.warning {
                        cliclack::log::warning(w)?;
                    }
                }
                Err(e) => sp.fail(format!("{}: {e}", a.listed())),
            }
        }
    }
    home.save_tools(&connected);
    let _ = Local::new().send(&LocalRequest::ToolsChanged).await;
    if !connected.is_empty() {
        cliclack::log::remark(ui::dim(
            "Sessions that were already open pick Imbo up after a restart.",
        ))?;
        for app in chosen.iter().filter_map(|(a, ..)| a.restart(&[])) {
            cliclack::log::remark(format!("{app} is open. Quit it and open it again."))?;
        }
    }
    if let Some(line) = path_line() {
        cliclack::log::warning(format!(
            "`imbo` isn't on your PATH yet. Add it, then open a new terminal:\n{line}"
        ))?;
    }
    cliclack::outro(format!(
        "You're {} · account ID {}  {}",
        ui::name(&creds.name),
        ui::s(ui::ok(), creds.account_id),
        ui::dim("share the ID so people can add you · `imbo whoami`")
    ))?;
    Ok(())
}

/// `imbo start`: leave a daemon that is at least this new alone; otherwise
/// this program takes its place.
pub async fn start() -> anyhow::Result<()> {
    if let Some(app) = crate::bundle::app() {
        return crate::bundle::start(&app).await;
    }
    let home = Home::resolve();
    // Not through `Local`, which wouldn't start one before a sign-in, and
    // would start the installed one, perhaps older, after it.
    let running = match imbo_proto::socket::connect(home.socket()).await {
        Ok(_) => daemon_status().await,
        Err(_) => None,
    };
    let same = |p: &PathBuf| p.canonicalize().ok() == exe().canonicalize().ok();
    if running.is_some_and(|s| !crate::update::newer(crate::VERSION, &s.version))
        && service::registered(&home).is_none_or(|r| same(&r.program))
    {
        return Ok(());
    }
    service::install(&home)?;
    let since = Instant::now();
    while since.elapsed() < STARTS {
        if imbo_proto::socket::connect(home.socket()).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!(
        "the background daemon didn't start; see {}",
        home.logs().join("daemon.log").display()
    )
}

pub async fn uninstall(a: UninstallArgs) -> anyhow::Result<()> {
    let home = Home::resolve();
    if !a.yes && ui::is_interactive() {
        let tools = home.tools();
        let on = adapters::all()
            .iter()
            .filter(|a| tools.contains(&a.id().into()));
        let names: Vec<&str> = on.map(|a| a.name()).collect();
        let go: bool = cliclack::confirm(match names[..] {
            [] => "Stop the daemon and sign this computer out?".into(),
            _ => format!(
                "Disconnect {}, stop the daemon and sign this computer out?",
                and_list(&names)
            ),
        })
        .initial_value(true)
        .interact()?;
        if !go {
            return Ok(());
        }
    }
    for a in adapters::all() {
        let bin = match a.find() {
            Install::Found(b) => Some(b),
            _ => None,
        };
        a.disconnect(&home, bin.as_deref());
        let left = a.left(&home);
        for (file, what) in &left {
            ui::warn_line(&format!(
                "{}: Imbo is still in {}  {}",
                a.name(),
                tilde(file),
                ui::dim(format!("delete {what} there"))
            ));
        }
        if left.is_empty() && bin.is_some() {
            ui::ok_line(&format!("{} disconnected", a.name()));
        }
    }
    if let Some(creds) = home.credentials() {
        let local = Local::new();
        let call = local.call("POST", "/v1/auth/logout", None, None);
        match home.sign_out_here(creds.account_id, call).await {
            Ok(_) => ui::ok_line("Signed out on the server"),
            Err(p) => ui::warn_line(&format!(
                "Couldn't sign out on the server ({}); signed out locally",
                p.title
            )),
        }
        home.clear_credentials();
    }
    service::uninstall(&home);
    let _ = std::fs::remove_file(home.socket());
    let _ = std::fs::remove_file(home.tools_path());
    ui::ok_line("Background daemon stopped and removed");
    let (bin, dir) = (exe(), home.dir.display());
    let delete = if cfg!(windows) {
        format!(
            "Remove-Item -Recurse -Force \"{}\", \"{dir}\"",
            bin.with_file_name("imbo*.exe").display()
        )
    } else {
        format!("rm {} && rm -rf {dir}", bin.display())
    };
    eprintln!(
        "  {}",
        ui::dim(format!("To delete the program too: {delete}"))
    );
    Ok(())
}

/// The files connecting `a` changes, on one line, and on one more for each
/// folder of `also` those there: all of them, as they are what is agreed to.
fn changes_of(a: &dyn Adapter, also: &[Row]) -> String {
    let files = a.changes().into_iter();
    let files: Vec<_> = files
        .map(|(path, what)| format!("{}  {what}", tilde(&path)))
        .collect();
    let mut lines = vec![format!("{}  {}", a.name(), files.join("; "))];
    for (h, row) in also.iter().filter_map(|row| Some((a.homes()?, row))) {
        let there = h.changes_in(&row.dir).into_iter();
        let there: Vec<_> = there.map(|(path, _)| tilde(&path)).collect();
        lines.push(format!("  the same in {}", there.join(", ")));
    }
    lines.join("\n")
}

/// Said of a tool whose `more` got no yes.
const NEEDS_YES: &str = "Imbo needs that setting; run `imbo setup` again to turn it on";

/// `imbo setup --refresh`, run by the new program after `imbo update`.
async fn refresh(home: &Home) -> anyhow::Result<()> {
    if home.credentials().is_none() {
        ui::ok_line("Not signed in on this computer · run `imbo setup` to sign in");
        return Ok(());
    }
    let how = match service::install(home) {
        Ok(h) => h,
        Err(e) => {
            ui::error_line(&format!("Couldn't restart the daemon: {e:#}"));
            return Err(Reported.into());
        }
    };
    ui::ok_line(&format!("Background daemon restarted  {}", ui::dim(how)));
    if reconnect(home) {
        eprintln!(
            "  {}",
            ui::dim("Sessions that were already open use the new version after a restart.")
        );
    }
    Ok(())
}

/// The folders `a` keeps its settings in besides the one this terminal uses,
/// but for copies someone put aside: those Imbo is connected in, and the rest.
fn other_folders(home: &Home, a: &dyn Adapter) -> (Vec<Row>, Vec<Row>) {
    let Some(h) = a.homes() else {
        return Default::default();
    };
    let mut rows = homes::find(h, &[]);
    let own = homes::settings_of(h, &h.own());
    rows.retain(|row| homes::settings_of(h, &row.dir) != own && !homes::is_copy(&row.dir));
    rows.into_iter().partition(|row| h.has_imbo(home, &row.dir))
}

/// Folders in one line, a long list as its first and a number.
fn in_line(rows: &[Row]) -> String {
    let shown: Vec<String> = rows.iter().take(3).map(|r| tilde(&r.dir)).collect();
    match rows.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// Where Imbo is in `a` now, for connecting it again: the folders it is
/// connected in, or whichever the tool uses.
fn places(home: &Home, a: &dyn Adapter) -> Vec<Vec<PathBuf>> {
    let of = |h: &dyn Homes| -> Vec<Vec<PathBuf>> {
        let rows = homes::find(h, &[]).into_iter();
        let had = rows.filter(|row| h.has_imbo(home, &row.dir));
        had.map(|row| row.dirs()).collect()
    };
    let had = a.homes().map(of).unwrap_or_default();
    if had.is_empty() { vec![vec![]] } else { had }
}

/// Connect the tools the last setup connected again; whether any was.
fn reconnect(home: &Home) -> bool {
    let mut reconnected = false;
    for id in home.tools() {
        let Some(a) = adapters::get(&id) else {
            continue;
        };
        match a.find() {
            Install::Found(_) if a.more(home).is_some_and(|m| !m.optional) => {
                ui::warn_line(&format!("{} skipped  {}", a.listed(), ui::dim(NEEDS_YES)))
            }
            Install::Found(bin) => {
                let places = places(home, a);
                let several = places.len() > 1;
                for dirs in places {
                    let at = dirs.first().filter(|_| several);
                    let at = at.map_or(String::new(), |d| format!(" in {}", tilde(d)));
                    match adapters::connect(home, a, &bin, &dirs) {
                        Ok(done) => {
                            reconnected = true;
                            ui::ok_line(&format!(
                                "{} reconnected{at}  {}",
                                a.listed(),
                                ui::dim(done.detail)
                            ));
                            if let Some(w) = done.warning {
                                ui::warn_line(&w);
                            }
                        }
                        Err(e) => ui::error_line(&format!("{}: {e}", a.listed())),
                    }
                }
            }
            Install::Unsupported(why) => {
                ui::warn_line(&format!("{} skipped  {}", a.listed(), ui::dim(why)))
            }
            _ => ui::warn_line(&format!("{} is no longer installed, skipped", a.listed())),
        }
    }
    reconnected
}

/// Tools in one line: the best known by name, the others as a number.
fn names_of(mut tools: Vec<&dyn Adapter>) -> Option<String> {
    let known = [TOOL_CLAUDE, TOOL_CODEX, TOOL_CURSOR, TOOL_OPENCODE];
    tools.sort_by_key(|t| {
        known
            .iter()
            .position(|k| *k == t.id())
            .unwrap_or(known.len())
    });
    let more = format!("{} more", tools.len().saturating_sub(3));
    let mut names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    if names.len() > 4 {
        names.splice(3.., [more.as_str()]);
    }
    (!names.is_empty()).then(|| and_list(&names))
}

/// What to add to the shell for `imbo` to be found there, `None` when it is:
/// the installer says it too, by now a screen or two up. The App's own copy
/// isn't for typing.
fn path_line() -> Option<String> {
    let exe = exe();
    let dir = exe.parent()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found =
        std::env::split_paths(&path).any(|p| p.canonicalize().ok() == dir.canonicalize().ok());
    if found || crate::bundle::app().is_some() {
        return None;
    }
    if cfg!(windows) {
        let dir = dir.display();
        return Some(format!(
            "[Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path', 'User') + ';{dir}', 'User')"
        ));
    }
    let shell = std::env::var("SHELL").unwrap_or_default();
    let export = format!("export PATH=\"{}:$PATH\"", dir.display());
    Some(match shell.rsplit('/').next() {
        Some("zsh") => format!("echo '{export}' >> ~/.zshrc"),
        Some("bash") => format!("echo '{export}' >> ~/.bashrc"),
        Some("fish") => format!("fish_add_path {}", dir.display()),
        _ => export,
    })
}

/// "A", "A and B", "A, B and C".
pub(super) fn and_list(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, [])) => last.to_string(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}
