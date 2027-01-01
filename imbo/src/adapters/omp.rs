//! Oh My Pi, a fork of pi: like pi, an extension Imbo writes gives each
//! session a socket that messages go through. It has no way to give an MCP
//! server its session, so the extension runs Imbo's itself and offers its
//! tools. It also says what the session is at and what it asks for.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::{Activity, AskContent, AskFile, MessageView, Model, ModelOffer, Step};
use imbo_proto::local::{At, LocalFile};
use serde_json::{Map, Value};

use super::models::{NoModel, Pick};
use super::pi::version_of;
use super::sockets::{Sockets, extension};
use super::told::Told;
use super::{
    Adapter, Change, Connected, Found, Install, Paste, PastedImage, Registration, changed, command,
    env, lines_changed, now, on_path, other, remember, remembered, remembered_all, run, visible,
    write_text, written,
};
use crate::paths::{Home, tilde, user_home};

/// The oldest version Imbo was tried with.
const MIN_VERSION: (u32, u32) = (19, 8);

pub static OMP: Omp = Omp {
    sessions: Sockets::new(imbo_proto::TOOL_OMP),
    told: Told::new(),
};

pub struct Omp {
    sessions: Sockets,
    /// What the extension says they are at.
    told: Told,
}

impl Adapter for Omp {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_OMP
    }

    fn name(&self) -> &'static str {
        "Oh My Pi"
    }

    /// The extension gives its MCP server the session, Oh My Pi gives it to
    /// shell commands. A subagent's session counts as the main session of
    /// its process.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        let (id, pid) = here()?;
        Some(remembered(self.id(), pid).unwrap_or(id))
    }

    fn tool_prefix(&self) -> &'static str {
        "imbo_"
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[
            "PI_CODING_AGENT_DIR",
            "PI_CONFIG_DIR",
            "OMP_PROFILE",
            "PI_PROFILE",
        ]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "PI_SESSION_ID",
            "OMP_BASH_SESSION",
            "IMBO_OMP_SESSION",
            "IMBO_OMP_SOCKET",
            "IMBO_OMP_TOKEN",
        ]
    }

    fn announce(&self) -> Option<Registration> {
        let (id, pid) = here()?;
        remember(self.id(), pid, &id);
        Some(Registration {
            session_id: id,
            messaging_socket: env("IMBO_OMP_SOCKET"),
            messaging_token: env("IMBO_OMP_TOKEN"),
            pid,
            config_dir: None,
        })
    }

    fn register(&self, r: Registration) -> Option<Found> {
        self.sessions.register(r)
    }

    fn adopt(&self, session_id: &str) -> Option<Found> {
        self.sessions.adopt(session_id)
    }

    fn poll_every(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>> {
        Box::pin(async {
            // Drops the notes of processes that have exited.
            remembered_all(self.id());
            let found = self.sessions.discover().await;
            self.told.forget(|id| self.sessions.adopt(id).is_none());
            Ok(found)
        })
    }

    fn at(&self, session_id: &str, at: At) {
        self.told.heard(session_id, at, |at| {
            let s = at.step.as_ref()?;
            step(&s.name, &s.input)
        });
    }

    fn activity(&self, session_id: &str) -> Option<Activity> {
        self.told.activity(session_id)
    }

    fn asks_imbo(&self, session_id: &str) -> bool {
        self.told.activity(session_id).is_some()
    }

    fn asked(
        &self,
        name: &str,
        input: &Value,
        _folder: Option<&Path>,
    ) -> Option<(&'static str, AskContent)> {
        asked(name, input)
    }

    fn channel(&self, session_id: &str) -> &'static str {
        self.sessions.channel(session_id)
    }

    fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        self.sessions.ready(session_id)
    }

    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(self.sessions.deliver(session_id, m, files))
    }

    fn note<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(self.sessions.note(session_id, text))
    }

    fn model(&self, session_id: &str) -> Option<Model> {
        self.sessions.model(session_id)
    }

    fn models<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(self.sessions.models(session_id))
    }

    fn set_model<'a>(
        &'a self,
        session_id: &'a str,
        pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(self.sessions.set_model(session_id, pick))
    }

    fn paste(&self) -> Paste {
        Paste::Path(
            " To send an image the user pasted, put the path Oh My Pi names for it in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Oh My Pi sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("omp") else {
            return Install::Missing;
        };
        let version = match run(&bin, &["--version"]) {
            Ok(v) => v,
            Err(e) => return Install::Unsupported(format!("`omp --version` fails: {e}")),
        };
        // `omp/19.8.9`
        match version_of(version.trim().trim_start_matches("omp/")) {
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            _ => Install::Unsupported(format!(
                "Oh My Pi {} is too old; Imbo works with {}.{} or later",
                version.trim(),
                MIN_VERSION.0,
                MIN_VERSION.1
            )),
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["omp", "/@oh-my-pi/"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![(extension_file(), "extension imbo".into())]
    }

    /// Oh My Pi loads extensions when it starts.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let path = extension_file();
        write_text(&path, &extension(include_str!("omp.ts"), home, self.id()))
            .map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        Ok(Connected {
            detail: "extension imbo: tools + messages",
            warning: None,
        })
    }

    fn disconnect(&self, _home: &Home, _bin: Option<&Path>) {
        let _ = std::fs::remove_file(extension_file());
    }
}

