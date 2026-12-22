//! FLOW-ASK on the computer: a tool asks before it runs a command or
//! changes files, and its owner may answer from the App, the web or the
//! desktop App. The tool's own prompt is there the whole time, or comes
//! back when someone sits down at the computer, so no session gets stuck
//! here.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use imbo_proto::api::AskContent;
use imbo_proto::frames::ClientFrame;
use imbo_proto::local::{AskReply, LocalResponse};
use imbo_proto::{ErrorCode, Problem};
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tracing::info;
use uuid::Uuid;

use super::D;
use super::sessions::Key;
use crate::adapters::{self, Adapter, Doing};
use crate::paths::{Home, write_private};
use crate::person;

const LOOK: Duration = Duration::from_millis(250);
/// A tool that hasn't shown its prompt after this many looks waits for the
/// hook first.
const HIDDEN_AFTER: u32 = 12;
/// How many looks between two at whether someone is at the computer.
const PERSON_EVERY: u32 = 8;
/// Ones that ended, told again after a reconnect in case the server missed
/// it.
const KEEP_ENDED: usize = 50;

/// `LocalRequest::Ask`.
pub struct Asked {
    pub id: Uuid,
    pub tool: String,
    pub session_id: String,
    pub name: String,
    pub input: Value,
    pub helper: bool,
    pub transcript: Option<PathBuf>,
}

#[derive(Default)]
pub struct Asks {
    open: HashMap<Uuid, Open>,
    ended: VecDeque<(Uuid, ClientFrame)>,
}

struct Open {
    key: Key,
    helper: bool,
    folder: Option<PathBuf>,
    frame: ClientFrame,
    tx: mpsc::UnboundedSender<Said>,
}

enum Said {
    /// From the App or the web.
    Afar(bool),
    /// In the desktop App.
    Here(bool),
    /// The session asks the next thing already.
    Past,
}

enum End {
    Afar(bool),
    Here(bool),
    /// Its prompt went away.
    Terminal,
    /// The tool ended the hook.
    Left,
    /// Back to the tool's own prompt, or the session closed.
    Nobody,
    SignedOut,
}

impl Asks {
    /// For `hello`.
    pub fn ids(&self) -> Vec<Uuid> {
        let ended = self.ended.iter().map(|(id, _)| *id);
        self.open.keys().copied().chain(ended).collect()
    }

    /// Another account, or none, is signed in here now.
    pub fn drop_all(&mut self) {
        self.open.clear();
        self.ended.clear();
    }

    fn tell(&self, id: &Uuid, said: Said) -> bool {
        self.open.get(id).is_some_and(|o| o.tx.send(said).is_ok())
    }
}

/// Everything the server may have missed.
pub fn connected(d: &D) {
    let asks = d.asks.lock().unwrap();
    let open = asks.open.values().map(|o| &o.frame);
    for f in open.chain(asks.ended.iter().map(|(_, f)| f)) {
        d.send_frame(f.clone());
    }
}

pub fn answered(d: &D, id: Uuid, allow: bool) {
    d.asks.lock().unwrap().tell(&id, Said::Afar(allow));
}

/// `LocalRequest::AnswerAsk`.
pub fn answer_here(d: &D, id: Uuid, allow: bool, always: bool) -> LocalResponse {
    let folder = {
        let asks = d.asks.lock().unwrap();
        if !asks.tell(&id, Said::Here(allow)) {
            return LocalResponse::err(Problem::new(
                ErrorCode::RequestClosed,
                "This was already answered, or the session no longer waits for it.",
            ));
        }
        asks.open.get(&id).and_then(|o| o.folder.clone())
    };
    match folder.filter(|_| allow && always) {
        Some(f) => {
            info!(folder = %f.display(), "sessions here no longer ask first");
            change_free(&d.home, |all| {
                all.insert(f);
            })
        }
        None => done(),
    }
}

/// `LocalRequest::AskAgain`.
pub fn ask_again(d: &D, folder: &Path) -> LocalResponse {
    change_free(&d.home, |all| {
        all.remove(folder);
    })
}

fn done() -> LocalResponse {
    LocalResponse::ok(200, Value::Null, None)
}

