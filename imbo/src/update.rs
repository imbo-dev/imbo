//! New versions: the daemon's daily check, the hint after terminal commands,
//! and `imbo update` (REQ-046, REQ-047, ADR-026).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

use crate::paths::{Home, exe, tilde};
use crate::ui;

const DEFAULT_BASE: &str = "https://github.com/imbo-dev/imbo/releases/latest/download";
/// `imbo update` tries a failed download this many more times, like install.sh:
/// connections to GitHub sometimes drop mid-way.
const RETRIES: u32 = 3;
const RETRY_GAP: Duration = Duration::from_secs(2);

/// Where releases are downloaded from; `IMBO_DOWNLOAD_BASE` as in install.sh.
pub fn base() -> String {
    std::env::var("IMBO_DOWNLOAD_BASE")
        .ok()
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE.into())
        .trim_end_matches('/')
        .to_string()
}

/// In the order versions sort in: a release after its own pre-releases, and
/// those by their parts, numbers before words.
#[derive(PartialEq, PartialOrd)]
struct Version([u64; 3], bool, Vec<Part>);

#[derive(PartialEq, PartialOrd)]
enum Part {
    Number(u64),
    Word(String),
}

fn parse(v: &str) -> Option<Version> {
    let (core, pre) = match v.trim().split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v.trim(), None),
    };
    let mut n = core.split('.').map(|p| p.parse::<u64>().ok());
    let r = [n.next()??, n.next()??, n.next()??];
    let parts = pre.into_iter().flat_map(|p| p.split('.'));
    let parts = parts.map(|p| {
        p.parse()
            .map_or_else(|_| Part::Word(p.into()), Part::Number)
    });
    n.next()
        .is_none()
        .then(|| Version(r, pre.is_none(), parts.collect()))
}

/// True when version `a` is newer than `b`; false when either doesn't parse.
pub fn newer(a: &str, b: &str) -> bool {
    matches!((parse(a), parse(b)), (Some(a), Some(b)) if a > b)
}

/// 2.0.0-alpha.1 and the like.
pub fn is_trial(v: &str) -> bool {
    v.contains('-')
}

fn curl(args: &[&str], retries: u32) -> anyhow::Result<Vec<u8>> {
    let mut tried = 0;
    loop {
        // Given up only when it stalls: the package takes minutes on a slow line.
        let out = Command::new("curl")
            .args(["-fsSL", "--connect-timeout", "30"])
            .args(["--speed-limit", "1000", "--speed-time", "30"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .context("run curl")?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        if tried == retries {
            bail!(
                "{}",
                String::from_utf8_lossy(&out.stderr)
                    .trim()
                    .trim_start_matches("curl: ")
            );
        }
        tried += 1;
        std::thread::sleep(RETRY_GAP);
    }
}

/// The daemon's daily check: one try, a failure waits for the next day.
pub fn fetch_latest() -> anyhow::Result<String> {
    latest(0)
}

/// The latest released version, read from the release's `version` file.
fn latest(retries: u32) -> anyhow::Result<String> {
    let url = format!("{}/version", base());
    let body = curl(&[&url], retries).with_context(|| format!("download {url}"))?;
    let v = String::from_utf8_lossy(&body).trim().to_string();
    if parse(&v).is_none() {
        bail!("{url} doesn't hold a version number");
    }
    Ok(v)
}

fn latest_path(home: &Home) -> PathBuf {
    home.state().join("latest-version")
}

pub fn save_latest(home: &Home, v: &str) {
    let _ = home.ensure();
    let _ = std::fs::write(latest_path(home), format!("{v}\n"));
}

/// The newest version the daemon found, when it is newer than this program.
pub fn available(home: &Home) -> Option<String> {
    let v = std::fs::read_to_string(latest_path(home)).ok()?;
    let v = v.trim();
    newer(v, crate::VERSION).then(|| v.to_string())
}

/// One line after a command run in a terminal when a newer version is out.
pub fn hint() {
    if !console::Term::stderr().is_term() {
        return;
    }
    if let Some(v) = available(&Home::resolve()) {
        eprintln!(
            "{}",
            ui::dim(format!(
                "imbo {v} is out (you have {}) · run `imbo update`",
                crate::VERSION
            ))
        );
    }
}

fn platform() -> anyhow::Result<String> {
    let os = match std::env::consts::OS {
        "macos" => "macos",
        "linux" => "linux",
        o => bail!("unsupported system {o}"),
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        a => bail!("unsupported chip {a}"),
    };
    Ok(format!("{os}-{arch}"))
}

/// Download, check and unpack the package; returns the new program's path.
fn download(base: &str, into: &Path) -> anyhow::Result<PathBuf> {
    let pkg = format!("imbo-{}.tar.gz", platform()?);
    let packed = curl(&[&format!("{base}/{pkg}")], RETRIES)
        .with_context(|| format!("download {base}/{pkg}"))?;
    let sums = curl(&[&format!("{base}/checksums.txt")], RETRIES)
        .with_context(|| format!("download {base}/checksums.txt"))?;
    let sums = String::from_utf8_lossy(&sums);
    let want = sums
        .lines()
        .find_map(|l| l.strip_suffix(&format!(" {pkg}")))
        .map(|h| h.trim().to_string())
        .with_context(|| format!("checksum mismatch: {pkg} is not listed in checksums.txt"))?;
    let got = hex::encode(Sha256::digest(&packed));
    if want != got {
        bail!("checksum mismatch for {pkg} (expected {want}, got {got})");
    }
    let at = into.join(&pkg);
    std::fs::write(&at, packed).with_context(|| format!("write {}", tilde(&at)))?;
    let out = Command::new("tar")
        .arg("-xzf")
        .arg(&at)
        .arg("-C")
        .arg(into)
        .output()
        .context("run tar")?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!(
            "unpack {}: {}",
            tilde(&at),
            why.lines().next().unwrap_or("tar failed")
        );
    }
    let bin = into.join("imbo");
    if !bin.is_file() {
        bail!("the package has no imbo program");
    }
    Ok(bin)
}

/// The version a program reports, e.g. "0.2.11" from "imbo 0.2.11".
pub fn version_of(bin: &Path) -> anyhow::Result<String> {
    let out = Command::new(bin)
        .arg("--version")
        .output()
        .with_context(|| format!("run {}", bin.display()))?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .strip_prefix("imbo ")
        .filter(|v| out.status.success() && parse(v).is_some())
        .map(str::to_string)
        .with_context(|| format!("{} doesn't run on this computer", bin.display()))
}

/// What is being put in place of a program is next to it under this name.
const STAGED: &str = ".imbo-update-";

/// Put `new` in place of `target`: copied next to it, then renamed over it.
/// Only its content: a copy would take along macOS's mark of a download.
pub fn replace(new: &Path, target: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let staged = target.with_file_name(format!("{STAGED}{}", std::process::id()));
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    std::fs::read(new)
        .and_then(|program| std::fs::write(&staged, program))
        .and_then(|()| {
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
            std::fs::rename(&staged, target)
        })
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&staged);
        })
        .with_context(|| format!("write {}", tilde(target)))
}

