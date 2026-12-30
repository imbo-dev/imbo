//! The program that comes inside the desktop App (FLOW-BUNDLE). The App can
//! be moved, renamed or deleted, so nothing points into it: this copy only
//! puts itself where the command line lives, and that one runs. A daemon the
//! App brought stops once the App is gone.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{info, warn};

use crate::adapters::{self, Install};
use crate::paths::{Home, exe, user_home, write_private};
use crate::service::{self, within};
use crate::update::{PROGRAM, is_trial, newer, renew, runs, version_of};

/// How often the daemon looks whether its App is still there.
const LOOK: Duration = Duration::from_secs(300);
/// How long a login shell may take to say what it has in its environment:
/// one that loads a version manager can need more than five seconds.
#[cfg(unix)]
const SHELL: Duration = Duration::from_secs(15);

/// Kept when the App brought the program: a computer that had the command
/// line first has none, and its daemon outlives the App.
#[derive(Serialize, Deserialize)]
struct Brought {
    /// Where the App is; `None` until it runs from a place it stays in.
    app: Option<PathBuf>,
    /// Its bundle identifier, to find it again after a move; empty on Windows.
    id: String,
}

impl Brought {
    fn read(home: &Home) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(home.brought_path()).ok()?).ok()
    }

    fn write(&self, home: &Home) {
        let data = serde_json::to_vec(self).unwrap_or_default();
        if let Err(e) = write_private(&home.brought_path(), &data) {
            warn!(error = %e, "can't note where the App is");
        }
    }
}

/// The App's own program, in one folder with this one.
#[cfg(windows)]
const APP: &str = "imbo-desktop.exe";

/// The folder both programs are in.
#[cfg(windows)]
fn app_of(program: &Path) -> Option<&Path> {
    program.parent().filter(|app| is_there(app))
}

/// `…/Imbo.app` for a program at `…/Imbo.app/Contents/MacOS/imbo`.
#[cfg(unix)]
fn app_of(program: &Path) -> Option<&Path> {
    let macos = program.parent().filter(|p| p.ends_with("Contents/MacOS"))?;
    let app = macos.parent()?.parent()?;
    app.extension().is_some_and(|e| e == "app").then_some(app)
}

fn is_there(app: &Path) -> bool {
    #[cfg(windows)]
    return app.join(APP).is_file();
    #[cfg(unix)]
    app.join("Contents").is_dir()
}

/// The App this program runs in.
pub fn app() -> Option<PathBuf> {
    app_of(&exe()).map(Path::to_path_buf)
}

/// False on a disk image, and where macOS puts an App opened straight from
/// the downloads: gone once it quits.
fn stays(app: &Path) -> bool {
    !app.starts_with("/Volumes") && !app.iter().any(|p| p == "AppTranslocation")
}

/// Where install.sh puts the program. Another home than the person's own, as
/// in tests, keeps its program to itself.
fn usual(home: &Home) -> PathBuf {
    let dir = std::env::var_os("IMBO_BIN_DIR").filter(|d| !d.is_empty());
    match dir {
        Some(d) => PathBuf::from(d),
        None if home.is_primary() => user_home().join(".local/bin"),
        None => home.dir.join("bin"),
    }
    .join(PROGRAM)
}

/// `imbo start`, run by the App with its own copy: the program at the usual
/// place becomes at least this new and starts the daemon.
pub async fn start(app: &Path) -> anyhow::Result<()> {
    let home = Home::resolve();
    home.ensure()?;
    let _turn = lock(&home)?;
    let old = service::registered(&home);
    // The place the service runs it from goes first: the tools' configs and
    // the open sessions name it too.
    let mut places: Vec<PathBuf> = old
        .iter()
        .map(|r| r.program.clone())
        .filter(|p| app_of(p).is_none() && p.is_file())
        .collect();
    let usual = usual(&home);
    let new_here = places.is_empty() && !usual.exists();
    if !places.contains(&usual) {
        places.push(usual);
    }
    let (program, had) = settle(&home, &exe(), &places)?;
    let brought = note(&home, app, new_here);

    let elsewhere = old.as_ref().is_some_and(|r| r.program != program);
    // Opened from the Finder, the App has none of what the person's terminal
    // sets: what the service had stays, and a first one asks a login shell.
    let env = old.map_or_else(|| login_env().unwrap_or_else(plain_env), |r| r.env);
    let with_env = |args: &[&str]| {
        let mut cmd = Command::new(&program);
        for k in adapters::all().iter().flat_map(|a| a.env_pass()) {
            cmd.env_remove(k);
        }
        cmd.args(args).envs(env.iter().map(|(k, v)| (k, v)));
        cmd
    };
    let back = home.left_path().exists();
    let out = with_env(&["start"])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("run {}", program.display()))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if (had.is_some() || elsewhere || back) && !home.tools().is_empty() {
        // Some tools take seconds; the App needn't wait for them.
        service::detach(&home, with_env(&["setup", "--reconnect"]))?;
    }
    // The person put that command line there: the App tells them.
    let replaced = had.filter(|_| !brought);
    println!(
        "{}",
        json!({ "version": crate::VERSION, "replaced": replaced })
    );
    Ok(())
}

