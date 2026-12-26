//! The folders a tool keeps its settings in, for a tool that can be pointed
//! at another one: a person can have a folder for each of their accounts,
//! made by hand or by a profile switcher (ADR-HOMES-002).

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use imbo_proto::local::ToolHome;
use serde_json::Value;

use super::{Adapter, Change, Connected};
use crate::paths::{HOME_VAR, Home, tilde, user_home};

/// How a tool keeps its settings in a folder.
pub trait Homes: Send + Sync {
    /// The variable that names the folder to the tool.
    fn var(&self) -> &'static str;

    /// Its name in the person's home when that isn't set, as `.claude`.
    fn name(&self) -> &'static str;

    /// The file in it that connecting changes.
    fn settings(&self) -> &'static str;

    /// The folder this process's own environment names.
    fn own(&self) -> PathBuf;

    /// Those Imbo was connected in or sessions registered from, by the
    /// session, the latest last.
    fn known(&self) -> Vec<(String, PathBuf)>;

    /// Whether the tool has kept its things in `dir`: other programs have
    /// a settings file of that name too.
    fn is_one(&self, dir: &Path) -> bool;

    /// Folders of profile switchers with one in each of theirs, below the
    /// person's home.
    fn switchers(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether Imbo is connected in `dir`.
    fn has_imbo(&self, home: &Home, dir: &Path) -> bool;

    fn changes_in(&self, dir: &Path) -> Vec<Change>;

    /// Connect Imbo in `dirs`, which have the same settings file.
    fn connect_in(&self, home: &Home, bin: &Path, dirs: &[PathBuf]) -> Result<Connected, String>;

    /// Undo that in `dirs`, and leave it working in the others.
    fn disconnect_in(&self, home: &Home, bin: Option<&Path>, dirs: &[PathBuf]);
}

/// One to list: a folder, and the others with the same settings file.
#[derive(Debug, PartialEq)]
pub struct Row {
    pub dir: PathBuf,
    pub same: Vec<PathBuf>,
}

impl Row {
    pub fn dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.dir.clone()];
        dirs.extend(self.same.iter().cloned());
        dirs
    }
}

/// Every folder of the tool there is, the default first; that one or the
/// daemon's own when the tool was never used. `login` is the environment of
/// the person's own terminal, as far as it's known.
pub fn find(h: &dyn Homes, login: &[(String, String)]) -> Vec<Row> {
    let user = user_home();
    // What a window was opened with, its helpers have too: which program each
    // process is takes much longer to tell.
    let named = |pid: u32| {
        let dir = crate::procs::env(pid, h.var())?;
        let theirs = crate::procs::env(pid, HOME_VAR).map(PathBuf::from);
        (theirs.as_ref() == Some(&user)).then(|| dir.into())
    };
    let running = crate::procs::pids().into_iter().filter_map(named).collect();
    look(h, &user, login, running)
}

fn look(
    h: &dyn Homes,
    user: &Path,
    login: &[(String, String)],
    running: BTreeSet<PathBuf>,
) -> Vec<Row> {
    let default = user.join(h.name());
    let mut dirs: Vec<PathBuf> = by_name(h, user);
    dirs.retain(|d| h.is_one(d));

    // The tool was told to use these.
    let mut told = vec![default.clone(), h.own()];
    told.extend(by_startup_files(h.var(), user));
    let said = login.iter().filter(|(k, _)| k == h.var());
    told.extend(said.map(|(_, v)| PathBuf::from(v)));
    let typed = told.len();
    told.extend(running);
    told.extend(h.known().into_iter().map(|(_, dir)| dir));
    for (i, dir) in told.into_iter().enumerate() {
        // Without what a trailing slash leaves.
        let dir: PathBuf = dir.components().collect();
        let there = h.is_one(&dir) || dir.join(h.settings()).exists();
        if dirs.contains(&dir) || !dir.is_absolute() || !there {
            continue;
        }
        // A tool may say where the folder it was given really is.
        let real = crate::paths::canonical(&dir).ok();
        let resolved = i >= typed && real.as_ref() == Some(&dir);
        if resolved && dirs.iter().any(|d| crate::paths::canonical(d).ok() == real) {
            continue;
        }
        dirs.push(dir);
    }
    if dirs.is_empty() {
        dirs.push(h.own());
    }
    dirs.sort_by_key(|d| (*d != default, d.is_symlink(), d.clone()));

    let mut rows: Vec<(PathBuf, Row)> = vec![];
    for dir in dirs {
        let file = settings_of(h, &dir);
        match rows.iter_mut().find(|(f, _)| *f == file) {
            Some((_, row)) => row.same.push(dir),
            None => rows.push((file, Row { dir, same: vec![] })),
        }
    }
    rows.into_iter().map(|(_, row)| row).collect()
}

