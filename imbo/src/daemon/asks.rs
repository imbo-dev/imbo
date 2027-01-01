//! FLOW-ASK on the computer: a tool asks before it runs a command or
//! changes files, and its owner may answer from the App, the web or the
//! desktop App, always through the server: only it can tell the person from
//! a session that uses this computer's sign-in. The tool's own prompt is there the whole time, or comes
//! back when someone sits down at the computer, so no session gets stuck
//! here. A tool asks through its hook ([`serve`]) or Imbo's extension in it
//! ([`beside`]), or the daemon hears it from the tool's own server
//! ([`watch`]).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use imbo_proto::api::AskContent;
use imbo_proto::frames::ClientFrame;
use imbo_proto::local::{AskEnd, AskReply, LocalResponse};
use imbo_proto::socket::{OwnedReadHalf, OwnedWriteHalf};
use imbo_proto::{ErrorCode, Problem};
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader, Lines};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tracing::{info, warn};
use uuid::Uuid;

use super::D;
use super::sessions::Key;
use crate::adapters::{self, Adapter, Doing, Over};
use crate::paths::{Home, write_private};
use crate::person;

const LOOK: Duration = Duration::from_millis(250);
/// A tool that hasn't shown its prompt after this many looks waits for the
/// hook first.
const HIDDEN_AFTER: u32 = 12;
/// How many looks between two at whether someone is at the computer.
const PERSON_EVERY: u32 = 8;
/// What a folder can stop asking about; tools of other services always ask.
const FREE: [&str; 2] = ["command", "edit"];
/// A session that asks and still isn't known after this long is none of
/// ours.
const FOUND: Duration = Duration::from_secs(12);
/// How long the tool's server takes at most to say it got the answer.
const HEARD: Duration = Duration::from_secs(5);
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

/// Something a session asks, on its way to a card.
struct Card {
    id: Uuid,
    key: Key,
    about: &'static str,
    content: AskContent,
    /// The folder the session was opened in, and the one it is in now.
    opened: Option<PathBuf>,
    now: Option<PathBuf>,
    /// It is done in a folder outside `opened`.
    elsewhere: bool,
    prompt: Prompt,
}

/// The tool's own prompt for it.
#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    /// There beside the card, one at a time in a session.
    One,
    /// There beside the card, as many as the session asks at once.
    Each,
    /// Only after the card is given up.
    Held,
}

struct Open {
    key: Key,
    prompt: Prompt,
    /// The one that can stop asking for things like this.
    folder: Option<PathBuf>,
    /// The card shows only the start of it.
    partial: bool,
    frame: ClientFrame,
    tx: mpsc::UnboundedSender<Said>,
}

enum Said {
    Answer {
        allow: bool,
        always: bool,
    },
    /// Nothing in the session needs an answer any more.
    Free,
    /// The session asks the next thing already.
    Past,
    /// The server made no card of it.
    NoCard,
}

enum End {
    Answer {
        allow: bool,
        always: bool,
    },
    Free,
    /// Its prompt went away.
    Terminal,
    /// The tool ended the hook.
    Left,
    /// Back to the tool's own prompt, or the session closed.
    Nobody,
    /// Nor does the server know of it.
    NoCard,
}

impl Asks {
    /// For `hello`.
    pub fn ids(&self) -> Vec<Uuid> {
        let ended = self.ended.iter().map(|(id, _)| *id);
        self.open.keys().copied().chain(ended).collect()
    }

    /// Whether a card of this session's waits for an answer.
    pub fn waits(&self, key: &Key) -> bool {
        self.open.values().any(|o| o.key == *key)
    }

