//! The same on Windows: a task that starts when this person signs in, or an
//! entry in what Windows itself starts then, where the task isn't let in.
//! Both run a program without a window (`background.rs`), which runs the
//! daemon and starts it again when it fails.

use std::os::windows::io::{AsRawHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use anyhow::{Context, bail};
use imbo_proto::local::LocalRequest;
use imbo_proto::socket;
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CREATE_SUSPENDED,
};

use super::{exe, within, xml_escape};
use crate::adapters;
use crate::paths::Home;

/// The program that runs the daemon, next to this one.
pub const BACKGROUND: &str = "imbo-background.exe";
/// What Windows starts for a person who signs in.
const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// A task has started the daemon after this, or it isn't going to: one runs
/// only for someone at the screen, not over SSH.
const COMES_UP: Duration = Duration::from_secs(3);

/// Shown in Windows' own list of tasks, which everyone on the computer
/// shares.
fn name(home: &Home) -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    match home.label().strip_prefix("dev.imbo.daemon.") {
        Some(other) => format!("Imbo ({user}) {other}"),
        None => format!("Imbo ({user})"),
    }
}

/// What the task was made from, there while it is.
fn task_path(home: &Home) -> PathBuf {
    home.state().join("task.xml")
}

/// One of Windows' own programs, whatever else goes by its name.
fn system(program: &str) -> Command {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut cmd = Command::new(PathBuf::from(windows).join("System32").join(program));
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn run(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let mut cmd = system(program);
    cmd.args(args);
    let out = within(cmd, Duration::from_secs(20)).with_context(|| format!("run {program}"))?;
    if !out.status.success() {
        bail!("{program} {}: {}", args[0], said(&out));
    }
    Ok(())
}

/// In the language and the old encoding of this Windows.
fn said(out: &Output) -> String {
    let bytes = if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    let mut wide = vec![0u16; bytes.len()];
    let size = bytes.len() as i32;
    // SAFETY: at most as many units as there are bytes are written.
    let n =
        unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), size, wide.as_mut_ptr(), size) };
    let text = String::from_utf16_lossy(&wide[..n.max(0) as usize]);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where the daemon's home and the tools' are, for `background.rs` to set:
/// the rest of the environment it has from the sign-in.
fn background_args(home: &Home) -> Vec<String> {
    let mut args = vec![];
    if !home.is_primary() {
        args.push(format!("IMBO_HOME={}", home.dir.display()));
    }
    let tools = adapters::all()
        .iter()
        .flat_map(|a| a.env_pass().iter().copied());
    for k in tools.chain(["IMBO_FAULT_INJECT", "IMBO_DOWNLOAD_BASE"]) {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            args.push(format!("{k}={v}"));
        }
    }
    args
}

/// `args` as one line that is taken apart into them again.
fn joined(args: &[String]) -> String {
    let quoted = args.iter().map(|a| {
        // A backslash before a quote counts double.
        let end = a.len() - a.trim_end_matches('\\').len();
        format!("\"{}{}\"", a.replace('"', "\\\""), &a[a.len() - end..])
    });
    quoted.collect::<Vec<_>>().join(" ")
}

fn background() -> PathBuf {
    exe().with_file_name(BACKGROUND)
}

/// Whether Windows starts `program`. It is ended before it does anything.
pub fn starts(program: &Path) -> anyhow::Result<()> {
    let mut started = Command::new(program)
        .creation_flags(CREATE_SUSPENDED)
        .spawn()
        .map_err(|e| super::refused(e, program))?;
    started.kill()?;
    started.wait()?;
    Ok(())
}

/// The time limit, the battery and the low priority are what a task has when
/// it doesn't say. The descriptor has to be there: without it, a task made in
/// an administrator's terminal is one only administrators can delete, and
/// `uninstall` as oneself leaves it behind.
fn task(home: &Home) -> std::io::Result<String> {
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Keeps Imbo running in the background.</Description>
    <SecurityDescriptor>D:(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{me})</SecurityDescriptor>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <UserId>{me}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{me}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
    </IdleSettings>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>{args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        me = socket::own_sid()?,
        program = xml_escape(&background().to_string_lossy()),
        args = xml_escape(&joined(&background_args(home))),
    ))
}

pub fn installed(home: &Home) -> bool {
    task_path(home).exists()
}

