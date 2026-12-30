//! New versions: the daemon's daily check, the hint after terminal commands,
//! and `imbo update` (REQ-046, REQ-047, ADR-026).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

use crate::paths::{Home, exe, tilde};
use crate::ui;

#[cfg(windows)]
mod proxy;

const DEFAULT_BASE: &str = "https://github.com/imbo-dev/imbo/releases/latest/download";
/// The program's file.
pub const PROGRAM: &str = if cfg!(windows) { "imbo.exe" } else { "imbo" };
/// `imbo update` tries a failed download again after each of these, like
/// install.sh: connections to GitHub sometimes drop mid-way, or for a while.
const GAPS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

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

fn curl(args: &[&str], url: &str) -> anyhow::Result<Output> {
    let mut curl = Command::new("curl");
    // Given up only when it stalls: the package takes minutes on a slow line.
    curl.args(["-fsSL", "--connect-timeout", "30"]);
    curl.args(["--speed-limit", "1000", "--speed-time", "30"]);
    #[cfg(windows)]
    if let Some(proxy) = proxy::to(url) {
        curl.args(["-x", &proxy]);
    }
    curl.args(args)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .context("run curl")
}

fn why(out: &Output) -> anyhow::Error {
    let said = String::from_utf8_lossy(&out.stderr);
    anyhow::anyhow!("{}", said.trim().trim_start_matches("curl: "))
}

/// Download `url` to `to`. One that broke off goes on from there, or starts
/// over where the server can't, and is given up when the tries after all of
/// `gaps` bring no more of it.
fn fetch(url: &str, to: &Path, gaps: &[Duration]) -> anyhow::Result<()> {
    let have = || std::fs::metadata(to).map_or(0, |m| m.len());
    let (mut most, mut left) = (0, gaps.iter());
    loop {
        let out = curl(&["-C", "-", "-o", &to.to_string_lossy()], url)?;
        if out.status.success() {
            return Ok(());
        }
        if out.status.code() == Some(23) {
            // It couldn't be written, and curl doesn't say why; writing more does.
            let mut to_end = std::fs::OpenOptions::new();
            to_end
                .create(true)
                .append(true)
                .open(to)
                .and_then(|mut f| f.write_all(&[0; 1 << 20]))
                .with_context(|| format!("write {}", tilde(to)))?;
            return Err(why(&out)).with_context(|| format!("download {url}"));
        }
        if have() > most {
            (most, left) = (have(), gaps.iter());
        } else if have() > 0 && matches!(out.status.code(), Some(22 | 33 | 36)) {
            // The server can't go on from there.
            std::fs::remove_file(to).with_context(|| format!("start over {}", to.display()))?;
            continue;
        }
        let Some(gap) = left.next() else {
            return Err(why(&out)).with_context(|| format!("download {url}"));
        };
        std::thread::sleep(*gap);
    }
}

/// The daemon's daily check: one try, a failure waits for the next day.
pub fn fetch_latest() -> anyhow::Result<String> {
    latest(&[])
}

/// The latest released version, read from the release's `version` file.
fn latest(gaps: &[Duration]) -> anyhow::Result<String> {
    let url = format!("{}/version", base());
    let mut left = gaps.iter();
    let out = loop {
        let out = curl(&[], &url)?;
        if out.status.success() {
            break out;
        }
        let Some(gap) = left.next() else {
            return Err(why(&out)).with_context(|| format!("download {url}"));
        };
        std::thread::sleep(*gap);
    };
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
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
        "windows" => "windows",
        o => bail!("unsupported system {o}"),
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        a => bail!("unsupported chip {a}"),
    };
    Ok(format!("{os}-{arch}"))
}

/// Download `pkg` into `into` and check it.
fn package(base: &str, pkg: &str, into: &Path, gaps: &[Duration]) -> anyhow::Result<PathBuf> {
    let (at, list) = (into.join(pkg), into.join("checksums.txt"));
    let mut again = true;
    loop {
        fetch(&format!("{base}/{pkg}"), &at, gaps)?;
        fetch(&format!("{base}/checksums.txt"), &list, gaps)?;
        let sums = std::fs::read_to_string(&list).context("read checksums.txt")?;
        let want = sums
            .lines()
            .find_map(|l| l.strip_suffix(&format!(" {pkg}")))
            .map(|h| h.trim().to_string())
            .with_context(|| format!("checksum mismatch: {pkg} is not listed in checksums.txt"))?;
        let packed = std::fs::read(&at).with_context(|| format!("read {}", tilde(&at)))?;
        let got = hex::encode(Sha256::digest(&packed));
        if want == got {
            return Ok(at);
        }
        if !again {
            bail!("checksum mismatch for {pkg} (expected {want}, got {got})");
        }
        // Once more, all of it: a newer version may have come out between two
        // parts of the download.
        again = false;
        let _ = std::fs::remove_file(&at);
        let _ = std::fs::remove_file(&list);
    }
}

