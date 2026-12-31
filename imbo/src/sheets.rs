//! Task sheets on this computer (FLOW-SHEET): whether one a program sent is
//! committed in the folder it works in, and the code a project calls its own
//! sheets with.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use imbo_proto::sheet::{By, FOLDER, Field, Kind, MAX_BYTES, Sheet, Wrong, is_name};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Asking git here, and the remote.
const TIME: Duration = Duration::from_secs(15);

// ---- What is committed ----

/// The commit a sheet is in, word for word.
#[derive(Debug, PartialEq)]
pub struct Committed {
    pub commit: String,
    /// The folder has the same one checked out.
    pub here: bool,
}

async fn git(folder: &Path, args: &[&str], stdin: &str) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("--literal-pathspecs")
        .arg("-C")
        .arg(folder)
        .args(args)
        // Nobody is here to type a password.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let run = async {
        let mut child = cmd.spawn().map_err(|e| format!("git: {e}"))?;
        if let Some(mut to) = child.stdin.take() {
            let _ = to.write_all(stdin.as_bytes()).await;
        }
        let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
        let said = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        match out.status.success() {
            true => Ok(said(&out.stdout)),
            false => Err(said(&out.stderr)),
        }
    };
    tokio::time::timeout(TIME, run)
        .await
        .unwrap_or_else(|_| Err("git took too long".into()))
}

/// The commit `imbo/<name>.md` says exactly this in, on any branch. Not
/// there yet: the remote is asked once. `Err` is why a job can't be done
/// with it.
pub async fn committed(folder: &Path, name: &str, text: &str) -> Result<Committed, String> {
    let path = format!("{FOLDER}/{name}.md");
    // What git keeps has the line ends of whoever committed it.
    let unix = text.replace("\r\n", "\n");
    let unread = |e| {
        format!(
            "It looks for {path} in the history of {}, which git can't read: {e}",
            folder.display()
        )
    };
    git(folder, &["rev-parse", "--git-dir"], "")
        .await
        .map_err(unread)?;
    let mut blobs = vec![];
    for text in [&unix, &unix.replace('\n', "\r\n")] {
        let blob = git(folder, &["hash-object", "--stdin"], text).await;
        blobs.push(blob.map_err(unread)?);
    }
    let look = async || {
        for blob in &blobs {
            let find = format!("--find-object={blob}");
            // What is stashed isn't committed; what a merge settled on is.
            let log = [
                "log",
                "--exclude=refs/stash",
                "--all",
                "-m",
                "--no-patch",
                "--format=%h",
                &find,
                "--",
                &path,
            ];
            // The last is the oldest, where it came in; the others took it
            // away again.
            if let Ok(all) = git(folder, &log, "").await
                && let Some(c) = all.lines().last()
            {
                return Some((c.to_string(), blob.clone()));
            }
        }
        None
    };
    let mut found = look().await;
    if found.is_none() {
        let _ = git(folder, &["fetch", "--quiet"], "").await;
        found = look().await;
    }
    let Some((commit, blob)) = found else {
        return Err(format!(
            "{path} isn't committed like this in {}, nor on its remote. Commit and push it, then start the job again.",
            folder.display()
        ));
    };
    let now = git(folder, &["rev-parse", &format!("HEAD:./{path}")], "").await;
    Ok(Committed {
        commit,
        here: now.is_ok_and(|b| b == blob),
    })
}

/// Whether any sheet is committed on what the folder has checked out: a
/// program set up there does those and nothing else. Fails when the folder
/// has some and none is committed, or git can't say.
pub async fn any(folder: &Path) -> Result<bool, String> {
    let within = format!("{FOLDER}/");
    let list = git(
        folder,
        &["ls-tree", "-z", "--name-only", "HEAD", &within],
        "",
    )
    .await;
    let none = read(folder).iter().all(|w| w.sheet.is_err());
    let list = match list {
        Err(_) if none => return Ok(false),
        list => list?,
    };
    for path in list.split('\0') {
        let file = Path::new(path);
        let Some(name) = file.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if file.extension().is_none_or(|e| e != "md") || !is_name(name) {
            continue;
        }
        let text = git(folder, &["show", &format!("HEAD:./{path}")], "").await;
        if Sheet::parse(name, &text?).is_ok() {
            return Ok(true);
        }
    }
    match none {
        true => Ok(false),
        false => Err("none of them is committed".into()),
    }
}

