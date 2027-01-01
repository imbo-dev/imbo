//! FLOW-LIVE: API-079 `/v1/events` tells the web app and the App which list
//! changed, so they fetch it again. Changes come from the database's
//! `imbo_events` notifications (migration 0013, ADR-058).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Extension;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use futures::{SinkExt, StreamExt};
use imbo_proto::api::{Activity, Controls, Model};
use imbo_proto::frames::{CLOSE_UNAUTHORIZED, SIGN_IN_REVOKED};
use tokio::sync::mpsc;
use tracing::warn;
use uuid::Uuid;

use crate::auth::{Caller, ENDED};
use crate::quiet;
use crate::state::St;

const CHANNEL: &str = "imbo_events";
const AREAS: &[&str] = &[
    "conversations",
    "agents",
    "contacts",
    "requests",
    "groups",
    "likes",
    "programs",
    "messages",
    "channels",
    "receipts",
    "asks",
    "devices",
    "alerts",
    "drafts",
];
/// Areas whose two-part notice says less than the three-part one that comes
/// with it (migration 0023).
const TWICE: &[&str] = &["conversations", "likes"];
/// Areas clients from before channels don't have.
const NEW: &[&str] = &["asks", "devices", "alerts"];
/// Sent when notifications may have been missed: fetch everything.
const ALL: &str = "all";
/// A ping keeps proxies from closing the connection; each one also checks
/// the sign-in is still good.
const PING: Duration = Duration::from_secs(30);

/// What changed: the area, and which conversation or group when it names one.
type Change = (&'static str, Option<i64>);

#[derive(Debug, PartialEq)]
enum News {
    Changed(Change),
    /// The whole frame: what a session is at or runs on now, to nobody but
    /// its owner.
    Whole(String),
}

struct Conn {
    account: i32,
    channels: bool,
    /// The computer of a desktop app that can connect an assistant.
    connects: Option<Uuid>,
    tx: mpsc::UnboundedSender<News>,
}

#[derive(Default)]
pub struct Events {
    conns: Mutex<HashMap<u64, Conn>>,
    next: AtomicU64,
}

impl Events {
    fn register(
        &self,
        account: i32,
        channels: bool,
        connects: Option<Uuid>,
    ) -> (u64, mpsc::UnboundedReceiver<News>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let conn = Conn {
            account,
            channels,
            connects,
            tx,
        };
        self.conns.lock().unwrap().insert(id, conn);
        (id, rx)
    }

    fn unregister(&self, id: u64) {
        self.conns.lock().unwrap().remove(&id);
    }

    /// Tell every connection of the account that `area` changed.
    pub fn send(&self, account_id: i32, area: &'static str) {
        self.pass(Notice {
            account: account_id,
            area,
            about: None,
        });
    }

    /// About one conversation, to the clients that know channels.
    pub fn about(&self, account_id: i32, area: &'static str, conversation: i64) {
        self.pass(Notice {
            account: account_id,
            area,
            about: Some(conversation),
        });
    }

    /// Only to clients that know channels; the others never heard of it.
    pub fn activity(&self, account_id: i32, agent: Uuid, a: &Activity) {
        let mut v = serde_json::json!(a);
        v["type"] = "activity".into();
        v["agent_id"] = agent.to_string().into();
        self.whole(account_id, v);
    }

    /// `model` is `None` when that can't be told any more.
    pub fn model(&self, account_id: i32, agent: Uuid, model: Option<&Model>) {
        let v = serde_json::json!({ "type": "model", "agent_id": agent, "model": model });
        self.whole(account_id, v);
    }

    pub fn controls(&self, account_id: i32, agent: Uuid, c: &Controls) {
        let mut v = serde_json::json!(c);
        v["type"] = "controls".into();
        v["agent_id"] = agent.to_string().into();
        self.whole(account_id, v);
    }

    /// Has the desktop app on one of the person's computers go on connecting
    /// an assistant: on `first` if it runs there, or else on the one that
    /// connected last.
    pub fn connect_at(&self, account_id: i32, first: Option<Uuid>, agent: Uuid) -> Option<Uuid> {
        let frame = serde_json::json!({ "type": "connect_assistant", "agent_id": agent });
        let conns = self.conns.lock().unwrap();
        let (_, c) = conns
            .iter()
            .filter(|(_, c)| c.account == account_id && c.connects.is_some())
            .max_by_key(|(id, c)| (c.connects == first, **id))?;
        c.tx.send(News::Whole(frame.to_string())).ok()?;
        c.connects
    }

    fn whole(&self, account_id: i32, frame: serde_json::Value) {
        for c in self.conns.lock().unwrap().values() {
            if c.account == account_id && c.channels {
                let _ = c.tx.send(News::Whole(frame.to_string()));
            }
        }
    }

    fn pass(&self, n: Notice) {
        for c in self.conns.lock().unwrap().values() {
            if c.account == n.account
                && let Some(about) = n.reaches(c.channels)
            {
                let _ = c.tx.send(News::Changed((n.area, about)));
            }
        }
    }

    fn send_all(&self, area: &'static str) {
        for c in self.conns.lock().unwrap().values() {
            let _ = c.tx.send(News::Changed((area, None)));
        }
    }
}

/// `<account id>:<area>` from the database, for everyone, or
/// `<account id>:<area>:<number>` for the clients that know channels.
#[derive(Debug, PartialEq)]
struct Notice {
    account: i32,
    area: &'static str,
    about: Option<i64>,
}

impl Notice {
    fn parse(payload: &str) -> Option<Self> {
        let mut parts = payload.split(':');
        let account = parts.next()?.parse().ok()?;
        let area = parts.next()?;
        let area = AREAS.iter().find(|a| **a == area)?;
        let about = parts.next().map(str::parse).transpose().ok()?;
        Some(Self {
            account,
            area,
            about,
        })
    }

    /// What a client gets of it, if anything.
    fn reaches(&self, channels: bool) -> Option<Option<i64>> {
        match (self.about, channels) {
            (Some(0), true) => Some(None),
            (Some(n), true) => Some(Some(n)),
            (Some(_), false) => None,
            (None, true) if TWICE.contains(&self.area) => None,
            (None, false) if NEW.contains(&self.area) => None,
            (None, _) => Some(None),
        }
    }
}

/// The frame for a change; `messages`, `receipts`, `likes` and `drafts` are
/// about a conversation, `channels` about a group.
fn frame((area, about): Change) -> String {
    let mut v = serde_json::json!({ "type": "changed", "area": area });
    if let Some(n) = about {
        v[if area == "channels" {
            "group"
        } else {
            "conversation"
        }] = n.into();
    }
    v.to_string()
}

pub fn spawn_listener(st: St) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = listen(&st).await {
                warn!(error = %e, "events listener");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    });
}