/// Download, check and unpack the package; returns the new program's path.
fn download(base: &str, into: &Path) -> anyhow::Result<PathBuf> {
    let pkg = format!("imbo-{}.tar.gz", platform()?);
    let at = package(base, &pkg, into, &GAPS)?;
    // Windows' own, for Git for Windows has one that takes `C:` for a computer.
    let tar = match std::env::var_os("SystemRoot").filter(|_| cfg!(windows)) {
        Some(windows) => PathBuf::from(windows).join(r"System32\tar.exe"),
        None => "tar".into(),
    };
    let out = Command::new(tar)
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
    let bin = into.join(PROGRAM);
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
        .map_err(|e| crate::service::refused(e, bin))?;
    version_in(&String::from_utf8_lossy(&out.stdout))
        .filter(|_| out.status.success())
        .map(str::to_string)
        .with_context(|| format!("{} doesn't run on this computer", bin.display()))
}

/// The same, and what the program comes with starts too: Smart App Control
/// asks about each by itself.
pub fn runs(bin: &Path) -> anyhow::Result<String> {
    let version = version_of(bin)?;
    #[cfg(windows)]
    crate::service::starts(&bin.with_file_name(crate::service::BACKGROUND))?;
    Ok(version)
}

/// The version in "imbo 0.2.11" or "imbo 0.2.11 Windows preview".
fn version_in(said: &str) -> Option<&str> {
    let version = said.trim().strip_prefix("imbo ")?.split(' ').next()?;
    parse(version).map(|_| version)
}

/// What is being put in place of a program is next to it under this name.
const STAGED: &str = ".imbo-update-";

/// Put the program `new` in place of `target`, and what it comes with.
pub fn renew(new: &Path, target: &Path) -> anyhow::Result<()> {
    // First: the old one runs the new program too, but not the other way.
    #[cfg(windows)]
    {
        let name = crate::service::BACKGROUND;
        replace(&new.with_file_name(name), &target.with_file_name(name))?;
    }
    replace(new, target)
}

/// Put `new` in place of `target`: copied next to it, then renamed over it.
/// Only its content: a copy would take along macOS's mark of a download.
fn replace(new: &Path, target: &Path) -> anyhow::Result<()> {
    let staged = target.with_file_name(format!("{STAGED}{}", std::process::id()));
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    std::fs::read(new)
        .and_then(|program| std::fs::write(&staged, program))
        .and_then(|()| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
            }
            swap(&staged, target)
        })
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&staged);
        })
        .with_context(|| format!("write {}", tilde(target)))
}

#[cfg(unix)]
fn swap(new: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(new, target)
}

/// A program that runs can't be replaced on Windows, but it can be renamed.
#[cfg(windows)]
fn swap(new: &Path, target: &Path) -> std::io::Result<()> {
    if !target.exists() {
        return std::fs::rename(new, target);
    }
    let old = format!("{STAGED}{}.old", uuid::Uuid::now_v7().simple());
    let old = target.with_file_name(old);
    std::fs::rename(target, &old)?;
    std::fs::rename(new, target).inspect_err(|_| {
        let _ = std::fs::rename(&old, target);
    })
}

/// Clear away what updates left in `dir`. Programs that still run stay.
pub fn clear(dir: &Path) {
    let there = std::fs::read_dir(dir).into_iter().flatten().flatten();
    for old in there.filter(|f| f.file_name().to_string_lossy().starts_with(STAGED)) {
        let _ = std::fs::remove_file(old.path());
        let _ = std::fs::remove_dir_all(old.path());
    }
}

/// A folder for the new program, next to `target`: whether that can be
/// replaced shows before downloading, and the one for temporary files may be
/// full or let nothing run. What an update that broke off left is cleared away.
pub fn workshop(target: &Path) -> anyhow::Result<PathBuf> {
    let dir = target.parent().unwrap_or(Path::new("/"));
    clear(dir);
    let new = target.with_file_name(format!("{STAGED}{}.new", std::process::id()));
    std::fs::create_dir(&new).with_context(|| format!("write in {}", tilde(dir)))?;
    Ok(new)
}

/// `imbo update`.
pub async fn update() -> anyhow::Result<()> {
    let base = base();
    let latest = latest(&GAPS).map_err(|e| failed(&e))?;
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
        let v = runs(&bin)?;
        renew(&bin, &target)?;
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
    let err = become_it(Command::new(&me).args(["setup", "--refresh"]));
    bail!("Couldn't restart Imbo with the new program ({err}); run `imbo setup`")
}

/// Go on as `cmd`; returns only when that failed.
#[cfg(unix)]
pub fn become_it(cmd: &mut Command) -> std::io::Error {
    std::os::unix::process::CommandExt::exec(cmd)
}

/// Go on as `cmd`, as far as Windows has that: this process waits for it and
/// ends as it does. Returns only when it didn't start.
#[cfg(windows)]
pub fn become_it(cmd: &mut Command) -> std::io::Error {
    match cmd.status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(e) => e,
    }
}