/// A folder for the new program, next to `target`: whether that can be
/// replaced shows before downloading, and the one for temporary files may be
/// full or let nothing run. What an update that broke off left is cleared away.
fn workshop(target: &Path) -> anyhow::Result<PathBuf> {
    let dir = target.parent().unwrap_or(Path::new("/"));
    let there = std::fs::read_dir(dir).into_iter().flatten().flatten();
    for old in there.filter(|f| f.file_name().to_string_lossy().starts_with(STAGED)) {
        let _ = std::fs::remove_file(old.path());
        let _ = std::fs::remove_dir_all(old.path());
    }
    let new = target.with_file_name(format!("{STAGED}{}.new", std::process::id()));
    std::fs::create_dir(&new).with_context(|| format!("write in {}", tilde(dir)))?;
    Ok(new)
}

/// `imbo update`.
pub async fn update() -> anyhow::Result<()> {
    let base = base();
    let latest = latest(RETRIES).map_err(|e| failed(&e))?;
    if !newer(&latest, crate::VERSION) {
        save_latest(&Home::resolve(), &latest);
        ui::ok_line(&format!("imbo {} is the latest version", crate::VERSION));
        return Ok(());
    }
    // Asked now: once the file is replaced, Linux says it is deleted.
    let me = exe();
    let target = me.canonicalize().unwrap_or_else(|_| me.clone());
    let tmp = workshop(&target).map_err(|e| failed(&e))?;
    eprintln!(
        "{}",
        ui::dim(format!("downloading imbo {latest} from {base}"))
    );
    let res = download(&base, &tmp).and_then(|bin| {
        let v = version_of(&bin)?;
        replace(&bin, &target)?;
        Ok(v)
    });
    let _ = std::fs::remove_dir_all(&tmp);
    let got = res.map_err(|e| failed(&e))?;
    ui::ok_line(&format!(
        "Updated imbo {} → {got}  {}",
        crate::VERSION,
        ui::dim(tilde(&me))
    ));
    // The new program restarts the daemon and reconnects the tools (ADR-026).
    // Started by the path the user ran, so the configs keep pointing there.
    use std::os::unix::process::CommandExt;
    let err = Command::new(&me).args(["setup", "--refresh"]).exec();
    bail!("Couldn't restart Imbo with the new program ({err}); run `imbo setup`")
}

fn failed(e: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("Couldn't update: {e:#}. Nothing was changed.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.2.11", "0.2.10"));
        assert!(newer("0.3.0", "0.2.99"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(!newer("0.2.10", "0.2.10"));
        assert!(!newer("0.2.9", "0.2.10"));
        assert!(newer("0.2.10", "0.2.10-rc.1"));
        assert!(!newer("0.2.10-rc.1", "0.2.10"));
        assert!(newer("2.0.0-alpha.2", "2.0.0-alpha.1"));
        assert!(newer("2.0.0-alpha.10", "2.0.0-alpha.9"));
        assert!(!newer("2.0.0-alpha.1", "2.0.0-alpha.1"));
        assert!(newer("2.0.0-beta.1", "2.0.0-alpha.9"));
        assert!(newer("2.0.0-alpha.1", "0.2.36"));
        assert!(!newer("0.2.36", "2.0.0-alpha.1"));
        assert!(newer("2.0.0", "2.0.0-alpha.9"));
        assert!(!newer("garbage", "0.2.10"));
        assert!(!newer("0.2", "0.1.0"));
        assert!(!newer("0.2.10.1", "0.1.0"));
    }
}
