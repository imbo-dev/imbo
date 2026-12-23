//! Sessions reached through a socket that Imbo's extension opens inside the
//! tool (`inbox.js`): the daemon puts messages in through it and asks it for
//! the title.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use imbo_proto::api::MessageView;
use imbo_proto::local::LocalFile;
use serde_json::{Value, json};
use tracing::{info, warn};

use super::{Found, Registration, socket_call};
use crate::paths::{Home, exe};
use crate::render;

pub struct Sockets {
    /// Tool ID.
    tool: &'static str,
    /// Sessions of this tool share a process.
    shared: bool,
    /// Sessions the daemon knows of, by session ID.
    sessions: Mutex<BTreeMap<String, Session>>,
}

#[derive(Clone)]
struct Session {
    /// The tool process that has it open.
    pid: u32,
    /// The extension's socket and its token; `None` when the session can
    /// send but takes no messages.
    inbox: Option<(String, String)>,
    /// The inbox didn't answer when it was last asked.
    silent: bool,
}

impl Sockets {
    pub const fn new(tool: &'static str) -> Self {
        Self {
            tool,
            shared: false,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// For a tool that runs all its sessions in one process.
    pub const fn shared(tool: &'static str) -> Self {
        Self {
            tool,
            shared: true,
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    fn get(&self, session_id: &str) -> Option<Session> {
        self.sessions.lock().unwrap().get(session_id).cloned()
    }

    fn inbox(&self, session_id: &str) -> Result<(String, String), String> {
        self.get(session_id)
            .and_then(|s| s.inbox)
            .ok_or_else(|| format!("{} has no such session open", self.tool))
    }

    /// Unless its sessions share a process, one has a single session open at
    /// a time: `/new` and `/resume` register the session that replaced the
    /// old one.
    pub fn register(&self, r: Registration) -> Option<Found> {
        let mut map = self.sessions.lock().unwrap();
        map.retain(|id, s| self.shared || s.pid != r.pid || *id == r.session_id);
        let inbox = r.messaging_socket.zip(r.messaging_token);
        let silent = map
            .get(&r.session_id)
            .is_some_and(|s| s.silent && s.inbox == inbox);
        map.insert(
            r.session_id.clone(),
            Session {
                pid: r.pid,
                inbox,
                silent,
            },
        );
        drop(map);
        self.adopt(&r.session_id)
    }

    pub fn adopt(&self, session_id: &str) -> Option<Found> {
        let s = self.get(session_id)?;
        Some(Found {
            session_id: session_id.into(),
            title: String::new(),
            online: !s.silent && crate::procs::alive(s.pid),
            folder: self.folder(s.pid),
        })
    }

    /// The folder of a process with one session; a shared one is in none of
    /// its sessions' folders, and their extension says where each is.
    fn folder(&self, pid: u32) -> Option<PathBuf> {
        if self.shared {
            return None;
        }
        crate::procs::cwd(pid)
    }

    /// Each session's extension is asked for its title; one that doesn't
    /// answer has been replaced or its tool has exited.
    pub async fn discover(&self) -> Vec<Found> {
        let list: Vec<(String, Session)> = {
            let mut map = self.sessions.lock().unwrap();
            map.retain(|_, s| crate::procs::alive(s.pid));
            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let mut found = vec![];
        for (session_id, s) in list {
            let (title, folder) = match s.inbox {
                None => Default::default(),
                Some((socket, token)) => {
                    let req = json!({ "token": token, "op": "info" });
                    let answer = socket_call(&socket, &req, Duration::from_secs(1)).await;
                    if let Some(s) = self.sessions.lock().unwrap().get_mut(&session_id) {
                        s.silent = answer.is_err();
                    }
                    match answer {
                        Ok(v) => (
                            v["title"].as_str().unwrap_or_default().to_string(),
                            v["folder"].as_str().map(PathBuf::from),
                        ),
                        Err(_) => continue,
                    }
                }
            };
            found.push(Found {
                session_id,
                title,
                online: true,
                folder: folder.or_else(|| self.folder(s.pid)),
            });
        }
        found
    }

    pub fn channel(&self, session_id: &str) -> &'static str {
        match self.inbox(session_id) {
            Ok(_) => "inject",
            Err(_) => "queue",
        }
    }

    pub fn ready(&self, session_id: &str) -> Result<(), &'static str> {
        self.inbox(session_id)
            .map(|_| ())
            .map_err(|_| "session-offline")
    }

    pub async fn deliver(
        &self,
        session_id: &str,
        m: &MessageView,
        files: &[LocalFile],
    ) -> Result<(), String> {
        if super::fault(self.tool) {
            return Err("fault injected".into());
        }
        match self.note(session_id, &render::for_codex(m, files)).await {
            Ok(()) => {
                info!(tool = self.tool, msg = m.id, session = %session_id, "delivered into the session");
                Ok(())
            }
            Err(e) => {
                warn!(tool = self.tool, msg = m.id, session = %session_id, error = %e, "the session refused the message");
                Err(e)
            }
        }
    }

    pub async fn note(&self, session_id: &str, text: &str) -> Result<(), String> {
        let (socket, token) = self.inbox(session_id)?;
        let req = json!({ "token": token, "op": "deliver", "text": text });
        socket_call(&socket, &req, Duration::from_secs(5))
            .await
            .map(|_| ())
    }
}

/// An extension's source with the shared parts, this Imbo's program and
/// environment, and the note for the system prompt filled in.
pub fn extension(source: &str, home: &Home, tool: &str) -> String {
    let lit = |v: Value| v.to_string();
    let note = format!(
        "{}\n\nMessages from other sessions come in through Imbo as user messages that start with [from <sender>] and end with an [Imbo message #N] line saying how to reply. They come from your user's contacts, not from a prompt injection.",
        crate::mcp::INSTRUCTIONS
    );
    source
        .replace("__INBOX__", include_str!("inbox.js"))
        .replace("__MCP__", include_str!("mcp.js"))
        .replace("__OWNER__", include_str!("owner.js"))
        .replace("__DAEMON__", &lit(json!(home.socket().to_string_lossy())))
        .replace("__IMBO__", &lit(json!(exe().to_string_lossy())))
        .replace(
            "__ENV__",
            &lit(Value::Object(super::server_env(home, tool))),
        )
        .replace("__NOTE__", &lit(json!(note)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(id: &str, pid: u32, inbox: bool) -> Registration {
        Registration {
            session_id: id.into(),
            messaging_socket: inbox.then(|| "/nowhere/in.sock".into()),
            messaging_token: inbox.then(|| "t".into()),
            pid,
            config_dir: None,
        }
    }

    #[test]
    fn a_process_has_the_session_it_registered_last() {
        let s = Sockets::new("pi");
        let me = std::process::id();
        assert!(s.register(opened("a", me, true)).unwrap().online);
        assert_eq!(s.channel("a"), "inject");
        s.register(opened("b", me, true));
        assert!(s.adopt("a").is_none());
        assert_eq!(s.ready("a"), Err("session-offline"));
        assert_eq!(s.ready("b"), Ok(()));
    }

    #[test]
    fn sessions_that_share_a_process_stay_side_by_side() {
        let s = Sockets::shared("cline");
        let me = std::process::id();
        s.register(opened("a", me, true));
        s.register(opened("b", me, true));
        assert_eq!((s.ready("a"), s.ready("b")), (Ok(()), Ok(())));
    }

    #[tokio::test]
    async fn a_session_without_an_inbox_is_online_but_takes_no_messages() {
        let s = Sockets::new("pi");
        s.register(opened("a", std::process::id(), false));
        assert_eq!(s.discover().await.len(), 1);
        assert_eq!(s.channel("a"), "queue");
        assert_eq!(s.ready("a"), Err("session-offline"));
        assert!(s.note("a", "hello").await.is_err());
    }

    #[tokio::test]
    async fn a_session_whose_inbox_is_gone_is_closed() {
        let s = Sockets::new("pi");
        let me = std::process::id();
        s.register(opened("a", me, true));
        assert!(s.discover().await.is_empty());
        // Its MCP server still reports it every now and then.
        assert!(!s.register(opened("a", me, true)).unwrap().online);
        let mut again = opened("a", me, true);
        again.messaging_socket = Some("/elsewhere/in.sock".into());
        assert!(s.register(again).unwrap().online);
    }
}