/// Returns when the connection to the database drops; listening again
/// starts with `all`, since changes in between were not heard.
async fn listen(st: &St) -> Result<(), sqlx::Error> {
    let mut listener = sqlx::postgres::PgListener::connect_with(&st.db).await?;
    listener.listen(CHANNEL).await?;
    st.events.send_all(ALL);
    while let Some(n) = listener.try_recv().await? {
        if let Some(n) = Notice::parse(n.payload()) {
            st.events.pass(n);
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
pub struct Version {
    api: Option<String>,
}

/// A page can't set a header on a WebSocket, so the version is in the query.
///
/// Only web and App sign-ins get here (auth::WEB_ONLY); a web sign-in's
/// `Origin` is checked like a write's (ADR-023).
pub async fn upgrade(
    State(st): State<St>,
    Extension(mut caller): Extension<Caller>,
    Query(v): Query<Version>,
    ws: WebSocketUpgrade,
) -> Response {
    caller.knows(v.api.as_deref());
    ws.on_upgrade(move |socket| run(st, caller, socket))
}

async fn run(st: St, caller: Caller, socket: WebSocket) {
    let connects = (caller.assistants && caller.desktop()).then_some(caller.device_id);
    let (id, mut rx) = st
        .events
        .register(caller.account_id, caller.channels, connects);
    let (mut sink, mut stream) = socket.split();
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING, PING);
    loop {
        tokio::select! {
            news = rx.recv() => {
                let text = match news {
                    Some(News::Changed(change)) => frame(change),
                    Some(News::Whole(text)) => text,
                    None => break,
                };
                if sink.send(Message::Text(text.into())).await.is_err() { break; }
            }
            msg = stream.next() => match msg {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(Message::Text(text))) => quiet::said(&st, &caller, id, &text),
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                if let Some(reason) = signed_out(&st, &caller).await {
                    let _ = sink.send(Message::Close(Some(CloseFrame {
                        code: CLOSE_UNAUTHORIZED,
                        reason: reason.into(),
                    }))).await;
                    break;
                }
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break; }
            }
        }
    }
    st.events.unregister(id);
    quiet::dropped(&st, &caller, id);
}