/// `imbo place`, run by the App's installer on Windows: the program is at the
/// usual place before anyone signs in. Smart App Control runs what an
/// installer it let through wrote, and what the App wrote that this installer
/// opened, but not what the App copies when it is opened again later.
pub fn place() -> anyhow::Result<()> {
    let app = app().context("the App isn't next to this program")?;
    let home = Home::resolve();
    home.ensure()?;
    let _turn = lock(&home)?;
    let usual = usual(&home);
    // One that runs is left to `start`, which connects the tools again.
    if runs(&usual).is_ok() {
        return Ok(());
    }
    let new_here = !usual.exists();
    put(&exe(), &usual)?;
    note(&home, &app, new_here);
    Ok(())
}

/// Notes where the App is when the program is the one it brought. True when it
/// was before.
fn note(home: &Home, app: &Path, new_here: bool) -> bool {
    let brought = Brought::read(home);
    if new_here || brought.is_some() {
        Brought {
            app: stays(app)
                .then(|| app.to_path_buf())
                .or(brought.as_ref().and_then(|b| b.app.clone())),
            id: id_of(app).unwrap_or_default(),
        }
        .write(home);
    }
    brought.is_some()
}

/// The first of `places` that is, or could be made, at least this new, and
/// the version it had before when it was replaced.
fn settle(
    home: &Home,
    mine: &Path,
    places: &[PathBuf],
) -> anyhow::Result<(PathBuf, Option<String>)> {
    let mut failed = None;
    for place in places {
        let had = version_of(place).ok();
        if let Some(v) = &had {
            if !newer(crate::VERSION, v) {
                return Ok((place.clone(), None));
            }
            if keeps_off(home.is_primary(), crate::VERSION, v) {
                bail!(
                    "imbo {} is a trial version and leaves imbo {v} at {} alone",
                    crate::VERSION,
                    place.display()
                );
            }
        }
        // A link stays; what it points to is replaced.
        let target = place.canonicalize().unwrap_or_else(|_| place.clone());
        // Smart App Control may let this one run, but not a copy. One that
        // runs stays then. One that doesn't isn't put there again and again:
        // the App asks every few seconds.
        #[cfg(windows)]
        if match had {
            Some(_) => !copy_runs(mine, &target),
            None => is_at(mine, &target),
        } {
            return Ok((place.clone(), None));
        }
        match put(mine, &target) {
            Ok(()) => return Ok((place.clone(), had)),
            Err(e) => failed = Some(e),
        }
    }
    Err(failed.context("no place for the program")?)
}

/// Whether a copy of `mine` next to `target` runs, with what it comes with.
#[cfg(windows)]
fn copy_runs(mine: &Path, target: &Path) -> bool {
    let ran = crate::update::workshop(target).and_then(|dir| {
        let copy = dir.join(PROGRAM);
        let ran = renew(mine, &copy).and_then(|()| runs(&copy));
        let _ = std::fs::remove_dir_all(dir);
        ran
    });
    ran.is_ok()
}

/// Whether `mine` is at `target` already, with what it comes with.
#[cfg(windows)]
fn is_at(mine: &Path, target: &Path) -> bool {
    [PROGRAM, service::BACKGROUND].iter().all(|f| {
        let read = |at: &Path| std::fs::read(at.with_file_name(f)).ok();
        read(mine) == read(target)
    })
}

/// `mine` in place of `target`.
fn put(mine: &Path, target: &Path) -> anyhow::Result<()> {
    renew(mine, target)?;
    // The daemon clears the old one away, but it may be blocked.
    #[cfg(windows)]
    if let Some(dir) = target.parent() {
        crate::update::clear(dir);
    }
    Ok(())
}

