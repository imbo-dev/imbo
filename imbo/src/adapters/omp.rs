//! Oh My Pi, a fork of pi: like pi, an extension Imbo writes gives each
//! session a socket that messages go through. It has no way to give an MCP
//! server its session, so the extension runs Imbo's itself and offers its
//! tools.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value};

use super::pi::version_of;
use super::sockets::{Sockets, extension};
use super::{
    Adapter, Connected, Found, Install, Paste, PastedImage, Registration, env, on_path, remember,
    remembered, remembered_all, run, write_text,
};
use crate::paths::{Home, tilde, user_home};

/// The oldest version Imbo was tried with.
const MIN_VERSION: (u32, u32) = (19, 8);

pub static OMP: Omp = Omp {
    sessions: Sockets::new(imbo_proto::TOOL_OMP),
};

pub struct Omp {
    sessions: Sockets,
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
        let id = env("PI_SESSION_ID")?;
        let pid = process_of(&id, env("OMP_BASH_SESSION").as_deref())?;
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
            "IMBO_OMP_SOCKET",
            "IMBO_OMP_TOKEN",
        ]
    }

    fn announce(&self) -> Option<Registration> {
        let id = env("PI_SESSION_ID")?;
        let pid = process_of(&id, env("OMP_BASH_SESSION").as_deref())?;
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
            Ok(self.sessions.discover().await)
        })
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

    fn changes(&self) -> String {
        format!("Oh My Pi  {}  extension imbo", tilde(&extension_file()))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_its_own_commands_from_those_of_a_pi_inside_it() {
        assert_eq!(process_of("019b", Some("019b@4711")), Some(4711));
        assert_eq!(process_of("019b", Some("019a@4711")), None);
        assert_eq!(process_of("019b", Some("019b7@4711")), None);
        assert_eq!(process_of("019b", None), None);
    }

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
}
