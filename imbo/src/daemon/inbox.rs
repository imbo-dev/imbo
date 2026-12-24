//! Taking what waits on the server for a session, or for the person in a
//! terminal (API-LOCAL-002, API-LOCAL-003). The server keeps it unread until
//! this computer says it arrived, so nothing is lost with an answer that is:
//! it is all there the next time, but for what was handed over already.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use imbo_proto::TOOL_TERMINAL;
use imbo_proto::api::ReceivedRequest;
use imbo_proto::local::LocalResponse;
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;
use tracing::info;
use uuid::Uuid;

use super::D;
use super::socket::call_now;

/// When to say again that messages arrived. After the last one they are only
/// said to have once the server gives them again.
const TRIES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(10),
];
/// How long a session's next request waits for the server to hear what it
/// already read.
const HEARD: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Taking {
    /// One at a time for each session, or two that ask at once, as the hooks
    /// of tools running side by side do, would get the same.
    turns: HashMap<Option<String>, Arc<tokio::sync::Mutex<()>>>,
    /// Handed over, and the server doesn't know yet.
    untold: HashMap<String, HashSet<i64>>,
}

/// What an answer brings, until whoever asked has it.
pub struct Handed {
    actor: Option<String>,
    via: &'static str,
    /// `None`: the server took them off already, as those of 1.x do.
    whose: Option<Uuid>,
    messages: Vec<i64>,
    _turn: OwnedMutexGuard<()>,
}

pub async fn pull(
    d: &D,
    actor: Option<String>,
    via: &'static str,
) -> (LocalResponse, Option<Handed>) {
    let turn = {
        let mut t = d.taking.lock().unwrap();
        t.turns.retain(|_, l| Arc::strong_count(l) > 1);
        t.turns.entry(actor.clone()).or_default().clone()
    };
    let turn = turn.lock_owned().await;
    let path = format!("/v1/inbox/pull?hold=true&via={via}");
    let mut r = call_now(d, "POST", &path, None, actor.clone()).await;
    if !r.ok {
        return (r, None);
    }
    let whose = serde_json::from_value(r.body["held_for"].take()).unwrap_or_default();
    let id = |m: &Value| m["id"].as_i64().unwrap_or_default();
    let mut messages = vec![];
    if let Some(all) = r.body["messages"].as_array_mut() {
        messages = all.iter().map(id).collect();
        if let Some(whose) = whose {
            let handed = d.dedupe.lock().unwrap();
            all.retain(|m| !handed.contains(id(m), whose));
            // The server counts what it holds as unread.
            r.unread = r.unread.map(|n| n.saturating_sub(messages.len() as u32));
        }
    }
    r.body = json!({ "messages": r.body["messages"] });
    let handed = Handed {
        actor,
        via,
        whose,
        messages,
        _turn: turn,
    };
    (r, Some(handed))
}

impl Handed {
    /// `got`: whoever asked was still there for the answer.
    pub fn done(self, d: &D, got: bool) {
        if got
            && self.via == "prompt_hook"
            && let Some((tool, sid)) = self.actor.as_deref().and_then(|a| a.split_once(':'))
        {
            d.nacked.lock().unwrap().remove(&(tool.into(), sid.into()));
        }
        let Some(whose) = self.whose.filter(|_| got && !self.messages.is_empty()) else {
            return;
        };
        {
            let mut handed = d.dedupe.lock().unwrap();
            self.messages.iter().for_each(|m| handed.add(*m, whose));
        }
        if let Some(a) = &self.actor {
            let mut t = d.taking.lock().unwrap();
            t.untold
                .entry(a.clone())
                .or_default()
                .extend(&self.messages);
        }
        tokio::spawn(tell(d.clone(), self.actor, self.via, self.messages));
    }
}

