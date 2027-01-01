//! One adapter per tool (ADR-016). Everything Imbo does differently for a
//! tool lives in its adapter; the rest of the client finds adapters through
//! `all()` and never names a tool.

pub mod agy;
pub mod claude;
pub mod cline;
pub mod cmdcode;
pub mod codebuddy;
pub mod codewhale;
pub mod codex;
pub mod copilot;
pub mod cursor;
pub mod dsh;
pub mod grok;
pub mod hermes;
pub mod homes;
pub mod kimi;
pub mod mcode;
pub mod models;
pub mod mods;
pub mod now;
pub mod omp;
pub mod opencode;
pub mod pi;
pub mod qwen;
mod sockets;
mod told;
pub mod zcode;

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use imbo_proto::api::{
    Activity, AskContent, AskFile, DoneResponse, MessageView, Model, ModelOffer,
};
use imbo_proto::local::{At, ListenerStatus, LocalFile, LocalRequest, NoResume, ResumeCommand};
use imbo_proto::text::visible;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::local::Local;
use crate::paths::Home;
use models::{NoModel, Pick};

/// Every tool Imbo works with. Without `IMBO_HOST` a session is recognised
/// by the first adapter that claims it, so the order matters when two tools
/// leave the same marks: ZCode sets Claude Code's session variable for its
/// hooks, Grok Build sets the Cursor CLI's for its commands, and tools
/// started from a Claude Code or Codex shell inherit theirs (ADR-018).
static ALL: [&dyn Adapter; 19] = [
    &zcode::ZCODE,
    &grok::GROK,
    &cursor::CURSOR,
    &mcode::MCODE,
    &kimi::KIMI,
    &omp::OMP,
    &pi::PI,
    &qwen::QWEN,
    &copilot::COPILOT,
    &cmdcode::CMDCODE,
    &codewhale::CODEWHALE,
    &codebuddy::CODEBUDDY,
    &cline::CLINE,
    &hermes::HERMES,
    &dsh::DSH,
    &agy::AGY,
    &opencode::OPENCODE,
    &claude::CLAUDE,
    &codex::CODEX,
];

/// Those Imbo connects on Windows so far. A session of the others is still
/// known by its marks there.
static ON_WINDOWS: [&dyn Adapter; 3] = [&agy::AGY, &claude::CLAUDE, &codex::CODEX];

/// Those Imbo connects.
pub fn all() -> &'static [&'static dyn Adapter] {
    if cfg!(windows) { &ON_WINDOWS } else { &ALL }
}

/// The adapter for a tool ID, `None` for tools Imbo doesn't know.
pub fn get(id: &str) -> Option<&'static dyn Adapter> {
    ALL.iter().copied().find(|a| a.id() == id)
}

/// An actor `tool:session` as the session its window has open now
/// (`Adapter::current_id`).
pub fn current_actor(actor: &str) -> String {
    actor
        .split_once(':')
        .and_then(|(tool, sid)| Some(format!("{tool}:{}", get(tool)?.current_id(sid)?)))
        .unwrap_or_else(|| actor.into())
}