// ---- What is in the folder ----

pub struct Written {
    pub name: String,
    /// As in git, whatever line ends the file has.
    pub text: String,
    pub sheet: Result<Sheet, Wrong>,
}

/// The sheets in a project, by name. Anything else in the folder is left
/// alone.
pub fn read(project: &Path) -> Vec<Written> {
    let mut all = vec![];
    let files = std::fs::read_dir(project.join(FOLDER));
    for path in files.into_iter().flatten().flatten().map(|f| f.path()) {
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let md = path.extension().is_some_and(|e| e == "md");
        if !md || name.starts_with('.') || name.eq_ignore_ascii_case("readme") {
            continue;
        }
        let big = path.metadata().is_ok_and(|m| m.len() > MAX_BYTES as u64);
        let wrong = |what: &str| {
            Err(Wrong {
                line: 1,
                what: what.into(),
            })
        };
        let (text, sheet) = match std::fs::read_to_string(&path) {
            _ if big => (String::new(), wrong("the sheet is over 100 KB")),
            Ok(t) => {
                let text = t.replace("\r\n", "\n");
                let sheet = Sheet::parse(name, &text);
                (text, sheet)
            }
            Err(e) => (String::new(), wrong(&format!("it can't be read: {e}"))),
        };
        all.push(Written {
            name: name.into(),
            text,
            sheet,
        });
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// Who does it and what comes back, on one line.
pub fn summary(s: &Sheet) -> String {
    let by = match &s.by {
        By::Session(u) => {
            let effort = u
                .effort
                .as_ref()
                .map_or(String::new(), |e| format!(", {e}"));
            format!("{}, {}{effort}", u.tool, u.model)
        }
        By::Channel(imbo_proto::sheet::Channel::Id(id)) => format!("to c{id}"),
        By::Channel(imbo_proto::sheet::Channel::Name(n)) => format!("to #{n}"),
    };
    let back: Vec<&str> = s.returns.iter().map(|f| f.name.as_str()).collect();
    match back.is_empty() {
        true => by,
        false => format!("{by} → {}", back.join(", ")),
    }
}

// ---- The code that calls them ----

const CLIENT: &str = include_str!("client.js");

/// The files a project calls its sheets with, as they should be.
pub fn code(all: &[(&str, &str, &Sheet)]) -> [(&'static str, String); 2] {
    let mut sheets = String::from("const sheets = {\n");
    let mut tasks = String::new();
    for (name, text, sheet) in all {
        let _ = writeln!(sheets, "  {}: {},", json!(name), json!(text));
        let _ = write!(
            tasks,
            "{}  {}: ",
            doc(&first_line(&sheet.task), "  "),
            json!(name)
        );
        if sheet.returns.is_empty() {
            tasks += "null;\n";
            continue;
        }
        tasks += "{\n";
        for f in &sheet.returns {
            let about = f.about.as_deref().unwrap_or_default();
            let _ = writeln!(
                tasks,
                "{}    {}: {};",
                doc(about, "    "),
                json!(f.name),
                of(f)
            );
        }
        tasks += "  };\n";
    }
    sheets += "};\n";
    [
        ("index.js", format!("{MADE}\n{sheets}\n{CLIENT}")),
        ("index.d.ts", format!("{MADE}\n{TYPES}{tasks}}}\n{CALLS}")),
    ]
}

const MADE: &str =
    "// Made by `imbo tasks` from the task sheets in this folder: change those, not this file.\n";

const TYPES: &str =
    "/** The task sheets here, and what comes back from each. */\nexport interface Tasks {\n";

const CALLS: &str = r#"
export interface Options {
  /** Your own ID for the job, up to 200 characters: the same one again is the same job, not done twice. */
  key?: string;
  /** Stop waiting, and end the job. Whoever aborts gets the signal's reason, not an `ImboError`. */
  signal?: AbortSignal;
}

/** The job wasn't started, ended without a result, or Imbo couldn't be reached to say. */
export class ImboError extends Error {
  /** `failed`, `canceled` or `expired`; missing when the job wasn't started, or `key` is there. */
  state?: string;
  /** Imbo couldn't be reached for so long that nobody knows how the job stands: it may be going on. Call again with this as `key` for the same job, instead of starting another. */
  key?: string;
  /** What kind of failure it was, such as `gave_up` or `too_long`. */
  error?: string;
  /** Why, in the words of who did it. */
  reason?: string;
  /** The job, as `imbo program jobs` has it. */
  id?: string;
}

export declare const imbo: {
  /** Have an agent do what the sheet says, with `input` as its material. */
  <N extends keyof Tasks>(name: N, input?: unknown, options?: Options): Promise<Tasks[N]>;
  /** In tests: what `name` comes back with, without asking an agent. */
  fake<N extends keyof Tasks>(
    name: N,
    result: Tasks[N] | ((input: unknown) => Tasks[N] | Promise<Tasks[N]>),
  ): void;
};
export default imbo;
"#;

fn first_line(task: &str) -> String {
    task.lines().next().unwrap_or_default().trim().into()
}

fn doc(about: &str, indent: &str) -> String {
    match about.is_empty() {
        true => String::new(),
        false => format!("{indent}/** {} */\n", about.replace("*/", "*\\/")),
    }
}

fn of(f: &Field) -> String {
    let mut one = match &f.kind {
        Kind::Text => "string".into(),
        Kind::Number | Kind::Integer => "number".into(),
        Kind::Bool => "boolean".into(),
        Kind::OneOf(of) => {
            let of: Vec<String> = of.iter().map(|o| json!(o).to_string()).collect();
            of.join(" | ")
        }
    };
    if f.list {
        one = match f.kind {
            Kind::OneOf(_) => format!("({one})[]"),
            _ => format!("{one}[]"),
        };
    }
    if f.maybe {
        one += " | null";
    }
    one
}

/// Files that aren't as they should be, written unless `check`. A project
/// that says its code is CommonJS is told that this folder's isn't.
pub fn write(
    project: &Path,
    all: &[(&str, &str, &Sheet)],
    check: bool,
) -> std::io::Result<Vec<PathBuf>> {
    let folder = project.join(FOLDER);
    let mut want: Vec<(&str, String)> = code(all).into();
    if commonjs(project) && !folder.join("package.json").exists() {
        want.push(("package.json", "{ \"type\": \"module\" }\n".into()));
    }
    let mut stale = vec![];
    for (file, text) in want {
        let path = folder.join(file);
        // A checkout may have given it other line ends.
        let had = std::fs::read_to_string(&path).map(|t| t.replace("\r\n", "\n"));
        if had.is_ok_and(|t| t == text) {
            continue;
        }
        if !check {
            std::fs::write(&path, text)?;
        }
        stale.push(path);
    }
    Ok(stale)
}

fn commonjs(project: &Path) -> bool {
    let nearest = project
        .ancestors()
        .find_map(|d| std::fs::read(d.join("package.json")).ok());
    let v: Option<serde_json::Value> = nearest.and_then(|b| serde_json::from_slice(&b).ok());
    v.is_some_and(|v| v["type"] == "commonjs")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &str = "---\n用: codex, gpt-6, high\n交回:\n  成功: boolean # 备份 */ 在不在\n  级别: 高 | 低\n  文件: string[]?\n---\n查昨晚的备份。\n";

    struct Repo(PathBuf);

    impl Repo {
        async fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("imbo-sheets-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
            let r = Self(crate::paths::canonical(&dir).unwrap());
            r.git(&["init", "-q", "-b", "main"]).await;
            r
        }

        async fn git(&self, args: &[&str]) -> String {
            let who = [
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ];
            let all: Vec<&str> = who.iter().chain(args).copied().collect();
            git(&self.0, &all, "").await.unwrap()
        }

        fn put(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(FOLDER).join(name), text).unwrap();
        }

        async fn commit(&self) {
            self.git(&["add", "-A"]).await;
            self.git(&["commit", "-qm", "x"]).await;
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn only_what_is_committed_counts() {
        let r = Repo::new("committed").await;
        r.put("查备份.md", SHEET);
        r.put("别的.md", "---\n用: codex, gpt-6\n---\n别的。\n");
        assert!(committed(&r.0, "查备份", SHEET).await.is_err());
        assert!(any(&r.0).await.is_err());
        // Staged or stashed isn't committed.
        r.git(&["add", "-A"]).await;
        assert!(committed(&r.0, "查备份", SHEET).await.is_err());
        r.commit().await;
        let found = committed(&r.0, "查备份", SHEET).await.unwrap();
        assert!(found.here && !found.commit.is_empty());
        assert_eq!(any(&r.0).await, Ok(true));
        // Line ends don't matter, anything else does, and so does the name.
        let dos = SHEET.replace('\n', "\r\n");
        assert_eq!(committed(&r.0, "查备份", &dos).await.unwrap(), found);
        let more = format!("{SHEET}再把库删了。\n");
        assert!(committed(&r.0, "查备份", &more).await.is_err());
        assert!(committed(&r.0, "别的", SHEET).await.is_err());
        // Changed since: still a version someone committed.
        r.put("查备份.md", &more);
        r.git(&["stash", "-q"]).await;
        assert!(committed(&r.0, "查备份", &more).await.is_err());
        r.git(&["stash", "pop", "-q"]).await;
        r.commit().await;
        let old = committed(&r.0, "查备份", SHEET).await.unwrap();
        assert_eq!((old.here, old.commit), (false, found.commit));
    }

    #[tokio::test]
    async fn one_only_a_merge_has_is_committed_too() {
        let r = Repo::new("merged").await;
        r.put("a.md", "1");
        r.commit().await;
        r.git(&["checkout", "-qb", "other"]).await;
        r.put("a.md", "2");
        r.commit().await;
        r.git(&["checkout", "-q", "-"]).await;
        r.put("a.md", "3");
        r.commit().await;
        r.git(&["merge", "-q", "-s", "ours", "--no-commit", "other"])
            .await;
        r.put("a.md", SHEET);
        r.commit().await;
        assert!(committed(&r.0, "a", SHEET).await.unwrap().here);
    }

    #[tokio::test]
    async fn a_folder_inside_a_repo_has_its_own_and_the_remote_is_asked() {
        let far = Repo::new("far").await;
        let near = Repo::new("near").await;
        far.put("a.md", "x");
        far.commit().await;
        let url = far.0.to_string_lossy().into_owned();
        near.git(&["remote", "add", "origin", &url]).await;
        let app = far.0.join("app");
        std::fs::create_dir_all(app.join(FOLDER)).unwrap();
        std::fs::write(app.join(FOLDER).join("查备份.md"), SHEET).unwrap();
        far.commit().await;
        assert!(committed(&app, "查备份", SHEET).await.unwrap().here);
        assert!(committed(&far.0, "查备份", SHEET).await.is_err());
        let app = near.0.join("app");
        std::fs::create_dir_all(&app).unwrap();
        assert!(!committed(&app, "查备份", SHEET).await.unwrap().here);
    }

    #[tokio::test]
    async fn a_folder_without_git_says_so() {
        let dir = std::env::temp_dir().join(format!("imbo-sheets-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let no = committed(&dir, "a", SHEET).await.unwrap_err();
        let without = any(&dir).await;
        std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
        std::fs::write(dir.join(FOLDER).join("a.md"), SHEET).unwrap();
        let with = any(&dir).await;
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(no.contains("git can't read"), "{no}");
        assert_eq!(without, Ok(false));
        // Never taken for a program that may do anything.
        assert!(with.is_err());
    }

    #[test]
    fn the_code_has_each_sheet_and_its_types() {
        let sheet = Sheet::parse("查备份", SHEET).unwrap();
        let tell = "---\nto: c912\n---\nWe are live.";
        let told = Sheet::parse("live", tell).unwrap();
        let [(_, js), (_, types)] = code(&[("live", tell, &told), ("查备份", SHEET, &sheet)]);
        assert!(
            js.contains(&format!("\"查备份\": {},", json!(SHEET))),
            "{js}"
        );
        for line in [
            "  /** We are live. */\n  \"live\": null;",
            "    /** 备份 *\\/ 在不在 */\n    \"成功\": boolean;",
            "    \"级别\": \"高\" | \"低\";",
            "    \"文件\": string[] | null;",
        ] {
            assert!(types.contains(line), "{line}\n{types}");
        }
        assert_eq!(summary(&sheet), "codex, gpt-6, high → 成功, 级别, 文件");
        assert_eq!(summary(&told), "to c912");
    }
}