/// The settings file of `dir` by its real path, there or not.
pub fn settings_of(h: &dyn Homes, dir: &Path) -> PathBuf {
    let file = dir.join(h.settings());
    crate::paths::canonical(&file).unwrap_or_else(|_| {
        crate::paths::canonical(dir)
            .unwrap_or_else(|_| dir.into())
            .join(h.settings())
    })
}

/// The usual places: named like the tool's own folder, in one named so, and
/// what profile switchers make. Not every folder of the person's home: other
/// programs have a `config.toml` too.
fn by_name(h: &dyn Homes, user: &Path) -> Vec<PathBuf> {
    let name = h.name().trim_start_matches('.');
    let below = |dir: &Path| {
        let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let mut all: Vec<_> = all.map(|e| e.path()).filter(|p| p.is_dir()).collect();
        all.sort();
        all
    };
    let starts = |p: &Path, with: &str| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(with))
    };
    let mut out = vec![];
    for dir in below(user) {
        // What is inside the tool's own folder is that one's.
        let own = dir == user.join(h.name());
        if starts(&dir, h.name()) && !own {
            let inside = below(&dir);
            let profiles = below(&dir.join("profiles"));
            out.push(dir);
            out.extend(inside.into_iter().chain(profiles));
        } else if starts(&dir, &format!("{name}-")) {
            out.push(dir);
        }
    }
    for dir in below(&user.join(".config")) {
        if starts(&dir, name) {
            let inside = below(&dir);
            out.push(dir);
            out.extend(inside);
        }
    }
    let switchers = h.switchers().iter();
    out.extend(switchers.flat_map(|s| below(&user.join(s))));
    out
}

/// Files a shell reads as it starts, where people write aliases.
const STARTUP: [&str; 10] = [
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".aliases",
    ".zsh_aliases",
    ".bash_aliases",
    ".config/fish/config.fish",
];

/// What the startup files set `var` to.
fn by_startup_files(var: &str, user: &Path) -> Vec<PathBuf> {
    let functions = std::fs::read_dir(user.join(".config/fish/functions"));
    let functions = functions.into_iter().flatten().flatten().map(|e| e.path());
    STARTUP
        .iter()
        .map(|f| user.join(f))
        .chain(functions)
        .filter_map(|f| std::fs::read(f).ok())
        .flat_map(|text| set_to(var, &String::from_utf8_lossy(&text), user))
        .collect()
}

/// The folders `text` sets `var` to; one put together from other variables
/// can't be told.
fn set_to(var: &str, text: &str, user: &Path) -> Vec<PathBuf> {
    let user = user.to_string_lossy();
    let value = |rest: &str| -> Option<PathBuf> {
        let rest = rest.strip_prefix(['=', ' '])?.trim_start_matches(' ');
        let quote = rest.chars().next().filter(|c| ['"', '\''].contains(c));
        let v = match quote {
            Some(q) => rest[1..].split(q).next()?,
            None => rest
                .split([' ', '\t', '\n', ';', '&', '|', ')', '"', '\''])
                .next()?,
        };
        let v = v.replace("${HOME}", &user).replace("$HOME", &user);
        let v = match v.strip_prefix('~') {
            Some(in_home) => format!("{user}{in_home}"),
            None => v,
        };
        (Path::new(&v).is_absolute() && !v.contains('$')).then(|| v.into())
    };
    text.match_indices(var)
        .filter_map(|(at, _)| value(&text[at + var.len()..]))
        .collect()
}

/// The folder process `pid` of the tool works with.
fn of_process(h: &dyn Homes, pid: u32) -> PathBuf {
    let set = |k| crate::procs::env(pid, k).filter(|v| !v.is_empty());
    set(h.var()).map_or_else(
        || {
            set(HOME_VAR)
                .map_or_else(user_home, PathBuf::from)
                .join(h.name())
        },
        PathBuf::from,
    )
}