/// Who runs an `imbo mcp` process (ADR-018).
pub enum Host {
    Tool(&'static dyn Adapter),
    /// Another tool imported a config Imbo wrote for a different one, such
    /// as Cursor loading the Claude Code plugin: it gets no tools, so the
    /// agent sees only the copy meant for it.
    Imported,
    Unknown,
}

/// `client` is the name the MCP client sent at initialize. `IMBO_HOST`,
/// which Imbo writes into every MCP config, wins; otherwise each tool's
/// marks are asked in order.
pub fn host(client: &str) -> Host {
    let by_name = ALL
        .iter()
        .copied()
        .find(|a| a.mcp_client().is_some_and(|c| client.starts_with(c)));
    if let Some(a) = env("IMBO_HOST").and_then(|h| get(&h)) {
        // Grok Build calls itself Cursor, and besides its own config loads
        // what Imbo wrote for other tools.
        let imported = match by_name {
            Some(b) if b.id() != a.id() => !a.owns_mcp(client),
            _ => a.id() != imbo_proto::TOOL_GROK && grok::above(),
        };
        return if imported {
            Host::Imported
        } else {
            Host::Tool(a)
        };
    }
    if by_name.is_some_and(|b| b.id() == imbo_proto::TOOL_CURSOR) {
        return Host::Imported;
    }
    match ALL.iter().copied().find(|a| a.owns_mcp(client)) {
        Some(a) => Host::Tool(a),
        None => Host::Unknown,
    }
}

/// How a tool Imbo doesn't work with shows that its agent runs a command.
enum Mark {
    /// It sets this variable for the command.
    Env(&'static str),
    /// It sets none; a process above the command is this program.
    Program(&'static str),
}

/// The marks and what to call the tool; the first one found counts.
const MARKS: [(Mark, &str); 5] = [
    (Mark::Env("VIBE_SESSION"), "Mistral Vibe"),
    (Mark::Env("LETTA_AGENT_ID"), "Letta"),
    (Mark::Program("cn"), "Continue"),
    (Mark::Env("AI_AGENT"), "an AI tool"),
    (Mark::Env("AGENT"), "an AI tool"),
];

/// Why a terminal command can't act as anyone (RULE-005).
#[derive(Debug, PartialEq)]
pub enum Unsure {
    /// Inside this tool's session, but not which one.
    Session(&'static str),
    /// Run by the agent of a tool Imbo doesn't work with; `mark` gave it
    /// away.
    Tool { name: &'static str, mark: String },
}

/// The session behind a terminal command as `<tool>:<session>`, from its
/// environment (ADR-008); `None` when a person runs it.
pub fn terminal_actor() -> Result<Option<String>, Unsure> {
    for a in ALL {
        if let Some(s) = a.session(&[]) {
            return Ok(Some(format!("{}:{s}", a.id())));
        }
        if a.marked() {
            return Err(Unsure::Session(a.name()));
        }
    }
    match other_agent(env, |program| {
        crate::procs::ancestors()
            .into_iter()
            .any(|pid| runs(&crate::procs::args(pid), program))
    }) {
        Some(tool) => Err(tool),
        None => Ok(None),
    }
}

/// The agent of a tool without an adapter that runs this command, by
/// `MARKS`; `None` when a person does.
fn other_agent(
    env: impl Fn(&str) -> Option<String>,
    above: impl Fn(&str) -> bool,
) -> Option<Unsure> {
    MARKS.iter().find_map(|(mark, name)| {
        let mark = match mark {
            Mark::Env(var) => {
                let value = env(var)?;
                if ["", "0", "false"].contains(&value.to_lowercase().as_str()) {
                    return None;
                }
                format!("{var}={value}")
            }
            Mark::Program(program) => {
                if !above(program) {
                    return None;
                }
                format!("started by {program}")
            }
        };
        Some(Unsure::Tool { name, mark })
    })
}

/// Whether a process started with `args` is `program`, on its own or as a
/// script.
fn runs(args: &[String], program: &str) -> bool {
    let name = |a: &String| {
        let file = a.rsplit(std::path::is_separator).next().unwrap_or_default();
        let name = file.strip_suffix(std::env::consts::EXE_SUFFIX);
        name.unwrap_or(file).to_string()
    };
    let Some(first) = args.first().map(name) else {
        return false;
    };
    first == program
        || (["node", "bun"].contains(&first.as_str())
            && args[1..]
                .iter()
                .find(|a| !a.starts_with('-'))
                .is_some_and(|a| name(a) == program))
}

/// What a tool process tells the daemon about its session (API-LOCAL-001).
pub struct Registration {
    pub session_id: String,
    pub messaging_socket: Option<String>,
    pub messaging_token: Option<String>,
    pub pid: u32,
    /// Where the tool keeps this session's files, when it isn't the
    /// daemon's own directory.
    pub config_dir: Option<String>,
}

/// A session an adapter knows of.
pub struct Found {
    pub session_id: String,
    /// Empty when the tool has no title for it (yet).
    pub title: String,
    pub online: bool,
    /// The folder it was opened in; `None` when the tool doesn't say.
    pub folder: Option<PathBuf>,
}

/// Whether a tool is installed, for `imbo setup` and `imbo uninstall`.
pub enum Install {
    /// Its command or app.
    Found(PathBuf),
    Missing,
    /// Installed, but a version Imbo doesn't work with; the text says why.
    Unsupported(String),
}

/// How an agent hands over pictures pasted into its session (ADR-014). The
/// text goes into the send tool's description.
pub enum Paste {
    /// By number, in send's `images`; the adapter finds the picture.
    Numbered(&'static str),
    /// By the path the tool shows, in send's `files`.
    Path(&'static str),
}

/// Connect Imbo to `a`: in `dirs`, of its folders with the same settings
/// file, or in the one it has. The files this changes are kept as they were,
/// under `~/.imbo/state/before/<tool>/` at the path they have: a tool can have
/// several directories, each with a file of the same name.
pub fn connect(
    home: &Home,
    a: &dyn Adapter,
    bin: &Path,
    dirs: &[PathBuf],
) -> Result<Connected, String> {
    let own: Vec<PathBuf> = a.homes().iter().map(|h| h.own()).collect();
    let dirs = if dirs.is_empty() { &own } else { dirs };
    let of = a.homes().zip(dirs.first());
    let files = of.map_or_else(|| a.changes(), |(h, dir)| h.changes_in(dir));
    let before: Vec<_> = files
        .into_iter()
        .filter_map(|(path, _)| Some((std::fs::read(&path).ok()?, path)))
        .collect();
    let done = match of {
        Some((h, dir)) => match homes::trouble(&dir.join(h.settings())) {
            Some(why) => return Err(why),
            None => h.connect_in(home, bin, dirs),
        },
        None => a.connect(home, bin),
    };
    if done.is_ok() {
        homes::cut(home, a, dirs, false);
    }
    let dir = home.state().join("before").join(a.id());
    for (was, path) in before {
        if std::fs::read(&path).ok().as_ref() != Some(&was)
            && let Some(root) = path.ancestors().last()
            && let Ok(name) = path.strip_prefix(root)
        {
            let copy = dir.join(name);
            let kept = std::fs::create_dir_all(copy.parent().unwrap_or(&dir))
                .map_err(Into::into)
                .and_then(|()| crate::paths::write_private(&copy, &was));
            if let Err(e) = kept {
                tracing::warn!(file = %path.display(), error = %e, "couldn't keep a copy");
            }
        }
    }
    done
}

/// What `imbo setup` shows once a tool is connected.
pub struct Connected {
    /// Shown after "<tool> connected".
    pub detail: &'static str,
    /// A step besides the connection itself that failed, and how to do it
    /// by hand.
    pub warning: Option<String>,
}

/// A picture the user pasted into a session (ADR-014).
pub struct PastedImage {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl PastedImage {
    pub fn ext(&self) -> &'static str {
        match self.media_type.as_str() {
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "png",
        }
    }
}

/// A folder a new session may open in, and the tool's own directory (its
/// account and settings) the folder was last used with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub path: PathBuf,
    pub config: PathBuf,
}

/// Runs a tool once, with the sign-in of a session of its and unknown to
/// that session (FLOW-DRAFT).
pub trait Drafter: Send + Sync {
    /// The folder of the session, open or closed, and the tool's own
    /// directory it runs with.
    fn folder(&self, session_id: &str) -> Option<Folder>;

    /// The command, which is given what to read on stdin and works by
    /// `rules`. `scratch` is an empty folder, where it runs.
    fn command(&self, folder: &Folder, rules: &str, scratch: &Path) -> Result<Command, String>;

    /// What it wrote.
    fn read(&self, out: &Output) -> Result<String, NoDraft>;
}

/// Why there is no draft: one of the `DRAFT_` constants, and the tool's own
/// words.
#[derive(Debug, PartialEq)]
pub struct NoDraft(pub &'static str, pub String);

/// What a tool that failed says outside of its own format.
fn complaint(out: &Output) -> String {
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    [text(&out.stderr), text(&out.stdout), out.status.to_string()]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or_default()
}

/// The command that opens a new session in a terminal (FLOW-SPAWN).
pub struct Launch {
    pub argv: Vec<String>,
    /// The session's ID, for tools that take one from outside; otherwise
    /// `launched` looks for it.
    pub session_id: Option<String>,
    /// The first message is in `argv`: the session only comes to be with it.
    pub said: bool,
}

/// A session a tool opened without a terminal of ours.
pub struct Quiet {
    pub session_id: String,
    /// The command that joins it in a terminal.
    pub attach: String,
}

/// What a session is doing now.
#[derive(Clone, Debug, PartialEq)]
pub enum Doing {
    Working,
    /// Its turn is over.
    Idle,
    /// The person archived or deleted it.
    Gone,
    /// The tool waits for an answer at the computer; the text says to what.
    Waiting(String),
}

/// Something a session waits for a yes or no to, from a tool whose own
/// prompt is open the whole time (FLOW-ASK).
pub struct Ask {
    pub id: Uuid,
    pub tool: &'static str,
    pub session_id: String,
    /// One of [`imbo_proto::api::ASKS`].
    pub about: &'static str,
    pub content: AskContent,
    /// The folder the session was opened in, and the one it is in now.
    pub opened: PathBuf,
    pub now: PathBuf,
    /// A command that runs outside `opened`.
    pub elsewhere: bool,
    /// Dropped when it is left to the tool's prompt.
    pub answer: oneshot::Sender<bool>,
    /// Dropped when nobody can answer any more.
    pub over: oneshot::Receiver<Over>,
}

/// How an [`Ask`] ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Over {
    /// The tool took the answer.
    Heard,
    /// It was answered at the tool's own prompt.
    There(bool),
}

/// A file or folder connecting a tool changes, and what in it.
pub type Change = (PathBuf, String);

/// A setting that changes more than Imbo, which the person says yes to on
/// its own.
pub struct More {
    /// As `imbo setup` asks it.
    pub question: String,
    /// Where it is written, and what.
    pub change: Change,
    /// Without it the tool connects too, and `unset` says what it is like.
    /// Otherwise `connect` makes the change.
    pub optional: bool,
    pub unset: &'static str,
}

pub trait Adapter: Send + Sync {
    /// Tool ID, the part before `:` in an actor.
    fn id(&self) -> &'static str;

    /// Name shown to people.
    fn name(&self) -> &'static str;

    /// Session ID of the caller, from the request's `_meta` objects or the
    /// environment; `None` when the call isn't from this tool.
    fn session(&self, meta: &[&Map<String, Value>]) -> Option<String>;

    /// Start of the client name the tool's MCP client sends at initialize.
    fn mcp_client(&self) -> Option<&'static str> {
        None
    }

    /// Whether this MCP process runs for this tool when `IMBO_HOST` is
    /// missing; `client` is the client name sent at initialize.
    fn owns_mcp(&self, client: &str) -> bool {
        self.mcp_client().is_some_and(|c| client.starts_with(c))
    }

    /// Put before the names of Imbo's tools in this tool, where plain names
    /// like `send` would clash.
    fn tool_prefix(&self) -> &'static str {
        ""
    }

    /// How long the tool waits for one call of an Imbo tool, when that is
    /// too short for a large upload (API-MCP-001).
    fn call_limit(&self) -> Option<Duration> {
        None
    }

    /// The environment says this command runs inside one of this tool's
    /// sessions, even when `session` can't tell which (RULE-005).
    fn marked(&self) -> bool {
        false
    }

    /// Environment the daemon keeps: where the tool stores its files.
    fn env_pass(&self) -> &'static [&'static str];

    /// Environment naming one session, which a daemon must not inherit.
    fn env_session(&self) -> &'static [&'static str];

    /// Registration the tool process repeats; `None` when the tool's
    /// sessions only show up in their calls.
    fn announce(&self) -> Option<Registration> {
        None
    }

    /// Registration the tool process sends before each call it makes for
    /// `session_id`.
    fn announce_call(&self, _session_id: &str) -> Option<Registration> {
        None
    }

    /// API-LOCAL-001 in the daemon; `None` when the session can't be found.
    fn register(&self, r: Registration) -> Option<Found> {
        self.adopt(&r.session_id)
    }

    /// A session that called the daemon before discovery found it; `None`
    /// when the session can't be found.
    fn adopt(&self, session_id: &str) -> Option<Found>;

    /// The session a caller's ID stands for now, when the window behind it
    /// switched sessions; `None` keeps the ID.
    fn current_id(&self, _session_id: &str) -> Option<String> {
        None
    }

    /// How often the daemon runs `discover`.
    fn poll_every(&self) -> Duration;

    /// Every session of this tool the daemon should know of, with titles.
    /// Sessions left out count as closed; an error keeps the last list.
    fn discover(&self) -> BoxFuture<'_, Result<Vec<Found>, String>>;

    /// How messages reach the session now, for `imbo status`: `inject`,
    /// `listen`, `prompt_hook` or `queue`.
    fn channel(&self, session_id: &str) -> &'static str;

    /// `Err(reason)` when messages can't be put into the session now; the
    /// delivery goes back to the server with that reason.
    fn ready(&self, _session_id: &str) -> Result<(), &'static str> {
        Ok(())
    }

    /// Whether a message has to wait for the turn the session is at: put in
    /// now, it would be gone should the session close before the turn ends.
    fn occupied(&self, _session_id: &str) -> bool {
        false
    }

    /// Messages go to the session's listener (FLOW-LISTEN) instead of
    /// `deliver`.
    fn listens(&self) -> bool {
        false
    }

    /// Messages reach the session over the MCP connection itself, so
    /// `imbo mcp` waits for them and pushes them there (see `mcp::push`).
    fn channel_push(&self) -> bool {
        false
    }

    /// When a second listener registers for a session, it replaces the one
    /// waiting; otherwise the second one ends at once (API-LOCAL-010).
    fn keep_newest(&self) -> bool {
        false
    }

    /// For `imbo wait` run inside this tool: the session it listens for and
    /// the tool process to outlive no longer than.
    fn wait_target(&self) -> Option<(String, Option<u32>)> {
        None
    }

