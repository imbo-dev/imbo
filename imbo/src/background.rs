//! `imbo-background.exe`: what Windows starts when the person signs in. It
//! runs `imbo daemon`, the program next to it, with no window, and again 5
//! seconds after it fails, as launchd and systemd do elsewhere. Its arguments
//! are variables to set, `NAME=value` each.

#![windows_subsystem = "windows"]

#[cfg(windows)]
fn main() {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(imbo) = std::env::current_exe().map(|me| me.with_file_name("imbo.exe")) else {
        return;
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let set: Vec<_> = args.iter().filter_map(|a| a.split_once('=')).collect();
    let home = set.iter().find(|(k, _)| *k == "IMBO_HOME");
    let home = home.map(|(_, v)| PathBuf::from(v));
    let home = home.or_else(|| std::env::var_os("IMBO_HOME").map(PathBuf::from));
    let home = home.unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".imbo")
    });
    while imbo.is_file() {
        let log = || {
            let mut log = std::fs::OpenOptions::new();
            let log = log.create(true).append(true);
            let log = log.open(home.join("logs").join("daemon.log"));
            log.map_or_else(|_| Stdio::null(), Stdio::from)
        };
        let ended = Command::new(&imbo)
            .arg("daemon")
            .envs(set.iter().copied())
            .stdin(Stdio::null())
            .stdout(log())
            .stderr(log())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if ended.is_ok_and(|s| s.success()) {
            return;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(not(windows))]
fn main() {}