/// How many of the windows with these processes are open by settings file.
pub fn windows(h: &dyn Homes, pids: &[u32]) -> HashMap<PathBuf, u32> {
    let mut out = HashMap::new();
    for pid in pids {
        *out.entry(settings_of(h, &of_process(h, *pid))).or_default() += 1;
    }
    out
}

/// How many of `sessions`, open ones by their ID, have which settings file.
pub fn known_open(h: &dyn Homes, sessions: &[String]) -> HashMap<PathBuf, u32> {
    let known = h.known();
    let mut out = HashMap::new();
    for id in sessions {
        *out.entry(session_settings(h, &known, id)).or_default() += 1;
    }
    out
}

/// The settings file of a session, `known` being [`Homes::known`].
fn session_settings(h: &dyn Homes, known: &[(String, PathBuf)], id: &str) -> PathBuf {
    let dir = known.iter().rev().find(|(s, _)| s == id);
    settings_of(h, &dir.map_or_else(|| h.own(), |(_, dir)| dir.clone()))
}

/// `rows` as they are listed; `connected` when the tool is.
pub fn listed(
    home: &Home,
    a: &dyn Adapter,
    h: &dyn Homes,
    rows: &[Row],
    open: &HashMap<PathBuf, u32>,
    connected: bool,
) -> Vec<ToolHome> {
    let default = user_home().join(h.name());
    let seen = Seen::of(home, a.id(), rows);
    let mut all: Vec<ToolHome> = rows
        .iter()
        .map(|row| {
            let dirs = row.dirs();
            let has = h.has_imbo(home, &row.dir);
            let default = dirs.contains(&default);
            let backup = !default && is_copy(&row.dir);
            ToolHome {
                path: tilde(&row.dir),
                default,
                connected: has,
                sessions: open.get(&settings_of(h, &row.dir)).copied().unwrap_or(0),
                idle_days: dirs.iter().filter_map(|d| idle(d)).min(),
                backup,
                new: connected && !has && !backup && seen.is_new(&row.dir),
                same: row.same.iter().map(|d| tilde(d)).collect(),
                why: trouble(&row.dir.join(h.settings())),
            }
        })
        .collect();
    all.sort_by_key(|r| (!r.new, r.backup));
    all
}

/// Whole days since something of a session was last written in `dir` itself:
/// what is a link there is another folder's too.
fn idle(dir: &Path) -> Option<u32> {
    const WRITTEN: [&str; 7] = [
        ".claude.json",
        "history.jsonl",
        "projects",
        "sessions",
        "session_index.jsonl",
        "installation_id",
        "logs_2.sqlite",
    ];
    let at = |name: &&str| {
        let m = std::fs::symlink_metadata(dir.join(name)).ok()?;
        m.modified().ok().filter(|_| !m.is_symlink())
    };
    let last = WRITTEN.iter().filter_map(at).max()?;
    let since = SystemTime::now().duration_since(last).unwrap_or_default();
    Some((since.as_secs() / 86400) as u32)
}

/// Named like a copy put aside: `.claude.bak-1201`, `.codex-backup`.
pub fn is_copy(dir: &Path) -> bool {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    name.to_lowercase()
        .split(|c: char| !c.is_alphabetic())
        .any(|w| ["bak", "backup", "backups", "old", "copy"].contains(&w))
}

/// Why `settings` can't be changed, there or not.
pub fn trouble(settings: &Path) -> Option<String> {
    let no = |why: String| Some(format!("Couldn't edit {} ({why})", tilde(settings)));
    let text = match std::fs::read_to_string(settings) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return no(e.to_string()),
    };
    let toml = settings.extension().is_some_and(|x| x == "toml");
    if toml {
        if let Err(e) = toml::from_str::<toml::Table>(&text) {
            return no(format!("not valid TOML: {}", e.message()));
        }
    } else if !text.trim().is_empty() {
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(_)) => {}
            Ok(_) => return no("not valid: not a JSON object".into()),
            Err(e) => return no(format!("not valid JSON: {e}")),
        }
    }
    // Both tools write a new file and put it in the old one's place.
    let dir = settings.parent()?;
    let real = crate::paths::canonical(settings).ok();
    let locked = [
        Some(dir),
        real.as_deref(),
        real.as_deref().and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    .any(|p| p.exists() && !can_write(p));
    if locked {
        return no("it can't be written".into());
    }
    None
}