    /// One of the hooks Imbo installs in this tool (`imbo hook <tool>
    /// <event>`); `input` is what the tool wrote to stdin. Returns what to
    /// print. Never fails: the tool must carry on whatever happens here.
    fn hook<'a>(&'a self, _event: &'a str, _input: &'a Value) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }

    /// Put a message into the session, written the way this tool shows it.
    fn deliver<'a>(
        &'a self,
        session_id: &'a str,
        m: &'a MessageView,
        files: &'a [LocalFile],
    ) -> BoxFuture<'a, Result<(), String>>;

    /// Put a note from Imbo itself into the session (FLOW-GROUP-CONSULT
    /// S5). Tools reached only through a listener or a prompt can't.
    fn note<'a>(
        &'a self,
        _session_id: &'a str,
        _text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(std::future::ready(Err("this tool takes no notes".into())))
    }

    /// `note` for a session `launch_quiet` opened in `folder`, loaded again
    /// when the tool has unloaded it.
    fn tell<'a>(
        &'a self,
        _folder: &'a Folder,
        session_id: &'a str,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.note(session_id, text)
    }

    /// Whether Imbo can open new sessions of it (FLOW-SPAWN).
    fn opens(&self) -> bool {
        false
    }

    /// Folders the person already lets this tool work in, the latest used
    /// first. Empty for tools Imbo can't open yet.
    fn folders(&self) -> Vec<Folder> {
        vec![]
    }

    /// `path`, by its real path, when the person already lets this tool work
    /// in it. A yes counts for that one folder unless the tool says otherwise.
    fn trusted(&self, path: &Path) -> Option<Folder> {
        self.folders().into_iter().find(|f| f.path == path)
    }

    /// Let the tool work in `path`, as a yes to its own question about the
    /// folder would. The person has agreed.
    fn trust<'a>(&'a self, _path: &'a Path) -> BoxFuture<'a, Result<Folder, String>> {
        Box::pin(std::future::ready(Err(format!(
            "Imbo can't open {} yet.",
            self.name()
        ))))
    }

    /// How to open a new session in a terminal, with the tool's own
    /// permission mode. `first` is the owner's first message as it goes into
    /// a session; it comes in like any other unless the launch says it.
    /// Without `pick` it runs on what the tool is set to. A tool whose
    /// sessions never ask Imbo has to be told here when this one is `free`.
    fn launch(
        &self,
        _folder: &Folder,
        _first: &str,
        _pick: Option<&Pick>,
        _free: bool,
    ) -> Option<Launch> {
        None
    }

    /// Whether a session Imbo opens can begin with everything allowed
    /// (FLOW-BYPASS).
    fn opens_free(&self) -> bool {
        false
    }

    /// The session `launch` opened in `folder` at `since` (milliseconds
    /// since 1970) as process `pid`, once it shows up.
    fn launched<'a>(
        &'a self,
        _folder: &'a Folder,
        _since: u64,
        _pid: Option<u32>,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }

    /// Open a new session without a terminal, on computers with no Herdr
    /// Core. `key` names this one opening.
    fn launch_quiet<'a>(
        &'a self,
        _folder: &'a Folder,
        _key: &'a str,
        _pick: Option<&'a Pick>,
    ) -> BoxFuture<'a, Result<Quiet, String>> {
        Box::pin(std::future::ready(Err(format!(
            "Opening {} needs Herdr Core on this computer.",
            self.name()
        ))))
    }

    /// The session a `launch_quiet` opened that a daemon which stopped
    /// meanwhile never heard of.
    fn half_open<'a>(&'a self, _key: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(std::future::ready(None))
    }

    /// Whether `launch_quiet` works; programs' jobs open no other way.
    fn opens_quietly(&self) -> bool {
        false
    }

    /// Close a session `launch_quiet` opened in `folder`, whatever it is
    /// doing; its conversation is kept.
    fn close<'a>(
        &'a self,
        _folder: &'a Folder,
        _session_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(std::future::ready(Err("this tool can't be closed".into())))
    }

    /// End a session, however it was opened and whatever it is doing; its
    /// conversation is kept (FLOW-END). `Err(None)` when Imbo can't.
    fn end<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), Option<String>>> {
        Box::pin(std::future::ready(Err(None)))
    }

    /// The folder a closed session goes on in, and the tool's own directory
    /// it is kept in, from what the tool has written down itself; or why it
    /// can't go on in a terminal window (FLOW-RESUME). Asked about every
    /// closed session at once: what takes longer to find out is left to
    /// `resume`.
    fn closed(&self, _session_id: &str) -> Result<Folder, NoResume> {
        Err(NoResume::new(
            "tool",
            format!("Imbo can't open {} sessions in a terminal.", self.name()),
        ))
    }

    /// What goes on with a session in the window that has come up for it,
    /// in `folder` from `closed`.
    fn resume(&self, _folder: &Folder, session_id: &str) -> Result<ResumeCommand, NoResume> {
        Err(self.closed(session_id).err().unwrap_or_else(no_record))
    }

    /// What a session `launch_quiet` opened in `folder` is doing; `None`
    /// when the tool doesn't say.
    fn doing<'a>(
        &'a self,
        _folder: &'a Folder,
        _session_id: &'a str,
    ) -> BoxFuture<'a, Option<Doing>> {
        Box::pin(std::future::ready(None))
    }

    /// What the session is at now (FLOW-ACTIVITY), `None` when nobody can
    /// tell.
    fn activity(&self, _session_id: &str) -> Option<Activity> {
        None
    }

    /// Whether what the session asks comes to Imbo first, so that Imbo can
    /// say yes for its person (FLOW-BYPASS).
    fn asks_imbo(&self, _session_id: &str) -> bool {
        false
    }

    /// Its tool was started to ask nothing, and can't be told otherwise any
    /// more.
    fn opened_free(&self, _session_id: &str) -> bool {
        false
    }

    /// Whether `compact` works on the session now (FLOW-COMPACT).
    fn compacts(&self, _session_id: &str) -> bool {
        false
    }

    /// Compact the context of an idle session, to the end.
    fn compact<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), DoneResponse>> {
        Box::pin(std::future::ready(Err(DoneResponse::no("by_hand", None))))
    }

    /// For a tool that compacts only from its own window: what to type there.
    fn compact_command(&self) -> Option<&'static str> {
        None
    }

    /// What Imbo's extension in the tool says the session is at now.
    fn at(&self, _session_id: &str, _at: At) {}

    /// What the session goes on with, `later` picks included (FLOW-MODEL);
    /// `None` when that can't be told.
    fn model(&self, _session_id: &str) -> Option<Model> {
        None
    }

    /// What it could go on with.
    fn models<'a>(
        &'a self,
        _session_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(std::future::ready(Err(NoModel("by_hand", None))))
    }

    /// Have it go on with `pick`, one of `models`, and leave what other
    /// sessions run on as it is. `true` when the turn it is at ends as it
    /// began.
    fn set_model<'a>(
        &'a self,
        _session_id: &'a str,
        _pick: &'a Pick,
    ) -> BoxFuture<'a, Result<bool, NoModel>> {
        Box::pin(std::future::ready(Err(NoModel("by_hand", None))))
    }

    /// Whether `launch` and `launch_quiet` take a pick.
    fn picks(&self) -> bool {
        false
    }

    /// What a new session could be opened with, in `folder` or wherever the
    /// tool goes first.
    fn models_for_new<'a>(
        &'a self,
        _folder: Option<&'a Folder>,
    ) -> BoxFuture<'a, Result<Vec<ModelOffer>, NoModel>> {
        Box::pin(std::future::ready(Err(NoModel("by_hand", None))))
    }

    /// For a tool whose windows change it themselves.
    fn mods(&self) -> Option<&mods::Mods> {
        None
    }

    /// What a session opened in `folder` wants to do, from the tool's name
    /// for it and what it is given: one of [`imbo_proto::api::ASKS`], and
    /// how to show it (FLOW-ASK). `None` for what only the tool's own prompt
    /// can take an answer to.
    fn asked(
        &self,
        _name: &str,
        _input: &Value,
        _folder: Option<&Path>,
    ) -> Option<(&'static str, AskContent)> {
        None
    }

    /// Pass on what its sessions ask, for a tool that says so by itself
    /// rather than through a hook, as long as the daemon runs.
    fn asks(&'static self, _to: mpsc::UnboundedSender<Ask>) -> BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }

    /// The folder the session with this record was opened in. Its process
    /// may have moved on since: the agent can take it to another worktree.
    fn opened_in(&self, _transcript: &Path) -> Option<PathBuf> {
        None
    }

    /// Whether its record says the person said no to this in the tool's own
    /// prompt.
    fn refused(&self, _transcript: &Path, _name: &str, _input: &Value) -> bool {
        false
    }

    /// Addresses of the model services it is set to use in `folder`,
    /// besides its own maker's.
    fn endpoints(&self, _folder: &Folder) -> Vec<String> {
        vec![]
    }

    /// Writes a text with this tool, for one that can do it with nothing
    /// else of the tool on: what it reads is from other people.
    fn drafter(&self) -> Option<&dyn Drafter> {
        None
    }

    fn paste(&self) -> Paste;

    /// Picture `[Image #n]` pasted into the session; the error is for the
    /// agent.
    fn pasted_image(&self, session_id: &str, n: u32) -> Result<PastedImage, String>;

    /// The tool's command or app; `imbo setup` connects only tools found.
    fn find(&self) -> Install;

    /// The name in the list of tools on this computer, where what is here can
    /// be more than its command.
    fn listed(&self) -> &'static str {
        self.name()
    }

    /// The App that brings its command along, by name, when that isn't here
    /// by itself.
    fn app(&self) -> Option<&'static str> {
        None
    }

    /// The programs that ask whether to allow Imbo the first time a session
    /// opens in them, where the person has to say it is for good.
    fn allow_in(&self) -> Vec<String> {
        vec![]
    }

    /// Its App, while that is open and the folders `dirs` being connected
    /// are its own: it read its settings when it started, so it has to be
    /// quit and opened again.
    fn restart(&self, _dirs: &[PathBuf]) -> Option<&'static str> {
        None
    }

    /// Whether its open windows load Imbo by themselves, seconds after it is
    /// connected.
    fn loads_itself(&self) -> bool {
        false
    }

    /// How its processes are told from others, whatever its version: the
    /// names of its commands and programs and those they give themselves,
    /// or, starting with `/`, a part of the path only its programs have.
    /// A name other programs go by too, like `agent`, needs the path.
    fn processes(&self) -> &'static [&'static str];

    /// What else to ask about before Imbo is connected; `None` when there is
    /// nothing, or it is that way already.
    fn more(&self, _home: &Home) -> Option<More> {
        None
    }

    /// Make the change of an optional `more`; the text is what it is like
    /// now.
    fn set_more(&self, _home: &Home) -> Result<&'static str, String> {
        Ok("")
    }

    /// What connecting changes, shown before it's done (ADR-013).
    fn changes(&self) -> Vec<Change>;

    /// Connect Imbo and let its tools run without asking each time.
    fn connect(&self, home: &Home, bin: &Path) -> Result<Connected, String>;

    /// Undo `connect`; `bin` is `None` when the tool isn't installed any more.
    fn disconnect(&self, home: &Home, bin: Option<&Path>);

    /// The files `disconnect` couldn't change, and what to delete in each by
    /// hand.
    fn left(&self, _home: &Home) -> Vec<Change> {
        let files = self.changes().into_iter();
        files.filter(|(path, _)| is_stuck(path)).collect()
    }

    /// For a tool that can keep its settings in more than one folder.
    fn homes(&self) -> Option<&dyn homes::Homes> {
        None
    }
}

