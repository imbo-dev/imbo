//! FLOW-RESUME: going on with a closed session in a terminal window here.
//! The window runs a file that only holds a ticket: what to run in it, and
//! whether that is still right, is settled once it comes with the ticket.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use imbo_proto::local::{CanResume, NoResume, ResumeCommand, ResumeKey};
use tracing::{info, warn};
use uuid::Uuid;

use super::jobs::is_online;
use super::sessions::Key;
use super::{D, Daemon};
use crate::adapters::{self, Adapter, Folder, sh_quote};
use crate::paths::{Home, exe};
use crate::procs::alive;

/// A window that hasn't come by then was closed, or never opened.
const COMES_WITHIN: Duration = Duration::from_secs(120);
/// What the terminal App gets from here. It hands all it gets to every
/// window it opens from then on, so nothing the daemon runs with.
const KEPT: [&str; 5] = ["HOME", "USER", "LOGNAME", "SHELL", "TMPDIR"];

/// Closed sessions being opened, each by one at a time: two would both write
/// into it.
#[derive(Default)]
pub struct Opening(HashMap<Key, By>);

#[derive(Clone, Debug, PartialEq)]
pub enum By {
    /// Imbo, in the background.
    Waking,
    Window(Window),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    ticket: Uuid,
    since: Instant,
    /// The process in it, which becomes the tool's, once it has come.
    pid: Option<u32>,
}

impl By {
    pub fn no(&self) -> NoResume {
        match self {
            By::Waking => NoResume::new("waking", "Imbo is opening it in the background."),
            By::Window(_) => NoResume::new("opening", "It's being opened in a terminal window."),
        }
    }
}

impl Opening {
    fn start(&mut self, key: &Key, by: By) -> Result<(), By> {
        match self.0.get(key) {
            Some(other) => Err(other.clone()),
            None => {
                self.0.insert(key.clone(), by);
                Ok(())
            }
        }
    }

    pub fn wake(&mut self, key: &Key) -> Result<(), By> {
        self.start(key, By::Waking)
    }

    pub fn woken(&mut self, key: &Key) {
        self.0.remove(key);
    }

    fn window(&mut self, key: &Key, ticket: Uuid) -> Result<(), By> {
        let window = Window {
            ticket,
            since: Instant::now(),
            pid: None,
        };
        self.start(key, By::Window(window))
    }

    /// The session `ticket` is for, the first time someone comes with it.
    fn take(&mut self, ticket: Uuid, pid: u32) -> Option<Key> {
        self.0.iter_mut().find_map(|(key, by)| match by {
            By::Window(w) if w.ticket == ticket && w.pid.is_none() => {
                w.pid = Some(pid);
                Some(key.clone())
            }
            _ => None,
        })
    }

    fn drop_window(&mut self, key: &Key, ticket: Uuid) {
        if matches!(self.0.get(key), Some(By::Window(w)) if w.ticket == ticket) {
            self.0.remove(key);
        }
    }

    /// Whether nothing opens the session with `ticket` any more: it is
    /// `online`, its tool ended, or nobody came.
    fn settled(&mut self, key: &Key, ticket: Uuid, online: bool) -> bool {
        let over = match self.0.get(key) {
            Some(By::Window(w)) if w.ticket == ticket => match w.pid {
                Some(pid) => online || !alive(pid),
                None => w.since.elapsed() > COMES_WITHIN,
            },
            _ => return true,
        };
        if over {
            self.0.remove(key);
        }
        over
    }
}

/// Which of `sessions` can go on in a terminal window.
pub async fn can(d: &D, sessions: Vec<ResumeKey>) -> Vec<CanResume> {
    let d = d.clone();
    let look = move |s: ResumeKey| {
        let key = (s.tool, s.session_id);
        let no = a_mac().and_then(|()| closed(&d, &key)).and_then(|_| {
            match d.opening.lock().unwrap().0.get(&key) {
                Some(by) => Err(by.no()),
                None => Ok(()),
            }
        });
        CanResume {
            tool: key.0,
            session_id: key.1,
            no: no.err(),
        }
    };
    let all = move || sessions.into_iter().map(look).collect();
    tokio::task::spawn_blocking(all).await.unwrap_or_default()
}

/// Open a terminal window for the session, and keep everything else from
/// opening it meanwhile.
pub async fn open(d: &D, key: Key) -> Result<(), NoResume> {
    a_mac()?;
    let ticket = Uuid::new_v4();
    let begun = d.opening.lock().unwrap().window(&key, ticket);
    begun.map_err(|by| by.no())?;
    let (me, k) = (d.clone(), key.clone());
    let shown = blocking(move || {
        closed(&me, &k)?;
        show(&me.home, ticket)
    });
    if let Err(no) = shown.await {
        d.opening.lock().unwrap().drop_window(&key, ticket);
        return Err(no);
    }
    info!(session = %key.1, "opened a terminal window for the session");
    tokio::spawn(watch(d.clone(), key, ticket));
    Ok(())
}

