//! Client side of the daemon socket, used by terminal commands, the MCP
//! process and the hook. Starts the daemon when it isn't running.

use std::sync::{Mutex, Once};
use std::time::Duration;

use imbo_proto::api::{MessageView, PullResponse};
use imbo_proto::local::{AskReply, LocalRequest, LocalResponse, WaitReply};
use imbo_proto::socket::{self, Stream};
use imbo_proto::{ErrorCode, Problem};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;

use crate::adapters::Unsure;
use crate::net;
use crate::paths::Home;
use crate::ui;

pub struct Local {
    pub home: Home,
    /// When whoever asks through this stops waiting.
    until: Mutex<Option<Instant>>,
}

/// After this long a terminal says that the command still waits, once.
const STILL: Duration = Duration::from_secs(5);
static SAID: Once = Once::new();

/// Messages that were unread.
pub struct Taken {
    pub messages: Vec<MessageView>,
    pub unread: Option<u32>,
    by: Stream,
}

impl Taken {
    /// They were given to whoever reads them. Otherwise the server keeps them
    /// for the next time.
    pub async fn given(mut self) {
        let _ = self.by.write_all(b"given\n").await;
    }
}

/// How long the daemon may take: a server request at its slowest, and what
/// comes before it.
const REPLY: Duration = net::TOTAL_TIMEOUT.saturating_add(Duration::from_secs(15));

/// How a listener ended (API-LOCAL-010).
pub enum Heard {
    /// Messages, handed to `show` and confirmed.
    Messages,
    /// Another listener already waits for this session.
    Already,
    /// Replaced, withdrawn, or the tool went away: nothing to show.
    Nothing,
}

/// Acting session from the environment (ADR-008): a terminal command run
/// inside an agent session acts as that session. `Err` when an agent runs
/// it and Imbo can't tell which session that is: the command must not act
/// as the person (RULE-005).
pub fn env_actor() -> Result<Option<String>, Problem> {
    crate::adapters::terminal_actor().map_err(|why| {
        let text = match why {
            Unsure::Session(tool) => format!(
                "This command runs inside a {tool} session, but Imbo can't tell which one. Use Imbo's tools in that session instead."
            ),
            Unsure::Tool { name, mark } => format!(
                "The agent of {name} runs this command ({mark}), and Imbo doesn't work with that tool, so it won't act as you. To do this yourself, run it in your own terminal."
            ),
        };
        Problem::new(ErrorCode::InvalidRequest, text)
    })
}

impl Local {
    pub fn new() -> Self {
        Self {
            home: Home::resolve(),
            until: Mutex::default(),
        }
    }

    /// For an asker that waits until `t`, however many requests it takes.
    pub fn until(t: Instant) -> Self {
        Self {
            until: Mutex::new(Some(t)),
            ..Self::new()
        }
    }

    /// `spent` doesn't count for the asker.
    pub fn put_off(&self, spent: Duration) {
        if let Some(t) = &mut *self.until.lock().unwrap() {
            *t += spent;
        }
    }

    /// `None` while no daemon is running.
    pub async fn connect(&self) -> Option<Stream> {
        tokio::time::timeout(
            Duration::from_millis(500),
            socket::connect(self.home.socket()),
        )
        .await
        .ok()?
        .ok()
    }