/// Imbo is in this file, or is it, and it can't be changed.
fn is_stuck(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if path.is_dir() || name.starts_with("imbo") {
        return path.exists() && name.starts_with("imbo");
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let broken = match path.extension().and_then(|x| x.to_str()) {
        Some("json") => serde_json::from_str::<Value>(&text).is_err(),
        Some("toml") => toml::from_str::<toml::Table>(&text).is_err(),
        _ => false,
    };
    text.contains("imbo") && (broken || !homes::can_write(path))
}

/// The agent tool process `pid` is part of or was started in, going by the
/// processes above it. A tool counts even when Imbo doesn't work with its
/// version. A process that cut itself loose from its parents passes.
pub fn runs_inside(pid: u32) -> Option<&'static str> {
    std::iter::once(pid)
        .chain(crate::procs::ancestors_of(pid))
        .find_map(program_of)
        .map(|a| a.name())
}

/// The windows tools have open in terminals here, whether or not Imbo is
/// connected to them: the tool's ID and its process, one for each.
pub fn windows() -> Vec<(&'static str, u32)> {
    let mut all = vec![];
    for pid in crate::procs::pids() {
        if !crate::procs::in_a_terminal(pid) {
            continue;
        }
        if let Some(a) = program_of(pid) {
            let part = |p: &u32| program_of(*p).is_some_and(|b| b.id() == a.id());
            if !crate::procs::ancestors_of(pid).iter().any(part) {
                all.push((a.id(), pid));
            }
        }
    }
    all
}

/// The tool whose program process `pid` runs.
fn program_of(pid: u32) -> Option<&'static dyn Adapter> {
    let mut args = crate::procs::args(pid).into_iter();
    let called = args.next();
    // A script's program is its interpreter; the script comes next.
    let script = args
        .find(|a| !a.starts_with("--"))
        .filter(|a| Path::new(a).is_absolute());
    let mut programs: Vec<PathBuf> = [called, script, crate::procs::name(pid)]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .chain(crate::procs::exe(pid))
        .collect();
    // The path behind a link shows what a command belongs to.
    let behind: Vec<_> = programs
        .iter()
        .filter(|p| p.is_absolute())
        .filter_map(|p| crate::paths::canonical(p).ok())
        .collect();
    programs.extend(behind);
    tool_of(&programs)
}

/// The tool that one of `programs`, a name or a path each, belongs to.
fn tool_of(programs: &[PathBuf]) -> Option<&'static dyn Adapter> {
    let is = |p: &Path, known: &str| match known.strip_prefix('/') {
        Some(_) => crate::paths::slashed(p).contains(known),
        None => p.file_stem().is_some_and(|s| s == known),
    };
    ALL.iter()
        .find(|a| {
            let known = a.processes();
            programs.iter().any(|p| known.iter().any(|k| is(p, k)))
        })
        .copied()
}

/// `IMBO_FAULT_INJECT=claude-code,codex` (tool IDs) makes those tools'
/// inserts fail (for listening tools, hand-overs), `download` makes
/// attachment downloads fail, `slow-upload` holds each upload 55 seconds,
/// `file-wait` keeps files to send from opening, `lose-ack` drops each
/// delivery's first ack, `short-stay` counts a Codex session as online
/// for 10 seconds after its last call, `app-gone` looks for the App every
/// second and `no-window` leaves the file that opens a terminal window for the
/// test to run (tests of the fallbacks).
pub fn fault(tool: &str) -> bool {
    std::env::var("IMBO_FAULT_INJECT")
        .map(|v| v.split(',').any(|t| t.trim() == tool))
        .unwrap_or(false)
}

/// Run a tool's command; the error is the last line it printed.
fn run(cmd: &Path, args: &[&str]) -> Result<String, String> {
    run_in(cmd, args, |_| ())
}

/// `run`, with the environment `set` gives it. Not in the folder we are in:
/// to Claude Code a `.claude` there is a project's, so in the home directory
/// it takes a plugin out of `~/.claude` too when told to in another folder.
fn run_in(cmd: &Path, args: &[&str], set: impl FnOnce(&mut Command)) -> Result<String, String> {
    run_within(cmd, args, Duration::from_secs(60), set)
}