/// A trial version doesn't take the released one off a computer in use.
fn keeps_off(primary: bool, mine: &str, theirs: &str) -> bool {
    primary && is_trial(mine) && !is_trial(theirs)
}

/// Two windows, or an App that opens as someone signs in, take turns.
fn lock(home: &Home) -> anyhow::Result<std::fs::File> {
    let f = std::fs::File::create(home.state().join("start.lock"))?;
    f.lock().context("lock start.lock")?;
    Ok(f)
}

fn id_of(app: &Path) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let mut cmd = Command::new("plutil");
    cmd.args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"));
    let out = within(cmd, Duration::from_secs(5))
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Those of `all` the daemon keeps; `None` without a PATH.
fn kept(all: impl Iterator<Item = (String, String)>) -> Option<Vec<(String, String)>> {
    let keep: Vec<&str> = adapters::all()
        .iter()
        .flat_map(|a| a.env_pass().iter().copied())
        .chain(["PATH"])
        .collect();
    let env: Vec<_> = all
        .filter(|(k, v)| keep.contains(&&**k) && !v.is_empty())
        .collect();
    env.iter().any(|(k, _)| k == "PATH").then_some(env)
}

/// PATH, and where the tools keep their files, as a terminal opened now would
/// have them.
#[cfg(windows)]
pub fn login_env() -> Option<Vec<(String, String)>> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut text = String::new();
    // SAFETY: Windows gives a list of texts that each end in a zero, with
    // another zero after the last; it is given back once read.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut token,
        ) == 0
        {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut block = std::ptr::null_mut();
        if CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0) == 0 {
            return None;
        }
        let all = block.cast::<u16>().cast_const();
        let len = (0..)
            .take_while(|n| *all.add(*n) != 0 || *all.add(n + 1) != 0)
            .count();
        text += &String::from_utf16_lossy(std::slice::from_raw_parts(all, len));
        DestroyEnvironmentBlock(block);
    }
    let all = text.split('\0').filter_map(|v| v.split_once('='));
    // It is called `Path` there.
    kept(all.map(|(k, v)| (k.to_uppercase(), v.into())))
}

/// PATH, and where the tools keep their files, as the person's own terminal
/// has them; `None` when it didn't say.
#[cfg(unix)]
pub fn login_env() -> Option<Vec<(String, String)>> {
    use std::os::unix::process::CommandExt;
    const FROM: &str = "__imbo__";
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
    let mut cmd = Command::new(shell);
    // Interactive too: PATH is often set in .zshrc.
    cmd.args(["-ilc", &format!("echo {FROM}; /usr/bin/env")]);
    // Away from the terminal the App may have been opened in: the shell
    // would stop to get hold of it.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    let out = within(cmd, SHELL)
        .inspect_err(|e| warn!(error = %e, "the login shell didn't say where the tools are"))
        .ok()?;
    let out = String::from_utf8_lossy(&out.stdout);
    let said = out
        .lines()
        .skip_while(|l| *l != FROM)
        .filter_map(|l| l.split_once('='));
    kept(said.map(|(k, v)| (k.into(), v.into())))
}

/// What the service starts with when the login shell didn't say: the daemon
/// asks it again when it looks for tools.
fn plain_env() -> Vec<(String, String)> {
    let own = user_home().join(".local/bin").display().to_string();
    let path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ';' } else { ':' };
    vec![("PATH".into(), format!("{own}{sep}{path}"))]
}

/// Stops this daemon once the App that brought it was deleted: gone twice in
/// a row, as an update takes it away for a moment.
pub async fn watch(home: Home) {
    let every = if adapters::fault("app-gone") {
        Duration::from_secs(1)
    } else {
        LOOK
    };
    let mut missed = 0;
    while missed < 2 {
        tokio::time::sleep(every).await;
        let h = home.clone();
        let gone = tokio::task::spawn_blocking(move || is_gone(&h)).await;
        missed = if gone.unwrap_or(false) { missed + 1 } else { 0 };
    }
    info!("the App was deleted; disconnecting the tools and stopping");
    let _ = tokio::task::spawn_blocking(move || leave(&home)).await;
}

fn is_gone(home: &Home) -> bool {
    let Some(mut brought) = Brought::read(home) else {
        return false;
    };
    let Some(app) = &brought.app else {
        return false;
    };
    if is_there(app) {
        return false;
    }
    match moved_to(&brought.id) {
        Some(app) => {
            brought.app = Some(app);
            brought.write(home);
            false
        }
        None => true,
    }
}

