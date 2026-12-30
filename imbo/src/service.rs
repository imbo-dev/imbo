//! Keeping `imbo daemon` running: a launchd agent on macOS, a systemd user
//! service on Linux, or a detached process when neither is available.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use anyhow::{Context, bail};

use crate::adapters;
use crate::paths::Home;
#[cfg(unix)]
use crate::paths::user_home;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("imbo"))
}

#[cfg(unix)]
fn uid() -> u32 {
    unsafe { libc::getuid() }
}

#[cfg(unix)]
fn plist_path(home: &Home) -> PathBuf {
    user_home()
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", home.label()))
}

#[cfg(unix)]
fn unit_path(home: &Home) -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".config"));
    base.join("systemd/user")
        .join(format!("{}.service", home.label()))
}

/// `systemctl --user`, which finds the user's systemd by a variable that a
/// shell opened with `su -` or `sudo -i` doesn't have.
#[cfg(unix)]
fn systemctl(args: &[&str]) -> Command {
    let mut cmd = Command::new("systemctl");
    cmd.arg("--user").args(args);
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        cmd.env("XDG_RUNTIME_DIR", format!("/run/user/{}", uid()));
    }
    cmd
}

/// Whether this is Linux inside Windows, which shuts all of it down when no
/// window is open, lingering or not.
pub fn in_wsl() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|s| s.contains("microsoft"))
}

/// Whether systemd ends the daemon once the user is logged out everywhere.
#[cfg(unix)]
pub fn ends_at_logout() -> bool {
    Command::new("loginctl")
        .args(["show-user", &uid().to_string(), "--property=Linger"])
        .output()
        .is_ok_and(|o| o.stdout.starts_with(b"Linger=no"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Environment the daemon needs: where its home is, and a PATH that finds
/// `codex` for `codex queue`.
#[cfg(unix)]
fn daemon_env(home: &Home) -> Vec<(String, String)> {
    let mut env = vec![];
    if !home.is_primary() {
        env.push(("IMBO_HOME".into(), home.dir.to_string_lossy().into_owned()));
    }
    let mut path = std::env::var("PATH").unwrap_or_default();
    for extra in ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin", "/bin"] {
        if !path.split(':').any(|p| p == extra) {
            path.push(':');
            path.push_str(extra);
        }
    }
    env.push(("PATH".into(), path));
    env.push(("HOME".into(), user_home().to_string_lossy().into_owned()));
    let tools = adapters::all()
        .iter()
        .flat_map(|a| a.env_pass().iter().copied());
    for k in tools.chain(["IMBO_FAULT_INJECT", "IMBO_DOWNLOAD_BASE"]) {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            env.push((k.into(), v));
        }
    }
    env
}

/// What the service runs, and with which environment.
pub struct Registered {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
}

/// As the launchd agent has it; `None` on other systems.
#[cfg(windows)]
pub fn registered(_home: &Home) -> Option<Registered> {
    None
}

/// As the launchd agent has it; `None` on other systems.
#[cfg(unix)]
pub fn registered(home: &Home) -> Option<Registered> {
    let mut cmd = Command::new("plutil");
    cmd.args(["-convert", "json", "-o", "-"])
        .arg(plist_path(home));
    let out = within(cmd, Duration::from_secs(5))
        .ok()
        .filter(|o| o.status.success())?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let env = v["EnvironmentVariables"].as_object().into_iter().flatten();
    Some(Registered {
        program: v["ProgramArguments"][0].as_str()?.into(),
        env: env
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect(),
    })
}

/// Run `cmd`, but not for longer than `limit`.
pub fn within(mut cmd: Command, limit: Duration) -> std::io::Result<Output> {
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(child.wait_with_output()));
    match rx.recv_timeout(limit) {
        Ok(out) => out,
        Err(_) => {
            crate::procs::kill(pid);
            Err(std::io::Error::other(format!(
                "no answer in {} seconds",
                limit.as_secs()
            )))
        }
    }
}