/// The session this process belongs to, and its Oh My Pi process. The
/// extension tells its MCP server in a variable of its own: with omp's, omp
/// takes the server for something a command left running, and has the model
/// deal with it.
fn here() -> Option<(String, u32)> {
    let id = env("PI_SESSION_ID")?;
    let at = env("IMBO_OMP_SESSION").or_else(|| env("OMP_BASH_SESSION"));
    let pid = process_of(&id, at.as_deref())?;
    Some((id, pid))
}

/// The Oh My Pi process a shell command with session `id` runs in: it sets
/// `PI_SESSION_ID` as pi does, and `OMP_BASH_SESSION=<session>@<pid>`. A pi
/// started from such a command inherits that one with another session.
pub(super) fn process_of(id: &str, omp: Option<&str>) -> Option<u32> {
    let (session, pid) = omp?.split_once('@')?;
    (session == id).then(|| pid.parse().ok())?
}

/// Named apart from pi's: `PI_CODING_AGENT_DIR` can send both to one folder.
fn extension_file() -> PathBuf {
    agent_dir(env, &user_home()).join("extensions/imbo-omp.ts")
}

/// A named profile has its own folder, and `PI_CODING_AGENT_DIR` doesn't
/// count then.
fn agent_dir(env: impl Fn(&str) -> Option<String>, home: &Path) -> PathBuf {
    let root = home.join(env("PI_CONFIG_DIR").unwrap_or_else(|| ".omp".into()));
    let profile = env("OMP_PROFILE")
        .or_else(|| env("PI_PROFILE"))
        .filter(|p| p != "default");
    match (profile, env("PI_CODING_AGENT_DIR")) {
        (Some(p), _) => root.join("profiles").join(p).join("agent"),
        (None, Some(dir)) => dir.into(),
        (None, None) => root.join("agent"),
    }
}

/// What a call of the tool `name` wants to do: `input` is what the extension
/// tells of an approval, with the call's arguments, the whole command of a
/// shell call, the prompt omp shows, the reason in it, and the folder the
/// session is in. A yes is for this one call.
fn asked(name: &str, input: &Value) -> Option<(&'static str, AskContent)> {
    let args = &input["arguments"];
    let cwd = &crate::paths::canonical(input["cwd"].as_str()?).ok()?;
    let files = match name {
        "write" => wrote(args, cwd),
        "edit" => edited(args, input["prompt"].as_str()?, cwd),
        _ => None,
    };
    let (about, mut content) = match files {
        Some(files) => {
            let content = AskContent {
                files,
                ..Default::default()
            };
            ("edit", content)
        }
        None if name == "bash" => ran(args, input["command"].as_str()?),
        None => {
            // omp's prompt shows only some of it, so without the arguments,
            // as for a call made by the code `eval` runs, there is no card.
            args.as_object()?;
            other(name.strip_prefix("mcp__").unwrap_or(name), args)
        }
    };
    content.why = input["reason"].as_str().map(visible);
    Some((about, content))
}

