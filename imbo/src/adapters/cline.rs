//! Cline CLI: a plugin Imbo writes gives each session Imbo's tools and a socket;
//! messages go through it into the session, which starts a turn when idle and
//! takes them after the running tools when busy (ADR-044). Most sessions live
//! in Cline's hub, one background process for all windows, and stay there
//! when their window closes; the plugin asks the hub before each message and
//! gives none to a session no window shows, which counts as offline.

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

/// The oldest version Imbo was tried with.
const MIN_VERSION: [u32; 3] = [3, 0, 77];

pub static CLINE: Cline = Cline {
    sessions: Sockets::shared(imbo_proto::TOOL_CLINE),
};

pub struct Cline {
    sessions: Sockets,
}

impl Adapter for Cline {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_CLINE
    }

    fn name(&self) -> &'static str {
        "Cline CLI"
    }

    /// The plugin gives the MCP server the session. Cline tells shell
    /// commands nothing of theirs.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        env("IMBO_CLINE_SESSION")
    }

    fn tool_prefix(&self) -> &'static str {
        "imbo_"
    }

    /// Everything Cline runs inherits this from its launcher.
    fn marked(&self) -> bool {
        env("CLINE_WRAPPER_PATH").is_some()
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "IMBO_CLINE_SESSION",
            "IMBO_CLINE_SOCKET",
            "IMBO_CLINE_TOKEN",
        ]
    }

    /// The plugin runs the MCP server, so it is a child of the Cline process
    /// that has the session: the window's own, or the hub.
    fn announce(&self) -> Option<Registration> {
        Some(Registration {
            session_id: self.session(&[])?,
            messaging_socket: env("IMBO_CLINE_SOCKET"),
            messaging_token: env("IMBO_CLINE_TOKEN"),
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
        Paste::Path(" To send an image the user pasted, put the path Cline shows for it in files.")
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Cline sessions send pasted images by path, in files.".into())
    }

    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("cline") else {
            return Install::Missing;
        };
        match version(&run(&bin, &["--version"]).unwrap_or_default()) {
            None => Install::Missing,
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            Some(v) => Install::Unsupported(format!(
                "Cline CLI {} is too old; Imbo works with {} or later",
                dotted(v),
                dotted(MIN_VERSION)
            )),
        }
    }

    /// `.cline` is the program behind the `cline` script; the hub runs
    /// without the script.
    fn processes(&self) -> &'static [&'static str] {
        &["cline", ".cline"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![(plugin_file(), "plugin imbo".into())]
    }

    /// Cline loads plugins when a session starts.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let path = plugin_file();
        write_text(&path, &plugin(home))
            .map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        Ok(Connected {
            detail: "plugin imbo: tools + messages; Imbo's tools run unasked while auto-approve is on",
            warning: None,
        })
    }

    fn disconnect(&self, _home: &Home, _bin: Option<&Path>) {
        let _ = std::fs::remove_file(plugin_file());
    }
}

fn plugin(home: &Home) -> String {
    let tools = Value::from(crate::mcp::tool_schemas(&CLINE)).to_string();
    let source = include_str!("cline.js").replace("__TOOLS__", &tools);
    extension(&source, home, imbo_proto::TOOL_CLINE)
}

fn plugin_file() -> PathBuf {
    env("CLINE_DIR")
        .map_or_else(|| user_home().join(".cline"), PathBuf::from)
        .join("plugins/imbo.js")
}

/// From `3.0.77`.
fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.trim().split(['.', '-']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

fn dotted(v: [u32; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version() {
        assert_eq!(version("3.0.77\n"), Some([3, 0, 77]));
        assert_eq!(version("cline"), None);
        assert!(version("3.0.9").unwrap() < MIN_VERSION);
    }

    #[test]
    fn the_plugin_has_every_value_filled_in() {
        let text = plugin(&Home::resolve());
        assert!(!text.contains("__INBOX__") && !text.contains("__MCP__"));
        assert!(text.contains("\"name\":\"imbo_send\""));
        assert!(text.contains("\"IMBO_HOST\":\"cline\""));
    }
}
