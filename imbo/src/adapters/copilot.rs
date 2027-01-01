//! GitHub Copilot CLI: an extension Imbo writes joins each open session,
//! offers Imbo's tools, opens a socket that messages go through and says
//! what the session is at and what it asks for. Extensions only run in Copilot CLI's experimental
//! mode. The Copilot in VS Code reads the same folder and runs them without.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use imbo_proto::api::{Activity, AskContent, MessageView, Model, ModelOffer, Step};
use imbo_proto::local::{At, LocalFile};
use serde_json::{Map, Value, json};

use super::models::{NoModel, Pick};
use super::sockets::{Sockets, extension};
use super::told::Told;
use super::{
    Adapter, Change, Connected, Found, Install, More, Paste, PastedImage, Registration, changed,
    command, edit_json, env, in_app, now, on_path, other, read_json, run, write_text,
};
use crate::paths::{Home, tilde, user_home};

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [1, 0, 129];
/// The same of VS Code: its Copilot has a number of its own, which people
/// don't get to see.
const MIN_VS_CODE: [u32; 3] = [1, 151, 0];
/// Copilot CLI's name for the extension, in the user's own folder.
const EXTENSION: &str = "user:imbo";

pub static COPILOT: Copilot = Copilot {
    sessions: Sockets::new(imbo_proto::TOOL_COPILOT),
    told: Told::new(),
};

pub struct Copilot {
    sessions: Sockets,
    /// What the extension says they are at.
    told: Told,
}

impl Adapter for Copilot {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_COPILOT
    }

    fn name(&self) -> &'static str {
        "GitHub Copilot CLI"
    }

    /// The extension gives its MCP server the session, Copilot CLI gives it
    /// to shell commands.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        env("COPILOT_AGENT_SESSION_ID")
    }

    fn mcp_client(&self) -> Option<&'static str> {
        Some("copilot-cli")
    }

    fn tool_prefix(&self) -> &'static str {
        "imbo_"
    }

    fn marked(&self) -> bool {
        env("COPILOT_CLI").as_deref() == Some("1")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "COPILOT_CLI",
            "COPILOT_AGENT_SESSION_ID",
            "IMBO_COPILOT_SOCKET",
            "IMBO_COPILOT_TOKEN",
        ]
    }

    /// Each session has an extension process of its own, which runs this
    /// MCP server. The one it runs first, to list the tools, has no session
    /// yet, but may inherit that of a session Copilot CLI was started from.
    fn announce(&self) -> Option<Registration> {
        std::env::var_os("IMBO_COPILOT_SOCKET")?;
        Some(Registration {
            session_id: self.session(&[])?,
            messaging_socket: env("IMBO_COPILOT_SOCKET"),
            messaging_token: env("IMBO_COPILOT_TOKEN"),
            pid: crate::procs::my_parent(),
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
        folder: Option<&Path>,
    ) -> Option<(&'static str, AskContent)> {
        asked(name, input, folder?)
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
            " To send an image the user pasted, put the path Copilot CLI names for it in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Copilot CLI sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        match cli() {
            Install::Missing => in_vs_code("/".as_ref(), &user_home()),
            found => found,
        }
    }

    fn listed(&self) -> &'static str {
        match in_vs_code("/".as_ref(), &user_home()) {
            Install::Found(_) => "GitHub Copilot",
            _ => self.name(),
        }
    }

    fn app(&self) -> Option<&'static str> {
        let here = !matches!(in_vs_code("/".as_ref(), &user_home()), Install::Missing);
        (here && matches!(cli(), Install::Missing)).then_some("VS Code")
    }

    fn allow_in(&self) -> Vec<String> {
        let vs_code = in_vs_code("/".as_ref(), &user_home());
        let mut asks = vec![];
        if self.app().is_none() {
            asks.push("Copilot CLI".into());
        }
        if matches!(vs_code, Install::Found(_)) {
            asks.push("VS Code".into());
        }
        asks
    }

    fn processes(&self) -> &'static [&'static str] {
        &["copilot", "/@github/copilot/"]
    }

    fn more(&self, _home: &Home) -> Option<More> {
        (self.app().is_none() && !experimental(&settings())).then(|| More {
            question: "Turn on GitHub Copilot CLI's experimental mode? Imbo runs in it as an extension. It also turns on what else GitHub is still trying out, such as cloud sessions, on-device models, MCP Apps and password prompts".into(),
            change: (settings(), "experimental: true".into()),
            optional: false,
            unset: "",
        })
    }

    fn changes(&self) -> Vec<Change> {
        let mut all = vec![(extension_dir(), "extension imbo".into())];
        if self.app().is_none() {
            all.push((settings(), "experimental: true".into()));
        }
        all
    }

    /// Both ask before they run an extension for the first time.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let path = extension_dir().join("extension.mjs");
        write_text(
            &path,
            &extension(include_str!("copilot.mjs"), home, self.id()),
        )
        .map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        let cli = self.app().is_none();
        if cli {
            turn_on(&settings(), &saved(home))?;
        }
        let vs_code = matches!(in_vs_code("/".as_ref(), &user_home()), Install::Found(_));
        Ok(Connected {
            detail: match (cli, vs_code) {
                (true, true) => {
                    "extension imbo: tools + messages; when Copilot CLI asks about it, allow it in any repository or folder; when VS Code asks \"Allow Extension imbo?\", open the menu next to Allow Once and choose Always Allow"
                }
                (true, false) => {
                    "extension imbo: tools + messages; when Copilot CLI asks about it, allow it in any repository or folder"
                }
                _ => {
                    "in VS Code, extension imbo: tools + messages; when it asks \"Allow Extension imbo?\", open the menu next to Allow Once and choose Always Allow"
                }
            },
            warning: None,
        })
    }

    fn disconnect(&self, home: &Home, _bin: Option<&Path>) {
        let _ = std::fs::remove_dir_all(extension_dir());
        turn_back(&settings(), &saved(home));
        let _ = edit_json(&dir().join("permissions-config.json"), "", |root| {
            forget_approvals(root);
            Ok(())
        });
    }
}

