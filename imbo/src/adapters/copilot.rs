//! GitHub Copilot CLI: an extension Imbo writes joins each open session,
//! offers Imbo's tools and opens a socket that messages go through.
//! Extensions only run in Copilot CLI's experimental mode.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value, json};

use super::sockets::{Sockets, extension};
use super::{
    Adapter, Change, Connected, Found, Install, More, Paste, PastedImage, Registration, edit_json,
    env, on_path, read_json, run, write_text,
};
use crate::paths::{Home, tilde, user_home};

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [1, 0, 129];
/// Copilot CLI's name for the extension, in the user's own folder.
const EXTENSION: &str = "user:imbo";

pub static COPILOT: Copilot = Copilot {
    sessions: Sockets::new(imbo_proto::TOOL_COPILOT),
};

pub struct Copilot {
    sessions: Sockets,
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
            pid: unsafe { libc::getppid() } as u32,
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
        Box::pin(async { Ok(self.sessions.discover().await) })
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

    fn paste(&self) -> Paste {
        Paste::Path(
            " To send an image the user pasted, put the path Copilot CLI names for it in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Copilot CLI sessions send pasted images by path, in files.".into())
    }

    /// AWS has a `copilot` command too.
    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("copilot") else {
            return Install::Missing;
        };
        let Ok(text) = run(&bin, &["--version"]) else {
            return Install::Missing;
        };
        match version(&text) {
            None => Install::Missing,
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            Some(v) => Install::Unsupported(format!(
                "GitHub Copilot CLI {} is too old; Imbo works with {} or later",
                dotted(v),
                dotted(MIN_VERSION)
            )),
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["copilot", "/@github/copilot/"]
    }

    fn more(&self, _home: &Home) -> Option<More> {
        (!experimental(&settings())).then(|| More {
            question: "Turn on GitHub Copilot CLI's experimental mode? Imbo runs in it as an extension. It also turns on what else GitHub is still trying out, such as cloud sessions, on-device models, MCP Apps and password prompts".into(),
            change: (settings(), "experimental: true".into()),
            optional: false,
            unset: "",
        })
    }

    fn changes(&self) -> Vec<Change> {
        vec![
            (extension_dir(), "extension imbo".into()),
            (settings(), "experimental: true".into()),
        ]
    }

    /// Copilot CLI asks before it runs an extension for the first time.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let path = extension_dir().join("extension.mjs");
        write_text(
            &path,
            &extension(include_str!("copilot.mjs"), home, self.id()),
        )
        .map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        turn_on(&settings(), &saved(home))?;
        Ok(Connected {
            detail: "extension imbo: tools + messages; when Copilot CLI asks about it, allow it in any repository or folder",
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

/// From `GitHub Copilot CLI 1.0.129.`
fn version(text: &str) -> Option<[u32; 3]> {
    let v = text.trim().strip_prefix("GitHub Copilot CLI ")?;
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
