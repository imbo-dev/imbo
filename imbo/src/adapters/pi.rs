//! pi: an extension Imbo writes gives each session Imbo's MCP server and a
//! socket; messages go through it into the session, which starts a turn
//! when idle and takes them after the running tool when busy (ADR-044).

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::{MessageView, Model, ModelOffer};
use imbo_proto::local::LocalFile;
use serde_json::{Map, Value};

use super::models::{NoModel, Pick};
use super::sockets::{Sockets, extension};
use super::{
    Adapter, Change, Connected, Found, Install, Paste, PastedImage, Registration, env, on_path,
    run, write_text,
};
use crate::paths::{Home, tilde, user_home};

/// The extension API Imbo uses (`registerMcpServer`) came with pi 1.4.
const MIN_VERSION: (u32, u32) = (1, 4);

pub static PI: Pi = Pi {
    sessions: Sockets::new(imbo_proto::TOOL_PI),
};

pub struct Pi {
    sessions: Sockets,
}

impl Adapter for Pi {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_PI
    }

    fn name(&self) -> &'static str {
        "pi"
    }

    /// The extension gives the MCP server the session; pi gives it to shell
    /// commands.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        let id = env("PI_SESSION_ID")?;
        super::omp::process_of(&id, env("OMP_BASH_SESSION").as_deref())
            .is_none()
            .then_some(id)
    }

    fn marked(&self) -> bool {
        env("PI_CODING_AGENT").as_deref() == Some("true")
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &["PI_CODING_AGENT_DIR"]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &["PI_SESSION_ID", "IMBO_PI_SOCKET", "IMBO_PI_TOKEN"]
    }

    fn announce(&self) -> Option<Registration> {
        Some(Registration {
            session_id: self.session(&[])?,
            messaging_socket: env("IMBO_PI_SOCKET"),
            messaging_token: env("IMBO_PI_TOKEN"),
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
        Paste::Path(" To send an image the user pasted, put the path pi shows for it in files.")
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("pi sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("pi") else {
            return Install::Missing;
        };
        let version = run(&bin, &["--version"]).unwrap_or_default();
        match version_of(&version) {
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            _ => Install::Unsupported(format!(
                "pi {} is too old; Imbo works with pi {}.{} or later",
                version.trim(),
                MIN_VERSION.0,
                MIN_VERSION.1
            )),
        }
    }

    fn processes(&self) -> &'static [&'static str] {
        &["pi", "/pi-coding-agent/"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![(extension_file(), "extension imbo".into())]
    }

    /// pi loads extensions when a session starts.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let path = extension_file();
        write_text(&path, &extension(include_str!("pi.ts"), home, self.id()))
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

fn agent_dir() -> PathBuf {
    env("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".pi/agent"))
}

fn extension_file() -> PathBuf {
    agent_dir().join("extensions/imbo.ts")
}

/// `1.4.0` or `pi 1.4.0` → (1, 4).
pub(super) fn version_of(text: &str) -> Option<(u32, u32)> {
    let v = text
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = v.trim_start_matches('v').split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions() {
        assert_eq!(version_of("1.4.0\n"), Some((1, 4)));
        assert_eq!(version_of("pi 1.12.3"), Some((1, 12)));
        assert_eq!(version_of("unknown"), None);
        assert!(version_of("1.3.9").unwrap() < MIN_VERSION);
    }

    #[test]
    fn extension_has_every_value_filled_in() {
        let text = extension(include_str!("pi.ts"), &Home::resolve(), imbo_proto::TOOL_PI);
        assert!(!text.contains("__"));
        assert!(text.contains("\"IMBO_HOST\":\"pi\""));
    }
}