/// Say that `messages` arrived.
async fn tell(d: D, actor: Option<String>, via: &'static str, messages: Vec<i64>) {
    let req = json!(ReceivedRequest {
        message_ids: messages.clone(),
        via: Some(via.into()),
    });
    let mut told = false;
    for wait in TRIES {
        tokio::time::sleep(wait).await;
        let r = call_now(
            &d,
            "POST",
            "/v1/inbox/received",
            Some(req.clone()),
            actor.clone(),
        )
        .await;
        told = r.ok;
        if told {
            break;
        }
    }
    if !told {
        info!(
            count = messages.len(),
            "the server doesn't know yet that messages arrived"
        );
    }
    let mut t = d.taking.lock().unwrap();
    if let Some(a) = &actor
        && let Some(u) = t.untold.get_mut(a)
    {
        u.retain(|m| !messages.contains(m));
        if u.is_empty() {
            t.untold.remove(a);
        }
    }
    drop(t);
    d.told.notify_waiters();
}

/// Before `actor` asks for anything else: to the server, what it just read is
/// still unread, and a session with unread messages can't always send.
pub async fn settled(d: &D, actor: &str) {
    let wait = async {
        loop {
            let told = d.told.notified();
            tokio::pin!(told);
            told.as_mut().enable();
            if !d.taking.lock().unwrap().untold.contains_key(actor) {
                return;
            }
            told.await;
        }
    };
    let _ = tokio::time::timeout(HEARD, wait).await;
}

