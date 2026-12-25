//! Local files under `~/.imbo` (or `IMBO_HOME`).

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::Context;
use imbo_proto::Problem;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const DEFAULT_SERVER: &str = "https://api.imbo.dev";

#[derive(Clone, Debug)]
pub struct Home {
    pub dir: PathBuf,
}

/// The login user's home from the passwd database, independent of `$HOME`.
fn passwd_home() -> Option<PathBuf> {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return None;
        }
        let s = std::ffi::CStr::from_ptr((*pw).pw_dir)
            .to_string_lossy()
            .into_owned();
        Some(PathBuf::from(s))
    }
}

pub fn user_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(passwd_home)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// This program, for writing into other tools' configs.
pub fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("imbo"))
}

/// `p` with the home directory written as `~`, also when `p` has the links
/// on the way there followed.
pub fn tilde(p: &Path) -> String {
    let home = user_home();
    let rest = p.strip_prefix(&home).ok().or_else(|| {
        let home = std::fs::canonicalize(&home).ok()?;
        p.strip_prefix(home).ok()
    });
    match rest {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

impl Home {
    pub fn resolve() -> Self {
        let dir = match std::env::var_os("IMBO_HOME").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => user_home().join(".imbo"),
        };
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        Home { dir }
    }

    /// True for the real user's `~/.imbo`; anything else (tests, temp homes)
    /// gets its own launchd/systemd label.
    pub fn is_primary(&self) -> bool {
        passwd_home().map(|h| h.join(".imbo")) == Some(self.dir.clone())
    }

    pub fn label(&self) -> String {
        if self.is_primary() {
            "dev.imbo.daemon".into()
        } else {
            let h = Sha256::digest(self.dir.to_string_lossy().as_bytes());
            format!("dev.imbo.daemon.{}", &hex::encode(h)[..8])
        }
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.join("daemon.sock")
    }
    /// The process ID of the daemon that runs.
    pub fn pid_file(&self) -> PathBuf {
        self.dir.join("daemon.pid")
    }
    pub fn credentials_path(&self) -> PathBuf {
        self.dir.join("credentials")
    }
    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.toml")
    }
    /// The programs set up on this computer.
    pub fn programs_path(&self) -> PathBuf {
        self.dir.join("programs.json")
    }
    /// The folders whose sessions no longer ask first.
    pub fn free_folders_path(&self) -> PathBuf {
        self.dir.join("free-folders.json")
    }
    /// What numbers the folders sessions are opened in: random, made on
    /// first use and never sent, so a number says nothing about its path.
    pub fn folders_key(&self) -> String {
        let path = self.dir.join("folders.key");
        if let Ok(key) = std::fs::read_to_string(&path)
            && key.len() == 64
        {
            return key;
        }
        let key = hex::encode(rand::random::<[u8; 32]>());
        if let Err(e) = write_private(&path, key.as_bytes()) {
            tracing::warn!(error = %e, "can't keep the key that numbers folders");
        }
        key
    }
    pub fn logs(&self) -> PathBuf {
        self.dir.join("logs")
    }
    pub fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    /// Where the App is that brought this program (FLOW-BUNDLE).
    pub fn brought_path(&self) -> PathBuf {
        self.state().join("app.json")
    }
    /// There while Imbo is stopped because that App was deleted.
    pub fn left_path(&self) -> PathBuf {
        self.state().join("app-gone")
    }

    /// When this account last signed out at this computer itself, in
    /// milliseconds. The desktop App's sign-in ends with this computer's and
    /// the server doesn't say why; by this it knows to keep the messages.
    /// Next to the messages too, as `imbo uninstall` says how to delete this
    /// folder, which may be done before that App is opened again.
    fn signed_out_paths(&self, user: &Path, account: i32) -> Vec<PathBuf> {
        let app = user.join("Library/Application Support/Imbo");
        let app = (self.dir == user.join(".imbo") && app.is_dir()).then_some(app);
        let folders = [Some(self.state()), app].into_iter().flatten();
        let name = format!("signed-out-{account}");
        folders.map(|f| f.join(&name)).collect()
    }

    /// Sign `account` out here with `call`, which tells the server. The note
    /// is there before the server passes it on. When the server refuses, the
    /// sign-in had been taken away already, and that wasn't done here.
    pub async fn sign_out_here<T>(
        &self,
        account: i32,
        call: impl Future<Output = Result<T, Problem>>,
    ) -> Result<T, Problem> {
        let paths = self.signed_out_paths(&user_home(), account);
        let now = chrono::Utc::now().timestamp_millis().to_string();
        let _ = self.ensure();
        for path in &paths {
            let _ = write_private(path, now.as_bytes());
        }
        let done = call.await;
        if done.is_err() {
            for path in &paths {
                let _ = std::fs::remove_file(path);
            }
        }
        done
    }

    /// The tools the last setup connected (ADR-026): `imbo update` reconnects
    /// these, and the server is told them.
    pub fn tools_path(&self) -> PathBuf {
        self.state().join("tools")
    }

    /// Folders Imbo made for one session each.
    pub fn loose_folders_path(&self) -> PathBuf {
        self.state().join("loose-folders")
    }
    /// Folders macOS guards that someone has looked into from the App.
    pub fn opened_folders_path(&self) -> PathBuf {
        self.state().join("opened-folders")
    }

    pub fn tools(&self) -> Vec<String> {
        std::fs::read_to_string(self.tools_path())
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn save_tools(&self, ids: &[&str]) {
        let _ = std::fs::write(
            self.tools_path(),
            ids.iter().map(|i| format!("{i}\n")).collect::<String>(),
        );
    }

    pub fn add_tool(&self, id: &str) {
        let mut all = self.tools();
        if !all.iter().any(|t| t == id) {
            all.push(id.into());
            self.save_tools(&all.iter().map(String::as_str).collect::<Vec<_>>());
        }
    }

    pub fn remove_tool(&self, id: &str) {
        let mut all = self.tools();
        all.retain(|t| t != id);
        self.save_tools(&all.iter().map(String::as_str).collect::<Vec<_>>());
    }

    /// The folders the person's own terminal finds commands in, one a line in
    /// its order, as a login shell last told them.
    pub fn login_path(&self) -> PathBuf {
        self.state().join("path")
    }

    pub fn ensure(&self) -> anyhow::Result<()> {
        for d in [self.dir.clone(), self.logs(), self.state()] {
            std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
        }
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700)).ok();
        Ok(())
    }

    pub fn config(&self) -> Config {
        std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, cfg: &Config) -> anyhow::Result<()> {
        self.ensure()?;
        std::fs::write(self.config_path(), toml::to_string(cfg)?)?;
        Ok(())
    }

    pub fn credentials(&self) -> Option<Credentials> {
        let s = std::fs::read_to_string(self.credentials_path()).ok()?;
        toml::from_str(&s).ok()
    }

    pub fn save_credentials(&self, c: &Credentials) -> anyhow::Result<()> {
        self.ensure()?;
        write_private(&self.credentials_path(), toml::to_string(c)?.as_bytes())
    }

    pub fn clear_credentials(&self) {
        let _ = std::fs::remove_file(self.credentials_path());
    }
}