/// Folders whose sessions no longer ask first. Kept on this computer only.
pub fn free(home: &Home) -> BTreeSet<PathBuf> {
    std::fs::read(home.free_folders_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn change_free(home: &Home, f: impl FnOnce(&mut BTreeSet<PathBuf>)) -> LocalResponse {
    let mut all = free(home);
    f(&mut all);
    let text = serde_json::to_vec_pretty(&all).unwrap_or_default();
    match write_private(&home.free_folders_path(), &text) {
        Ok(()) => done(),
        Err(e) => LocalResponse::err(Problem::new(
            ErrorCode::Unavailable,
            format!("This couldn't be saved on this computer: {e:#}"),
        )),
    }
}

pub async fn serve(
    d: &D,
    ask: Asked,
    mut lines: Lines<BufReader<OwnedReadHalf>>,
    mut w: OwnedWriteHalf,
) {
    let (a, key, mut rx) = match take(d, &ask) {
        Ok(held) => held,
        Err(allow) => {
            reply(&mut w, allow).await;
            return;
        }
    };
    let end = wait(d, a, &key, &ask, &mut rx, &mut lines).await;
    d.asks.lock().unwrap().open.remove(&ask.id);
    let over = |allow: Option<bool>, by: &str| ClientFrame::AskOver {
        ask_id: ask.id,
        allow,
        by: by.into(),
    };
    let refused = || {
        let t = ask.transcript.as_deref();
        t.is_some_and(|t| a.refused(t, &ask.name, &ask.input))
    };
    let frame = match end {
        End::Afar(allow) if reply(&mut w, Some(allow)).await => {
            ClientFrame::AskHeard { ask_id: ask.id }
        }
        End::Here(allow) if reply(&mut w, Some(allow)).await => over(Some(allow), "desktop"),
        End::Terminal => {
            reply(&mut w, None).await;
            // The tool writes a no down a moment later.
            tokio::time::sleep(Duration::from_millis(300)).await;
            over(Some(!refused()), "terminal")
        }
        End::Afar(_) | End::Here(_) | End::Left => {
            tokio::time::sleep(Duration::from_millis(500)).await;
            over(refused().then_some(false), "terminal")
        }
        End::Nobody => {
            reply(&mut w, None).await;
            over(None, "terminal")
        }
        End::SignedOut => {
            reply(&mut w, None).await;
            return;
        }
    };
    info!(ask = %ask.id, session = %key.1, end = %serde_json::to_string(&frame).unwrap_or_default(), "ask over");
    let mut asks = d.asks.lock().unwrap();
    d.send_frame(frame.clone());
    asks.ended.push_front((ask.id, frame));
    asks.ended.truncate(KEEP_ENDED);
}

async fn reply(w: &mut OwnedWriteHalf, allow: Option<bool>) -> bool {
    let mut line = serde_json::to_vec(&AskReply { allow }).unwrap_or_default();
    line.push(b'\n');
    w.write_all(&line).await.is_ok()
}

type Held = (&'static dyn Adapter, Key, mpsc::UnboundedReceiver<Said>);

/// Keep the ask and tell the server; `Err` is an answer for right now.
fn take(d: &D, ask: &Asked) -> Result<Held, Option<bool>> {
    let a = adapters::get(&ask.tool).ok_or(None)?;
    let signed_in = d.creds().is_some() && {
        let l = d.link.lock().unwrap();
        !l.revoked && l.outdated.is_none()
    };
    if !signed_in {
        return Err(None);
    }
    let session = a.current_id(&ask.session_id);
    let key = (
        ask.tool.clone(),
        session.unwrap_or_else(|| ask.session_id.clone()),
    );
    let folder = {
        let mut s = d.sessions.lock().unwrap();
        if !s.adopt(&key.0, &key.1) {
            return Err(None);
        }
        s.get(&key)
            .and_then(|e| e.folder())
            .and_then(adapters::openable)
    };
    let (about, content) = a
        .asked(&ask.name, &ask.input, folder.as_deref())
        .ok_or(None)?;
    if folder.as_ref().is_some_and(|f| free(&d.home).contains(f)) && stays_inside(&content) {
        info!(ask = %ask.id, session = %key.1, about, "allowed: this folder no longer asks");
        return Err(Some(true));
    }
    if ask.helper && person::is_here() {
        return Err(None);
    }
    d.flush_presence();
    let frame = ClientFrame::Ask {
        ask_id: ask.id,
        tool: key.0.clone(),
        session_id: key.1.clone(),
        about: about.into(),
        content: serde_json::to_value(&content).unwrap_or_default(),
    };
    info!(ask = %ask.id, session = %key.1, about, helper = ask.helper, "ask");
    let (tx, rx) = mpsc::unbounded_channel();
    let mut asks = d.asks.lock().unwrap();
    if !ask.helper {
        // A session shows one prompt at a time.
        for o in asks.open.values().filter(|o| !o.helper && o.key == key) {
            let _ = o.tx.send(Said::Past);
        }
    }
    d.send_frame(frame.clone());
    asks.open.insert(
        ask.id,
        Open {
            key: key.clone(),
            helper: ask.helper,
            folder,
            frame,
            tx,
        },
    );
    Ok((a, key, rx))
}

/// Files elsewhere are asked about even when this folder no longer is.
fn stays_inside(c: &AskContent) -> bool {
    !c.files.iter().any(|f| f.path.starts_with(['/', '~']))
}

async fn wait(
    d: &D,
    a: &'static dyn Adapter,
    key: &Key,
    ask: &Asked,
    rx: &mut mpsc::UnboundedReceiver<Said>,
    lines: &mut Lines<BufReader<OwnedReadHalf>>,
) -> End {
    let mut look = tokio::time::interval(LOOK);
    let (mut shown, mut looks) = (false, 0u32);
    loop {
        tokio::select! {
            said = rx.recv() => return match said {
                Some(Said::Afar(allow)) => End::Afar(allow),
                Some(Said::Here(allow)) => End::Here(allow),
                Some(Said::Past) => End::Terminal,
                None => End::SignedOut,
            },
            _ = lines.next_line() => return End::Left,
            _ = look.tick() => looks += 1,
        }
        let online = d
            .sessions
            .lock()
            .unwrap()
            .get(key)
            .is_some_and(|e| e.online);
        if !online {
            return End::Nobody;
        }
        if !ask.helper {
            match a.doing(&key.1).await {
                Some(Doing::Waiting(_)) => shown = true,
                Some(_) if shown => return End::Terminal,
                _ => {}
            }
        }
        let hidden = ask.helper || (!shown && looks > HIDDEN_AFTER);
        if hidden && looks.is_multiple_of(PERSON_EVERY) && person::is_here() {
            return End::Nobody;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use imbo_proto::api::AskFile;

    fn edit(paths: &[&str]) -> AskContent {
        AskContent {
            files: paths
                .iter()
                .map(|p| AskFile {
                    path: p.to_string(),
                    added: 1,
                    removed: 0,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_free_folder_covers_only_its_own_files() {
        assert!(stays_inside(&edit(&["src/main.rs"])));
        assert!(!stays_inside(&edit(&["src/main.rs", "~/.zshrc"])));
        assert!(!stays_inside(&edit(&["/etc/hosts"])));
        assert!(stays_inside(&AskContent::default()));
    }
}