/// What `pick` finds in a line `cmd` prints, with `given`, which a pipe has
/// to hold, on its stdin; all it said when that isn't there. It isn't waited
/// for once it has answered: while a lot of files change on a Mac, Claude
/// Code takes seconds to end.
pub fn answered<T: Send + 'static>(
    mut cmd: Command,
    given: &[u8],
    limit: Duration,
    pick: impl Fn(&str) -> Option<T> + Send + 'static,
) -> std::io::Result<Result<T, Output>> {
    let (r, mut w) = std::io::pipe()?;
    w.write_all(given)?;
    drop(w);
    let mut child = cmd
        .stdin(r)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    let mut out = BufReader::new(child.stdout.take().expect("piped"));
    let mut err = child.stderr.take().expect("piped");
    let err = std::thread::spawn(move || {
        let mut said = vec![];
        let _ = err.read_to_end(&mut said);
        said
    });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stdout, mut line) = (vec![], vec![]);
        while out.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if let Some(found) = pick(&String::from_utf8_lossy(&line)) {
                let _ = tx.send(Ok(Ok(found)));
                let since = Instant::now();
                while since.elapsed() < limit && matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            stdout.append(&mut line);
        }
        let all = child.wait().map(|status| Output {
            status,
            stdout,
            stderr: err.join().unwrap_or_default(),
        });
        let _ = tx.send(all.map(Err));
    });
    rx.recv_timeout(limit).unwrap_or_else(|_| {
        crate::procs::kill(pid);
        Err(std::io::ErrorKind::TimedOut.into())
    })
}

#[cfg(unix)]
pub fn installed(home: &Home) -> bool {
    if cfg!(target_os = "macos") {
        plist_path(home).exists()
    } else {
        unit_path(home).exists()
    }
}