fn run_within(
    cmd: &Path,
    args: &[&str],
    limit: Duration,
    set: impl FnOnce(&mut Command),
) -> Result<String, String> {
    let mut cmd = Command::new(cmd);
    // A script's interpreter can be in the same new folder as the tool.
    cmd.args(args)
        .env("PATH", crate::paths::path())
        .current_dir("/");
    set(&mut cmd);
    match crate::service::within(cmd, limit) {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
        Ok(o) => {
            let mut e = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if e.is_empty() {
                e = String::from_utf8_lossy(&o.stdout).trim().to_string();
            }
            Err(e.lines().last().unwrap_or("failed").to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Of the folders a tool trusts, the one `path` is in, or the latest used:
/// a session there gets its account and settings.
fn nearest<'a>(folders: &'a [Folder], path: &Path) -> Option<&'a Folder> {
    let above = folders.iter().filter(|f| path.starts_with(&f.path));
    above
        .max_by_key(|f| f.path.components().count())
        .or(folders.first())
}

/// `path` with the settings a session `a` opens there gets, whether or not it
/// is trusted yet.
pub fn settled_in(a: &dyn Adapter, path: PathBuf) -> Option<Folder> {
    a.trusted(&path).or_else(|| {
        let config = nearest(&a.folders(), &path)?.config.clone();
        Some(Folder { path, config })
    })
}

/// A folder a tool trusts, by its real path, when a new session may open in
/// it: it still exists, and it isn't the whole home directory or above it.
pub fn openable(path: impl AsRef<Path>) -> Option<PathBuf> {
    let p = crate::paths::canonical(path).ok().filter(|p| p.is_dir())?;
    let home = crate::paths::user_home();
    let home = crate::paths::canonical(&home).unwrap_or(home);
    (!home.starts_with(&p)).then_some(p)
}

/// Characters of a command shown to the person who allows it.
const SHOWN: usize = 8000;

/// Bytes of it once the characters nobody can see are written out. Each of
/// those takes up to 13, and the server drops a card over 64 KB without a
/// word; 8000 characters of any other kind fit in this.
const WRITTEN: usize = 4 * SHOWN;

/// The start of `text`, and how many characters are left out.
fn shown(text: &str) -> (String, Option<u32>) {
    let ends = text.char_indices().map(|(at, c)| at + c.len_utf8());
    let ends: Vec<usize> = ends.take(SHOWN).collect();
    let mut start = visible(&text[..ends.last().copied().unwrap_or(0)]);
    let mut fit = ends.len();
    if start.len() > WRITTEN {
        fit = ends.partition_point(|&at| visible(&text[..at]).len() <= WRITTEN);
        start = visible(&text[..fit.checked_sub(1).map_or(0, |last| ends[last])]);
    }
    let more = text.chars().count() - fit;
    let more = (more > 0).then(|| more.try_into().unwrap_or(u32::MAX));
    (start, more)
}

/// A changed file and its lines, `path` as people write it from `folder`.
fn changed(path: &Path, folder: Option<&Path>, before: &str, after: &str) -> AskFile {
    let (removed, added) = lines_changed(before, after);
    AskFile {
        path: written(path, folder),
        added,
        removed,
    }
}

/// `path` as people write it from `folder`; in full when it leads out of
/// there or that can't be told.
fn written(path: &Path, folder: Option<&Path>) -> String {
    let path: PathBuf = folder.unwrap_or(path).join(path).components().collect();
    // Only what is already there has a real path of its own.
    let real = path
        .ancestors()
        .find(|p| p.symlink_metadata().is_ok())
        .and_then(|there| {
            let new = path.strip_prefix(there).ok()?;
            let known = new.components().all(|c| c != Component::ParentDir);
            let there = crate::paths::canonical(there).ok().filter(|_| known)?;
            Some(
                there
                    .components()
                    .chain(new.components())
                    .collect::<PathBuf>(),
            )
        });
    let inside = real.as_ref().zip(folder);
    visible(&match inside.and_then(|(r, f)| r.strip_prefix(f).ok()) {
        Some(inside) => crate::paths::slashed(inside),
        None => crate::paths::tilde(&real.unwrap_or(path)),
    })
}

/// A folder as it is typed in a shell.
fn typed(folder: &Path) -> String {
    let short = crate::paths::tilde(folder);
    let plain = |c: char| c.is_alphanumeric() || "~/._-".contains(c);
    if short.chars().all(plain) {
        return short;
    }
    let path = folder.to_string_lossy();
    let quoted = shlex::try_quote(&path).map(|q| q.into_owned());
    quoted.unwrap_or_else(|_| path.into_owned())
}

/// Told to the session when its owner says no from elsewhere.
const REFUSED: &str =
    "The user said no to this in Imbo. Don't try it another way; ask them what they want instead.";

/// Characters of a tool's own words about a command. They can run to tens of
/// thousands, and a card the server will not take means nobody learns the
/// session is waiting at all, so they are cut short rather than counted.
const WHY_SHOWN: usize = 2000;

/// Why a command is run, in the tool's words, short enough to leave the card
/// room for the command itself.
fn why_shown(text: &str) -> String {
    match text.char_indices().nth(WHY_SHOWN) {
        Some((at, _)) => format!("{}…", visible(&text[..at])),
        None => visible(text),
    }
}

/// A command and why it is run.
fn command(text: &str, why: Option<&str>) -> (&'static str, AskContent) {
    let (command, more) = shown(text);
    let content = AskContent {
        command: Some(command),
        why: why.map(why_shown),
        more,
        ..Default::default()
    };
    ("command", content)
}

/// Another tool and what it is given.
fn other(name: &str, given: &Value) -> (&'static str, AskContent) {
    let given = given.as_object().into_iter().flatten();
    let given = given.map(|(k, v)| match v.as_str() {
        Some(s) => format!("\n{k}: {s}"),
        None => format!("\n{k}: {v}"),
    });
    let (text, more) = shown(&format!("{name}{}", given.collect::<String>()));
    let content = AskContent {
        text: Some(text),
        more,
        ..Default::default()
    };
    ("other", content)
}

/// Lines taken out of and put into `before` to make `after`, but for those
/// both start and end with.
fn lines_changed(before: &str, after: &str) -> (u32, u32) {
    let (a, b): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[same..], &b[same..]);
    let end = a.iter().rev().zip(b.iter().rev());
    let same = end.take_while(|(x, y)| x == y).count();
    ((a.len() - same) as u32, (b.len() - same) as u32)
}

/// `argv` run without the variables that name another session, and with
/// `set` added. Herdr Core can only add variables, so `env` takes them out.
fn clean_argv(set: &[(&str, &Path)], unset: &[&str], argv: &[&str]) -> Vec<String> {
    let mut out = vec!["/usr/bin/env".to_string()];
    for k in ALL.iter().flat_map(|a| a.env_session().iter()).chain(unset) {
        out.extend(["-u".into(), k.to_string()]);
    }
    out.extend(set.iter().map(|(k, v)| format!("{k}={}", v.display())));
    out.extend(argv.iter().map(|a| a.to_string()));
    out
}

/// `clean_argv` for a window the person opens, which starts from their own
/// environment rather than the daemon's.
fn in_a_window(
    folder: &Folder,
    set: &[(&str, &Path)],
    unset: &[&str],
    argv: &[&str],
) -> ResumeCommand {
    let sessions = ALL.iter().flat_map(|a| a.env_session().iter());
    ResumeCommand {
        argv: argv.iter().map(|a| a.to_string()).collect(),
        folder: folder.path.clone(),
        set: set.iter().map(|(k, v)| (k.to_string(), v.into())).collect(),
        unset: sessions.chain(unset).map(|k| k.to_string()).collect(),
    }
}

fn no_record() -> NoResume {
    NoResume::new("record", "No record of this session on this computer.")
}

fn open_elsewhere() -> NoResume {
    NoResume::new(
        "window",
        "It's open in a window that isn't connected to Imbo.",
    )
}

/// A non-empty environment variable.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

/// The command on PATH, as `Install`.
fn on_path(name: &str) -> Install {
    match crate::paths::which(name) {
        Some(p) => Install::Found(p),
        None => Install::Missing,
    }
}

/// The program `bin` of the tool `name`, as `Install`: Imbo works with it
/// from `min` on. One that doesn't tell its version, or not soon, is taken as
/// it is. The daemon looks each time it connects, so only one that was too
/// old is asked again.
fn new_enough(name: &str, bin: PathBuf, min: [u32; 3]) -> Install {
    const LIMIT: Duration = Duration::from_secs(5);
    static PASSED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    if PASSED.lock().unwrap().contains(&bin) {
        return Install::Found(bin);
    }
    let said = run_within(&bin, &["--version"], LIMIT, |_| ()).unwrap_or_default();
    let dotted = |v: [u32; 3]| v.map(|n| n.to_string()).join(".");
    match version_in(&said) {
        Some(v) if v < min => Install::Unsupported(format!(
            "{name} {} is too old; Imbo works with {} or later",
            dotted(v),
            dotted(min)
        )),
        _ => {
            PASSED.lock().unwrap().insert(bin.clone());
            Install::Found(bin)
        }
    }
}

/// The first version in what a tool says of itself.
fn version_in(said: &str) -> Option<[u32; 3]> {
    said.split_whitespace().find_map(|word| {
        let mut parts = word.split(['.', '-', '+']).map(|p| p.parse().ok());
        Some([parts.next()??, parts.next()??, parts.next()??])
    })
}

/// What an App brings along: `on_mac` in one of the two Applications
/// folders, or `on_linux` where its packages put it.
fn in_app(root: &Path, home: &Path, on_mac: &str, on_linux: &str) -> Option<PathBuf> {
    [
        root.join("Applications").join(on_mac),
        home.join("Applications").join(on_mac),
        root.join(on_linux),
    ]
    .into_iter()
    .find(|p| p.exists())
}

/// Where the session each process of `tool` has open is kept, as its hooks
/// last reported it (API-LOCAL-001). On disk, so commands run in that
/// session and a restarted daemon find it.
fn pids_dir(tool: &str) -> PathBuf {
    crate::paths::Home::resolve()
        .state()
        .join("pids")
        .join(tool)
}

/// Note that process `pid` of `tool` has `session_id` open.
fn remember(tool: &str, pid: u32, session_id: &str) {
    let dir = pids_dir(tool);
    if remembered(tool, pid).as_deref() == Some(session_id) {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!(".{pid}.tmp"));
    if std::fs::write(&tmp, session_id).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(pid.to_string()));
    }
}