async fn watch(d: D, key: Key, ticket: Uuid) {
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let online = is_online(&d, &key);
        if d.opening.lock().unwrap().settled(&key, ticket, online) {
            break;
        }
    }
    let _ = std::fs::remove_file(file(&d.home, ticket));
}

/// The window has come with its ticket, as process `pid`: what it becomes.
/// The session may have been opened elsewhere since.
pub async fn take(d: &D, ticket: Uuid, pid: u32) -> Result<ResumeCommand, NoResume> {
    let taken = d.opening.lock().unwrap().take(ticket, pid);
    let key = taken.ok_or_else(|| {
        NoResume::new(
            "ticket",
            "This window came too late, or a second time. Open the session from Imbo again.",
        )
    })?;
    let (me, k) = (d.clone(), key.clone());
    let command = blocking(move || {
        let (a, folder) = closed(&me, &k)?;
        a.resume(&folder, &k.1)
    });
    let command = command.await;
    match &command {
        Ok(_) => info!(session = %key.1, pid, "the session goes on in a terminal window"),
        Err(no) => {
            warn!(session = %key.1, reason = no.reason, "the session can't go on in its window");
            d.opening.lock().unwrap().drop_window(&key, ticket);
        }
    }
    command
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, NoResume> + Send + 'static,
) -> Result<T, NoResume> {
    let done = tokio::task::spawn_blocking(f).await;
    done.unwrap_or_else(|e| Err(NoResume::new("other", e.to_string())))
}

fn a_mac() -> Result<(), NoResume> {
    if cfg!(target_os = "macos") {
        return Ok(());
    }
    Err(NoResume::new(
        "system",
        "Imbo opens terminal windows only on a Mac.",
    ))
}

/// The session as its tool has it now, when nobody has it open.
fn closed(d: &Daemon, key: &Key) -> Result<(&'static dyn Adapter, Folder), NoResume> {
    if is_online(d, key) {
        return Err(NoResume::new("online", "It's open already."));
    }
    let a = adapters::get(&key.0)
        .ok_or_else(|| NoResume::new("tool", format!("Imbo doesn't know the tool `{}`.", key.0)))?;
    let folder = a.closed(&key.1)?;
    still_there(&folder.path)?;
    Ok((a, folder))
}

fn still_there(folder: &Path) -> Result<(), NoResume> {
    if folder.is_dir() {
        return Ok(());
    }
    let why = format!("Its folder {} is gone.", folder.display());
    Err(NoResume::new("folder", why))
}

fn files(home: &Home) -> PathBuf {
    home.state().join("resume")
}

/// What the window for `ticket` runs. It is gone once it runs.
pub fn file(home: &Home, ticket: Uuid) -> PathBuf {
    files(home).join(format!("{ticket}.command"))
}

/// Windows of an earlier daemon have nobody to come to.
pub fn sweep(home: &Home) {
    let _ = std::fs::remove_dir_all(files(home));
}

fn show(home: &Home, ticket: Uuid) -> Result<(), NoResume> {
    let file = file(home, ticket);
    let failed = |e: String| {
        let _ = std::fs::remove_file(&file);
        let why = format!("A terminal window couldn't be opened: {e}");
        NoResume::new("other", why)
    };
    write(&file, &script(home, &exe(), ticket)).map_err(|e| failed(e.to_string()))?;
    if adapters::fault("no-window") {
        return Ok(());
    }
    let mut cmd = Command::new("/usr/bin/open");
    let kept = KEPT.iter().filter_map(|k| Some((k, std::env::var_os(k)?)));
    cmd.arg(&file).env_clear().envs(kept);
    match crate::service::within(cmd, Duration::from_secs(20)) {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(failed(
            String::from_utf8_lossy(&o.stderr).trim().to_string(),
        )),
        Err(e) => Err(failed(e.to_string())),
    }
}

fn script(home: &Home, imbo: &Path, ticket: Uuid) -> String {
    let mut out = "#!/bin/sh\n".to_string();
    if !home.is_primary() {
        let dir = sh_quote(&home.dir.to_string_lossy());
        out += &format!("export IMBO_HOME={dir}\n");
    }
    out + &format!(
        "exec {} resume {ticket}\n",
        sh_quote(&imbo.to_string_lossy())
    )
}