/// What the request `r` of this kind wants to do, for a session opened in
/// `folder`: Copilot CLI's `permissionRequest`. A yes is for this one.
fn asked(kind: &str, r: &Value, folder: &Path) -> Option<(&'static str, AskContent)> {
    // An organization wants the first at the computer, and a yes to the
    // second also takes away the sandbox.
    if r["managedApprovalRequired"] == true || r["requestSandboxBypass"] == true {
        return None;
    }
    let given = |k: &str| r[k].as_str();
    let why = given("intention");
    Some(match kind {
        "shell" => {
            let text = given("fullCommandText")?;
            match given("resolvedWorkingDirectory") {
                // As a command it would go through unasked once its owner no
                // longer wants to be asked in the session's folder.
                Some(at) if Path::new(at) != folder => {
                    let at = tilde(Path::new(at));
                    other("shell", &json!({ "command": text, "folder": at }))
                }
                _ => command(text, why),
            }
        }
        "write" => {
            // Left out when Copilot CLI has no whole view of the change.
            let mut files = vec![];
            for edit in r["fileEdits"].as_array()? {
                let (before, after) = (&edit["before"], &edit["after"]);
                let text = |v: &Value| v["content"].as_str().unwrap_or_default().to_string();
                let (old, new) = (before["path"].as_str(), after["path"].as_str());
                match (old, new) {
                    (Some(old), Some(new)) if old != new => {
                        files.push(changed(old.as_ref(), Some(folder), &text(before), ""));
                        files.push(changed(new.as_ref(), Some(folder), "", &text(after)));
                    }
                    _ => files.push(changed(
                        old.or(new)?.as_ref(),
                        Some(folder),
                        &text(before),
                        &text(after),
                    )),
                }
            }
            let content = AskContent {
                files,
                why: why.map(super::visible),
                ..Default::default()
            };
            (!content.files.is_empty()).then_some(("edit", content))?
        }
        "mcp" => {
            let tool = format!("{} · {}", given("serverName")?, given("toolName")?);
            other(&tool, &r["args"])
        }
        "custom-tool" => other(given("toolName")?, &r["args"]),
        "url" => other("web_fetch", &json!({ "url": given("url")? })),
        _ => return None,
    })
}