fn remembered(tool: &str, pid: u32) -> Option<String> {
    std::fs::read_to_string(pids_dir(tool).join(pid.to_string()))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Every running process of `tool` with the session it has open; entries of
/// processes that have exited are removed.
fn remembered_all(tool: &str) -> Vec<(u32, String)> {
    let Ok(dir) = std::fs::read_dir(pids_dir(tool)) else {
        return vec![];
    };
    let mut out = vec![];
    for e in dir.filter_map(|e| e.ok()) {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if !crate::procs::alive(pid) {
            let _ = std::fs::remove_file(e.path());
            continue;
        }
        if let Some(s) = remembered(tool, pid) {
            out.push((pid, s));
        }
    }
    out
}

/// In place of a session ID in `remembered_dirs`.
const CONNECTED: &str = "-";

/// Process `pid` of `tool` no longer has `session_id` open.
fn forget(tool: &str, pid: u32, session_id: &str) {
    if remembered(tool, pid).as_deref() == Some(session_id) {
        let _ = std::fs::remove_file(pids_dir(tool).join(pid.to_string()));
    }
}

/// Where a tool's sessions keep their records, one `<session id> <dir>` line
/// each in `state/<file>`, so a closed one can be found again (FLOW-WAKE).
/// A directory Imbo was connected in has one with `CONNECTED` for the ID.
fn remembered_dirs(file: &str) -> String {
    let path = crate::paths::Home::resolve().state().join(file);
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The same by session, the latest last.
fn dirs_by_session(file: &str) -> Vec<(String, PathBuf)> {
    let text = remembered_dirs(file);
    let lines = text.lines().filter_map(|l| l.split_once(' '));
    lines.map(|(id, dir)| (id.into(), dir.into())).collect()
}

fn remember_dir(file: &str, session_id: &str, dir: &Path) {
    let known = remembered_dirs(file);
    let line = format!("{session_id} {}", dir.to_string_lossy());
    if !known.lines().any(|l| l == line) {
        let state = crate::paths::Home::resolve().state();
        let _ = std::fs::create_dir_all(&state);
        let _ = std::fs::write(state.join(file), format!("{known}{line}\n"));
    }
}

/// API-LOCAL-001 from a hook: `session_id` is open in the tool process
/// `pid`.
async fn hook_register(tool: &str, session_id: &str, pid: u32) {
    let req = LocalRequest::Register {
        tool: tool.into(),
        session_id: session_id.into(),
        messaging_socket: None,
        messaging_token: None,
        pid,
        config_dir: None,
    };
    let _ = Local::new().send_with(&req, Duration::from_secs(1)).await;
}

/// API-LOCAL-003 from a hook: messages sent back to the server, as context
/// for the turn of at most `limit` characters; `None` when there are none
/// or anything fails.
async fn hook_context(tool: &str, session_id: &str, limit: usize) -> Option<String> {
    let req = LocalRequest::HookPrompt {
        tool: tool.into(),
        session_id: session_id.into(),
        limit: Some(limit),
    };
    let res = tokio::time::timeout(
        Duration::from_secs(8),
        Local::new().send_with(&req, Duration::from_secs(1)),
    )
    .await
    .ok()?
    .ok()
    .filter(|r| r.ok)?;
    res.body.get("context")?.as_str().map(str::to_string)
}

/// API-LOCAL-011 from a stop hook: whether to ask the agent for a listener
/// before the turn ends. `again` when a stop hook already kept this turn
/// going. `false` when anything fails, so the turn ends.
async fn needs_listener(tool: &str, session_id: &str, again: bool) -> bool {
    let req = LocalRequest::Listening {
        tool: tool.into(),
        session_id: session_id.into(),
    };
    let Ok(res) = Local::new().send_with(&req, Duration::from_secs(1)).await else {
        return false;
    };
    match serde_json::from_value::<ListenerStatus>(res.body) {
        Ok(st) if res.ok => ask_for_listener(&st, again),
        _ => false,
    }
}

/// No listener waits, and the session's listeners haven't been crashing. A
/// turn is asked once, and again only when the listener it started has
/// already handed over messages: the agent dealt with those in the same
/// turn, and nothing listens any more.
fn ask_for_listener(st: &ListenerStatus, again: bool) -> bool {
    !st.listening && !st.stalled && (!again || st.handed)
}

/// What the agent writes as the description of the background `imbo wait`
/// (API-LOCAL-011): the wake turn shows it, and it says where the messages
/// are.
const WAKE: &str = "Imbo: new messages. Call the inbox tool to fetch them.";

/// `channel` of a tool that listens: without a listener, messages wait for
/// the next prompt.
fn listen_channel(tool: &str, session_id: &str) -> &'static str {
    if crate::daemon::listen::waiting(tool, session_id) {
        "listen"
    } else {
        "prompt_hook"
    }
}

/// Whether `command`, from a tool's hook config, is one `imbo setup`
/// wrote for `tool` and this Imbo home.
fn our_hook(command: &str, home: &Home, tool: &str) -> bool {
    command.contains(&format!(" hook {tool} "))
        && if home.is_primary() {
            !command.starts_with("IMBO_HOME=")
        } else {
            command.contains(&*home.dir.to_string_lossy())
        }
}

/// The nearest process above this one that `tool` has a session for.
fn ancestor_session(tool: &str) -> Option<(u32, String)> {
    crate::procs::ancestors()
        .into_iter()
        .find_map(|pid| remembered(tool, pid).map(|s| (pid, s)))
}

/// A message put in through such a socket is taken within this: a session just
/// opened may hold it up to 20 s, until it has Imbo's tools to answer with. The
/// server sends one again after 30 s.
const TAKEN_WITHIN: Duration = Duration::from_secs(25);

/// One JSON line to a socket that Imbo's extension or plugin listens on
/// inside a tool, and the one-line answer; `Err` when there is none within
/// `within` or it says `ok: false`.
async fn socket_call(path: &str, req: &Value, within: Duration) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let exchange = async {
        let mut s = imbo_proto::socket::connect(path)
            .await
            .map_err(|e| format!("connect {path}: {e}"))?;
        let mut line = serde_json::to_vec(req).unwrap_or_default();
        line.push(b'\n');
        s.write_all(&line)
            .await
            .map_err(|e| format!("write: {e}"))?;
        let mut answer = String::new();
        BufReader::new(s)
            .read_line(&mut answer)
            .await
            .map_err(|e| format!("read: {e}"))?;
        let v: Value = serde_json::from_str(&answer).map_err(|_| "no answer".to_string())?;
        match v["ok"].as_bool() {
            Some(true) => Ok(v),
            _ => Err(v["error"].as_str().unwrap_or("refused").to_string()),
        }
    };
    tokio::time::timeout(within, exchange)
        .await
        .map_err(|_| "timed out".to_string())?
}

/// Another tool's SQLite database, read-only. Its WAL is read too, so rows
/// written a moment ago show; close it soon so the tool can checkpoint.
fn open_ro(path: &Path) -> Option<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = rusqlite::Connection::open_with_flags(path, flags).ok()?;
    db.busy_timeout(Duration::from_millis(500)).ok()?;
    Some(db)
}

/// The nearest process above this one that isn't a shell: the tool that
/// runs this hook or command.
fn tool_process() -> Option<u32> {
    crate::procs::ancestors()
        .into_iter()
        .find(|p| !crate::procs::is_shell(*p))
}

/// A tool's JSON config; a missing or empty file reads as `{}`.
fn read_json(path: &Path) -> Result<Value, String> {
    as_json(&read_text(path)?)
}

/// A tool's config file; a missing one reads as an empty one.
fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        text => text.map_err(|e| e.to_string()),
    }
}

fn as_json(text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    if !v.is_object() {
        return Err("not a JSON object".into());
    }
    Ok(v)
}

/// Replace a tool's JSON config in one step, so the tool never reads half
/// a file.
fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    let mut text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    text.push('\n');
    write_text(path, &text)
}

/// Replace a tool's config file in one step.
fn write_text(path: &Path, text: &str) -> Result<(), String> {
    // A config kept elsewhere through a link stays there.
    let real = crate::paths::canonical(path).unwrap_or_else(|_| path.to_path_buf());
    let path = real.as_path();
    let dir = path.parent().ok_or("no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp = dir.join(format!(".{name}.imbo-tmp"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Read `path`, let `edit` change it, and write it back when it changed.
/// When the file can't be read as JSON nothing is written and the error
/// says what to add by hand (FLOW-LOGIN S7).
fn edit_json(
    path: &Path,
    by_hand: &str,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    let fail = |e: String| {
        format!(
            "Couldn't edit {} ({e}). Add this yourself: {by_hand}",
            crate::paths::tilde(path)
        )
    };
    let mut v = read_json(path).map_err(fail)?;
    let before = v.clone();
    edit(v.as_object_mut().expect("read_json returns an object")).map_err(fail)?;
    if v != before {
        write_json(path, &v).map_err(fail)?;
    }
    Ok(())
}

/// `parent[key]` as an object, created when missing.
fn object<'a>(
    parent: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    parent
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("`{key}` isn't an object"))
}

/// Remove `parent[key]` when it is an empty object or list.
fn drop_empty(parent: &mut Map<String, Value>, key: &str) {
    let empty = match parent.get(key) {
        Some(Value::Object(m)) => m.is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        _ => false,
    };
    if empty {
        parent.remove(key);
    }
}

/// Put Imbo's hook for `event` in `events`, replacing the one an earlier
/// setup wrote; `None` only takes it out.
fn set_hook(
    events: &mut Map<String, Value>,
    event: &str,
    home: &Home,
    tool: &str,
    command: Option<&str>,
) -> Result<(), String> {
    let groups = events
        .entry(event)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| format!("the `{event}` hooks aren't a list"))?;
    for g in groups.iter_mut() {
        if let Some(Value::Array(hooks)) = g.get_mut("hooks") {
            hooks.retain(|h| {
                !h["command"]
                    .as_str()
                    .is_some_and(|c| our_hook(c, home, tool))
            });
        }
    }
    groups.retain(|g| g["hooks"].as_array().is_none_or(|h| !h.is_empty()));
    if let Some(command) = command {
        groups
            .push(json!({ "hooks": [ { "type": "command", "command": command, "timeout": 15 } ] }));
    }
    drop_empty(events, event);
    Ok(())
}