fn write(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o700);
    new.open(file)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        ("codex".into(), "s1".into())
    }

    fn reason(r: Result<(), By>) -> String {
        r.unwrap_err().no().reason
    }

    #[test]
    fn a_session_is_opened_by_one_at_a_time() {
        let (k, ticket) = (key(), Uuid::new_v4());
        let other = ("codex".to_string(), "s2".to_string());
        let mut o = Opening::default();

        o.window(&k, ticket).unwrap();
        assert_eq!(reason(o.window(&k, Uuid::new_v4())), "opening");
        assert_eq!(reason(o.wake(&k)), "opening");
        o.wake(&other).unwrap();
        // Still so once the tool is starting in the window.
        assert_eq!(o.take(ticket, std::process::id()), Some(k.clone()));
        assert_eq!(reason(o.wake(&k)), "opening");
        // An earlier window doesn't end this one.
        o.drop_window(&k, Uuid::new_v4());
        assert_eq!(reason(o.wake(&k)), "opening");
        o.drop_window(&k, ticket);

        o.wake(&k).unwrap();
        assert_eq!(reason(o.window(&k, ticket)), "waking");
        assert_eq!(reason(o.wake(&k)), "waking");
        o.drop_window(&k, ticket);
        assert_eq!(reason(o.wake(&k)), "waking");
        o.woken(&k);
        o.window(&k, ticket).unwrap();
    }

    #[test]
    fn a_ticket_is_good_for_once() {
        let (k, ticket) = (key(), Uuid::new_v4());
        let mut o = Opening::default();
        o.window(&k, ticket).unwrap();
        assert_eq!(o.take(Uuid::new_v4(), 1), None);
        assert_eq!(o.take(ticket, 1), Some(k.clone()));
        assert_eq!(o.take(ticket, 2), None);
        o.drop_window(&k, ticket);
        assert_eq!(o.take(ticket, 3), None);
    }

    #[test]
    fn a_window_lets_go_once_its_session_is_online_or_its_tool_ended() {
        let (k, ticket) = (key(), Uuid::new_v4());
        let mut o = Opening::default();
        o.window(&k, ticket).unwrap();
        // Opened elsewhere: the window still has to be told when it comes.
        assert!(!o.settled(&k, ticket, true));
        o.take(ticket, std::process::id());
        assert!(!o.settled(&k, ticket, false));
        assert!(o.settled(&k, ticket, true));
        o.wake(&k).unwrap();
        o.woken(&k);

        let program = if cfg!(windows) { "whoami" } else { "true" };
        let mut ended = Command::new(program).spawn().unwrap();
        o.window(&k, ticket).unwrap();
        o.take(ticket, ended.id());
        ended.wait().unwrap();
        // Nor does it wait for a later window of the same session.
        assert!(o.settled(&k, Uuid::new_v4(), false));
        assert_eq!(reason(o.wake(&k)), "opening");
        assert!(o.settled(&k, ticket, false));
        o.wake(&k).unwrap();
    }

    #[test]
    fn a_window_that_doesnt_come_lets_go_after_two_minutes() {
        let (k, ticket) = (key(), Uuid::new_v4());
        let mut o = Opening::default();
        let window = |ago| Window {
            ticket,
            since: Instant::now().checked_sub(ago).unwrap(),
            pid: None,
        };
        o.0.insert(k.clone(), By::Window(window(Duration::from_secs(110))));
        assert!(!o.settled(&k, ticket, false));
        o.0.insert(k.clone(), By::Window(window(Duration::from_secs(121))));
        assert!(o.settled(&k, ticket, false));
        assert_eq!(o.take(ticket, 1), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_runs_imbo_wherever_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("imbo it's \"我的\" $HOME {}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let imbo = dir.join("im bo");
        write(
            &imbo,
            "#!/bin/sh\nprintf '%s|' \"$IMBO_HOME\" \"$$\" \"$@\"\n",
        )
        .unwrap();
        let home = Home {
            dir: dir.join("home"),
        };
        let ticket = Uuid::new_v4();
        let file = file(&home, ticket);
        write(&file, &script(&home, &imbo, ticket)).unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let run = Command::new(&file)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The process stays the one the window started.
        let said = format!("{}|{}|resume|{ticket}|", home.dir.display(), run.id());
        let out = run.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), said);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_that_is_gone_is_named() {
        let dir = std::env::temp_dir().join(format!("imbo-gone-{}", Uuid::new_v4()));
        let no = still_there(&dir).unwrap_err();
        assert_eq!(no.reason, "folder");
        assert!(no.why.contains(&*dir.to_string_lossy()), "{}", no.why);
        std::fs::create_dir(&dir).unwrap();
        still_there(&dir).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn other_tools_sessions_stay_closed() {
        let can = [
            imbo_proto::TOOL_CLAUDE,
            imbo_proto::TOOL_CODEX,
            imbo_proto::TOOL_OPENCODE,
            imbo_proto::TOOL_AGY,
        ];
        for a in adapters::all().iter().filter(|a| !can.contains(&a.id())) {
            assert_eq!(a.closed("s1").unwrap_err().reason, "tool", "{}", a.id());
        }
    }
}