/// The temporary file is made anew, so a link left in its place is
/// replaced, not followed.
pub fn write_private(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("write {}", tmp.display()))?;
        f.write_all(data)?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub server: String,
    /// The account whose owner may open new sessions here from the App or
    /// the web; signing in to another account turns it off (FLOW-SPAWN).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_for: Option<i32>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.into(),
            spawn_for: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credentials {
    pub server: String,
    pub token: String,
    pub device_id: String,
    pub account_id: i32,
    pub name: String,
    #[serde(default)]
    pub email: String,
}

/// `macos-aarch64`, `linux-x86_64`, …
pub fn platform() -> String {
    let os = std::env::consts::OS;
    format!("{os}-{}", std::env::consts::ARCH)
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
    if ok {
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        let s = String::from_utf8_lossy(&buf[..end]).to_string();
        let s = s.trim_end_matches(".local").to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "computer".into()
}

/// Where to look for commands: the folders in `Home::login_path`, then PATH.
/// The service has the PATH it was set up with, where the copy of a tool the
/// person has replaced since can come before the new one.
pub fn path() -> OsString {
    let own = std::env::var_os("PATH").unwrap_or_default();
    let login = std::fs::read_to_string(Home::resolve().login_path()).unwrap_or_default();
    let login = login.lines().map(PathBuf::from);
    std::env::join_paths(login.chain(std::env::split_paths(&own))).unwrap_or(own)
}

/// The path `tilde` wrote as `p`.
pub fn untilde(p: &str) -> PathBuf {
    match p.strip_prefix('~') {
        Some("") => user_home(),
        Some(rest) if rest.starts_with('/') => user_home().join(&rest[1..]),
        _ => p.into(),
    }
}

/// Find an executable on [`path`].
pub fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&path())
        .map(|d| d.join(name))
        .find(|p| runs(p))
}

/// Whether `path` is a program.
pub fn runs(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use imbo_proto::{ErrorCode, Problem};

    #[tokio::test]
    async fn only_a_sign_out_the_server_took_leaves_a_note() {
        let dir = std::env::temp_dir().join(format!("imbo-left-{}", std::process::id()));
        let home = super::Home { dir: dir.clone() };
        let note = dir.join("state/signed-out-7");
        let start = chrono::Utc::now().timestamp_millis();
        let there = async {
            assert!(note.exists(), "before the server hears of it");
            Ok(())
        };
        home.sign_out_here(7, there).await.unwrap();
        let at: i64 = std::fs::read_to_string(&note).unwrap().parse().unwrap();
        assert!(at >= start && !dir.join("state/signed-out-8").exists());
        for code in [ErrorCode::Unauthorized, ErrorCode::ServerUnreachable] {
            let no = async { Err::<(), _>(Problem::new(code, "")) };
            home.sign_out_here(7, no).await.unwrap_err();
            assert!(!note.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_note_is_next_to_the_messages_too_once_the_app_was_there() {
        let user = std::env::temp_dir().join(format!("imbo-left-app-{}", std::process::id()));
        let app = user.join("Library/Application Support/Imbo");
        let home = |dir: &str| super::Home {
            dir: user.join(dir),
        };
        let paths = |dir| home(dir).signed_out_paths(&user, 7);
        let own = user.join(".imbo/state/signed-out-7");
        assert_eq!(paths(".imbo"), std::slice::from_ref(&own));
        std::fs::create_dir_all(&app).unwrap();
        assert_eq!(paths(".imbo"), [own, app.join("signed-out-7")]);
        assert_eq!(paths("tmp"), [user.join("tmp/state/signed-out-7")]);
        std::fs::remove_dir_all(user).unwrap();
    }

    #[test]
    fn a_link_in_place_of_the_temporary_file_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("imbo-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("1.tmp")).unwrap();
        super::write_private(&dir.join("1.json"), b"{}").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(dir.join("1.json")).unwrap(), "{}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
