//! FLOW-FOLDERS: the folders of this computer, for its owner to open a new
//! session in. Read when someone looks, and nothing is kept of it: not
//! here, and not on the server it goes through.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use imbo_proto::api::{FolderLook, FolderView, FoldersResponse};
use imbo_proto::{ErrorCode, Problem};

use super::D;
use super::sessions::project;
use crate::adapters;
use crate::paths::{Home, tilde, user_home};

/// Folders of one level, and those a search finds.
const LEVEL: usize = 500;
const FOUND: usize = 50;
/// A search goes this deep and this long.
const DEPTH: usize = 6;
const SEARCH: Duration = Duration::from_secs(3);
/// macOS may be asking at the computer all this while.
const LOOK: Duration = Duration::from_secs(15);
/// Before a program in the background gets to look into these, macOS asks
/// at the computer: only when someone opens one of them, not on the way.
const GUARDED: [&str; 3] = ["Desktop", "Documents", "Downloads"];
/// Folders that look like one file.
const BUNDLES: [&str; 8] = [
    "app",
    "bundle",
    "framework",
    "photoslibrary",
    "musiclibrary",
    "tvlibrary",
    "xcodeproj",
    "xcworkspace",
];
/// Where programs keep their files in the home folder.
const OWN: &str = if cfg!(windows) { "AppData" } else { "Library" };
/// A search doesn't look for a project among what tools put here.
const MADE: [&str; 9] = [
    "node_modules",
    "target",
    "build",
    "dist",
    "vendor",
    "Pods",
    "DerivedData",
    "venv",
    "__pycache__",
];

fn home() -> PathBuf {
    let home = user_home();
    crate::paths::canonical(&home).unwrap_or(home)
}

/// `path` as people write it, or without `~`.
pub fn written(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some(rest) => home().join(rest.trim_start_matches(std::path::is_separator)),
        None => path.into(),
    }
}

/// The folders sessions open in without asking at the computer first, the
/// latest used first: where a tool is trusted already, and where one is
/// open.
pub fn used(d: &D) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![];
    let open = d.sessions.lock().unwrap().folders();
    let known = open.into_iter().filter_map(adapters::openable).chain(
        adapters::all()
            .iter()
            .flat_map(|a| a.folders())
            .map(|f| f.path),
    );
    let loose = loose(&d.home);
    for f in known {
        if !out.contains(&f) && !loose.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Whether `path` is one of them, or below one.
pub fn is_used(used: &[PathBuf], path: &Path) -> bool {
    used.iter().any(|u| path.starts_with(u))
}

/// The folder a session's `Project::key` stands for.
pub fn of_project(d: &D, key: &str) -> Option<PathBuf> {
    let number = d.home.folders_key();
    used(d)
        .into_iter()
        .find(|f| project(&number, f).is_some_and(|p| p.key == key))
}

/// Folders [`make`] made.
pub fn loose(home: &Home) -> BTreeSet<PathBuf> {
    let text = std::fs::read_to_string(home.loose_folders_path()).unwrap_or_default();
    text.lines().map(PathBuf::from).collect()
}

/// A new empty folder for a session that needs none: `~/Imbo/2026-12-23-0935`.
pub fn make(d: &D) -> std::io::Result<PathBuf> {
    let all = home().join("Imbo");
    std::fs::create_dir_all(&all)?;
    let now = chrono::Utc::now();
    let name = now
        .with_timezone(&crate::mcp::local_offset(now))
        .format("%Y-%m-%d-%H%M")
        .to_string();
    let mut n = 1;
    let path = loop {
        let path = all.join(match n {
            1 => name.clone(),
            n => format!("{name}-{n}"),
        });
        match std::fs::create_dir(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            r => break r.map(|()| path)?,
        }
    };
    let path = crate::paths::canonical(path)?;
    let mut s = d.sessions.lock().unwrap();
    s.loose.insert(path.clone());
    let text: String = s
        .loose
        .iter()
        .map(|p| format!("{}\n", p.display()))
        .collect();
    std::fs::write(d.home.loose_folders_path(), text)?;
    Ok(path)
}

pub async fn look(d: &D, look: FolderLook) -> Result<FoldersResponse, Problem> {
    let me = d.clone();
    let done = tokio::task::spawn_blocking(move || {
        let see = See {
            used: used(&me),
            key: me.home.folders_key(),
            opened: me.home.opened_folders_path(),
        };
        match look.find {
            Some(words) => Ok(see.find(words.trim())),
            None => see.level(look.path.as_deref().unwrap_or("~")),
        }
    });
    match tokio::time::timeout(LOOK, done).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(Problem::new(ErrorCode::Unavailable, e.to_string())),
        Err(_) => Err(kept_out()),
    }
}

fn no(code: ErrorCode, reason: &str, detail: &str) -> Problem {
    let mut p = Problem::new(code, detail);
    p.extra.insert("reason".into(), reason.into());
    p
}

