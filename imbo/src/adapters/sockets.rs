//! Sessions reached through a socket that Imbo's extension opens inside the
//! tool (`inbox.js`): the daemon puts messages in through it and asks it for
//! the title.

use std::collections::BTreeMap;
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
}

impl Sockets {
    pub const fn new(tool: &'static str) -> Self {
        Self {
            tool,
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

    /// A process of these tools has one session open at a time: `/new` and
    /// `/resume` register the session that replaced the old one.
    pub fn register(&self, r: Registration) -> Option<Found> {
        let mut map = self.sessions.lock().unwrap();
        map.retain(|id, s| s.pid != r.pid || *id == r.session_id);
        map.insert(
            r.session_id.clone(),
            Session {
                pid: r.pid,
                inbox: r.messaging_socket.zip(r.messaging_token),
            },
        );
        drop(map);
        self.adopt(&r.session_id)
    }

    pub fn adopt(&self, session_id: &str) -> Option<Found> {
        Some(Found {
            session_id: session_id.into(),
            title: String::new(),
            online: crate::procs::alive(self.get(session_id)?.pid),
        })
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
            let title = match s.inbox {
                None => String::new(),
                Some((socket, token)) => {
                    let req = json!({ "token": token, "op": "info" });
                    match socket_call(&socket, &req, Duration::from_secs(1)).await {
                        Ok(v) => v["title"].as_str().unwrap_or_default().to_string(),
                        Err(_) => continue,
                    }
                }
            };
            found.push(Found {
                session_id,
                title,
                online: true,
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
        s.register(opened("a", std::process::id(), true));
        assert!(s.discover().await.is_empty());
    }
}