    /// The open ones of this session's, and whether the tool shows its own
    /// prompt only after them.
    pub fn of(&self, key: &Key) -> Vec<(Uuid, bool)> {
        let open = self.open.iter().filter(|(_, o)| o.key == *key);
        open.map(|(id, o)| (*id, o.prompt == Prompt::Held))
            .collect()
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

pub fn answered(d: &D, id: Uuid, allow: bool, always: bool) {
    let asks = d.asks.lock().unwrap();
    if allow && asks.open.get(&id).is_some_and(|o| o.partial) {
        warn!(ask = %id, "a yes to what was shown only in part doesn't count");
        return;
    }
    asks.tell(&id, Said::Answer { allow, always });
}

/// This session needn't ask any more (FLOW-BYPASS): a yes to what it has
/// asked already, also to what was shown only in part.
pub fn allow_all(d: &D, key: &Key) {
    let asks = d.asks.lock().unwrap();
    for o in asks.open.values().filter(|o| o.key == *key) {
        let _ = o.tx.send(Said::Free);
    }
}

/// `ServerFrame::AskLeft`: from now on it waits at the computer only.
pub fn left(d: &D, id: Uuid) {
    let gone = d.asks.lock().unwrap().open.remove(&id);
    if let Some(o) = gone {
        let _ = o.tx.send(Said::NoCard);
    }
}

/// The yes that reached the tool was for its whole folder.
fn stop_asking(home: &Home, open: Option<Open>) {
    let Some(folder) = open.and_then(|o| o.folder) else {
        return;
    };
    let shown = folder.display().to_string();
    match change_free(home, |all| {
        all.insert(folder);
    }) {
        Ok(()) => info!(folder = %shown, "sessions here no longer ask first"),
        Err(e) => warn!("{e:#}"),
    }
}

/// `LocalRequest::AskAgain`.
pub fn ask_again(d: &D, folder: &Path) -> LocalResponse {
    let saved = change_free(&d.home, |all| {
        all.remove(folder);
    });
    match saved {
        Ok(()) => LocalResponse::ok(200, Value::Null, None),
        Err(e) => LocalResponse::err(Problem::new(ErrorCode::Unavailable, format!("{e:#}"))),
    }
}

/// Folders whose sessions no longer ask before what is in [`FREE`]. Kept on
/// this computer only.
pub fn free(home: &Home) -> BTreeSet<PathBuf> {
    std::fs::read(home.free_folders_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn change_free(home: &Home, f: impl FnOnce(&mut BTreeSet<PathBuf>)) -> anyhow::Result<()> {
    let mut all = free(home);
    f(&mut all);
    let text = serde_json::to_vec_pretty(&all).unwrap_or_default();
    write_private(&home.free_folders_path(), &text)
        .context("This couldn't be saved on this computer")
}

pub async fn serve(
    d: &D,
    ask: Asked,
    mut lines: Lines<BufReader<OwnedReadHalf>>,
    mut w: OwnedWriteHalf,
) {
    let (a, key, mut rx) = match hooked(d, &ask) {
        Ok(held) => held,
        Err(allow) => {
            reply(&mut w, allow).await;
            return;
        }
    };
    let end = wait(d, a, &key, &ask, &mut rx, &mut lines).await;
    let open = d.asks.lock().unwrap().open.remove(&ask.id);
    let ended = |allow: Option<bool>| ClientFrame::AskOver {
        ask_id: ask.id,
        allow,
    };
    let refused = || {
        let t = ask.transcript.as_deref();
        t.is_some_and(|t| a.refused(t, &ask.name, &ask.input))
    };
    let frame = match end {
        End::Answer { allow, always } if reply(&mut w, Some(allow)).await => {
            if always {
                stop_asking(&d.home, open);
            }
            ClientFrame::AskHeard { ask_id: ask.id }
        }
        End::Free if reply(&mut w, Some(true)).await => ended(Some(true)),
        End::Terminal => {
            reply(&mut w, None).await;
            // The tool writes a no down a moment later.
            tokio::time::sleep(Duration::from_millis(300)).await;
            ended(Some(!refused()))
        }
        End::Answer { .. } | End::Free | End::Left => {
            tokio::time::sleep(Duration::from_millis(500)).await;
            ended(refused().then_some(false))
        }
        End::Nobody => {
            reply(&mut w, None).await;
            ended(None)
        }
        End::NoCard => {
            reply(&mut w, None).await;
            return;
        }
    };
    over(d, ask.id, frame);
}

/// An ask whose prompt the tool has open beside the card.
pub async fn beside(
    d: &D,
    ask: Asked,
    opened: PathBuf,
    now: PathBuf,
    mut lines: Lines<BufReader<OwnedReadHalf>>,
    mut w: OwnedWriteHalf,
) {
    let shown = adapters::get(&ask.tool)
        .zip(adapters::openable(opened))
        .and_then(|(a, f)| Some((a, a.asked(&ask.name, &ask.input, Some(&f))?, f)));
    let Some((a, (about, content), opened)) = shown else {
        reply(&mut w, None).await;
        return;
    };
    let (answer, said) = oneshot::channel();
    let (end, over) = oneshot::channel();
    let ask = adapters::Ask {
        id: ask.id,
        tool: a.id(),
        session_id: ask.session_id,
        about,
        content,
        opened,
        now,
        elsewhere: false,
        answer,
        over,
    };
    let asker = async {
        let line = tokio::select! {
            allow = said => {
                let allow = allow.ok();
                if !reply(&mut w, allow).await || allow.is_none() {
                    return;
                }
                lines.next_line().await
            }
            line = lines.next_line() => line,
        };
        let line = line.ok().flatten().unwrap_or_default();
        let _ = match serde_json::from_str::<AskEnd>(&line) {
            Ok(AskEnd { heard: true, .. }) => end.send(Over::Heard),
            Ok(AskEnd { allow: Some(a), .. }) => end.send(Over::There(a)),
            _ => return,
        };
    };
    tokio::join!(follow(d.clone(), ask), asker);
}

async fn reply(w: &mut OwnedWriteHalf, allow: Option<bool>) -> bool {
    let mut line = serde_json::to_vec(&AskReply { allow }).unwrap_or_default();
    line.push(b'\n');
    w.write_all(&line).await.is_ok()
}

type Held = (&'static dyn Adapter, Key, mpsc::UnboundedReceiver<Said>);

/// Keep what the hook asks; `Err` is an answer for right now.
fn hooked(d: &D, ask: &Asked) -> Result<Held, Option<bool>> {
    let a = adapters::get(&ask.tool).ok_or(None)?;
    let session = a.current_id(&ask.session_id);
    let key = (
        ask.tool.clone(),
        session.unwrap_or_else(|| ask.session_id.clone()),
    );
    let now = {
        let mut s = d.sessions.lock().unwrap();
        if !s.adopt(&key.0, &key.1) {
            return Err(None);
        }
        s.get(&key)
            .and_then(|e| e.folder())
            .and_then(adapters::openable)
    };
    let (about, content) = a.asked(&ask.name, &ask.input, now.as_deref()).ok_or(None)?;
    let card = Card {
        id: ask.id,
        key: key.clone(),
        about,
        content,
        opened: ask.transcript.as_deref().and_then(|t| a.opened_in(t)),
        now,
        elsewhere: false,
        prompt: if ask.helper {
            Prompt::Held
        } else {
            Prompt::One
        },
    };
    Ok((a, key, take(d, card)?))
}

/// Keep the ask and tell the server; `Err` is an answer for right now.
fn take(d: &D, card: Card) -> Result<mpsc::UnboundedReceiver<Said>, Option<bool>> {
    let signed_in = d.creds().is_some() && {
        let l = d.link.lock().unwrap();
        !l.revoked && l.outdated.is_none()
    };
    if !signed_in {
        return Err(None);
    }
    let Card { id, key, about, .. } = card;
    if super::controls::bypasses(d, &key) {
        info!(ask = %id, session = %key.1, about, "allowed: this session no longer asks");
        return Err(Some(true));
    }
    // An agent can take its session to another folder, so what counts is the
    // one the person opened it in.
    let folder = card
        .opened
        .and_then(adapters::openable)
        .filter(|f| card.now.as_ref().is_some_and(|n| n.starts_with(f)));
    let free = folder.as_ref().is_some_and(|f| free(&d.home).contains(f));
    if free && !card.elsewhere && covered(about, &card.content) {
        info!(ask = %id, session = %key.1, about, "allowed: this folder no longer asks");
        return Err(Some(true));
    }
    if card.prompt == Prompt::Held && person::is_here() {
        return Err(None);
    }
    d.flush_presence();
    let partial = card.content.more.is_some();
    let can_stop = folder.filter(|f| FREE.contains(&about) && card.now.as_ref() == Some(f));
    let frame = ClientFrame::Ask {
        ask_id: id,
        tool: key.0.clone(),
        session_id: key.1.clone(),
        about: about.into(),
        content: serde_json::to_value(&card.content).unwrap_or_default(),
        partial,
        can_always: can_stop.is_some(),
    };
    info!(ask = %id, tool = key.0, session = %key.1, about, partial, "ask");
    let (tx, rx) = mpsc::unbounded_channel();
    let mut asks = d.asks.lock().unwrap();
    // Turned on since it was looked at, it found no card of this to answer.
    if super::controls::bypasses(d, &key) {
        return Err(Some(true));
    }
    if card.prompt == Prompt::One {
        let before = asks.open.values();
        for o in before.filter(|o| o.prompt == Prompt::One && o.key == key) {
            let _ = o.tx.send(Said::Past);
        }
    }
    d.send_frame(frame.clone());
    asks.open.insert(
        id,
        Open {
            key,
            prompt: card.prompt,
            folder: can_stop,
            partial,
            frame,
            tx,
        },
    );
    Ok(rx)
}

/// Tell the server how it ended.
fn over(d: &D, id: Uuid, frame: ClientFrame) {
    info!(ask = %id, end = %serde_json::to_string(&frame).unwrap_or_default(), "ask over");
    let mut asks = d.asks.lock().unwrap();
    d.send_frame(frame.clone());
    asks.ended.push_front((id, frame));
    asks.ended.truncate(KEEP_ENDED);
}

/// What the tools that need no hook ask, as long as the daemon runs.
pub async fn watch(d: D) {
    let (tx, mut asked) = mpsc::unbounded_channel();
    for a in adapters::all() {
        tokio::spawn(a.asks(tx.clone()));
    }
    drop(tx);
    while let Some(ask) = asked.recv().await {
        tokio::spawn(follow(d.clone(), ask));
    }
}

/// One of them, to its end. Leaving early gives it back to the tool's own
/// prompt, which was there all along.
async fn follow(d: D, mut ask: adapters::Ask) {
    let id = ask.id;
    let key = (ask.tool.to_string(), ask.session_id);
    // One that asks as soon as it is opened is found a moment later.
    let found = async {
        while !d
            .sessions
            .lock()
            .unwrap()
            .get(&key)
            .is_some_and(|e| e.online)
        {
            tokio::time::sleep(LOOK).await;
        }
    };
    if timeout(FOUND, found).await.is_err() {
        return;
    }
    let card = Card {
        id,
        key,
        about: ask.about,
        content: ask.content,
        opened: Some(ask.opened),
        now: adapters::openable(ask.now),
        elsewhere: ask.elsewhere,
        prompt: Prompt::Each,
    };
    let mut rx = match take(&d, card) {
        Ok(rx) => rx,
        Err(allow) => {
            if let Some(allow) = allow {
                let _ = ask.answer.send(allow);
            }
            return;
        }
    };
    let (allow, always, free) = tokio::select! {
        said = rx.recv() => match said {
            Some(Said::Answer { allow, always }) => (allow, always, false),
            Some(Said::Free) => (true, false, true),
            Some(Said::Past | Said::NoCard) | None => return,
        },
        end = &mut ask.over => {
            d.asks.lock().unwrap().open.remove(&id);
            return over(&d, id, there(id, end.ok()));
        }
    };
    let open = d.asks.lock().unwrap().open.remove(&id);
    let _ = ask.answer.send(allow);
    let end = timeout(HEARD, ask.over).await.ok().and_then(Result::ok);
    let frame = match end {
        // The server has no answer of its own to this one.
        Some(Over::Heard) if free => there(id, Some(Over::There(true))),
        Some(Over::Heard) => {
            if always {
                stop_asking(&d.home, open);
            }
            ClientFrame::AskHeard { ask_id: id }
        }
        end => there(id, end),
    };
    over(&d, id, frame);
}

/// It ended at the tool's own prompt.
fn there(ask_id: Uuid, end: Option<Over>) -> ClientFrame {
    ClientFrame::AskOver {
        ask_id,
        allow: match end {
            Some(Over::There(allow)) => Some(allow),
            _ => None,
        },
    }
}

/// Whether a folder that no longer asks lets this pass. Files elsewhere are
/// still asked about.
fn covered(about: &str, c: &AskContent) -> bool {
    // Windows writes `C:/…` too.
    let elsewhere = |p: &str| p.starts_with(['/', '~']) || Path::new(p).is_absolute();
    FREE.contains(&about) && !c.files.iter().any(|f| elsewhere(&f.path))
}

async fn wait(
    d: &D,
    a: &'static dyn Adapter,
    key: &Key,
    ask: &Asked,
    rx: &mut mpsc::UnboundedReceiver<Said>,
    lines: &mut Lines<BufReader<OwnedReadHalf>>,
) -> End {
    // The tools that ask know their sessions without it.
    let folder = adapters::Folder {
        path: PathBuf::new(),
        config: PathBuf::new(),
    };
    let mut look = tokio::time::interval(LOOK);
    let (mut shown, mut looks) = (false, 0u32);
    loop {
        tokio::select! {
            said = rx.recv() => return match said {
                Some(Said::Answer { allow, always }) => End::Answer { allow, always },
                Some(Said::Free) => End::Free,
                Some(Said::Past) => End::Terminal,
                Some(Said::NoCard) | None => End::NoCard,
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
            match a.doing(&folder, &key.1).await {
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
    fn a_free_folder_covers_commands_and_its_own_files() {
        assert!(covered("edit", &edit(&["src/main.rs"])));
        assert!(!covered("edit", &edit(&["src/main.rs", "~/.zshrc"])));
        assert!(!covered("edit", &edit(&["/etc/hosts"])));
        #[cfg(windows)]
        for path in [
            "C:/Windows/win.ini",
            r"C:\Windows\win.ini",
            "//pc/share/a.txt",
        ] {
            assert!(!covered("edit", &edit(&[path])), "{path}");
        }
        assert!(covered("command", &AskContent::default()));
        assert!(!covered("other", &AskContent::default()));
    }
}