fn kept_out() -> Problem {
    no(
        ErrorCode::Unavailable,
        "permission",
        "macOS doesn't let Imbo look into this folder until someone allows it at that computer.",
    )
}

struct See {
    used: Vec<PathBuf>,
    key: String,
    /// A file with the [`GUARDED`] folders someone opened, which macOS let
    /// us look into.
    opened: PathBuf,
}

impl See {
    fn level(&self, path: &str) -> Result<FoldersResponse, Problem> {
        let missing = || no(ErrorCode::NotFound, "missing", "No such folder there.");
        let at = crate::paths::canonical(written(path)).map_err(|_| missing())?;
        // Nothing outside, or that `inside` leaves out, is anyone's business,
        // but for a project there.
        if !listed(&at) && !is_used(&self.used, &at) {
            return Err(missing());
        }
        let mut folders = inside(&at).map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => kept_out(),
            _ => missing(),
        })?;
        if self.guards(&at) {
            let text = std::fs::read_to_string(&self.opened).unwrap_or_default();
            let _ = std::fs::write(&self.opened, format!("{text}{}\n", at.display()));
        }
        let more = folders.len() > LEVEL;
        folders.truncate(LEVEL);
        Ok(FoldersResponse {
            at: Some(tilde(&at)),
            folders: folders.iter().map(|f| self.view(f)).collect(),
            more,
        })
    }

    /// Folders with `words` in their names; without words, the used ones.
    fn find(&self, words: &str) -> FoldersResponse {
        let words = words.to_lowercase();
        let fits = |p: &Path| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.to_lowercase().contains(&words)
        };
        let mut found: Vec<PathBuf> = self.used.iter().filter(|p| fits(p)).cloned().collect();
        let mut more = false;
        if !words.is_empty() {
            let end = Instant::now() + SEARCH;
            let mut next = VecDeque::from([(home(), 0)]);
            while let Some((at, depth)) = next.pop_front() {
                if found.len() > FOUND || Instant::now() > end {
                    more = true;
                    break;
                }
                for f in inside(&at).unwrap_or_default() {
                    if fits(&f) && !found.contains(&f) {
                        found.push(f.clone());
                    }
                    let name = f.file_name().unwrap_or_default().to_string_lossy();
                    if depth + 1 < DEPTH && !MADE.contains(&name.as_ref()) && !self.guards(&f) {
                        next.push_back((f, depth + 1));
                    }
                }
            }
        }
        more |= found.len() > FOUND;
        found.truncate(FOUND);
        FoldersResponse {
            at: None,
            folders: found.iter().map(|f| self.view(f)).collect(),
            more,
        }
    }

    fn view(&self, path: &Path) -> FolderView {
        FolderView {
            path: tilde(path),
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            key: project(&self.key, path).map(|p| p.key),
            has_more: self.guards(path) || inside(path).is_ok_and(|l| !l.is_empty()),
            used: is_used(&self.used, path),
        }
    }

    /// Whether macOS would ask before we look into `path`.
    fn guards(&self, path: &Path) -> bool {
        cfg!(target_os = "macos")
            && path.parent() == Some(home().as_path())
            && path
                .file_name()
                .is_some_and(|n| GUARDED.iter().any(|g| n == *g))
            && !std::fs::read_to_string(&self.opened)
                .unwrap_or_default()
                .lines()
                .any(|l| Path::new(l) == path)
    }
}

/// Whether going down from the home folder leads to `path`.
fn listed(path: &Path) -> bool {
    path.strip_prefix(home()).is_ok_and(|rest| {
        let hidden = |c: Component| c.as_os_str().as_encoded_bytes().starts_with(b".");
        !rest.starts_with(OWN) && !rest.components().any(hidden)
    })
}

/// Windows marks what it doesn't show, such as the links it keeps in the
/// home folder for old programs.
#[cfg(windows)]
fn out_of_sight(e: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
    e.metadata()
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

/// The folders in `at` that people know of, by name.
fn inside(at: &Path) -> std::io::Result<Vec<PathBuf>> {
    let home = home();
    let mut out: Vec<(String, PathBuf)> = vec![];
    for e in std::fs::read_dir(at)?.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        let bundle = Path::new(&name)
            .extension()
            .is_some_and(|x| BUNDLES.iter().any(|b| x == *b));
        if name.starts_with('.') || bundle || (at == home && name == OWN) {
            continue;
        }
        #[cfg(windows)]
        if out_of_sight(&e) {
            continue;
        }
        let path = match e.file_type() {
            Ok(t) if t.is_dir() => e.path(),
            // A link to one, unless it leads away.
            Ok(t) if t.is_symlink() => match crate::paths::canonical(e.path()) {
                Ok(p) if p.is_dir() && p.starts_with(&home) && !at.starts_with(&p) => p,
                _ => continue,
            },
            _ => continue,
        };
        out.push((name.to_lowercase(), path));
    }
    out.sort();
    Ok(out.into_iter().map(|(_, p)| p).collect())
}