/// A list of unread messages (API-016), as the server has it once it hears
/// what this computer handed over already: read, so only with `all` in it.
pub fn listed(d: &D, body: &mut Value, all: bool) {
    let Some(items) = body.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    // What the person takes is held for the account (`held_for`), not for the
    // terminal in the list.
    let person = d.creds().map(|c| Uuid::from_u128(c.account_id as u128));
    let handed = d.dedupe.lock().unwrap();
    items.retain_mut(|i| {
        let whose = match i["agent"]["tool"] == TOOL_TERMINAL {
            true => person,
            false => i["agent"]["id"].as_str().and_then(|a| a.parse().ok()),
        };
        let id = i["message"]["id"].as_i64();
        let read = id.zip(whose).is_some_and(|(m, w)| handed.contains(m, w));
        if read {
            i["state"] = json!("delivered");
        }
        all || !read
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, UnixStream};

    use super::super::{Daemon, socket};
    use super::*;
    use crate::paths::{Credentials, Home};

    /// A server with messages 1 and 2 waiting for whoever asks.
    #[derive(Default)]
    struct Server {
        taken: Mutex<HashSet<i64>>,
        /// Whether it does what a path with this in it asks and the answer is
        /// lost.
        loses: Mutex<Option<&'static str>>,
        /// Knows nothing of `hold`.
        old: bool,
        slow: Duration,
    }

    impl Server {
        fn answer(&self, path: &str, body: &str) -> Value {
            let mut taken = self.taken.lock().unwrap();
            if path.starts_with("/v1/inbox?") || path == "/v1/inbox" {
                let item = |(m, tool, agent): (i64, &str, u128)| {
                    json!({
                        "message": { "id": m },
                        "agent": { "id": Uuid::from_u128(agent), "tool": tool },
                        "state": "pending",
                    })
                };
                let all = [(1, "terminal", 9), (2, "codex", 7), (3, "terminal", 9)];
                return json!({ "items": all.map(item) });
            }
            if path == "/v1/inbox/received" {
                let r: ReceivedRequest = serde_json::from_str(body).unwrap();
                taken.extend(r.message_ids);
                return Value::Null;
            }
            assert!(path.starts_with("/v1/inbox/pull"), "{path}");
            let new: Vec<i64> = [1, 2].into_iter().filter(|m| !taken.contains(m)).collect();
            let messages: Vec<Value> = new.iter().map(|m| json!({ "id": m })).collect();
            if path.contains("hold=true") && !self.old {
                return json!({ "messages": messages, "held_for": Uuid::from_u128(7) });
            }
            taken.extend(new);
            json!({ "messages": messages })
        }

        async fn run(self: Arc<Self>, l: TcpListener) {
            loop {
                let (s, _) = l.accept().await.unwrap();
                let me = self.clone();
                tokio::spawn(async move {
                    let mut s = BufReader::new(s);
                    let (mut head, mut size) = (vec![], 0);
                    loop {
                        let mut line = String::new();
                        s.read_line(&mut line).await.unwrap();
                        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                            size = n.trim().parse().unwrap();
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                        head.push(line);
                    }
                    let mut body = vec![0; size];
                    s.read_exact(&mut body).await.unwrap();
                    let path = head[0].split(' ').nth(1).unwrap();
                    tokio::time::sleep(me.slow).await;
                    let answer = me
                        .answer(path, &String::from_utf8(body).unwrap())
                        .to_string();
                    if me.loses.lock().unwrap().is_some_and(|p| path.contains(p)) {
                        return;
                    }
                    let n = answer.len();
                    let head = "HTTP/1.1 200 OK\r\nimbo-unread: 2\r\ncontent-length";
                    let _ = s
                        .write_all(format!("{head}: {n}\r\n\r\n{answer}").as_bytes())
                        .await;
                });
            }
        }
    }

    async fn computer(name: &str, server: Server) -> (D, Arc<Server>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let server = Arc::new(server);
        tokio::spawn(server.clone().run(l));
        let dir = std::env::temp_dir().join(format!("imbo-taking-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let d = Arc::new(Daemon::new(Home { dir }));
        *d.creds.write().unwrap() = Some(Credentials {
            server: at,
            token: "t".into(),
            device_id: Uuid::nil().to_string(),
            account_id: 1,
            name: "alice".into(),
            email: String::new(),
        });
        (d, server)
    }

    /// What a session's inbox tool gets, by number, and the count of unread.
    async fn take(d: &D) -> Result<(Vec<i64>, u64), String> {
        let (mine, theirs) = UnixStream::pair().unwrap();
        tokio::spawn(socket::conn(d.clone(), theirs));
        let mut mine = BufReader::new(mine);
        mine.write_all(ASK).await.unwrap();
        let mut line = String::new();
        mine.read_line(&mut line).await.unwrap();
        let r: Value = serde_json::from_str(&line).unwrap();
        if r["ok"] != json!(true) {
            return Err(r.to_string());
        }
        let ids = r["body"]["messages"].as_array().unwrap().iter();
        let ids = ids.map(|m| m["id"].as_i64().unwrap()).collect();
        Ok((ids, r["unread"].as_u64().unwrap()))
    }

    const ASK: &[u8] =
        b"{\"op\":\"call\",\"method\":\"POST\",\"path\":\"/v1/inbox/pull\",\"actor\":\"claude-code:s\"}\n";

    async fn until(what: impl Fn() -> bool) {
        for _ in 0..200 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never");
    }

    #[tokio::test]
    async fn an_answer_lost_on_the_way_loses_no_message() {
        let (d, server) = computer("lost", Server::default()).await;
        *server.loses.lock().unwrap() = Some("pull");
        assert!(take(&d).await.is_err());
        *server.loses.lock().unwrap() = None;
        assert_eq!(take(&d).await, Ok((vec![1, 2], 0)));
        until(|| server.taken.lock().unwrap().len() == 2).await;
        assert_eq!(take(&d).await.unwrap().0, [0; 0]);
    }

    #[tokio::test]
    async fn one_that_left_before_the_answer_gets_them_the_next_time() {
        let slow = Duration::from_millis(200);
        let (d, server) = computer(
            "left",
            Server {
                slow,
                ..Server::default()
            },
        )
        .await;
        let (mut mine, theirs) = UnixStream::pair().unwrap();
        let served = tokio::spawn(socket::conn(d.clone(), theirs));
        mine.write_all(ASK).await.unwrap();
        tokio::time::sleep(slow / 2).await;
        drop(mine);
        served.await.unwrap();
        assert!(server.taken.lock().unwrap().is_empty());
        assert_eq!(take(&d).await.unwrap().0, [1, 2]);
    }

    #[tokio::test]
    async fn an_asker_that_says_when_it_gave_them_can_still_leave() {
        let (d, server) = computer("confirm", Server::default()).await;
        let ask = |confirm: &'static [u8]| {
            let d = d.clone();
            async move {
                let (mine, theirs) = UnixStream::pair().unwrap();
                let served = tokio::spawn(socket::conn(d, theirs));
                let mut mine = BufReader::new(mine);
                let line = String::from_utf8_lossy(ASK).replace("}\n", ",\"confirm\":true}\n");
                mine.write_all(line.as_bytes()).await.unwrap();
                let mut line = String::new();
                mine.read_line(&mut line).await.unwrap();
                mine.write_all(confirm).await.unwrap();
                drop(mine);
                served.await.unwrap();
                let r: Value = serde_json::from_str(&line).unwrap();
                r["body"]["messages"].as_array().unwrap().len()
            }
        };
        // Its tool stopped waiting while the attachments came.
        assert_eq!(ask(b"").await, 2);
        assert!(d.taking.lock().unwrap().untold.is_empty());
        assert_eq!(ask(b"given\n").await, 2);
        until(|| server.taken.lock().unwrap().len() == 2).await;
        assert_eq!(ask(b"given\n").await, 0);
    }

    #[tokio::test]
    async fn what_the_server_missed_the_arrival_of_is_not_given_twice() {
        let (d, server) = computer("twice", Server::default()).await;
        *server.loses.lock().unwrap() = Some("received");
        assert_eq!(take(&d).await.unwrap().0, [1, 2]);
        until(|| server.taken.lock().unwrap().len() == 2).await;
        // As if it had missed the request as well.
        server.taken.lock().unwrap().clear();
        *server.loses.lock().unwrap() = None;
        assert_eq!(take(&d).await, Ok((vec![], 0)));
        until(|| server.taken.lock().unwrap().len() == 2).await;
    }

    #[tokio::test]
    async fn what_was_just_shown_is_not_listed_as_waiting() {
        let (d, _server) = computer("listed", Server::default()).await;
        {
            let mut handed = d.dedupe.lock().unwrap();
            // To the person, whose terminal has an id of its own in the list,
            // and to a session.
            handed.add(1, Uuid::from_u128(1));
            handed.add(2, Uuid::from_u128(7));
        }
        let list = async |path: &str| {
            let (mine, theirs) = UnixStream::pair().unwrap();
            tokio::spawn(socket::conn(d.clone(), theirs));
            let mut mine = BufReader::new(mine);
            let ask = json!({ "op": "call", "method": "GET", "path": path });
            mine.write_all(format!("{ask}\n").as_bytes()).await.unwrap();
            let mut line = String::new();
            mine.read_line(&mut line).await.unwrap();
            let r: Value = serde_json::from_str(&line).unwrap();
            let items = r["body"]["items"].as_array().unwrap().clone();
            let one =
                |i: &Value| format!("{} {}", i["message"]["id"], i["state"].as_str().unwrap());
            items.iter().map(one).collect::<Vec<_>>()
        };
        assert_eq!(list("/v1/inbox").await, ["3 pending"]);
        assert_eq!(
            list("/v1/inbox?all=true").await,
            ["1 delivered", "2 delivered", "3 pending"]
        );
    }

    #[tokio::test]
    async fn two_that_ask_at_once_do_not_both_get_them() {
        let slow = Duration::from_millis(50);
        let (d, _server) = computer(
            "both",
            Server {
                slow,
                ..Server::default()
            },
        )
        .await;
        let (a, b) = tokio::join!(take(&d), take(&d));
        assert_eq!([a.unwrap().0, b.unwrap().0].concat(), [1, 2]);
    }

    #[tokio::test]
    async fn a_server_of_before_gives_them_as_it_did() {
        let old = Server {
            old: true,
            ..Server::default()
        };
        let (d, _server) = computer("old", old).await;
        assert_eq!(take(&d).await, Ok((vec![1, 2], 2)));
        assert_eq!(take(&d).await.unwrap().0, [0; 0]);
    }
}