/// A shell command, which omp runs in the session's folder. With more to it,
/// such as the name of a service that stays up, all of it is shown: as a
/// command it would go through unasked once its owner no longer wants to be
/// asked in the folder.
fn ran(args: &Value, text: &str) -> (&'static str, AskContent) {
    const PLAIN: [&str; 4] = ["command", "timeout", "pty", "notify"];
    let given = args.as_object().into_iter().flatten();
    let mut more = given.filter(|(k, v)| !PLAIN.contains(&k.as_str()) && !v.is_null() && **v != "");
    match more.next() {
        None => command(text, None),
        Some(_) => other("bash", args),
    }
}

fn wrote(args: &Value, cwd: &Path) -> Option<Vec<AskFile>> {
    let path = place(args["path"].as_str()?, cwd)?;
    // A pipe or a device might never end.
    let before = path.is_file().then(|| std::fs::read(&path).ok()).flatten();
    let before = before.unwrap_or_default();
    let before = String::from_utf8_lossy(&before);
    let after = args["content"].as_str()?;
    Some(vec![changed(&path, Some(cwd), &before, after)])
}

/// The files an `edit` changes, when that can be read from what it is given
/// and they are the ones its prompt names.
fn edited(args: &Value, prompt: &str, cwd: &Path) -> Option<Vec<AskFile>> {
    let edits = edits(args["input"].as_str()?)?;
    let named = prompt.lines().filter_map(|l| l.strip_prefix("File: "));
    let named: BTreeSet<&str> = named.collect();
    if named != edits.iter().map(|(path, ..)| *path).collect() {
        return None;
    }
    let file = |(path, added, removed): (&str, u32, u32)| {
        // For one that isn't there, omp looks for another like it.
        let path = place(path, cwd).filter(|p| p.is_file())?;
        Some(AskFile {
            path: written(&path, Some(cwd)),
            added,
            removed,
        })
    };
    edits.into_iter().map(file).collect()
}

/// Each file of an edit in omp's own format, with the lines put in and taken
/// out: `@@:open <path>`, then `@@:find` with lines that are there, followed
/// by `@@:rep` with those that replace them, or by `@@:before` or `@@:after`
/// with those to put there. `None` for what depends on the file as well:
/// `@@:repn` replaces every match, and `…` stands for any text.
fn edits(input: &str) -> Option<Vec<(&str, u32, u32)>> {
    let mut files: Vec<(&str, u32, u32)> = vec![];
    let mut find: Vec<&str> = vec![];
    let mut lines = input.trim_start_matches('\n').lines().peekable();
    while let Some(head) = lines.next() {
        let head = head.strip_prefix("@@:")?;
        let mut rows = vec![];
        while let Some(row) = lines.next_if(|l| !l.starts_with("@@:")) {
            rows.push(row);
        }
        if rows.iter().any(|r| r.contains('…')) {
            return None;
        }
        match head {
            "find" => find = rows,
            "rep" => {
                let (removed, added) = replaced(&find, &rows);
                let (_, put, taken) = files.last_mut()?;
                *put += added;
                *taken += removed;
            }
            "before" | "after" => files.last_mut()?.1 += rows.len() as u32,
            _ => {
                let path = head.strip_prefix("open ").filter(|_| rows.is_empty())?;
                files.push((path.trim(), 0, 0));
            }
        }
    }
    (!files.is_empty()).then_some(files)
}

/// Lines taken out and put in when the lines `new` replace `old`. Empty ones
/// at the end of `new` only set the next part of the edit apart.
fn replaced(old: &[&str], new: &[&str]) -> (u32, u32) {
    let empty = |rows: &[&str]| {
        let end = rows.iter().rev().take_while(|r| r.trim().is_empty());
        end.count()
    };
    let spare = empty(new).saturating_sub(empty(old));
    let kept = &new[..new.len() - spare.min(new.len().saturating_sub(1))];
    let new = if kept == old { new } else { kept };
    let text = |rows: &[&str]| rows.iter().map(|r| format!("{r}\n")).collect::<String>();
    lines_changed(&text(old), &text(new))
}

