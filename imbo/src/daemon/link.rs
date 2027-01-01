//! The device WebSocket (API-023): hello, presence, deliveries, reconnects.

use std::time::Duration;

use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use imbo_proto::api::DeviceTool;
use imbo_proto::frames::{CLOSE_REPLACED, CLOSE_UNAUTHORIZED, ClientFrame, ServerFrame};
use imbo_proto::{ErrorCode, Problem};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use super::D;
use super::sessions::Sessions;
use crate::net::{TOTAL_TIMEOUT, Ws, WsError, ws_connect};
use crate::paths::Credentials;

/// Nothing from the server for this long, and it is asked whether it is still
/// there. It says something every 10 s by itself, those before 2.0 every 25.
const QUIET: Duration = Duration::from_secs(20);
/// It has this long to say so: some lines take 10 s for an answer.
const ANSWER: Duration = Duration::from_secs(15);
/// A connection that held this long was a good one: the next is tried at once.
const HELD: Duration = Duration::from_secs(10);

/// Two computers with one sign-in, as after `~/.imbo` was copied to a new
/// one, push each other off the server. Each waits longer every time.
const CROWDED: &str =
    "another computer is using this one's sign-in; run `imbo login` on each to give it its own";
const CROWDED_MIN: Duration = Duration::from_secs(30);
const CROWDED_MAX: Duration = Duration::from_secs(600);

/// How long to stay away after being pushed off again, having `waited` the
/// time before and been connected for `held`. The other one stays away up to
/// [`CROWDED_MAX`], so only well past that is it gone.
fn crowded(waited: Duration, held: Duration) -> Duration {
    if held > CROWDED_MAX * 2 {
        CROWDED_MIN
    } else {
        (waited * 2).clamp(CROWDED_MIN, CROWDED_MAX)
    }
}

/// How long to wait after a connection that `held` this long, and the seconds
/// to wait after the next one.
fn again(held: Duration, backoff: u64) -> (Duration, u64) {
    if held >= HELD {
        return (Duration::from_millis(500), 1);
    }
    (Duration::from_secs(backoff), (backoff * 2).min(8))
}

pub async fn run(d: D) {
    let mut backoff = 1u64;
    let mut waited = Duration::ZERO;
    let mut reload = d.reload.subscribe();
    loop {
        // Before reading them, so a change from here on is not missed.
        reload.borrow_and_update();
        let Some(creds) = d.creds() else {
            {
                let mut l = d.link.lock().unwrap();
                l.connected = false;
                l.last_error = Some("not logged in".into());
            }
            let _ = reload.changed().await;
            continue;
        };
        let stopped = {
            let l = d.link.lock().unwrap();
            l.revoked || l.outdated.is_some()
        };
        if stopped {
            let _ = reload.changed().await;
            continue;
        }
        let connected = tokio::select! {
            r = ws_connect(&creds.server, &creds.token) => r,
            _ = reload.changed() => continue,
        };
        match connected {
            Err(WsError::Unauthorized) => {
                warn!("the server rejected this computer's token; run `imbo login`");
                d.link.lock().unwrap().connected = false;
                d.revoked(&creds.token);
                continue;
            }
            Err(WsError::Other(e)) => {
                {
                    let mut l = d.link.lock().unwrap();
                    l.connected = false;
                    l.last_error = Some(format!("cannot reach {}: {e}", creds.server));
                }
                warn!(server = %creds.server, error = %e, retry_in = backoff, "connect failed");
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                    _ = reload.changed() => {
                        backoff = 1;
                        continue;
                    }
                }
                backoff = (backoff * 2).min(60);
                continue;
            }
            Ok(ws) => {
                let since = Instant::now();
                let replaced = session(&d, ws, &creds, &mut reload).await;
                *d.out.lock().unwrap() = None;
                {
                    let mut l = d.link.lock().unwrap();
                    l.connected = false;
                    if replaced {
                        l.last_error = Some(CROWDED.into());
                    }
                }
                if !replaced {
                    let pause;
                    (pause, backoff) = again(since.elapsed(), backoff);
                    tokio::select! {
                        _ = tokio::time::sleep(pause) => {}
                        _ = reload.changed() => backoff = 1,
                    }
                    continue;
                }
                waited = crowded(waited, since.elapsed());
                warn!(retry_in = waited.as_secs(), "{CROWDED}");
                tokio::select! {
                    _ = tokio::time::sleep(waited) => {}
                    _ = reload.changed() => waited = Duration::ZERO,
                }
            }
        }
    }
}