/// What a call of the tool `name` does; the extension names a tool of an MCP
/// server `server · tool`.
fn step(name: &str, args: &Value) -> Option<Step> {
    let given = |k: &str| args[k].as_str();
    Some(match name {
        "bash" => now::command(given("command")?),
        "create" | "edit" => now::file("edit", given("path")),
        "apply_patch" => {
            // Models that take free text send the patch by itself.
            let patch = args.as_str().or(given("input")).or(given("patch"))?;
            let mut lines = patch.lines();
            now::file(
                "edit",
                lines.find_map(|l| Some(l.strip_prefix("*** ")?.split_once(" File: ")?.1)),
            )
        }
        "view" => now::file("read", given("path")),
        "web_fetch" => now::page(given("url")),
        "grep" | "rg" | "glob" => now::search(given("pattern")),
        "web_search" => now::search(given("query")),
        _ => name
            .contains(" · ")
            .then(|| now::step("other", Some(name)))?,
    })
}

/// The command. AWS has a `copilot` too, and VS Code brings one that only
/// says GitHub's isn't installed.
fn cli() -> Install {
    // Asked several times over while it is connected; the file may be the
    // same after an update.
    static SAID: Mutex<Option<(Instant, PathBuf, Option<[u32; 3]>)>> = Mutex::new(None);
    let Install::Found(bin) = on_path("copilot") else {
        return Install::Missing;
    };
    let mut said = SAID.lock().unwrap();
    let v = match &*said {
        Some((at, of, v)) if *of == bin && at.elapsed() < Duration::from_secs(5) => *v,
        _ => {
            let v = run(&bin, &["--version"]).ok().and_then(|t| version(&t));
            *said = Some((Instant::now(), bin.clone(), v));
            v
        }
    };
    match v {
        None => Install::Missing,
        Some(v) if v >= MIN_VERSION => Install::Found(bin),
        Some(v) => Install::Unsupported(format!(
            "GitHub Copilot CLI {} is too old; Imbo works with {} or later",
            dotted(v),
            dotted(MIN_VERSION)
        )),
    }
}

/// The Copilot VS Code brings along. It doesn't tell its version, and isn't
/// run by Imbo.
fn in_vs_code(root: &Path, home: &Path) -> Install {
    let mut old = None;
    for (mac, linux) in [
        ("Visual Studio Code.app", "usr/share/code"),
        (
            "Visual Studio Code - Insiders.app",
            "usr/share/code-insiders",
        ),
    ] {
        let mac = format!("{mac}/Contents/Resources/app");
        let linux = format!("{linux}/resources/app");
        let Some(app) = in_app(root, home, &mac, &linux) else {
            continue;
        };
        let about = read_json(&app.join("package.json")).unwrap_or_default();
        let Some(v) = about["version"].as_str().and_then(numbers) else {
            continue;
        };
        if v < MIN_VS_CODE {
            old = old.max(Some(v));
            continue;
        }
        let all = std::fs::read_dir(app.join("node_modules.asar.unpacked/@microsoft"));
        let mut all = all.into_iter().flatten().flatten();
        let ours = |name: &str| name.starts_with("copilot-sdk-");
        if let Some(sdk) = all.find(|e| e.file_name().to_str().is_some_and(ours)) {
            return Install::Found(sdk.path());
        }
    }
    old.map_or(Install::Missing, |v| {
        Install::Unsupported(format!(
            "Visual Studio Code {} is too old; Imbo works with the Copilot in {} or later",
            dotted(v),
            dotted(MIN_VS_CODE)
        ))
    })
}

/// From `GitHub Copilot CLI 1.0.129.`
fn version(text: &str) -> Option<[u32; 3]> {
    numbers(text.trim().strip_prefix("GitHub Copilot CLI ")?)
}

