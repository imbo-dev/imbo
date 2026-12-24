//! The device WebSocket (API-023): hello, presence, deliveries, reconnects.

use std::time::Duration;

use futures::{SinkExt, StreamExt};
use imbo_proto::api::DeviceTool;
use imbo_proto::frames::{CLOSE_REPLACED, CLOSE_UNAUTHORIZED, ClientFrame, ServerFrame};
use imbo_proto::{ErrorCode, Problem};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

use super::D;
use super::sessions::Sessions;
use crate::net::{WsError, ws_connect};
use crate::paths::Credentials;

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
                backoff = 1;
                let since = tokio::time::Instant::now();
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
                    tokio::time::sleep(Duration::from_millis(500)).await;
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
pub(super) fn tools(d: &D) -> Vec<DeviceTool> {
    let connected = |tool| DeviceTool {
        tool,
        connected: true,
    };
    d.home.tools().into_iter().map(connected).collect()
}

/// Returns whether another connection of this computer took its place.
async fn session(
    d: &D,
    ws: crate::net::Ws,
    creds: &Credentials,
    reload: &mut watch::Receiver<()>,
) -> bool {
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ClientFrame>();
    let hello = d.told(Sessions::hello);
    let n = hello.len();
    let told = tools(d);
    let frame = ClientFrame::Hello {
        client_version: crate::VERSION.into(),
        api: Some(imbo_proto::API_CHANNELS),
        sessions: hello,
        spawn: super::spawn::offer(&d.home),
        wakes: super::spawn::wakes(&d.home),
        tools: Some(told.clone()),
        programs: super::jobs::places(&d.home).into_keys().collect(),
        jobs: d.jobs.lock().unwrap().ids(),
        asks: d.asks.lock().unwrap().ids(),
        spawning: d.spawns.lock().unwrap().ids(),
        drafts: Some(super::draft::offer(&d.home)),
        drafting: d.drafts.lock().unwrap().ids(),
    };
    if sink
        .send(Message::Text(
            serde_json::to_string(&frame).unwrap_or_default().into(),
        ))
        .await
        .is_err()
    {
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
    let now = tools(d);
    if now != told {
        d.send_frame(ClientFrame::Tools { tools: now });
    }

    let mut last_seen = tokio::time::Instant::now();
    let mut check = tokio::time::interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            out = rx.recv() => {
                let Some(f) = out else { break };
                let text = serde_json::to_string(&f).unwrap_or_default();
                if sink.send(Message::Text(text.into())).await.is_err() { break; }
            }
            msg = stream.next() => {
                let Some(Ok(msg)) = msg else {
                    warn!("connection lost");
                    break;
                };
                last_seen = tokio::time::Instant::now();
                match msg {
                    Message::Text(t) => match serde_json::from_str::<ServerFrame>(&t) {
                        Ok(f) => if !handle(d, f) { break; },
                        Err(e) => warn!(error = %e, "unknown frame"),
                    },
                    Message::Ping(p) => { let _ = sink.send(Message::Pong(p)).await; }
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
            _ = check.tick() => {
                if last_seen.elapsed() > Duration::from_secs(70) {
                    warn!("no traffic from the server for 70 s; reconnecting");
                    break;
                }
            }
            _ = reload.changed() => {
                info!("credentials changed; reconnecting");
                break;
            }
        }
    }
    false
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
        ServerFrame::JobStop { job_id } => super::jobs::stop(d, job_id),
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
    use super::*;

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