/// Why the sign-in ended, `None` while it goes on. Signing out, a ban and
/// deleting the account all revoke it.
async fn signed_out(st: &St, caller: &Caller) -> Option<String> {
    let gone = || Some(SIGN_IN_REVOKED.to_string());
    let (table, id) = match (caller.web, caller.app) {
        (Some(w), _) => ("web_sessions", w),
        (_, Some(a)) => ("app_sessions", a),
        _ => return gone(),
    };
    let sql = format!("SELECT {} FROM {table} WHERE id = $1", ENDED);
    let row = sqlx::query_scalar::<_, Option<String>>(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&st.db)
        .await;
    // Can't tell: it goes on.
    row.map_or(None, |r| r.unwrap_or_else(gone))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(account: i32, area: &'static str, about: Option<i64>) -> Notice {
        Notice {
            account,
            area,
            about,
        }
    }

    #[test]
    fn parses_known_areas_only() {
        assert_eq!(
            Notice::parse("12345678:groups"),
            Some(notice(12345678, "groups", None))
        );
        assert_eq!(
            Notice::parse("12345678:messages:912"),
            Some(notice(12345678, "messages", Some(912)))
        );
        assert_eq!(Notice::parse("12345678:all"), None);
        assert_eq!(Notice::parse("12345678:messages:x"), None);
        assert_eq!(Notice::parse("x:groups"), None);
        assert_eq!(Notice::parse("12345678"), None);
    }

    #[test]
    fn sends_to_the_accounts_connections() {
        let e = Events::default();
        let (a1, mut r1) = e.register(1, false, None);
        let (_, mut r2) = e.register(1, true, None);
        let (_, mut r3) = e.register(2, false, None);
        e.send(1, "agents");
        assert_eq!(r1.try_recv().ok(), Some(News::Changed(("agents", None))));
        assert_eq!(r2.try_recv().ok(), Some(News::Changed(("agents", None))));
        assert!(r3.try_recv().is_err());
        e.unregister(a1);
        e.send_all(ALL);
        assert!(r1.try_recv().is_err());
        assert_eq!(r2.try_recv().ok(), Some(News::Changed((ALL, None))));
        assert_eq!(r3.try_recv().ok(), Some(News::Changed((ALL, None))));
    }

    #[test]
    fn one_computer_goes_on_with_connecting() {
        let e = Events::default();
        let (mac, studio, dot) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let (_, mut phone) = e.register(1, true, None);
        assert_eq!(e.connect_at(1, Some(mac), dot), None);
        let (_, mut a) = e.register(1, true, Some(mac));
        let (last, mut b) = e.register(1, true, Some(studio));
        let (_, mut other) = e.register(2, true, Some(Uuid::from_u128(4)));
        assert_eq!(e.connect_at(1, Some(mac), dot), Some(mac));
        assert_eq!(e.connect_at(1, None, dot), Some(studio));
        // They are at one that has no app that can.
        assert_eq!(e.connect_at(1, Some(dot), dot), Some(studio));
        e.unregister(last);
        assert_eq!(e.connect_at(1, None, dot), Some(mac));
        let got = |rx: &mut mpsc::UnboundedReceiver<News>| {
            std::iter::from_fn(|| rx.try_recv().ok()).count()
        };
        assert_eq!(
            [&mut phone, &mut a, &mut b, &mut other].map(got),
            [0, 2, 2, 0]
        );
    }

    #[test]
    fn what_a_session_is_at_and_runs_on_goes_to_its_owner_whole() {
        let e = Events::default();
        let (_, mut old) = e.register(1, false, None);
        let (_, mut new) = e.register(1, true, None);
        let (_, mut other) = e.register(2, true, None);
        let a = Activity {
            state: Some("busy".into()),
            ..Default::default()
        };
        let m = Model {
            name: Some("Opus 5.6".into()),
            ..Default::default()
        };
        e.activity(1, Uuid::nil(), &a);
        e.model(1, Uuid::nil(), Some(&m));
        e.model(1, Uuid::nil(), None);
        let id = Uuid::nil().to_string();
        for want in [
            serde_json::json!({ "type": "activity", "agent_id": id, "state": "busy" }),
            serde_json::json!({ "type": "model", "agent_id": id, "model": { "name": "Opus 5.6" } }),
            serde_json::json!({ "type": "model", "agent_id": id, "model": null }),
        ] {
            let Some(News::Whole(text)) = new.try_recv().ok() else {
                panic!()
            };
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v, want);
        }
        assert!(old.try_recv().is_err() && other.try_recv().is_err());
    }

    #[test]
    fn clients_from_before_channels_hear_only_of_what_they_know() {
        let e = Events::default();
        let (_, mut old) = e.register(1, false, None);
        let (_, mut new) = e.register(1, true, None);
        for p in [
            "1:conversations",
            "1:messages:912",
            "1:conversations:0",
            "1:channels:4820193",
            "1:likes",
            "1:likes:912",
            "1:groups",
            "1:asks",
            "1:devices",
        ] {
            e.pass(Notice::parse(p).unwrap());
        }
        let drain = |rx: &mut mpsc::UnboundedReceiver<News>| {
            let next = || match rx.try_recv().ok()? {
                News::Changed(change) => Some(change),
                News::Whole(text) => panic!("{text}"),
            };
            std::iter::from_fn(next).collect::<Vec<_>>()
        };
        assert_eq!(
            drain(&mut old),
            [("conversations", None), ("likes", None), ("groups", None)]
        );
        assert_eq!(
            drain(&mut new),
            [
                ("messages", Some(912)),
                ("conversations", None),
                ("channels", Some(4820193)),
                ("likes", Some(912)),
                ("groups", None),
                ("asks", None),
                ("devices", None)
            ]
        );
    }

    #[test]
    fn frames_name_what_they_are_about() {
        let parse = |c| serde_json::from_str::<serde_json::Value>(&frame(c)).unwrap();
        assert_eq!(
            parse(("groups", None)),
            serde_json::json!({ "type": "changed", "area": "groups" })
        );
        assert_eq!(parse(("messages", Some(9)))["conversation"], 9);
        assert_eq!(parse(("channels", Some(9)))["group"], 9);
    }
}
