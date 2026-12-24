//! What was sent and got no clear answer. When the same comes again from the
//! same sender, it goes out as the same message: the server knows it by its
//! `client_msg_id`, so it can't arrive twice (API-LOCAL-002).

use std::time::Duration;

use imbo_proto::local::{LocalRequest, LocalResponse};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::net;

const REMEMBER: Duration = Duration::from_secs(10 * 60);
/// Not part of what is sent: found or read anew each time.
const ASIDE: [&str; 3] = ["client_msg_id", "mentions", "seen"];

#[derive(Default)]
pub struct Sends(Vec<Sent>);

struct Sent {
    id: String,
    what: Value,
    /// Since when its sender can't tell whether it arrived; `None` while the
    /// sender waits for the answer.
    unsure: Option<Instant>,
}

/// One send, until its sender has the answer.
pub struct Sending {
    id: String,
    again: bool,
}

impl Sends {
    /// `req` on its way, as the same message as before when it is one that
    /// may have arrived. `None` when it isn't a message.
    pub fn start(&mut self, req: &mut LocalRequest) -> Option<Sending> {
        let LocalRequest::Call {
            path,
            actor,
            body: Some(Value::Object(body)),
            ..
        } = req
        else {
            return None;
        };
        let id = body.get("client_msg_id")?.as_str()?.to_string();
        let said = body.iter().filter(|(k, _)| !ASIDE.contains(&k.as_str()));
        let said: serde_json::Map<_, _> = said.map(|(k, v)| (k.clone(), v.clone())).collect();
        let what = json!([path, actor, said]);
        self.0
            .retain(|s| s.unsure.is_none_or(|t| t.elapsed() < REMEMBER));
        let before = self.0.iter().find(|s| s.unsure.is_some() && s.what == what);
        if let Some(s) = before {
            body.insert("client_msg_id".into(), json!(s.id));
            return Some(Sending {
                id: s.id.clone(),
                again: true,
            });
        }
        self.0.push(Sent {
            id: id.clone(),
            what,
            unsure: None,
        });
        Some(Sending { id, again: false })
    }

    /// Its sender didn't wait for the answer.
    pub fn left(&mut self, s: &Sending) {
        if let Some(s) = self.0.iter_mut().find(|x| x.id == s.id) {
            s.unsure = Some(Instant::now());
        }
    }

    /// `told`: its sender has the answer.
    pub fn done(&mut self, s: &Sending, res: &LocalResponse, told: bool) {
        let maybe = match &res.problem {
            // One that may have arrived before still may.
            Some(p) => s.again || net::maybe_done(p),
            None => !told,
        };
        if maybe {
            self.left(s);
        } else {
            self.0.retain(|x| x.id != s.id);
        }
    }
}