/// Where Spotlight knows an App with this identifier, outside the Trash.
fn moved_to(id: &str) -> Option<PathBuf> {
    if id.is_empty() {
        return None;
    }
    let mut cmd = Command::new("mdfind");
    cmd.arg(format!("kMDItemCFBundleIdentifier == '{id}'"));
    let out = within(cmd, Duration::from_secs(20)).ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(PathBuf::from)
        .find(|p| stays(p) && !p.iter().any(|x| x == ".Trash" || x == ".Trashes") && is_there(p))
}

/// The sign-in, the program and the list of tools stay, so opening the App
/// again brings everything back. Ends this process.
fn leave(home: &Home) {
    if let Err(e) = std::fs::write(home.left_path(), "") {
        warn!(error = %e, "can't note that the App is gone");
        return;
    }
    for a in adapters::all() {
        let bin = match a.find() {
            Install::Found(bin) => Some(bin),
            _ => None,
        };
        a.disconnect(home, bin.as_deref());
        for (file, what) in a.left(home) {
            warn!(tool = a.id(), file = %file.display(), %what, "still there");
        }
    }
    service::uninstall(home);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn knows_the_app_it_is_in() {
        let of = |p| app_of(Path::new(p)).map(|a| a.display().to_string());
        assert_eq!(
            of("/Applications/Imbo 2.app/Contents/MacOS/imbo").as_deref(),
            Some("/Applications/Imbo 2.app")
        );
        assert_eq!(of("/Users/a/.local/bin/imbo"), None);
        assert_eq!(of("/tmp/x/Contents/MacOS/imbo"), None);
    }

    #[test]
    fn a_trial_leaves_a_release_alone() {
        assert!(keeps_off(true, "2.0.0-alpha.1", "0.2.36"));
        assert!(!keeps_off(true, "2.0.0-alpha.2", "2.0.0-alpha.1"));
        assert!(!keeps_off(true, "2.0.0", "0.2.36"));
        assert!(!keeps_off(false, "2.0.0-alpha.1", "0.2.36"));
    }

    /// The App asks again and again while Windows blocks the program.
    #[cfg(windows)]
    #[test]
    fn a_program_that_doesnt_run_is_put_there_once() {
        let at = std::env::temp_dir().join(format!("imbo-bundle-{}", std::process::id()));
        let (app, bin) = (at.join("app"), at.join("bin"));
        let home = Home {
            dir: at.join("home"),
        };
        let both = [crate::service::BACKGROUND, PROGRAM];
        for dir in [&app, &bin] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Windows' own: they don't answer as Imbo does. For a file that is no
        // program at all it opens a window that waits for someone.
        let other = |name: &str| {
            let windows = std::env::var_os("SystemRoot").unwrap();
            std::fs::read(Path::new(&windows).join("System32").join(name)).unwrap()
        };
        let lay = |name| both.map(|f| std::fs::write(app.join(f), other(name)).unwrap());
        let there = || {
            let files = std::fs::read_dir(&bin).unwrap().map(|f| f.unwrap());
            let mut files: Vec<_> = files
                .map(|f| (f.file_name(), f.metadata().unwrap().modified().unwrap()))
                .collect();
            files.sort();
            files
        };
        let settled = || {
            let (_, had) = settle(&home, &app.join(PROGRAM), &[bin.join(PROGRAM)]).unwrap();
            assert_eq!(had, None);
            there()
        };
        std::fs::write(bin.join(".imbo-update-1.old"), "from an earlier version").unwrap();
        lay("whoami.exe");
        let first = settled();
        assert!(first.iter().map(|(name, _)| name).eq(both), "{first:?}");
        assert_eq!(settled(), first);

        lay("where.exe");
        assert!(settled().iter().map(|(name, _)| name).eq(both));
        assert_eq!(
            std::fs::read(bin.join(PROGRAM)).unwrap(),
            other("where.exe")
        );
        std::fs::remove_dir_all(&at).unwrap();
    }

    #[test]
    fn an_app_that_wont_stay_isnt_installed() {
        assert!(stays(Path::new("/Applications/Imbo.app")));
        assert!(!stays(Path::new("/Volumes/Imbo/Imbo.app")));
        assert!(!stays(Path::new(
            "/private/var/folders/x/T/AppTranslocation/1-2/d/Imbo.app"
        )));
    }
}