/// Write and (re)start the service. Returns a description of what runs it.
pub fn install(home: &Home) -> anyhow::Result<&'static str> {
    home.ensure()?;
    let _ = std::fs::remove_file(home.left_path());
    if !background().is_file() {
        bail!("{} is missing; install Imbo again", background().display());
    }
    let (name, file) = (name(home), task_path(home));
    let text: Vec<u8> = std::iter::once(0xfeff)
        .chain(task(home)?.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(&file, text)?;
    let at = file.to_string_lossy();
    let made = run(
        "schtasks.exe",
        &["/Create", "/TN", &name, "/XML", &at, "/F"],
    );
    stop_running(home);
    let Err(why) = made else {
        let _ = run("reg.exe", &["delete", RUN, "/v", &name, "/f"]);
        start(home)?;
        return Ok("Task Scheduler");
    };
    let _ = std::fs::remove_file(&file);
    let line: Vec<_> = std::iter::once(background().to_string_lossy().into_owned())
        .chain(background_args(home))
        .collect();
    let line = joined(&line);
    run(
        "reg.exe",
        &["add", RUN, "/v", &name, "/t", "REG_SZ", "/d", &line, "/f"],
    )
    .with_context(|| format!("no task either: {why:#}"))?;
    spawn_detached(home)?;
    Ok("startup entry")
}

/// The daemon calls this too, so what ends it comes last.
pub fn uninstall(home: &Home) {
    let name = name(home);
    let _ = run("schtasks.exe", &["/Delete", "/TN", &name, "/F"]);
    let _ = run("reg.exe", &["delete", RUN, "/v", &name, "/f"]);
    let _ = std::fs::remove_file(task_path(home));
    stop_running(home);
}

fn running(home: &Home) -> Option<u32> {
    let pid = std::fs::read_to_string(home.pid_file()).ok()?;
    pid.trim().parse().ok().filter(|p| crate::procs::alive(*p))
}

/// Ask a running daemon (if any) to exit and wait briefly for it, and for
/// what runs it to see that.
fn stop_running(home: &Home) {
    let Some(pid) = running(home) else { return };
    let path = home.socket();
    // Its own thread: the caller's may already run a runtime.
    let ask = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut line = serde_json::to_vec(&LocalRequest::Shutdown)?;
            line.push(b'\n');
            let ask = async {
                let mut s = socket::connect(&path).await?;
                s.write_all(&line).await?;
                s.read(&mut [0; 64]).await
            };
            tokio::time::timeout(Duration::from_secs(2), ask).await?
        })
    });
    let _ = ask.join();
    if pid == std::process::id() {
        return;
    }
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if !crate::procs::alive(pid) {
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(200));
}

fn spawn_detached(home: &Home) -> anyhow::Result<()> {
    let mut cmd = Command::new(background());
    cmd.args(background_args(home));
    super::detach(home, cmd).context("start imbo daemon")
}

/// Run `cmd` with no window, apart from whatever ends this process and
/// everything it started.
pub(super) fn spawn_apart(cmd: &mut Command) -> std::io::Result<()> {
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
    cmd.spawn()
        .or_else(|_| cmd.creation_flags(CREATE_NO_WINDOW).spawn())
        .map(|_| ())
}

/// Errors are ignored; the caller retries the socket.
pub fn start_daemon(home: &Home) {
    let _ = start(home);
}

/// Start the daemon as it was set up, or else as a detached process, which
/// tells why it can't be started. The task doesn't.
fn start(home: &Home) -> anyhow::Result<()> {
    if installed(home) && run("schtasks.exe", &["/Run", "/TN", &name(home)]).is_ok() {
        let since = std::time::Instant::now();
        while since.elapsed() < COMES_UP {
            if running(home).is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    spawn_detached(home)
}

pub fn ends_at_logout() -> bool {
    false
}

/// What this process was given to read and write stays its own. Windows
/// passes it on to every process it starts otherwise, and a tool would wait
/// for the daemon to close what the tool gave Imbo.
pub fn keep_stdio() {
    let own: [RawHandle; 3] = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for h in own.into_iter().filter(|h| !h.is_null()) {
        // SAFETY: only marks the handle; one that isn't open is refused.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn arguments_come_apart_as_they_were() {
        let args = [r"IMBO_HOME=C:\a b\", r#"X=say "hi""#, "Y=中文"].map(String::from);
        assert_eq!(
            super::joined(&args),
            r#""IMBO_HOME=C:\a b\\" "X=say \"hi\"" "Y=中文""#
        );
    }
}