impl Sending {
    /// The server says that it had this message. Only news to its sender when
    /// this is the second time that it was sent, not when the daemon asked
    /// twice.
    pub fn tell(&self, res: &mut LocalResponse) {
        if !self.again
            && let Some(b) = res.body.as_object_mut()
        {
            b.remove("repeated");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    use super::super::{D, Daemon, socket};
    use super::*;
    use crate::net::fake;
    use crate::paths::{Credentials, Home};

    /// The messages that got to the server, by `client_msg_id`, and how it
    /// answers.
    #[derive(Default)]
    struct Server {
        got: Vec<String>,
        status: u16,
    }

    async fn computer(name: &str, wait: Duration) -> (D, Arc<Mutex<Server>>) {
        let server = Arc::new(Mutex::new(Server {
            status: 201,
            ..Server::default()
        }));
        let s = server.clone();
        let at = fake::server(wait, move |body| {
            let mut s = s.lock().unwrap();
            let id = body["client_msg_id"].as_str().unwrap().to_string();
            let repeated = s.got.contains(&id);
            if !repeated {
                s.got.push(id);
            }
            match s.status {
                201 => (201, json!({ "message_id": 1, "repeated": repeated })),
                other => (other, Value::Null),
            }
        })
        .await;
        let dir = std::env::temp_dir().join(format!("imbo-sends-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let d = Arc::new(Daemon::new(Home { dir }));
        *d.creds.write().unwrap() = Some(Credentials {
            server: at,
            token: "t".into(),
            device_id: uuid::Uuid::nil().to_string(),
            account_id: 1,
            name: "alice".into(),
            email: String::new(),
        });
        (d, server)
    }

    fn line(from: Option<&str>, body: &str) -> String {
        let id = uuid::Uuid::now_v7().to_string();
        let req = LocalRequest::Call {
            method: "POST".into(),
            path: "/v1/messages".into(),
            body: Some(json!({ "to": "bob", "body": body, "client_msg_id": id })),
            actor: from.map(str::to_string),
            picture: None,
            confirm: false,
        };
        serde_json::to_string(&req).unwrap() + "\n"
    }

    async fn send(d: &D, from: Option<&str>, body: &str) -> Value {
        let (mine, theirs) = UnixStream::pair().unwrap();
        tokio::spawn(socket::conn(d.clone(), theirs));
        let mut mine = BufReader::new(mine);
        mine.write_all(line(from, body).as_bytes()).await.unwrap();
        let mut answer = String::new();
        mine.read_line(&mut answer).await.unwrap();
        serde_json::from_str(&answer).unwrap()
    }

    #[tokio::test]
    async fn one_with_no_clear_answer_goes_out_again_as_the_same() {
        let (d, server) = computer("same", Duration::ZERO).await;
        let count = || server.lock().unwrap().got.len();
        // It arrived, and something on the way says it didn't.
        server.lock().unwrap().status = 502;
        let r = send(&d, None, "hi").await;
        assert_eq!((r["ok"].as_bool(), count()), (Some(false), 1), "{r}");
        server.lock().unwrap().status = 201;
        // Another message, and another sender, aren't the same.
        send(&d, None, "hi!").await;
        send(&d, Some("claude-code:s"), "hi").await;
        assert_eq!(count(), 3);
        let r = send(&d, None, "hi").await;
        assert_eq!((r["body"]["repeated"].as_bool(), count()), (Some(true), 3));
        // Now it is known to have arrived: the same words are a new message.
        let r = send(&d, None, "hi").await;
        assert_eq!((r["body"]["repeated"].as_bool(), count()), (None, 4));
    }

    #[tokio::test]
    async fn a_second_try_of_the_daemon_is_nothing_to_tell() {
        let mut res = LocalResponse::ok(201, json!({ "repeated": true }), None);
        let (id, again) = (String::new(), false);
        Sending { id, again }.tell(&mut res);
        assert_eq!(res.body, json!({}));
    }

    #[tokio::test]
    async fn one_whose_sender_left_is_the_same_when_sent_again() {
        let (d, server) = computer("left", Duration::from_millis(300)).await;
        let (mut mine, theirs) = UnixStream::pair().unwrap();
        let first = tokio::spawn(socket::conn(d.clone(), theirs));
        mine.write_all(line(None, "hi").as_bytes()).await.unwrap();
        let until = async |left: bool| {
            while !(d.sends.lock().unwrap().0.iter()).any(|s| s.unsure.is_some() == left) {
                tokio::task::yield_now().await;
            }
        };
        until(false).await;
        drop(mine);
        until(true).await;
        // While the first is still on its way, and after it.
        send(&d, None, "hi").await;
        first.await.unwrap();
        assert_eq!(server.lock().unwrap().got.len(), 1);
        // Two that wait for their answers side by side are two messages.
        tokio::join!(send(&d, None, "ho"), send(&d, None, "ho"));
        assert_eq!(server.lock().unwrap().got.len(), 3);
    }

    #[test]
    fn it_is_remembered_for_ten_minutes() {
        let mut sends = Sends::default();
        let mut start = |ago: Option<Duration>| {
            let mut req = serde_json::from_str(&line(None, "hi")).unwrap();
            let s = sends.start(&mut req).unwrap();
            if let Some(ago) = ago {
                sends.left(&s);
                sends.0[0].unsure = Instant::now().checked_sub(ago);
            }
            s.again
        };
        assert!(!start(Some(REMEMBER - Duration::from_secs(5))));
        assert!(start(Some(REMEMBER)));
        assert!(!start(None));
    }
}