/// Whether opening it to write works; a folder always counts as writable.
#[cfg(windows)]
pub fn can_write(path: &Path) -> bool {
    path.is_dir() || std::fs::OpenOptions::new().append(true).open(path).is_ok()
}

#[cfg(unix)]
pub fn can_write(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` ends in a zero byte and outlives the call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// `~/.imbo/state/cut-off`: what the person disconnected while the daemon
/// stays, a line each: `<tool> <settings file>`, or `-` for all of a tool.
/// A session that was open keeps Imbo's tool process until it ends, and would
/// go on getting messages.
fn cut_path(home: &Home) -> PathBuf {
    home.state().join("cut-off")
}

/// The settings files of `dirs`, or `-`, as they are in that file.
fn cut_lines(a: &dyn Adapter, dirs: &[PathBuf]) -> Vec<String> {
    let files = a.homes().map_or(vec![], |h| {
        let of = dirs.iter().map(|d| settings_of(h, d));
        of.map(|f| f.to_string_lossy().into_owned()).collect()
    });
    let what = if files.is_empty() {
        vec!["-".into()]
    } else {
        files
    };
    what.iter().map(|f| format!("{} {f}", a.id())).collect()
}

/// Sessions of `a` in `dirs` are offline from now on (`off`), or again what
/// their tool says.
pub fn cut(home: &Home, a: &dyn Adapter, dirs: &[PathBuf], off: bool) {
    let was = std::fs::read_to_string(cut_path(home)).unwrap_or_default();
    let these = cut_lines(a, dirs);
    let mut lines: Vec<&str> = was.lines().collect();
    lines.retain(|l| !these.iter().any(|t| t == l));
    if off {
        lines.extend(these.iter().map(String::as_str));
    }
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    if text != was {
        let _ = std::fs::write(cut_path(home), text);
    }
}

pub fn is_cut(tool: &str, session_id: &str) -> bool {
    let cut = std::fs::read_to_string(cut_path(&Home::resolve())).unwrap_or_default();
    let mut of = cut.lines().filter_map(|l| l.split_once(' '));
    if !of.clone().any(|(t, _)| t == tool) {
        return false;
    }
    let homes = super::get(tool).and_then(|a| a.homes());
    let file = homes.map(|h| session_settings(h, &h.known(), session_id));
    of.any(|(t, what)| t == tool && (what == "-" || file.as_deref() == Some(Path::new(what))))
}

/// `~/.imbo/state/homes-seen`: when a folder was first listed, and when the
/// person last connected or disconnected some of a tool's, a line each:
/// `<tool> <milliseconds> <folder>`, `-` for the latter.
struct Seen {
    first: HashMap<PathBuf, u128>,
    chosen: u128,
}

const CHOSEN: &str = "-";

fn seen_path(home: &Home) -> PathBuf {
    home.state().join("homes-seen")
}

fn note(home: &Home, tool: &str, what: &str) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let line = format!("{tool} {} {what}\n", now.unwrap_or_default().as_millis());
    let mut file = std::fs::OpenOptions::new();
    let file = file.create(true).append(true).open(seen_path(home));
    let _ = file.and_then(|mut f| f.write_all(line.as_bytes()));
}

/// The person connected or disconnected some of the folders of `tool`: what
/// was listed by now isn't new to them any more.
pub fn chose(home: &Home, tool: &str) {
    note(home, tool, CHOSEN);
}

impl Seen {
    /// Of `tool`, with `rows` noted as listed.
    fn of(home: &Home, tool: &str, rows: &[Row]) -> Self {
        let read = || {
            let text = std::fs::read_to_string(seen_path(home)).unwrap_or_default();
            let (mut first, mut chosen) = (HashMap::new(), 0);
            for line in text.lines() {
                let mut parts = line.splitn(3, ' ');
                let (Some(t), Some(at), Some(what)) = (parts.next(), parts.next(), parts.next())
                else {
                    continue;
                };
                let Some(at) = at.parse().ok().filter(|_| t == tool) else {
                    continue;
                };
                if what == CHOSEN {
                    chosen = at;
                } else {
                    first.entry(PathBuf::from(what)).or_insert(at);
                }
            }
            Seen { first, chosen }
        };
        let seen = read();
        let unseen: Vec<_> = rows
            .iter()
            .filter(|r| !seen.first.contains_key(&r.dir))
            .collect();
        if unseen.is_empty() {
            return seen;
        }
        for row in unseen {
            note(home, tool, &row.dir.to_string_lossy());
        }
        read()
    }

    fn is_new(&self, dir: &Path) -> bool {
        self.first.get(dir).is_none_or(|at| *at > self.chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code's folders, for a person whose home is a scratch folder.
    struct Theirs {
        own: PathBuf,
        known: Vec<(String, PathBuf)>,
    }

    impl Homes for Theirs {
        fn var(&self) -> &'static str {
            "CLAUDE_CONFIG_DIR"
        }
        fn name(&self) -> &'static str {
            ".claude"
        }
        fn settings(&self) -> &'static str {
            "settings.json"
        }
        fn own(&self) -> PathBuf {
            self.own.clone()
        }
        fn known(&self) -> Vec<(String, PathBuf)> {
            self.known.clone()
        }
        fn is_one(&self, dir: &Path) -> bool {
            super::super::claude::CLAUDE.is_one(dir)
        }
        fn switchers(&self) -> &'static [&'static str] {
            super::super::claude::CLAUDE.switchers()
        }
        fn has_imbo(&self, _: &Home, dir: &Path) -> bool {
            std::fs::read_to_string(dir.join("settings.json")).is_ok_and(|t| t.contains("imbo@"))
        }
        fn changes_in(&self, _: &Path) -> Vec<Change> {
            vec![]
        }
        fn connect_in(&self, _: &Home, _: &Path, _: &[PathBuf]) -> Result<Connected, String> {
            unreachable!()
        }
        fn disconnect_in(&self, _: &Home, _: Option<&Path>, _: &[PathBuf]) {}
    }

    /// A person's home, deleted after the test.
    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An empty home and what stands in for the tool there.
    fn person() -> (Scratch, PathBuf, Theirs) {
        let dir = std::env::temp_dir().join(format!("imbo-homes-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let user = crate::paths::canonical(&dir).unwrap();
        let own = user.join(".claude");
        (Scratch(dir), user, Theirs { own, known: vec![] })
    }

    /// A folder Claude Code has kept its things in.
    fn used(dir: PathBuf) -> PathBuf {
        std::fs::create_dir_all(dir.join("projects")).unwrap();
        std::fs::write(dir.join("history.jsonl"), "").unwrap();
        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        dir
    }

    fn found(h: &Theirs, user: &Path) -> Vec<PathBuf> {
        let rows = look(h, user, &[], BTreeSet::new()).into_iter();
        rows.map(|r| r.dir).collect()
    }

    #[test]
    fn finds_the_folders_of_every_account() {
        let (_dir, user, mut h) = person();
        // Nothing there: the one the tool would make.
        assert_eq!(found(&h, &user), [user.join(".claude")]);
        let mut all: Vec<PathBuf> = [
            ".claude",
            ".ccs/instances/router",
            ".claude-profiles/work",
            ".claude-team",
            ".config/claude",
            "claude-lab",
            "elsewhere/by-alias",
            "elsewhere/by-session",
            "elsewhere/by-shell",
            "elsewhere/by-window",
        ]
        .iter()
        .map(|d| used(user.join(d)))
        .collect();
        std::fs::write(
            user.join(".zshrc"),
            "alias b='CLAUDE_CONFIG_DIR=~/elsewhere/by-alias claude'\n",
        )
        .unwrap();
        h.known = vec![("s".into(), all[7].clone()), ("t".into(), "/gone".into())];
        // What isn't one: other programs', a project's, one never used.
        for (dir, file) in [
            (".claude-mem", "settings.json"),
            (".claude-squad", "config.json"),
            (".claude-profiles/new", "notes.txt"),
            ("code/app/.claude", "settings.json"),
            (".claude/skills/x", "settings.json"),
            (".stripe", "settings.json"),
        ] {
            std::fs::create_dir_all(user.join(dir)).unwrap();
            std::fs::write(user.join(dir).join(file), "{}").unwrap();
        }
        let login = [("CLAUDE_CONFIG_DIR".into(), all[8].display().to_string())];
        let running = [all[9].clone(), all[0].clone()].into();
        let rows = look(&h, &user, &login, running);
        assert!(rows.iter().all(|r| r.same.is_empty()), "{rows:?}");
        let dirs: Vec<PathBuf> = rows.into_iter().map(|r| r.dir).collect();
        assert_eq!(dirs[0], all[0]);
        all.sort();
        let mut sorted = dirs;
        sorted.sort();
        assert_eq!(sorted, all);
    }

    #[cfg(unix)]
    #[test]
    fn folders_with_one_settings_file_are_one() {
        use std::os::unix::fs::symlink;
        let (_dir, user, mut h) = person();
        let main = used(user.join("dotfiles/claude"));
        symlink(&main, user.join(".claude")).unwrap();
        // One that is a link itself, and one whose settings file is.
        symlink(&main, user.join(".claude-a")).unwrap();
        let b = used(user.join(".claude-b"));
        std::fs::remove_file(b.join("settings.json")).unwrap();
        symlink(main.join("settings.json"), b.join("settings.json")).unwrap();
        let c = used(user.join(".claude-c"));
        // The tool said where the default really is.
        h.known = vec![("s".into(), main.clone())];
        let rows = look(&h, &user, &[], BTreeSet::new());
        let row = |dir: &str, same: &[&str]| Row {
            dir: user.join(dir),
            same: same.iter().map(|d| user.join(d)).collect(),
        };
        assert_eq!(
            rows,
            [
                row(".claude", &[".claude-b", ".claude-a"]),
                row(".claude-c", &[])
            ]
        );
        let file = settings_of(&h, &b);
        assert_eq!(file, main.join("settings.json"));
        assert_ne!(file, settings_of(&h, &c));
        // Sessions of the one count for the other.
        h.known = vec![
            ("s".into(), b),
            ("t".into(), c.clone()),
            ("s2".into(), main),
        ];
        let open = known_open(&h, &["s", "s2", "t"].map(String::from));
        assert_eq!(open.get(&file), Some(&2));
        assert_eq!(open.get(&settings_of(&h, &c)), Some(&1));
    }

    #[test]
    fn a_startup_file_names_folders() {
        let drive = if cfg!(windows) { "C:" } else { "" };
        let of = |text: &str| {
            let text = text.replace("=/", &format!("={drive}/"));
            let me = format!("{drive}/h/me");
            let all = set_to("CLAUDE_CONFIG_DIR", &text, Path::new(&me)).into_iter();
            all.map(|p| p.display().to_string().replace(drive, ""))
                .collect::<Vec<_>>()
        };
        assert_eq!(of("alias w='CLAUDE_CONFIG_DIR=~/.w claude'"), ["/h/me/.w"]);
        assert_eq!(
            of("export CLAUDE_CONFIG_DIR=\"$HOME/a b\"\n"),
            ["/h/me/a b"]
        );
        assert_eq!(of("set -gx CLAUDE_CONFIG_DIR ${HOME}/.f; x"), ["/h/me/.f"]);
        assert_eq!(of("f() { CLAUDE_CONFIG_DIR=/x/y claude; }"), ["/x/y"]);
        let nothing = "unset CLAUDE_CONFIG_DIR\nCLAUDE_CONFIG_DIR=$BASE/x\nCLAUDE_CONFIG_DIRS=/z\n";
        assert_eq!(of(nothing), Vec::<String>::new());
        assert_eq!(of("echo $CLAUDE_CONFIG_DIR"), Vec::<String>::new());
    }

    #[test]
    fn a_copy_put_aside_is_told_by_its_name() {
        for name in [
            ".claude.bak-1201",
            ".codex-backup",
            ".claude.old",
            "claude copy",
            ".claude-bak2",
        ] {
            assert!(is_copy(Path::new("/h").join(name).as_path()), "{name}");
        }
        for name in [
            ".claude",
            ".claude-gold",
            ".claude-copywriting",
            "backoffice",
        ] {
            assert!(!is_copy(Path::new("/h").join(name).as_path()), "{name}");
        }
    }

    #[test]
    fn a_folder_is_new_until_the_next_choice() {
        let (_dir, user, h) = person();
        let home = Home {
            dir: user.join(".imbo"),
        };
        std::fs::create_dir_all(home.state()).unwrap();
        let a = super::super::get(imbo_proto::TOOL_CLAUDE).unwrap();
        let list = |connected: bool| {
            let rows = look(&h, &user, &[], BTreeSet::new());
            listed(&home, a, &h, &rows, &HashMap::new(), connected)
        };
        let news = |all: &[ToolHome]| -> Vec<bool> { all.iter().map(|r| r.new).collect() };
        let wait = || std::thread::sleep(std::time::Duration::from_millis(5));

        let main = used(user.join(".claude"));
        used(user.join(".claude-a"));
        used(user.join(".claude-a.bak"));
        // Not connected at all: nothing is news.
        assert_eq!(news(&list(false)), [false; 3]);
        std::fs::write(main.join("settings.json"), "{\"x\": \"imbo@imbo\"}").unwrap();
        wait();
        chose(&home, a.id());
        let all = list(true);
        assert_eq!(news(&all), [false; 3]);
        assert!(all[0].connected && all[2].backup);
        wait();
        used(user.join(".claude-z"));
        let all = list(true);
        assert_eq!(news(&all), [true, false, false, false]);
        assert!(all[0].path.ends_with("/.claude-z"));
        assert_eq!(all[0].idle_days, Some(0));
        // Listed again it stays so; the next choice ends it, whatever it was.
        assert!(list(true)[0].new);
        wait();
        chose(&home, a.id());
        assert_eq!(news(&list(true)), [false; 4]);
        // Connected before Imbo kept track: all the others are.
        std::fs::remove_file(seen_path(&home)).unwrap();
        assert_eq!(news(&list(true)), [true, true, false, false]);
    }

    #[cfg(unix)]
    #[test]
    fn says_why_a_settings_file_cant_be_changed() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, user, _) = person();
        let json = user.join("settings.json");
        assert_eq!(trouble(&json), None);
        for (text, why) in [
            ("{\"a\": 1}\n", None),
            ("", None),
            ("{\"a\": 1,}", Some("(not valid JSON: ")),
            ("[]", Some("(not valid: ")),
        ] {
            std::fs::write(&json, text).unwrap();
            let said = trouble(&json);
            assert_eq!(said.is_some(), why.is_some(), "{text} {said:?}");
            if let (Some(said), Some(why)) = (said, why) {
                let start = format!("Couldn't edit {} {why}", json.display());
                assert!(said.starts_with(&start), "{said}");
            }
        }
        let toml = user.join("config.toml");
        std::fs::write(&toml, "[a\n").unwrap();
        assert!(trouble(&toml).unwrap().contains("(not valid TOML: "));
        std::fs::write(&toml, "a = 1\n").unwrap();
        assert_eq!(trouble(&toml), None);
        // Root can write anything.
        if unsafe { libc::geteuid() } != 0 {
            let locked = |mode| std::fs::set_permissions(&toml, PermissionsExt::from_mode(mode));
            locked(0o444).unwrap();
            assert!(trouble(&toml).unwrap().ends_with("(it can't be written)"));
            locked(0o644).unwrap();
        }
    }

    #[test]
    fn what_was_disconnected_is_noted_by_its_settings_file() {
        let (_dir, user, _) = person();
        let home = Home {
            dir: user.join(".imbo"),
        };
        std::fs::create_dir_all(home.state()).unwrap();
        let read = || std::fs::read_to_string(cut_path(&home)).unwrap_or_default();
        let claude = super::super::get(imbo_proto::TOOL_CLAUDE).unwrap();
        let cursor = super::super::get(imbo_proto::TOOL_CURSOR).unwrap();
        let (a, b) = (used(user.join("a")), used(user.join("b")));
        cut(&home, claude, std::slice::from_ref(&a), true);
        cut(&home, claude, &[b.clone(), a.clone()], true);
        cut(&home, cursor, &[], true);
        let line = |d: &Path| format!("claude-code {}\n", d.join("settings.json").display());
        assert_eq!(read(), format!("{}{}cursor -\n", line(&b), line(&a)));
        cut(&home, claude, &[b], false);
        cut(&home, cursor, &[], false);
        assert_eq!(read(), line(&a));
    }
}