/// Write and (re)start the service. Returns a description of what runs it.
#[cfg(unix)]
pub fn install(home: &Home) -> anyhow::Result<&'static str> {
    home.ensure()?;
    let _ = std::fs::remove_file(home.left_path());
    if cfg!(target_os = "macos") {
        let plist = plist_path(home);
        std::fs::create_dir_all(plist.parent().unwrap())?;
        let env: String = daemon_env(home)
            .iter()
            .map(|(k, v)| {
                format!(
                    "    <key>{}</key><string>{}</string>\n",
                    xml_escape(k),
                    xml_escape(v)
                )
            })
            .collect();
        let log = home.logs().join("daemon.log");
        // No ProcessType of Background: the sessions it opens would be held
        // back like it, and take several times as long on a busy Mac.
        let body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array><string>{exe}</string><string>daemon</string></array>
  <key>EnvironmentVariables</key>
  <dict>
{env}  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
            label = xml_escape(&home.label()),
            exe = xml_escape(&exe().to_string_lossy()),
            log = xml_escape(&log.to_string_lossy()),
        );
        std::fs::write(&plist, body)?;
        let target = format!("gui/{}", uid());
        let service = format!("{target}/{}", home.label());
        let _ = Command::new("launchctl")
            .args(["bootout", &service])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        wait_unloaded(&service);
        stop_running(home);
        let out = Command::new("launchctl")
            .args(["bootstrap", &target, &plist.to_string_lossy()])
            .output()
            .context("launchctl bootstrap")?;
        if !out.status.success() {
            bail!(
                "launchctl bootstrap failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok("launchd")
    } else {
        let unit = unit_path(home);
        if systemctl(&["show-environment"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            std::fs::create_dir_all(unit.parent().unwrap())?;
            let env: String = daemon_env(home)
                .iter()
                .map(|(k, v)| format!("Environment=\"{k}={v}\"\n"))
                .collect();
            let body = format!(
                "[Unit]\nDescription=Imbo daemon\nAfter=network-online.target\n\n[Service]\nExecStart={exe} daemon\n{env}StandardOutput=append:{log}\nStandardError=append:{log}\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
                exe = exe().display(),
                log = home.logs().join("daemon.log").display()
            );
            std::fs::write(&unit, body)?;
            let label = home.label();
            run_ok(&["daemon-reload"])?;
            stop_running(home);
            run_ok(&["enable", &label])?;
            run_ok(&["restart", &label])?;
            Ok("systemd")
        } else {
            stop_running(home);
            spawn_detached(home)?;
            Ok("background process (no systemd user session; it will not start after reboot)")
        }
    }
}

#[cfg(unix)]
fn run_ok(args: &[&str]) -> anyhow::Result<()> {
    let out = systemctl(args).output().context("run systemctl")?;
    if !out.status.success() {
        bail!(
            "systemctl --user {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The daemon calls this too, so what ends it comes last.
#[cfg(unix)]
pub fn uninstall(home: &Home) {
    if cfg!(target_os = "macos") {
        let _ = std::fs::remove_file(plist_path(home));
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("gui/{}/{}", uid(), home.label())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let label = home.label();
        let _ = systemctl(&["disable", "--now", &label]).output();
        let unit = unit_path(home);
        let _ = std::fs::remove_file(&unit);
        // What `enable` made is still there when systemd couldn't be asked.
        let wants = unit.with_file_name("default.target.wants");
        let _ = std::fs::remove_file(wants.join(format!("{label}.service")));
        let _ = std::fs::remove_dir(wants);
        let _ = systemctl(&["daemon-reload"]).output();
    }
    stop_running(home);
}

/// `bootout` returns while the old daemon may still be exiting, and until
/// launchd lets go of it `bootstrap` fails with error 5. Waits up to 10 s.
#[cfg(unix)]
fn wait_unloaded(service: &str) {
    for _ in 0..100 {
        let loaded = Command::new("launchctl")
            .args(["print", service])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !loaded {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Ask a running daemon (if any) to exit and wait briefly for it.
#[cfg(unix)]
fn stop_running(home: &Home) {
    let pid_file = home.pid_file();
    if let Some(pid) = std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
    {
        unsafe {
            if libc::kill(pid, 0) == 0 {
                libc::kill(pid, libc::SIGTERM);
                for _ in 0..30 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if libc::kill(pid, 0) != 0 {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
fn spawn_detached(home: &Home) -> anyhow::Result<()> {
    let mut cmd = Command::new(exe());
    cmd.arg("daemon");
    detach(home, cmd).context("start imbo daemon")
}

/// Run `cmd` on its own, with what it prints in the daemon's log.
pub fn detach(home: &Home, mut cmd: Command) -> anyhow::Result<()> {
    home.ensure()?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.logs().join("daemon.log"))?;
    cmd.env("IMBO_HOME", &home.dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // Never let a daemon inherit an agent session's identity.
    for k in adapters::all().iter().flat_map(|a| a.env_session()) {
        cmd.env_remove(k);
    }
    spawn_apart(&mut cmd).map_err(|e| refused(e, Path::new(cmd.get_program())))
}

/// Why `program` didn't start. Smart App Control in Windows stops one that
/// isn't signed and that it doesn't know, with 4551; the other codes come from
/// asking how well known it is. The desktop app looks for the code at the end.
pub fn refused(e: std::io::Error, program: &Path) -> anyhow::Error {
    let said = match e.raw_os_error() {
        Some(4551 | 4556..=4559 | 4580 | 4581) => format!(
            "Smart App Control in Windows blocked {}. Downloading it again won't help",
            program.file_name().unwrap_or_default().display()
        ),
        _ => format!("run {}", program.display()),
    };
    anyhow::Error::new(e).context(said)
}

/// In a session of its own.
#[cfg(unix)]
fn spawn_apart(cmd: &mut Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

/// Start the daemon through the service manager if installed, otherwise as
/// a detached process. Errors are ignored; the caller retries the socket.
#[cfg(unix)]
pub fn start_daemon(home: &Home) {
    if installed(home) {
        if cfg!(target_os = "macos") {
            // It never returns when the program can't be run.
            let mut cmd = Command::new("launchctl");
            cmd.args(["kickstart", &format!("gui/{}/{}", uid(), home.label())]);
            let _ = within(cmd, Duration::from_secs(5));
            return;
        }
        // Nobody is logged in, say, and this shell came from `sudo -i`.
        if systemctl(&["start", &home.label()])
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
    }
    let _ = spawn_detached(home);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn an_answer_is_taken_before_the_program_ends() {
        let ask = |script: &str, limit| {
            let mut sh = Command::new("sh");
            sh.args(["-c", script]);
            let got = |line: &str| Some(line.strip_prefix("got ")?.trim().to_string());
            answered(sh, b"hi\n", limit, got)
        };
        let (since, limit) = (Instant::now(), Duration::from_secs(5));
        let answer = ask("echo so; read x; echo got $x; sleep 30", limit);
        assert_eq!(answer.unwrap().unwrap(), "hi");
        assert!(since.elapsed() < limit, "it was waited for");
        let none = ask("echo so; echo no >&2; exit 3", limit);
        let none = none.unwrap().unwrap_err();
        assert_eq!(none.status.code(), Some(3));
        assert_eq!((&*none.stdout, &*none.stderr), (&b"so\n"[..], &b"no\n"[..]));
        let silent = ask("sleep 30", Duration::from_millis(300)).unwrap_err();
        assert_eq!(silent.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_blocked_program_tells_what_blocked_it() {
        let why = |code| {
            let e = std::io::Error::from_raw_os_error(code);
            format!("{:#}", refused(e, Path::new("/bin/imbo.exe")))
        };
        let blocked = why(4551);
        assert!(blocked.starts_with("Smart App Control in Windows blocked imbo.exe. "));
        assert!(blocked.ends_with("(os error 4551)"), "{blocked}");
        assert!(why(2).starts_with("run /bin/imbo.exe: "));
    }
}