/// Add `rule` to `permissions.allow` of a tool's settings, once, or take it
/// out.
fn allow_rule(root: &mut Map<String, Value>, rule: &str, add: bool) -> Result<(), String> {
    if !add && !root.contains_key("permissions") {
        return Ok(());
    }
    let rules = object(root, "permissions")?
        .entry("allow")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("`permissions.allow` isn't a list")?;
    let has = rules.iter().any(|r| r == rule);
    if add && !has {
        rules.push(json!(rule));
    } else if !add {
        rules.retain(|r| r != rule);
    }
    Ok(())
}

/// Put back what Imbo replaced, unless the user changed it since.
fn put_back(text: &str, section: &str, key: &str, before: &Value) -> String {
    match before[format!("{section}.{key}")].as_str() {
        Some(was) => set_key(text, section, key, was).0,
        None => drop_key(text, section, key),
    }
}

/// Lines of `[section]`, as the range after its header.
fn table(lines: &[&str], section: &str) -> Option<(usize, usize)> {
    let head = lines
        .iter()
        .position(|l| l.trim() == format!("[{section}]"))?;
    let end = lines[head + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| head + 1 + i);
    Some((head, end))
}

/// The lines `key` takes in `lines[range]`, a list that runs over several
/// lines included.
fn key_lines(lines: &[&str], range: (usize, usize), key: &str) -> Option<(usize, usize)> {
    let at = (range.0 + 1..range.1).find(|i| {
        lines[*i]
            .trim_start()
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })?;
    let value = lines[at].split_once('=').map_or("", |(_, v)| v).trim();
    if !value.starts_with('[') || value.contains(']') {
        return Some((at, at + 1));
    }
    let close = (at + 1..range.1)
        .find(|i| lines[*i].contains(']'))
        .unwrap_or(at);
    Some((at, close + 1))
}

/// Set `key` in a TOML `[section]` to `value`, writing the table or the key
/// when it isn't there yet; the second value is what was there before. For
/// tools whose own `config set` can't reach a nested key.
fn set_key(config: &str, section: &str, key: &str, value: &str) -> (String, Option<String>) {
    let lines: Vec<&str> = config.lines().collect();
    let line = format!("{key} = {value}");
    let Some(range) = table(&lines, section) else {
        let mut text = config.trim_end().to_string();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!("[{section}]\n{line}\n"));
        return (text, None);
    };
    let Some((from, to)) = key_lines(&lines, range, key) else {
        let mut out = lines[..=range.0].to_vec();
        out.push(&line);
        out.extend(&lines[range.0 + 1..]);
        return (joined(&out, config), None);
    };
    let was = lines[from..to]
        .iter()
        .map(|l| l.split_once('=').map_or(*l, |(_, v)| v))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    let mut out = lines[..from].to_vec();
    out.push(&line);
    out.extend(&lines[to..]);
    (joined(&out, config), Some(was))
}

/// Take `key` out of `[section]`, and the table with it once it is empty.
fn drop_key(config: &str, section: &str, key: &str) -> String {
    let lines: Vec<&str> = config.lines().collect();
    let Some(range) = table(&lines, section) else {
        return config.to_string();
    };
    let Some((from, to)) = key_lines(&lines, range, key) else {
        return config.to_string();
    };
    let alone =
        (range.0 + 1..range.1).all(|i| (from..to).contains(&i) || lines[i].trim().is_empty());
    let (from, to) = if alone {
        // The table header was written with a blank line before it; take that back too.
        let head = range.0 - usize::from(range.0 > 0 && lines[range.0 - 1].trim().is_empty());
        (head, range.1)
    } else {
        (from, to)
    };
    let mut out = lines[..from].to_vec();
    out.extend(&lines[to..]);
    joined(&out, config)
}