/// Where omp finds `path` from `cwd`; `None` for an address, and for a path
/// it reads differently than it is written.
fn place(path: &str, cwd: &Path) -> Option<PathBuf> {
    let odd = |c: char| ":\\\"".contains(c) || (c.is_whitespace() && c != ' ');
    if path.contains(odd) || path.trim() != path || path.trim_matches('/').is_empty() {
        return None;
    }
    match path.strip_prefix("~/") {
        Some(rest) => Some(user_home().join(rest)),
        None => (!path.starts_with(['~', '@', '['])).then(|| cwd.join(path)),
    }
}

fn step(name: &str, args: &Value) -> Option<Step> {
    let given = |k: &str| args[k].as_str();
    Some(match name {
        "bash" => now::command(given("command")?),
        "eval" => now::step("command", None),
        "write" => now::file("edit", given("path")),
        "edit" => {
            let input = given("input").unwrap_or_default();
            let path = input.lines().find_map(|l| l.strip_prefix("@@:open "));
            now::file("edit", given("path").or(path))
        }
        "read" => match given("path")? {
            url if url.contains("://") => now::page(Some(url)),
            // `a.rs:10-20`, and several with `;` between them.
            path => now::file("read", path.split([':', ';']).next()),
        },
        "grep" | "glob" | "find" | "ast_grep" | "web_search" => {
            let keys = ["pattern", "pat", "query", "path"];
            now::search(keys.into_iter().find_map(given))
        }
        _ => now::step("other", Some(name.strip_prefix("mcp__")?)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tells_its_own_commands_from_those_of_a_pi_inside_it() {
        assert_eq!(process_of("019b", Some("019b@4711")), Some(4711));
        assert_eq!(process_of("019b", Some("019a@4711")), None);
        assert_eq!(process_of("019b", Some("019b7@4711")), None);
        assert_eq!(process_of("019b", None), None);
    }

    #[cfg(unix)]
    #[test]
    fn finds_the_folder_of_the_profile_in_use() {
        let dir = |vars: &[(&str, &str)]| {
            let get = |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            };
            agent_dir(get, Path::new("/h"))
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(dir(&[]), "/h/.omp/agent");
        assert_eq!(dir(&[("PI_CONFIG_DIR", ".x")]), "/h/.x/agent");
        assert_eq!(dir(&[("PI_CODING_AGENT_DIR", "/a")]), "/a");
        assert_eq!(
            dir(&[("OMP_PROFILE", "work"), ("PI_CODING_AGENT_DIR", "/a")]),
            "/h/.omp/profiles/work/agent"
        );
        assert_eq!(dir(&[("OMP_PROFILE", "default")]), "/h/.omp/agent");
    }

    #[test]
    fn extension_has_every_value_filled_in() {
        let text = extension(
            include_str!("omp.ts"),
            &Home::resolve(),
            imbo_proto::TOOL_OMP,
        );
        assert!(!text.contains("__"));
        assert!(text.contains("\"IMBO_HOST\":\"oh-my-pi\""));
    }

    /// What the extension tells of an approval in the folder `dir`; `prompt`
    /// is what omp's own shows below its first rows.
    fn told(dir: &Path, name: &str, arguments: Value, prompt: &str) -> Value {
        json!({
            "arguments": arguments,
            "prompt": format!("Allow tool: {name}\nReason: writes files\n{prompt}"),
            "reason": "writes files",
            "cwd": dir,
        })
    }

    /// The card for it: the files as `path +added -removed`, or the text.
    fn card(name: &str, input: &Value) -> Option<(&'static str, String)> {
        let (about, c) = asked(name, input)?;
        assert_eq!(c.why.as_deref(), Some("writes files"));
        let file = |f: &AskFile| format!("{} +{} -{}", f.path, f.added, f.removed);
        let files: Vec<_> = c.files.iter().map(file).collect();
        Some((about, c.command.or(c.text).unwrap_or(files.join("\n"))))
    }

    /// A folder with two files in it.
    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("imbo-omp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("src/b.txt"), "x\n").unwrap();
        crate::paths::canonical(dir).unwrap()
    }

    #[test]
    fn a_command_is_shown_whole() {
        let dir = folder();
        // One that the code of `eval` runs comes without its arguments.
        let mut input = told(&dir, "bash", Value::Null, "Command: make a…");
        assert_eq!(card("bash", &input), None);
        input["command"] = json!("make all");
        assert_eq!(card("bash", &input), Some(("command", "make all".into())));
        input["command"] = json!("x".repeat(super::super::SHOWN + 7));
        assert_eq!(asked("bash", &input).unwrap().1.more, Some(7));
        let mut with = |arguments| {
            input["arguments"] = arguments;
            input["command"] = input["arguments"]["command"].clone();
            card("bash", &input).unwrap()
        };
        let plain = with(json!({ "command": "cd /etc && ls", "timeout": 9, "name": "" }));
        assert_eq!(plain, ("command", "cd /etc && ls".into()));
        let service = with(json!({ "command": "make serve", "name": "web" }));
        assert_eq!(
            service,
            ("other", "bash\ncommand: make serve\nname: web".into())
        );
        let away = with(json!({ "command": "ls", "cwd": "/etc" }));
        assert_eq!(away, ("other", "bash\ncommand: ls\ncwd: /etc".into()));
        input["cwd"] = json!(dir.join("gone"));
        assert_eq!(asked("bash", &input), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_written_file_is_shown_with_its_lines() {
        let dir = folder();
        let write = |path: &str| {
            let given = json!({ "path": path, "content": "one\n2\n3\n" });
            card("write", &told(&dir, "write", given, "")).unwrap()
        };
        assert_eq!(write("a.txt"), ("edit", "a.txt +2 -1".into()));
        assert_eq!(write("new/c.txt"), ("edit", "new/c.txt +3 -0".into()));
        let home = "~/imbo-no-such-file";
        assert_eq!(write(home), ("edit", format!("{home} +3 -0")));
        let (about, out) = write("../imbo-no-such-file");
        assert!(about == "edit" && out.starts_with(['/', '~']), "{out}");
        // Not files here, or not by the name that is given.
        for odd in ["a.zip:b", "ssh://h/a", "@/a", "~x/a", "[a.txt#0A1B]", "/"] {
            let shown = format!("write\npath: {odd}\ncontent: one\n2\n3\n");
            assert_eq!(write(odd), ("other", shown));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_edit_is_shown_with_its_files_or_as_it_is_given() {
        let dir = folder();
        let edit = |input: &str, prompt: &str| {
            let given = json!({ "input": input });
            card("edit", &told(&dir, "edit", given, prompt)).unwrap()
        };
        let input = "@@:open a.txt\n@@:find\none\ntwo\n@@:rep\none\n2\n\\@@:find\n\n\
            @@:find\none\n@@:after\nnew\n\n@@:open src/b.txt\n@@:find\nx\n@@:rep\n";
        let both = "File: a.txt\nFile: src/b.txt";
        let files = "a.txt +4 -1\nsrc/b.txt +0 -1";
        assert_eq!(edit(input, both), ("edit", files.into()));
        let as_given = |input: &str| ("other", format!("edit\ninput: {input}"));
        // Its prompt names other files.
        assert_eq!(edit(input, "File: a.txt"), as_given(input));
        for (input, file) in [
            ("@@:open a.txt\n@@:find\none\n@@:repn\n1", "a.txt"),
            ("@@:open a.txt\n@@:find\none…two\n@@:rep\n1", "a.txt"),
            ("@@:open a.txt\n@@:mv b.txt", "a.txt"),
            ("@@:open b.txt\n@@:find\nx\n@@:rep\ny", "b.txt"),
            ("*** Update File: a.txt\n@@\n-one\n+1", "a.txt"),
            ("[a.txt#0A1B]\nreplace 1..1:\n+1", "a.txt"),
        ] {
            assert_eq!(edit(input, &format!("File: {file}")), as_given(input));
        }
        let input = json!({ "path": "a.txt", "old_string": "one", "new_string": "1" });
        let shown = "edit\npath: a.txt\nold_string: one\nnew_string: 1";
        let input = told(&dir, "edit", input, "File: a.txt");
        assert_eq!(card("edit", &input), Some(("other", shown.into())));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_new_lines_count_in_a_replacement() {
        assert_eq!(replaced(&["a"], &["b", "", ""]), (1, 1));
        assert_eq!(replaced(&["a", ""], &["b", "", ""]), (1, 1));
        assert_eq!(replaced(&["a"], &["a", ""]), (0, 1));
        assert_eq!(replaced(&["a"], &[""]), (1, 1));
        assert_eq!(replaced(&["a"], &[]), (1, 0));
    }

    #[test]
    fn other_tools_are_shown_with_what_they_are_given() {
        let dir = folder();
        let shown = |name: &str, given: Value| card(name, &told(&dir, name, given, "…"));
        let refund = shown("mcp__shop_refund", json!({ "id": 7 }));
        assert_eq!(refund, Some(("other", "shop_refund\nid: 7".into())));
        let code = shown("eval", json!({ "code": "1 + 1" }));
        assert_eq!(code, Some(("other", "eval\ncode: 1 + 1".into())));
        assert_eq!(shown("write", Value::Null), None);
        assert_eq!(shown("mcp__shop_refund", Value::Null), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn steps_are_told_in_the_words_of_every_tool() {
        let said = |name: &str, args: Value| step(name, &args).map(|s| (s.about, s.text));
        let is = |about: &str, text: &str| Some((about.to_string(), Some(text.to_string())));
        let run = json!({ "command": "pnpm test --run" });
        assert_eq!(said("bash", run), is("command", "pnpm test"));
        assert_eq!(said("eval", json!({ "code": "1" })).unwrap().1, None);
        assert_eq!(
            said("write", json!({ "path": "/w/a.rs" })),
            is("edit", "a.rs")
        );
        let edit = json!({ "input": "@@:open src/b.rs\n@@:find\nx" });
        assert_eq!(said("edit", edit), is("edit", "b.rs"));
        let read = |path: &str| said("read", json!({ "path": path }));
        assert_eq!(read("src/c.rs:10-20"), is("read", "c.rs"));
        assert_eq!(read("https://docs.rs/tokio?q=1"), is("read", "docs.rs"));
        let find = json!({ "pattern": "useCoupon", "path": "/w" });
        assert_eq!(said("grep", find), is("search", "useCoupon"));
        assert_eq!(
            said("glob", json!({ "path": "**/*.rs" })),
            is("search", "**/*.rs")
        );
        let search = json!({ "query": "omp extensions" });
        assert_eq!(said("web_search", search), is("search", "omp extensions"));
        assert_eq!(
            said("mcp__shop_refund", json!({})),
            is("other", "shop_refund")
        );
        assert_eq!(said("ask", json!({})), None);
    }

    #[test]
    fn a_session_that_waits_for_an_answer_says_so() {
        let omp = Omp {
            sessions: Sockets::new(imbo_proto::TOOL_OMP),
            told: Told::new(),
        };
        // As `tellOwner` writes it.
        let at = |waits: bool| {
            serde_json::from_value(json!({
                "busy": true, "since": "2026-12-23T01:00:00.000Z", "waits": waits,
                "step": { "id": "call_1", "name": "read", "input": { "path": "a.ts" } }
            }))
            .unwrap()
        };
        omp.at("s", at(false));
        let a = omp.activity("s").unwrap();
        assert_eq!(a.state.as_deref(), Some(imbo_proto::api::BUSY));
        assert_eq!(a.doing.unwrap().text.as_deref(), Some("a.ts"));
        omp.at("s", at(true));
        let state = omp.activity("s").unwrap().state;
        assert_eq!(state.as_deref(), Some(imbo_proto::api::STUCK));
    }
}