    /// Connect, starting the daemon first if needed (waits up to `wait`).
    pub async fn connect_or_start(&self, wait: Duration) -> Result<Stream, Problem> {
        if let Some(s) = self.connect().await {
            return Ok(s);
        }
        // After its App was deleted, and not signed in, as after `imbo
        // uninstall`: the tool processes of sessions still open must not
        // bring the daemon back.
        if self.home.left_path().exists() {
            return Err(Problem::new(
                ErrorCode::DaemonUnavailable,
                "Imbo stopped on this computer because its App was deleted. Open the App again, or run `imbo setup` in a terminal.",
            ));
        }
        if self.home.credentials().is_none() {
            return Err(Problem::new(
                ErrorCode::DaemonUnavailable,
                "Imbo isn't set up on this computer. Run `imbo setup` in a terminal.",
            ));
        }
        crate::service::start_daemon(&self.home);
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Some(s) = self.connect().await {
                return Ok(s);
            }
        }
        Err(Problem::new(
            ErrorCode::DaemonUnavailable,
            "The Imbo background daemon is not running and could not be started. Run `imbo status`.",
        ))
    }

    pub async fn send(&self, req: &LocalRequest) -> Result<LocalResponse, Problem> {
        self.send_with(req, Duration::from_millis(1500)).await
    }

    pub async fn send_with(
        &self,
        req: &LocalRequest,
        wait: Duration,
    ) -> Result<LocalResponse, Problem> {
        self.exchange(req, wait, REPLY).await
    }

    /// For uploads and downloads (API-LOCAL-008, 009): the daemon gives up
    /// on a stalled transfer itself, so only a hung daemon hits this limit.
    pub async fn send_slow(&self, req: &LocalRequest) -> Result<LocalResponse, Problem> {
        self.exchange(req, Duration::from_millis(1500), Duration::from_secs(3600))
            .await
    }

    async fn exchange(
        &self,
        req: &LocalRequest,
        wait: Duration,
        reply_within: Duration,
    ) -> Result<LocalResponse, Problem> {
        let (res, _) = self.exchange_on(req, wait, reply_within).await?;
        Ok(res)
    }

    /// The daemon's answer, and the connection it came on.
    async fn exchange_on(
        &self,
        req: &LocalRequest,
        wait: Duration,
        reply_within: Duration,
    ) -> Result<(LocalResponse, Stream), Problem> {
        let mut stream = self.connect_or_start(wait).await?;
        let mut line = serde_json::to_vec(req).unwrap_or_default();
        line.push(b'\n');
        let lost = || {
            Problem::new(
                ErrorCode::DaemonUnavailable,
                "Lost the connection to the Imbo daemon.",
            )
        };
        stream.write_all(&line).await.map_err(|_| lost())?;
        let mut reader = BufReader::new(stream);
        let mut buf = String::new();
        let since = Instant::now();
        match tokio::time::timeout(reply_within, reader.read_line(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => {
                let res = serde_json::from_str(&buf).map_err(|_| lost())?;
                Ok((res, reader.into_inner()))
            }
            Ok(_) => Err(lost()),
            Err(_) => Err(self.late(req, since.elapsed())),
        }
    }

    /// The daemon still waits for the server, and whoever asks can't any more.
    fn late(&self, req: &LocalRequest, waited: Duration) -> Problem {
        let creds = self.home.credentials();
        let p = net::slow(&creds.map(|c| c.server).unwrap_or_default(), waited);
        match req {
            LocalRequest::Call {
                method, path, body, ..
            } => net::unsure(p, net::twice(method, path, body.as_ref())),
            _ => p,
        }
    }

    /// API-LOCAL-010: wait for the session's next messages, give them to
    /// `show`, then confirm; `show` returns `false` when it didn't print
    /// them, and nothing is confirmed. Registers again when the daemon
    /// restarts, and ends quietly once the tool process `pid` is gone.
    pub async fn listen(
        &self,
        tool: &str,
        session_id: &str,
        pid: Option<u32>,
        show: impl FnOnce(&str) -> bool,
    ) -> Result<Heard, Problem> {
        let req = LocalRequest::Wait {
            tool: tool.into(),
            session_id: session_id.into(),
            pid,
        };
        let mut line = serde_json::to_vec(&req).unwrap_or_default();
        line.push(b'\n');
        let gone = || pid.is_some_and(|p| !crate::procs::alive(p));
        loop {
            if gone() {
                return Ok(Heard::Nothing);
            }
            let (r, mut w) = self
                .connect_or_start(Duration::from_millis(1500))
                .await?
                .into_split();
            let mut buf = String::new();
            let got = w.write_all(&line).await.is_ok() && {
                let mut reader = BufReader::new(r);
                let read = reader.read_line(&mut buf);
                tokio::pin!(read);
                loop {
                    tokio::select! {
                        n = &mut read => break matches!(n, Ok(n) if n > 0),
                        _ = tokio::time::sleep(Duration::from_secs(2)) => if gone() {
                            return Ok(Heard::Nothing);
                        },
                    }
                }
            };
            if !got {
                // The daemon stopped, as in an upgrade: register again.
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let v: Value = serde_json::from_str(&buf).unwrap_or_default();
            if v.get("ok") == Some(&Value::Bool(false)) {
                let problem = serde_json::from_value::<LocalResponse>(v)
                    .ok()
                    .and_then(|r| r.problem);
                return Err(problem.unwrap_or_else(|| {
                    Problem::new(ErrorCode::Unavailable, "Unknown error from the daemon.")
                }));
            }
            let reply: WaitReply = serde_json::from_value(v).unwrap_or_default();
            if reply.already {
                return Ok(Heard::Already);
            }
            let Some(text) = reply.text else {
                return Ok(Heard::Nothing);
            };
            if !show(&text) {
                return Ok(Heard::Nothing);
            }
            let _ = w.write_all(b"printed\n").await;
            return Ok(Heard::Messages);
        }
    }

    /// FLOW-ASK: wait for the answer to `ask`; `None` leaves it to the
    /// tool's own prompt. `session` registers who asks: a daemon that just
    /// restarted may not know it yet.
    pub async fn ask(&self, session: &LocalRequest, ask: &LocalRequest) -> Option<bool> {
        /// The daemon is back from a restart within this time.
        const BACK_WITHIN: Duration = Duration::from_secs(60);
        let mut both = serde_json::to_vec(session).unwrap_or_default();
        both.push(b'\n');
        both.extend(serde_json::to_vec(ask).unwrap_or_default());
        both.push(b'\n');
        let mut stream = self
            .connect_or_start(Duration::from_millis(1500))
            .await
            .ok()?;
        loop {
            if stream.write_all(&both).await.is_ok() {
                let mut lines = BufReader::new(&mut stream).lines();
                if let Ok(Some(_registered)) = lines.next_line().await
                    && let Ok(Some(answer)) = lines.next_line().await
                {
                    return serde_json::from_str::<AskReply>(&answer).ok()?.allow;
                }
            }
            let deadline = Instant::now() + BACK_WITHIN;
            stream = loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if let Some(s) = self.connect().await {
                    break s;
                }
                if Instant::now() > deadline {
                    return None;
                }
            };
        }
    }

    /// API-LOCAL-002. `Ok` carries the body and the actor's unread count.
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        actor: Option<String>,
    ) -> Result<(Value, Option<u32>), Problem> {
        let req = LocalRequest::Call {
            method: method.into(),
            path: path.into(),
            body,
            actor,
            picture: None,
            confirm: false,
        };
        let (res, _) = self.within(&req).await?;
        Ok((res.body, res.unread))
    }

    /// The same for the messages that wait unread for `actor`: they stay so
    /// until `Taken::given`.
    pub async fn take(&self, actor: Option<String>) -> Result<Taken, Problem> {
        let req = LocalRequest::Call {
            method: "POST".into(),
            path: "/v1/inbox/pull".into(),
            body: None,
            actor,
            picture: None,
            confirm: true,
        };
        let (res, by) = self.within(&req).await?;
        let r: PullResponse =
            serde_json::from_value(res.body).map_err(|_| crate::mcp::bad_reply())?;
        Ok(Taken {
            messages: r.messages,
            unread: res.unread,
            by,
        })
    }

    async fn within(&self, req: &LocalRequest) -> Result<(LocalResponse, Stream), Problem> {
        let until = *self.until.lock().unwrap();
        let left = until.map_or(REPLY, |t| t.saturating_duration_since(Instant::now()));
        let ask = self.exchange_on(req, Duration::from_millis(1500), left.min(REPLY));
        tokio::pin!(ask);
        let (res, by) = tokio::select! {
            r = &mut ask => r,
            () = tokio::time::sleep(STILL) => {
                SAID.call_once(|| {
                    if console::Term::stderr().is_term() {
                        eprintln!("{}", ui::dim("The server is slow to answer; still waiting…"));
                    }
                });
                ask.await
            }
        }?;
        if res.ok {
            Ok((res, by))
        } else {
            Err(res.problem.unwrap_or_else(|| {
                Problem::new(ErrorCode::Unavailable, "Unknown error from the daemon.")
            }))
        }
    }

    /// API-LOCAL-002 with a picture file as the body (API-056).
    pub async fn call_picture(
        &self,
        method: &str,
        path: &str,
        picture: String,
        actor: Option<String>,
    ) -> Result<Value, Problem> {
        let copy = crate::files::staged(&self.home, &picture)?;
        let req = LocalRequest::Call {
            method: method.into(),
            path: path.into(),
            body: None,
            actor,
            picture: Some(copy.clone()),
            confirm: false,
        };
        self.read_by_daemon(&req, &picture, &copy).await
    }

    /// API-LOCAL-008: upload the file `path`.
    pub async fn upload(&self, path: &str) -> Result<Value, Problem> {
        let copy = crate::files::staged(&self.home, path)?;
        let req = LocalRequest::UploadFile { path: copy.clone() };
        self.read_by_daemon(&req, path, &copy).await
    }

    /// A request for which the daemon reads `copy`, the copy of `path` made
    /// for it, and removes it when done. A failure names `path`.
    async fn read_by_daemon(
        &self,
        req: &LocalRequest,
        path: &str,
        copy: &str,
    ) -> Result<Value, Problem> {
        self.files_op(req).await.map_err(|mut p| {
            // The daemon may never have got the request.
            crate::files::unstage(&self.home, copy);
            p.detail = p.detail.replace(copy, path);
            p
        })
    }

    /// API-LOCAL-008 / 009 with the problem unwrapped.
    pub async fn files_op(&self, req: &LocalRequest) -> Result<Value, Problem> {
        let res = self.send_slow(req).await?;
        if res.ok {
            Ok(res.body)
        } else {
            Err(res.problem.unwrap_or_else(|| {
                Problem::new(ErrorCode::Unavailable, "Unknown error from the daemon.")
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn whoever_asks_hears_before_it_gives_up() {
        let dir = std::env::temp_dir().join(format!("imbo-late-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let home = Home { dir };
        // Its server never answers.
        let mut daemon = socket::bind(&home.socket()).unwrap();
        tokio::spawn(async move {
            let mut callers = vec![];
            while let Ok(s) = daemon.accept().await {
                callers.push(s);
            }
        });
        let mut local = Local::until(Instant::now() + Duration::from_secs(20));
        local.home = home;
        let since = Instant::now();
        let send = json!({ "to": "bob", "body": "hi", "client_msg_id": "a" });
        let p = local.call("POST", "/v1/messages", Some(send), None).await;
        let p = p.unwrap_err();
        assert!(
            net::maybe_done(&p) && p.detail.contains("exactly the same"),
            "{p:?}"
        );
        // The time is up for all of the call's requests together, but for
        // what doesn't count.
        let p = local
            .call("GET", "/v1/groups", None, None)
            .await
            .unwrap_err();
        assert!(!net::maybe_done(&p), "{p:?}");
        assert_eq!(since.elapsed().as_secs(), 20);
        local.put_off(Duration::from_secs(5));
        local
            .call("GET", "/v1/groups", None, None)
            .await
            .unwrap_err();
        assert_eq!(since.elapsed().as_secs(), 25);
        std::fs::remove_dir_all(&local.home.dir).unwrap();
    }
}