fn failed(e: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("Couldn't update: {e:#}. Nothing was changed.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_program_tells_its_version() {
        assert_eq!(version_in("imbo 0.2.11\n"), Some("0.2.11"));
        assert_eq!(version_in("imbo 2.1.0-alpha.1\n"), Some("2.1.0-alpha.1"));
        let windows = "imbo 2.1.0 Windows preview\r\n";
        assert_eq!(version_in(windows), Some("2.1.0"));
        assert_eq!(version_in("imbo: command not found\n"), None);
        assert_eq!(version_in("imbo Windows preview\n"), None);
    }

    /// A place to download from that breaks every answer off after `most`
    /// bytes. Its address, and where each request for the package started.
    fn site(
        most: usize,
        ranges: bool,
        file: impl Fn(&str, usize) -> Vec<u8> + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<usize>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(vec![]));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = BufReader::new(s.unwrap());
                let mut head = vec![];
                loop {
                    let mut line = String::new();
                    s.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    head.push(line.to_lowercase());
                }
                let from = head.iter().find_map(|l| l.strip_prefix("range: bytes="));
                let from = from.map_or(0, |r| r.trim().trim_end_matches('-').parse().unwrap());
                let path = head[0].split(' ').nth(1).unwrap().to_string();
                let n = {
                    let mut seen = seen.lock().unwrap();
                    if path == "/p" {
                        seen.push(from);
                    }
                    seen.len()
                };
                let all = file(&path, n);
                let from = if ranges { from } else { 0 };
                let (size, rest) = (all.len(), &all[from..]);
                let status = match from {
                    0 => "200 OK".to_string(),
                    _ => format!(
                        "206 Partial\r\ncontent-range: bytes {from}-{}/{size}",
                        size - 1
                    ),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n",
                    rest.len()
                );
                let s = s.get_mut();
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&rest[..rest.len().min(most)]);
            }
        });
        (at, asked)
    }

    fn sums(p: &[u8]) -> Vec<u8> {
        format!("{}  p\n", hex::encode(Sha256::digest(p))).into_bytes()
    }

    /// What `package` gets from there, and how it asked.
    fn got(
        name: &str,
        site: (String, Arc<Mutex<Vec<usize>>>),
    ) -> (Result<Vec<u8>, String>, Vec<usize>) {
        let into = std::env::temp_dir().join(format!("imbo-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&into);
        std::fs::create_dir_all(&into).unwrap();
        let r = package(&site.0, "p", &into, &[Duration::ZERO; 3]);
        let r = r.map(|at| std::fs::read(at).unwrap());
        std::fs::remove_dir_all(&into).unwrap();
        (
            r.map_err(|e| format!("{e:#}")),
            site.1.lock().unwrap().clone(),
        )
    }

    #[test]
    fn a_download_that_keeps_breaking_off_goes_on_from_there() {
        let all: Vec<u8> = (0..700_000).map(|n| (n % 251) as u8).collect();
        let file = all.clone();
        let site = site(100_000, true, move |path, _| match path {
            "/p" => file.clone(),
            _ => sums(&file),
        });
        let (r, asked) = got("on", site);
        assert!(r == Ok(all));
        assert_eq!(asked, [0, 1, 2, 3, 4, 5, 6].map(|n| n * 100_000));
    }

    #[test]
    fn it_starts_over_where_that_is_not_possible() {
        let site = site(100_000, false, |_, n| match n {
            // The rest came through on the third try.
            ..3 => vec![7; 200_000],
            _ => vec![7; 100_000],
        });
        let (r, asked) = got("over", site);
        assert!(r.unwrap_err().contains("checksums.txt"));
        assert_eq!(asked[..3], [0, 100_000, 0]);
    }

    #[test]
    fn finding_out_it_must_start_over_is_not_a_try() {
        let site = site(100_000, false, |_, _| vec![7; 200_000]);
        let (r, asked) = got("tries", site);
        assert!(r.is_err());
        assert_eq!(asked.iter().filter(|n| **n == 0).count(), 4);
        assert_eq!(asked.last(), Some(&0));
    }

    #[test]
    fn what_cannot_be_written_is_not_downloaded_again() {
        let (url, asked) = site(100_000, true, |_, _| vec![7; 200_000]);
        let to = Path::new("/imbo-nowhere/p");
        let e = fetch(&format!("{url}/p"), to, &[Duration::ZERO; 3]).unwrap_err();
        let e = format!("{e:#}");
        // Windows says why in the person's language.
        let why = if cfg!(windows) { "" } else { "No such file" };
        assert!(
            e.starts_with(&format!("write /imbo-nowhere/p: {why}")),
            "{e}"
        );
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn one_that_changed_halfway_is_downloaded_once_more() {
        // Version 2 came out after the first part of version 1.
        let version = |n: usize| {
            if n < 2 {
                vec![1; 150_000]
            } else {
                vec![2; 150_000]
            }
        };
        let new = site(100_000, true, move |path, n| match path {
            "/p" => version(n),
            _ => sums(&version(9)),
        });
        assert_eq!(
            got("new", new),
            (Ok(vec![2; 150_000]), vec![0, 100_000, 0, 100_000])
        );
        let wrong = site(100_000, true, move |path, n| match path {
            "/p" => version(n),
            _ => sums(b"another"),
        });
        let (r, asked) = got("wrong", wrong);
        assert!(r.unwrap_err().contains("checksum mismatch"));
        assert_eq!(asked.len(), 4);
    }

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