fn joined(lines: &[&str], like: &str) -> String {
    let mut s = lines.join("\n");
    if like.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// `imbo` as a hook command, with `IMBO_HOME` for a second home (tests).
fn hook_command(home: &crate::paths::Home, args: &str) -> String {
    let exe = sh_quote(&crate::paths::exe().to_string_lossy());
    if home.is_primary() {
        format!("{exe} {args}")
    } else {
        format!(
            "IMBO_HOME={} {exe} {args}",
            sh_quote(&home.dir.to_string_lossy())
        )
    }
}

/// Environment for Imbo's MCP server in a tool's config (ADR-018).
fn server_env(home: &crate::paths::Home, tool: &str) -> Map<String, Value> {
    let mut env = Map::new();
    env.insert("IMBO_HOST".into(), json!(tool));
    if !home.is_primary() {
        env.insert("IMBO_HOME".into(), json!(home.dir.to_string_lossy()));
    }
    env
}

pub fn sh_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+:=@".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// A hook's stdin as JSON; `{}` when there is none.
pub fn read_stdin() -> Value {
    use std::io::Read;
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    serde_json::from_str(&input).unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOML: &str = "provider = \"deepseek\"\n\n[control_socket]\nenabled = false\n\n[tools]\nalways_load = [\n  \"mine\",\n]\n\n[projects.\"/w\"]\ntrust_level = \"trusted\"\n";

    #[test]
    fn reads_the_version_a_tool_says() {
        assert_eq!(version_in("2.1.187 (Claude Code)"), Some([2, 1, 187]));
        assert_eq!(version_in("codex-cli 0.181.0-alpha.3\n"), Some([0, 181, 0]));
        assert_eq!(version_in("codex-cli dev"), None);
        assert_eq!(version_in(""), None);
    }

    /// The card has to reach the account at all, so the tool's own words
    /// about a command are cut without a count.
    #[test]
    fn a_long_explanation_is_cut_so_the_card_still_fits() {
        let (_, content) = super::command("ls", Some(&"长".repeat(super::WHY_SHOWN + 5)));
        let why = content.why.unwrap();
        assert_eq!(why.chars().count(), super::WHY_SHOWN + 1);
        assert!(why.ends_with('…'));
        let (_, content) = super::command("ls", Some("列出文件\u{202E}"));
        assert_eq!(content.why.as_deref(), Some("列出文件⟨U+202E⟩"));
    }

    #[test]
    fn a_command_nobody_can_see_is_cut_by_its_size_once_written_out() {
        let (start, more) = super::shown(&"\u{200B}".repeat(super::SHOWN + 5));
        let marks = super::WRITTEN / "⟨U+200B⟩".len();
        assert_eq!(start, "⟨U+200B⟩".repeat(marks));
        assert_eq!(more, Some((super::SHOWN + 5 - marks) as u32));
        // Four bytes each, the most a character people can see takes.
        let emoji = "😀".repeat(super::SHOWN);
        assert_eq!(super::shown(&emoji), (emoji, None));
        assert_eq!(super::shown(""), (String::new(), None));
    }

    /// The most a card can come to: marks of 13 bytes, and quotes, which
    /// JSON writes with two.
    #[test]
    fn a_card_always_fits_what_the_server_takes() {
        let tags = "\u{E0041}".repeat(super::SHOWN);
        let mixed = "\u{E0041}".repeat(2000) + &"\"".repeat(6000);
        for text in [&tags, &mixed] {
            let (_, content) = super::command(text, Some(&tags));
            let size = serde_json::to_string(&content).unwrap().len();
            assert!(size <= 64 * 1024, "{size}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_is_short_only_when_it_stays_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("imbo-written-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("w/src")).unwrap();
        let dir = crate::paths::canonical(dir).unwrap();
        let w = dir.join("w");
        std::os::unix::fs::symlink(&dir, w.join("up")).unwrap();
        std::os::unix::fs::symlink(dir.join("none"), w.join("lost")).unwrap();
        for (path, inside) in [
            ("src/new/a.rs", Some("src/new/a.rs")),
            ("src/../b.rs", Some("b.rs")),
            ("../c.rs", None),
            ("new/../../c.rs", None),
            ("up/c.rs", None),
            ("lost", None),
            ("lost/", None),
        ] {
            for path in [w.join(path), path.into()] {
                let shown = super::written(&path, Some(&w));
                match inside {
                    Some(inside) => assert_eq!(shown, inside),
                    None => assert!(shown.starts_with(['/', '~']), "{shown}"),
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_path_is_short_only_when_it_stays_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("imbo-written-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(r"w\src")).unwrap();
        let dir = crate::paths::canonical(dir).unwrap();
        for (path, inside) in [
            (r"src\new\a.rs", Some("src/new/a.rs")),
            ("SRC/a.rs", Some("src/a.rs")),
            (r"src\..\b.rs", Some("b.rs")),
            (r"..\c.rs", None),
            (r"new\..\..\c.rs", None),
            (r"\c.rs", None),
            (r"C:\Windows\win.ini", None),
        ] {
            let shown = super::written(Path::new(path), Some(&dir.join("w")));
            match inside {
                Some(inside) => assert_eq!(shown, inside),
                None => assert!(shown.starts_with("~/") || &shown[1..3] == ":/", "{shown}"),
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_lines_that_differ_count() {
        for (before, after, counts) in [
            ("1\n2\n3\n", "1\ntwo\n2.5\n3\n", (1, 2)),
            ("", "a\nb\n", (0, 2)),
            ("a\nb", "", (2, 0)),
            ("a\na", "a\na\na", (0, 1)),
            ("same", "same", (0, 0)),
        ] {
            assert_eq!(super::lines_changed(before, after), counts, "{before:?}");
        }
    }

    #[test]
    fn a_toml_key_is_replaced_and_put_back() {
        let (text, was) = set_key(TOML, "control_socket", "enabled", "true");
        assert_eq!(was.as_deref(), Some("false"));
        assert!(text.contains("[control_socket]\nenabled = true\n"));
        assert!(text.contains("trust_level = \"trusted\""));
        let back = put_back(
            &text,
            "control_socket",
            "enabled",
            &json!({ "control_socket.enabled": was }),
        );
        assert_eq!(back, TOML);
    }

    #[test]
    fn a_toml_table_goes_away_with_the_key_imbo_added() {
        let plain = "provider = \"deepseek\"\n";
        let (text, was) = set_key(plain, "control_socket", "enabled", "true");
        assert_eq!(was, None);
        assert_eq!(
            text,
            "provider = \"deepseek\"\n\n[control_socket]\nenabled = true\n"
        );
        assert_eq!(drop_key(&text, "control_socket", "enabled"), plain);
    }

    fn agent(var: &str, value: &str) -> Option<Unsure> {
        other_agent(|k| (k == var).then(|| value.to_string()), |_| false)
    }

    fn found(name: &'static str, mark: &str) -> Option<Unsure> {
        Some(Unsure::Tool {
            name,
            mark: mark.into(),
        })
    }

    #[test]
    fn mistral_vibe_is_not_the_person() {
        assert_eq!(
            agent("VIBE_SESSION", "1"),
            found("Mistral Vibe", "VIBE_SESSION=1")
        );
    }

    #[test]
    fn letta_is_not_the_person() {
        assert_eq!(
            agent("LETTA_AGENT_ID", "agent-local-0"),
            found("Letta", "LETTA_AGENT_ID=agent-local-0")
        );
    }

    #[test]
    fn continue_is_not_the_person() {
        let args = |l: &[&str]| l.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let tool = |l: &[&str]| other_agent(|_| None, |p| runs(&args(l), p));
        let cn = found("Continue", "started by cn");
        assert_eq!(tool(&["node", "/home/me/.npm-global/bin/cn", "--auto"]), cn);
        assert_eq!(tool(&["node", "--no-warnings", "/opt/bin/cn"]), cn);
        assert_eq!(tool(&["/usr/local/bin/cn"]), cn);
        assert_eq!(tool(&["vim", "cn"]), None);
        assert_eq!(tool(&["node", "server.js", "cn"]), None);
        assert_eq!(tool(&[]), None);
    }

    #[test]
    fn ai_agent_is_not_the_person() {
        assert_eq!(
            agent("AI_AGENT", "crush"),
            found("an AI tool", "AI_AGENT=crush")
        );
    }

    #[test]
    fn agent_is_not_the_person() {
        assert_eq!(agent("AGENT", "goose"), found("an AI tool", "AGENT=goose"));
        assert_eq!(agent("AGENT", "1"), found("an AI tool", "AGENT=1"));
    }

    #[test]
    fn without_marks_the_person_acts() {
        assert_eq!(other_agent(|_| None, |_| false), None);
        for off in ["", "0", "false", "False"] {
            assert_eq!(agent("AGENT", off), None);
            assert_eq!(agent("AI_AGENT", off), None);
        }
    }

    #[test]
    fn a_long_command_is_cut_between_characters() {
        assert_eq!(super::shown("好"), ("好".into(), None));
        let (start, more) = super::shown(&"好".repeat(super::SHOWN + 5));
        assert_eq!((start.chars().count(), more), (super::SHOWN, Some(5)));
    }

    #[test]
    fn a_turn_is_asked_again_only_after_its_listener_handed_messages_over() {
        let none = ListenerStatus::default();
        let handed = ListenerStatus {
            handed: true,
            ..Default::default()
        };
        assert!(ask_for_listener(&none, false));
        assert!(!ask_for_listener(&none, true));
        assert!(ask_for_listener(&handed, true));
        for st in [
            ListenerStatus {
                listening: true,
                ..handed.clone()
            },
            ListenerStatus {
                stalled: true,
                ..handed
            },
        ] {
            assert!(!ask_for_listener(&st, false) && !ask_for_listener(&st, true));
        }
    }

    #[test]
    fn hooks_are_replaced_and_taken_out_leaving_others() {
        let home = Home {
            dir: crate::paths::user_home().join(".imbo"),
        };
        let mut events = json!({
            "Stop": [
                { "hooks": [ { "type": "command", "command": "/old/imbo hook zcode Stop" } ] },
                { "hooks": [ { "type": "command", "command": "my-stop.sh" } ] }
            ]
        });
        let events = events.as_object_mut().unwrap();
        set_hook(
            events,
            "Stop",
            &home,
            "zcode",
            Some("/new/imbo hook zcode Stop"),
        )
        .unwrap();
        let commands: Vec<_> = events["Stop"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["hooks"][0]["command"].as_str().unwrap())
            .collect();
        assert_eq!(commands, ["my-stop.sh", "/new/imbo hook zcode Stop"]);
        set_hook(events, "Stop", &home, "zcode", None).unwrap();
        set_hook(events, "UserPromptSubmit", &home, "zcode", None).unwrap();
        assert_eq!(
            Value::Object(events.clone()),
            json!({ "Stop": [ { "hooks": [ { "type": "command", "command": "my-stop.sh" } ] } ] })
        );
    }

    #[test]
    fn allow_rule_is_added_once_and_removed() {
        const RULE: &str = "Mcp(imbo:*)";
        let mut v = json!({ "permissions": { "allow": ["Shell(ls)"], "deny": [] }, "model": "x" });
        let root = v.as_object_mut().unwrap();
        allow_rule(root, RULE, true).unwrap();
        allow_rule(root, RULE, true).unwrap();
        assert_eq!(root["permissions"]["allow"], json!(["Shell(ls)", RULE]));
        allow_rule(root, RULE, false).unwrap();
        assert_eq!(root["permissions"]["allow"], json!(["Shell(ls)"]));
        let mut empty = Map::new();
        allow_rule(&mut empty, RULE, false).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn every_tool_is_told_by_its_own_processes() {
        for a in ALL {
            for known in a.processes() {
                let program = match known.strip_prefix('/') {
                    Some(_) => format!("/somewhere{known}run"),
                    None => format!("/somewhere/{known}"),
                };
                assert_eq!(
                    tool_of(&[program.clone().into()]).map(|a| a.name()),
                    Some(a.name()),
                    "{program}"
                );
            }
        }
    }

    #[test]
    fn a_name_others_go_by_too_needs_the_path() {
        for (program, tool) in [
            ("/usr/local/bin/agent", None),
            ("/usr/local/bin/cmd", None),
            ("/usr/local/bin/node", None),
            ("/h/.grok/downloads/agent-host-2.0.25", Some("Grok Build")),
            (
                "/h/.local/share/cursor-agent/versions/1/node",
                Some("Cursor"),
            ),
            (
                "/h/lib/node_modules/command-code/dist/index.mjs",
                Some("Command Code"),
            ),
        ] {
            let found = tool_of(&[program.into()]).map(|a| a.name());
            assert_eq!(found, tool, "{program}");
        }
    }

    /// What `run` prints first is the number of a process it started.
    #[cfg(unix)]
    fn tool_around(mut run: std::process::Command) -> Option<&'static str> {
        use std::io::BufRead;
        let mut run = run.stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut pid = String::new();
        let mut out = std::io::BufReader::new(run.stdout.take().unwrap());
        out.read_line(&mut pid).unwrap();
        let found = runs_inside(pid.trim().parse().unwrap());
        run.kill().unwrap();
        run.wait().unwrap();
        found
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_counts_whatever_version_and_wherever_it_is() {
        use std::os::unix::process::CommandExt;
        let titled = |title: &str| {
            let mut run = std::process::Command::new("/bin/sh");
            run.arg0(title).args(["-c", "sleep 5 & echo $!; wait"]);
            tool_around(run)
        };
        assert_eq!(titled("codex"), Some("Codex"));
        assert_eq!(titled("kimi-code"), Some("Kimi Code"));

        let dir = std::env::temp_dir().join(format!("imbo-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("pi");
        std::fs::write(&script, "sleep 5 & echo $!; wait").unwrap();
        std::os::unix::fs::symlink(&script, dir.join("p")).unwrap();
        for called in ["pi", "p"] {
            let mut run = std::process::Command::new("/bin/sh");
            run.arg(dir.join(called));
            assert_eq!(tool_around(run), Some("pi"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