/// The tools on this computer, for the server.
fn tools(d: &D) -> Vec<DeviceTool> {
    let connected = |tool| DeviceTool {
        tool,
        connected: true,
    };
    d.home.tools().into_iter().map(connected).collect()
}

/// The tools here, and what may be opened with them from elsewhere.
pub(super) fn offers(d: &D) -> ClientFrame {
    ClientFrame::Tools {
        tools: tools(d),
        spawn: Some(super::spawn::offer(&d.home)),
        wakes: super::spawn::wakes(&d.home),
        drafts: Some(super::draft::offer(&d.home)),
    }
}

/// Returns whether another connection of this computer took its place.
async fn session(d: &D, ws: Ws, creds: &Credentials, reload: &mut watch::Receiver<()>) -> bool {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ClientFrame>();
    let hello = d.told(Sessions::hello);
    let n = hello.len();
    let told = text(&offers(d));
    let frame = ClientFrame::Hello {
        client_version: crate::VERSION.into(),
        api: Some(imbo_proto::API_PROGRAMS),
        sessions: hello,
        spawn: super::spawn::offer(&d.home),
        wakes: super::spawn::wakes(&d.home),
        tools: Some(tools(d)),
        programs: super::jobs::places(&d.home).into_keys().collect(),
        jobs: super::jobs::ids(d),
        asks: d.asks.lock().unwrap().ids(),
        spawning: d.spawns.lock().unwrap().ids(),
        drafts: Some(super::draft::offer(&d.home)),
        drafting: d.drafts.lock().unwrap().ids(),
    };
    if !say(&mut sink, text(&frame)).await {
        return false;
    }
    *d.out.lock().unwrap() = Some(tx);
    {
        let mut l = d.link.lock().unwrap();
        l.connected = true;
        l.last_error = None;
    }
    info!(sessions = n, "connected");
    d.flush_presence();
    super::jobs::connected(d);
    super::asks::connected(d);
    super::spawn::connected(d);
    super::draft::connected(d);
    // Connected while the hello went out, before `out` was there to tell.
    let now = offers(d);
    if text(&now) != told {
        d.send_frame(now);
    }

    let mut heard = Instant::now();
    let mut asked = false;
    loop {
        let due = if asked { QUIET + ANSWER } else { QUIET };
        tokio::select! {
            out = rx.recv() => {
                let Some(f) = out else { break };
                if !say(&mut sink, text(&f)).await { break; }
            }
            msg = stream.next() => {
                let Some(Ok(msg)) = msg else {
                    warn!("connection lost");
                    break;
                };
                (heard, asked) = (Instant::now(), false);
                match msg {
                    Message::Text(t) => match serde_json::from_str::<ServerFrame>(&t) {
                        Ok(f) => if !handle(d, f) { break; },
                        Err(e) => warn!(error = %e, "unknown frame"),
                    },
                    Message::Ping(p) => { let _ = say(&mut sink, Message::Pong(p)).await; }
                    Message::Close(c) => {
                        let code: u16 = c.as_ref().map(|c| c.code.into()).unwrap_or(1000);
                        info!(code, "server closed the connection");
                        if code == CLOSE_UNAUTHORIZED {
                            d.revoked(&creds.token);
                        }
                        return code == CLOSE_REPLACED;
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(heard + due) => {
                if asked {
                    warn!(secs = due.as_secs(), "nothing from the server; reconnecting");
                    break;
                }
                asked = true;
                if !say(&mut sink, Message::Ping(Default::default())).await { break; }
            }
            _ = reload.changed() => {
                info!("credentials changed; reconnecting");
                break;
            }
        }
    }
    false
}

fn text(f: &ClientFrame) -> Message {
    Message::Text(serde_json::to_string(f).unwrap_or_default().into())
}

/// `false`: the connection takes nothing any more.
async fn say(sink: &mut SplitSink<Ws, Message>, m: Message) -> bool {
    let sent = tokio::time::timeout(TOTAL_TIMEOUT, sink.send(m)).await;
    matches!(sent, Ok(Ok(())))
}

/// Returns false when the connection should end.
fn handle(d: &D, f: ServerFrame) -> bool {
    match f {
        ServerFrame::Welcome {
            account,
            device_id,
            min_client_version,
        } => {
            info!(account = account.id, name = %account.name, %device_id, "welcome");
            d.known_as(&account);
            if crate::update::newer(&min_client_version, crate::VERSION) {
                // REQ-048: stop until the program is updated or signed in again.
                warn!(min = %min_client_version, "this server needs a newer imbo; run `imbo update`");
                let mut l = d.link.lock().unwrap();
                l.outdated = Some(min_client_version.clone());
                l.last_error = Some(format!(
                    "this server needs imbo {min_client_version} or newer; run `imbo update`"
                ));
                return false;
            }
        }
        ServerFrame::Deliver(delivery) => {
            info!(msg = delivery.message.id, tool = %delivery.tool, session = %delivery.session_id, "deliver");
            d.enqueue(delivery);
        }
        ServerFrame::Cancel {
            message_id,
            agent_id,
        } => {
            info!(msg = message_id, %agent_id, "cancel");
            d.canceled.lock().unwrap().insert((message_id, agent_id));
        }
        ServerFrame::Notice(n) => d.push_notice(n),
        ServerFrame::Wake {
            agent_id,
            tool,
            session_id,
        } => {
            info!(%agent_id, %tool, session = %session_id, "wake");
            d.wake(agent_id, tool, session_id);
        }
        ServerFrame::Spawn(order) => {
            info!(spawn_id = %order.spawn_id, tool = %order.tool, by = %order.by, "spawn");
            super::spawn::begin(d.clone(), order);
        }
        ServerFrame::SpawnStop { spawn_id } => super::spawn::stop(d, spawn_id),
        ServerFrame::Folders { call_id, look } => {
            let d = d.clone();
            tokio::spawn(async move {
                let look = if super::spawn::allowed(&d.home) {
                    super::folders::look(&d, look).await
                } else {
                    Err(Problem::new(ErrorCode::Forbidden, super::spawn::OFF))
                };
                let (found, error) = match look {
                    Ok(f) => (Some(f), None),
                    Err(e) => (None, Some(e)),
                };
                d.send_frame(ClientFrame::Folders {
                    call_id,
                    found,
                    error,
                });
            });
        }
        ServerFrame::End {
            call_id,
            tool,
            session_id,
        } => {
            let d = d.clone();
            tokio::spawn(async move {
                let how = super::end::end(&d, (tool, session_id)).await;
                d.flush_presence();
                d.send_frame(ClientFrame::Ended { call_id, how });
            });
        }
        ServerFrame::Models {
            call_id,
            tool,
            session_id,
            folder,
            project,
        } => {
            let d = d.clone();
            tokio::spawn(async move {
                let look = match session_id {
                    Some(s) => super::models::of_session(&d, (tool, s)).await,
                    None if super::spawn::allowed(&d.home) => {
                        super::models::of_new(&d, &tool, folder, project).await
                    }
                    None => Err(Problem::new(ErrorCode::Forbidden, super::spawn::OFF)),
                };
                let (found, error) = match look {
                    Ok(f) => (Some(f), None),
                    Err(e) => (None, Some(e)),
                };
                d.send_frame(ClientFrame::Offers {
                    call_id,
                    found,
                    error,
                });
            });
        }
        ServerFrame::SetModel {
            call_id,
            tool,
            session_id,
            pick,
        } => {
            let d = d.clone();
            tokio::spawn(async move {
                let how = super::models::set(&d, (tool, session_id), pick).await;
                d.send_frame(ClientFrame::ModelSet { call_id, how });
            });
        }
        ServerFrame::SetBypass {
            call_id,
            tool,
            session_id,
            on,
        } => {
            let how = super::controls::set_bypass(d, (tool, session_id), on);
            d.send_frame(ClientFrame::Did { call_id, how });
        }
        ServerFrame::Compact {
            call_id,
            tool,
            session_id,
        } => {
            let d = d.clone();
            tokio::spawn(async move {
                let how = super::controls::compact(&d, (tool, session_id)).await;
                d.send_frame(ClientFrame::Did { call_id, how });
            });
        }
        ServerFrame::Job(order) => {
            info!(job = %order.job_id, program = %order.program, access = %order.access, "job");
            super::jobs::begin(d.clone(), order);
        }
        ServerFrame::JobAnswer {
            job_id,
            n,
            about,
            allow,
            content,
        } => {
            info!(job = %job_id, n, allow, "job answer");
            super::jobs::answer(d, job_id, n, &about, allow, &content);
        }
        ServerFrame::JobStop { job_id, goes_on } => super::jobs::stop(d, job_id, goes_on),
        ServerFrame::AskAnswer {
            ask_id,
            allow,
            always,
        } => {
            info!(ask = %ask_id, allow, always, "ask answer");
            super::asks::answered(d, ask_id, allow, always);
        }
        ServerFrame::AskLeft { ask_id } => {
            info!(ask = %ask_id, "ask left here");
            super::asks::left(d, ask_id);
        }
        ServerFrame::Draft {
            draft_id,
            conversation,
            tool,
            session_id,
        } => {
            info!(%draft_id, conversation, %tool, session = %session_id, "draft");
            super::draft::begin(d, draft_id, conversation, tool, session_id);
        }
        ServerFrame::DraftStop { draft_id } => super::draft::stop(d, draft_id),
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::io::DuplexStream;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    use super::super::Daemon;
    use super::*;
    use crate::paths::Home;

    /// This computer's connection to a server that does as `server` says, for
    /// at most five minutes; how long it lasted.
    async fn lasts<F: Future>(
        name: &str,
        server: impl FnOnce(WebSocketStream<DuplexStream>) -> F,
    ) -> u64 {
        let dir = std::env::temp_dir().join(format!("imbo-link-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let d = Arc::new(Daemon::new(Home { dir }));
        let (mine, theirs) = tokio::io::duplex(1024 * 1024);
        let ws = Ws::from_raw_socket(Box::new(mine), Role::Client, None).await;
        let far = WebSocketStream::from_raw_socket(theirs, Role::Server, None).await;
        let creds = Credentials {
            server: String::new(),
            token: String::new(),
            device_id: String::new(),
            account_id: 1,
            name: String::new(),
            email: String::new(),
        };
        let mut reload = d.reload.subscribe();
        let since = Instant::now();
        let five = Duration::from_secs(300);
        tokio::select! {
            _ = tokio::time::timeout(five, session(&d, ws, &creds, &mut reload)) => {}
            _ = server(far) => {}
        }
        since.elapsed().as_secs()
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_that_died_unsaid_is_given_up_in_35_seconds() {
        let deaf = |far| async move {
            let _far: WebSocketStream<DuplexStream> = far;
            std::future::pending::<()>().await;
        };
        assert_eq!(lasts("deaf", deaf).await, 35);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_one_is_kept() {
        // It answers when asked, each time after 14 s.
        let slow = |mut far: WebSocketStream<DuplexStream>| async move {
            while let Some(Ok(m)) = far.next().await {
                if matches!(m, Message::Ping(_)) {
                    tokio::time::sleep(Duration::from_secs(14)).await;
                    far.send(Message::Text("{}".into())).await.unwrap();
                }
            }
        };
        assert_eq!(lasts("slow", slow).await, 300);
    }

    #[test]
    fn a_line_that_drops_every_few_seconds_is_tried_again_within_8() {
        let mut backoff = 1;
        let mut waits = |held| {
            let pause;
            (pause, backoff) = again(Duration::from_secs(held), backoff);
            pause.as_secs_f32()
        };
        assert_eq!([3; 6].map(&mut waits), [1.0, 2.0, 4.0, 8.0, 8.0, 8.0]);
        assert_eq!([12, 3, 3].map(waits), [0.5, 1.0, 2.0]);
    }

    /// Two computers taking turns: when each came on, in seconds.
    fn turns(hours: u64) -> Vec<u64> {
        let mut waited = [Duration::ZERO; 2];
        // The other one comes just after this one.
        let (mut on, mut since, mut back) = (0, 0, 0);
        let mut came = vec![0];
        while back < hours * 3600 {
            let held = Duration::from_secs(back - since);
            waited[on] = crowded(waited[on], held);
            (on, since) = (1 - on, back);
            came.push(since);
            // A second to connect.
            back = since + waited[1 - on].as_secs() + 1;
        }
        came
    }

    #[test]
    fn two_with_one_sign_in_push_each_other_off_less_and_less() {
        let came = turns(24);
        assert_eq!(came[..6], [0, 0, 31, 62, 123, 184]);
        // Never back to short waits, however long it goes on.
        let last = came.windows(2).skip(12).map(|w| w[1] - w[0]);
        assert_eq!(last.clone().min(), Some(601), "{came:?}");
        assert!(came.len() < 160, "{}", came.len());
    }

    #[test]
    fn once_the_other_is_long_gone_it_starts_over() {
        let hour = Duration::from_secs(3600);
        assert_eq!(crowded(CROWDED_MAX, hour), CROWDED_MIN);
        assert_eq!(crowded(CROWDED_MIN, CROWDED_MAX), CROWDED_MIN * 2);
    }
}
