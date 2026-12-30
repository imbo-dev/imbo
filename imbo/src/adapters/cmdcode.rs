//! Command Code: a mod Imbo writes gives each session Imbo's tools and a
//! socket; messages go through it into the session, which starts a turn when
//! idle and takes them after the running tools when busy (ADR-044).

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
const MIN_VERSION: [u32; 3] = [1, 100, 1];

pub static CMDCODE: CmdCode = CmdCode {
    sessions: Sockets::new(imbo_proto::TOOL_CMDCODE),
};

pub struct CmdCode {
    sessions: Sockets,
}

impl Adapter for CmdCode {
    fn id(&self) -> &'static str {
        imbo_proto::TOOL_CMDCODE
    }

    fn name(&self) -> &'static str {
        "Command Code"
    }

    /// The mod gives the MCP server the session. Command Code doesn't give
    /// it to shell commands.
    fn session(&self, _meta: &[&Map<String, Value>]) -> Option<String> {
        env("COMMANDCODE_SESSION_ID")
    }

    fn tool_prefix(&self) -> &'static str {
        "imbo_"
    }

    /// Every command Command Code runs gets a scratchpad of its own.
    fn marked(&self) -> bool {
        env("COMMANDCODE_SCRATCHPAD").is_some()
    }

    fn env_pass(&self) -> &'static [&'static str] {
        &[]
    }

    fn env_session(&self) -> &'static [&'static str] {
        &[
            "COMMANDCODE_SESSION_ID",
            "IMBO_CMDCODE_SOCKET",
            "IMBO_CMDCODE_TOKEN",
        ]
    }

    /// The mod runs the MCP server, so it is a child of Command Code.
    fn announce(&self) -> Option<Registration> {
        Some(Registration {
            session_id: self.session(&[])?,
            messaging_socket: env("IMBO_CMDCODE_SOCKET"),
            messaging_token: env("IMBO_CMDCODE_TOKEN"),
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
        Paste::Path(
            " To send an image the user pasted, put the path Command Code shows for it in files.",
        )
    }

    fn pasted_image(&self, _session_id: &str, _n: u32) -> Result<PastedImage, String> {
        Err("Command Code sessions send pasted images by path, in files.".into())
    }

    /// Windows has a `cmd` of its own, and so may a user's own scripts, so
    /// the help's first line has to name Command Code.
    fn find(&self) -> Install {
        let Install::Found(bin) = on_path("cmd") else {
            return Install::Missing;
        };
        let Ok(text) = run(&bin, &["--help"]) else {
            return Install::Missing;
        };
        match version(&text) {
            None => Install::Missing,
            Some(v) if v >= MIN_VERSION => Install::Found(bin),
            Some(v) => Install::Unsupported(format!(
                "Command Code {} is too old; Imbo works with {} or later",
                dotted(v),
                dotted(MIN_VERSION)
            )),
        }
    }

    /// It calls itself `command-code`; its command, `cmd`, could be anyone's.
    fn processes(&self) -> &'static [&'static str] {
        &["command-code", "commandcode", "/command-code/"]
    }

    fn changes(&self) -> Vec<Change> {
        vec![(mod_file(), "mod imbo".into())]
    }

    /// Command Code loads mods when a session starts.
    fn connect(&self, home: &Home, _bin: &Path) -> Result<Connected, String> {
        let path = mod_file();
        write_text(
            &path,
            &extension(include_str!("cmdcode.ts"), home, self.id()),
        )
        .map_err(|e| format!("Couldn't write {} ({e})", tilde(&path)))?;
        Ok(Connected {
            detail: "mod imbo: tools + messages",
            warning: None,
        })
    }

    fn disconnect(&self, _home: &Home, _bin: Option<&Path>) {
        let _ = std::fs::remove_file(mod_file());
    }
}

fn mod_file() -> PathBuf {
    user_home().join(".commandcode/mods/imbo.ts")
}

/// From the first line of `cmd --help`, `Command Code v1.100.1`.
fn version(help: &str) -> Option<[u32; 3]> {
    let line = help.lines().find(|l| !l.trim().is_empty())?;
    let v = line.trim().strip_prefix("Command Code v")?;
    let mut parts = v.split(['.', '-', ' ']).map(|p| p.parse().ok());
    Some([parts.next()??, parts.next()??, parts.next()??])
}

fn dotted(v: [u32; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_command_code_from_other_commands_of_that_name() {
        assert_eq!(
            version("\nCommand Code v1.100.1\nCoding agent\n"),
            Some([1, 100, 1])
        );
        assert_eq!(version("Microsoft Windows [Version 10.0]"), None);
        assert!(version("Command Code v1.99.9").unwrap() < MIN_VERSION);
    }

    #[test]
    fn the_mod_has_every_value_filled_in() {
        let text = extension(
            include_str!("cmdcode.ts"),
            &Home::resolve(),
            imbo_proto::TOOL_CMDCODE,
        );
        assert!(!text.contains("__INBOX__") && !text.contains("__MCP__"));
        assert!(text.contains("\"IMBO_HOST\":\"command-code\""));
    }
}