/// From `1.0.129.`, `1.1.0-2` or `1.152.0-insider`.
fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut parts = v.split(['.', '-', '\n', ' ']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

fn dotted(v: [u32; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

fn dir() -> PathBuf {
    env("COPILOT_HOME").map_or_else(|| user_home().join(".copilot"), PathBuf::from)
}

fn extension_dir() -> PathBuf {
    dir().join("extensions/imbo")
}

fn settings() -> PathBuf {
    dir().join("settings.json")
}

/// Holds the `experimental` setting `turn_on` replaced, `null` when there
/// was none.
fn saved(home: &Home) -> PathBuf {
    home.state().join("copilot-experimental")
}

fn experimental(settings: &Path) -> bool {
    read_json(settings).is_ok_and(|v| v["experimental"] == true)
}

fn turn_on(settings: &Path, saved: &Path) -> Result<(), String> {
    if experimental(settings) {
        return Ok(());
    }
    edit_json(settings, "\"experimental\": true", |root| {
        let before = root.insert("experimental".into(), json!(true));
        write_text(saved, &before.unwrap_or_default().to_string())
    })
}

/// Put back the setting `turn_on` replaced, unless the user changed it since.
fn turn_back(settings: &Path, saved: &Path) {
    let Ok(before) = std::fs::read_to_string(saved) else {
        return;
    };
    if experimental(settings) {
        let _ = edit_json(settings, "", |root| {
            match serde_json::from_str(&before) {
                Ok(Value::Null) | Err(_) => root.remove("experimental"),
                Ok(v) => root.insert("experimental".into(), v),
            };
            Ok(())
        });
    }
    let _ = std::fs::remove_file(saved);
}

/// Take out the user's approvals of Imbo's extension, for one folder or all.
fn forget_approvals(root: &mut Map<String, Value>) {
    for scope in ["locations", "cross_location_approvals"] {
        for place in root
            .get_mut(scope)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|m| m.values_mut())
        {
            if let Some(list) = place["tool_approvals"].as_array_mut() {
                list.retain(|a| a["extensionName"] != EXTENSION);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_github_copilot_from_other_commands_of_that_name() {
        assert_eq!(version("GitHub Copilot CLI 1.0.129.\n"), Some([1, 0, 129]));
        assert_eq!(version("GitHub Copilot CLI 1.1.0-2"), Some([1, 1, 0]));
        assert_eq!(version("copilot version: v1.34.1"), None);
    }

    #[test]
    fn the_copilot_in_vs_code_does_for_people_without_the_command() {
        let dir = std::env::temp_dir().join(format!("imbo-copilot-{}", uuid::Uuid::new_v4()));
        let (root, home) = (dir.join("root"), dir.join("home"));
        let find = || in_vs_code(&root, &home);
        let put = |app: PathBuf, version: &str, sdk: &str| {
            let about = json!({ "name": "Code", "version": version }).to_string();
            write_text(&app.join("package.json"), &about).unwrap();
            let sdk = app.join("node_modules.asar.unpacked").join(sdk);
            std::fs::create_dir_all(&sdk).unwrap();
            sdk
        };
        assert!(matches!(find(), Install::Missing));

        // As 1.147 is, whose Copilot goes by another name.
        let linux = root.join("usr/share/code/resources/app");
        put(linux.clone(), "1.147.0", "@github/copilot-sdk-linux-arm64");
        let Install::Unsupported(why) = find() else {
            panic!("an old one");
        };
        assert!(why.starts_with("Visual Studio Code 1.147.0 is too old"));

        let mac = "Applications/Visual Studio Code - Insiders.app/Contents/Resources/app";
        let sdk = "@microsoft/copilot-sdk-darwin-arm64";
        let insiders = put(home.join(mac), "1.152.0-insider", sdk);
        assert!(matches!(find(), Install::Found(p) if p == insiders));

        // The one most people have goes first.
        let sdk = "@microsoft/copilot-sdk-linux-arm64";
        let stable = put(linux, "1.151.1", sdk);
        assert!(matches!(find(), Install::Found(p) if p == stable));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn steps_are_told_in_the_words_of_every_tool() {
        let said = |name: &str, args: Value| step(name, &args).map(|s| (s.about, s.text));
        let is = |about: &str, text: &str| Some((about.to_string(), Some(text.to_string())));
        let run = json!({ "command": "cd /w && pnpm test --run", "description": "Run tests" });
        assert_eq!(said("bash", run), is("command", "pnpm test"));
        let edit = json!({ "path": "/w/src/a.rs", "old_str": "x", "new_str": "y" });
        assert_eq!(said("edit", edit), is("edit", "a.rs"));
        let create = json!({ "path": "/w/b.md", "file_text": "x" });
        assert_eq!(said("create", create), is("edit", "b.md"));
        let patch = "*** Begin Patch\n*** Update File: src/c.rs\n@@\n-x\n+y\n*** End Patch";
        for args in [json!(patch), json!({ "input": patch })] {
            assert_eq!(said("apply_patch", args), is("edit", "c.rs"));
        }
        let view = json!({ "path": "/w/d.ts", "view_range": [1, 20] });
        assert_eq!(said("view", view), is("read", "d.ts"));
        let find = json!({ "pattern": "useCoupon", "path": "/w" });
        assert_eq!(said("grep", find), is("search", "useCoupon"));
        let page = json!({ "url": "https://docs.rs/tokio?q=1" });
        assert_eq!(said("web_fetch", page), is("read", "docs.rs"));
        let refund = json!({ "order": 1 });
        assert_eq!(said("shop · refund", refund), is("other", "shop · refund"));
        assert_eq!(said("report_intent", json!({ "intent": "x" })), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_card_shows_all_a_yes_would_allow() {
        let dir = std::env::temp_dir().join(format!("imbo-copilot-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = crate::paths::canonical(dir).unwrap();
        let shell = |at: &Path| {
            json!({
                "kind": "shell", "fullCommandText": "rm -rf dist && pnpm build",
                "intention": "Rebuild", "possiblePaths": ["dist"], "resolvedWorkingDirectory": at
            })
        };
        let (about, c) = asked("shell", &shell(&dir), &dir).unwrap();
        assert_eq!(about, "command");
        assert_eq!(c.command.as_deref(), Some("rm -rf dist && pnpm build"));
        assert_eq!(c.why.as_deref(), Some("Rebuild"));
        // Elsewhere, the folder is on the card and it isn't a plain command.
        let (about, c) = asked("shell", &shell("/etc".as_ref()), &dir).unwrap();
        assert_eq!(about, "other");
        assert!(c.text.unwrap().contains("folder: /etc"));

        let side = |p: &str, text: &str| json!({ "path": dir.join(p), "content": text });
        let write = json!({
            "kind": "write", "fileName": "a.rs", "diff": "", "intention": "Fix",
            "fileEdits": [
                { "before": side("a.rs", "x\ny\n"), "after": side("a.rs", "x\nz\nw\n") },
                { "after": side("new.rs", "1\n2\n") },
                { "before": side("old.rs", "1\n") },
                { "before": side("from.rs", "1\n"), "after": { "path": "/etc/to.rs", "content": "1\n2\n" } }
            ]
        });
        let (about, c) = asked("write", &write, &dir).unwrap();
        let files = c
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.added, f.removed));
        assert_eq!(about, "edit");
        let etc = crate::paths::canonical("/etc").unwrap().join("to.rs");
        assert_eq!(
            files.collect::<Vec<_>>(),
            [
                ("a.rs", 2, 1),
                ("new.rs", 2, 0),
                ("old.rs", 0, 1),
                ("from.rs", 0, 1),
                (etc.to_str().unwrap(), 2, 0),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let mcp = json!({ "serverName": "shop", "toolName": "refund", "args": { "order": 7 } });
        let (about, c) = asked("mcp", &mcp, &dir).unwrap();
        assert_eq!(about, "other");
        assert_eq!(c.text.as_deref(), Some("shop · refund\norder: 7"));
    }

    #[test]
    fn what_a_card_cant_show_whole_or_answer_gets_none() {
        let dir = Path::new("/w");
        let run = json!({ "fullCommandText": "ls" });
        assert!(asked("shell", &run, dir).is_some());
        for more in ["managedApprovalRequired", "requestSandboxBypass"] {
            let mut run = run.clone();
            run[more] = json!(true);
            assert!(asked("shell", &run, dir).is_none(), "{more}");
        }
        let half = json!({ "fileName": "a.bin", "diff": "@@", "intention": "Edit" });
        assert!(asked("write", &half, dir).is_none());
        assert!(asked("shell", &json!({ "intention": "x" }), dir).is_none());
        for kind in ["hook", "memory", "read", "extension-launch"] {
            assert!(asked(kind, &json!({ "path": "/w/a" }), dir).is_none());
        }
    }

    #[test]
    fn a_session_is_at_what_the_extension_said_last() {
        let copilot = Copilot {
            sessions: Sockets::new(imbo_proto::TOOL_COPILOT),
            told: Told::new(),
        };
        assert!(copilot.activity("s").is_none());
        // As `tellOwner` writes it.
        let at = |busy: bool| {
            serde_json::from_value(json!({
                "busy": busy, "since": "2026-12-23T01:00:00.000Z",
                "step": { "id": "call_1", "name": "view", "input": { "path": "/w/d.ts" } }
            }))
            .unwrap()
        };
        copilot.at("s", at(true));
        let a = copilot.activity("s").unwrap();
        assert_eq!(a.state.as_deref(), Some(imbo_proto::api::BUSY));
        assert_eq!(a.doing.unwrap().text.as_deref(), Some("d.ts"));
        copilot.at("s", at(false));
        let a = copilot.activity("s").unwrap();
        assert!(a.state.is_none() && a.doing.is_none() && a.state_at.is_some());
        // Its process is gone.
        futures::executor::block_on(copilot.discover()).unwrap();
        assert!(copilot.activity("s").is_none());
    }

    #[test]
    fn experimental_mode_goes_back_to_what_it_was() {
        let dir = std::env::temp_dir().join(format!("imbo-copilot-{}", uuid::Uuid::new_v4()));
        let (settings, saved) = (dir.join("settings.json"), dir.join("state/saved"));
        let read = || read_json(&settings).unwrap();
        for (before, on) in [
            (json!({ "theme": "dark" }), false),
            (json!({ "experimental": false, "theme": "dark" }), false),
            (json!({ "experimental": true }), true),
        ] {
            write_text(&settings, &before.to_string()).unwrap();
            assert_eq!(experimental(&settings), on);
            turn_on(&settings, &saved).unwrap();
            // Another setup, as after `imbo update`, keeps what was saved.
            turn_on(&settings, &saved).unwrap();
            assert!(experimental(&settings));
            turn_back(&settings, &saved);
            assert_eq!(read(), before);
            assert!(!saved.exists());
        }
        // Turned off by the user since: stays off.
        write_text(&settings, "{}").unwrap();
        turn_on(&settings, &saved).unwrap();
        write_text(&settings, r#"{"experimental":false}"#).unwrap();
        turn_back(&settings, &saved);
        assert_eq!(read(), json!({ "experimental": false }));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_approvals_of_imbos_extension_are_taken_out() {
        let ours = json!({ "kind": "extension-permission-access", "extensionName": EXTENSION });
        let other = json!({ "kind": "extension-permission-access", "extensionName": "user:x" });
        let git = json!({ "kind": "commands", "commandIdentifiers": ["git"] });
        let mut v = json!({
            "locations": { "/w": { "tool_approvals": [git, ours] }, "/x": {} },
            "cross_location_approvals": { "*": { "tool_approvals": [ours, other] } }
        });
        forget_approvals(v.as_object_mut().unwrap());
        assert_eq!(v["locations"]["/w"]["tool_approvals"], json!([git]));
        assert_eq!(
            v["cross_location_approvals"]["*"]["tool_approvals"],
            json!([other])
        );
        let mut empty = Map::new();
        forget_approvals(&mut empty);
        assert!(empty.is_empty());
    }

    #[test]
    fn extension_has_every_value_filled_in() {
        let text = extension(
            include_str!("copilot.mjs"),
            &Home::resolve(),
            imbo_proto::TOOL_COPILOT,
        );
        assert!(!text.contains("__"));
        assert!(text.contains("\"IMBO_HOST\":\"copilot-cli\""));
    }
}
