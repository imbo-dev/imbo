//! Line-delimited JSON spoken on `~/.imbo/daemon.sock` (API-LOCAL-001..011).
//! Client, MCP process and daemon are the same binary, so this is not a
//! public contract.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{FolderLook, JobReport, SpawnTool};
use crate::problem::Problem;

/// Items `from` to `to`, from 1, of forwarded chat: the message's own when
/// `within` is empty, or the one inside that item (`3`, `3.1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardPart {
    pub within: String,
    pub from: usize,
    pub to: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LocalRequest {
    /// API-LOCAL-001: a session's tool process or hook announces it.
    Register {
        tool: String,
        session_id: String,
        messaging_socket: Option<String>,
        messaging_token: Option<String>,
        pid: u32,
        /// Claude Code's config directory for the session; older tool
        /// processes don't send it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_dir: Option<String>,
    },
    /// API-LOCAL-002: forward one REST call with the device token.
    Call {
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Value>,
        /// `<tool>:<session_id>`; absent means the person.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<String>,
        /// Absolute path of a JPEG or PNG the daemon sends as the request
        /// body instead of `body`, as `imbo group avatar` does (API-056).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        picture: Option<String>,
        /// The unread messages this gets count as read only once one more
        /// line on this connection says that they were given to the reader.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirm: bool,
    },
    /// API-LOCAL-003: a prompt or tool hook asks for messages sent back to
    /// the server.
    HookPrompt {
        tool: String,
        session_id: String,
        /// Longest context the tool accepts, in characters.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// API-LOCAL-008: upload one local file (absolute path); the body is
    /// the `FileView`.
    UploadFile {
        path: String,
    },
    /// API-LOCAL-009: download a message's attachments (or one of them)
    /// into `~/.imbo/files/<message_id>/`; the body is a `FetchResponse`.
    FetchFiles {
        message_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_id: Option<uuid::Uuid>,
        /// Those of the chat it forwards, for these items.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forward: Option<ForwardPart>,
    },
    /// API-LOCAL-010: a listener waits for the session's next messages. The
    /// connection stays open; the daemon answers with one `WaitReply` line
    /// and, when it carries text, expects one line back once it is printed.
    Wait {
        tool: String,
        session_id: String,
        /// The tool's main process; the listener ends when it does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
    },
    /// API-LOCAL-011: is a listener waiting for this session? The body is
    /// a `ListenerStatus`.
    Listening {
        tool: String,
        session_id: String,
    },
    /// The turn was aborted: drop the session's waiting listener, which
    /// ends without output (API-LOCAL-010).
    Unlisten {
        tool: String,
        session_id: String,
    },
    /// What a session says about the job it was opened for; the daemon
    /// checks a result against the job's schema. The body is the `JobView`,
    /// or null when the report waits here for the server.
    Report {
        tool: String,
        session_id: String,
        report: JobReport,
    },
    /// A tool asks before it runs a command or changes files (FLOW-ASK).
    /// The connection stays open until the daemon answers with one
    /// `AskReply` line. The hook asks again as the same `ask_id` when the
    /// daemon restarts.
    Ask {
        ask_id: uuid::Uuid,
        tool: String,
        session_id: String,
        /// The tool's own name for what it is about to use, and what it
        /// gives it.
        name: String,
        input: Value,
        /// A helper the session started asks, not the session itself.
        #[serde(default)]
        helper: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transcript: Option<PathBuf>,
        /// The tool's own prompt is open beside the card: the asker says how
        /// it ended with one `AskEnd` line, after the answer when it got one.
        #[serde(default)]
        beside: bool,
        /// With `beside`, the folder the session was opened in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<PathBuf>,
        /// The one it is in now, when it has moved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        now: Option<PathBuf>,
    },
    /// What a session is at (FLOW-ACTIVITY), from Imbo's extension in its
    /// tool.
    At {
        tool: String,
        session_id: String,
        #[serde(flatten)]
        at: At,
    },
    /// Imbo's helper beside a window of a tool, `pid`, whose plugin can
    /// change what it runs on (FLOW-MODEL). The connection stays open: the
    /// daemon writes `Errand`s, one a line, and takes a `RunsOn` a line.
    Attend {
        tool: String,
        pid: u32,
    },
    /// What Imbo's plugin in the window says.
    RunsOn {
        tool: String,
        pid: u32,
        #[serde(flatten)]
        says: RunsOn,
    },
    /// What a new session here could be opened with. The body is a
    /// `ModelsResponse`.
    Models {
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Ask before everything in this folder again.
    AskAgain {
        folder: PathBuf,
    },
    /// Let the account's owner open sessions here from elsewhere, or no
    /// longer (`imbo spawn on`).
    AllowPhone {
        on: bool,
    },
    /// The folders on this computer. The body is a `FoldersResponse`.
    Folders {
        #[serde(flatten)]
        look: FolderLook,
    },
    /// The desktop App on this computer is about to open a session with
    /// this `client_msg_id`: it opens whether or not that is allowed from
    /// elsewhere, and without asking about the folder.
    OpenHere {
        client_msg_id: String,
    },
    /// Whether a session may open in a folder nobody has used before, one
    /// of `DaemonStatus::folder_asks`.
    AnswerFolder {
        id: uuid::Uuid,
        allow: bool,
    },
    /// Which of these sessions, closed now, can go on in a terminal window
    /// here. The body is a list of `CanResume`, in the same order.
    CanResume {
        sessions: Vec<ResumeKey>,
    },
    /// Go on with a closed session in a terminal window, in the folder it
    /// was opened in. Nothing else opens it from here on until it is online,
    /// its tool has ended, or nobody has come with the window's ticket for
    /// two minutes. Refused with the `reason` and `detail` of a `NoResume`.
    Resume {
        tool: String,
        session_id: String,
    },
    /// The window is up: what to become in it. A ticket is good for once;
    /// `pid` stays the tool's. The body is a `ResumeCommand`; refused as
    /// `Resume` is.
    TakeResume {
        ticket: uuid::Uuid,
        pid: u32,
    },
    /// The tools installed on this computer, looked for anew. The body is a
    /// list of `LocalTool`. A login shell is asked first where else commands
    /// are, which can take 15 seconds; `quick` leaves that out.
    FindTools {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        quick: bool,
    },
    /// Connect one of them. `more` is the person's answer about its
    /// `MoreChange`, left out until they gave one. The body is a
    /// `ToolConnected`.
    ConnectTool {
        tool: String,
        /// In which of its `LocalTool::homes`, by path. Without one it is
        /// the folder the daemon itself would use.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        home: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        more: Option<bool>,
    },
    /// Take Imbo out of a tool: of these of its folders, or of all of them
    /// without `homes`. The body is a `ToolDisconnected`.
    DisconnectTool {
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        homes: Option<Vec<String>>,
    },
    /// The folder the person says a tool keeps its settings in. The body is
    /// its `ToolHome`, with the path it has in the list when it's there
    /// already, or null when it has no settings of that tool.
    CheckHome {
        tool: String,
        path: String,
    },
    /// The tools connected on this computer changed, as `Home::tools` has
    /// them; the daemon tells the server.
    ToolsChanged,
    /// Pin a session that has no live tool behind it (tests and demos).
    FakeSession {
        tool: String,
        session_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<PathBuf>,
        #[serde(default)]
        remove: bool,
    },
    /// Daemon state for `imbo status`.
    Status,
    /// Re-read credentials and reconnect (after login or logout).
    Reload,
    /// The desktop App signed in: this computer's old sign-in ends, then
    /// this one takes over, open sessions with it.
    SignIn {
        server: String,
        token: String,
        device_id: uuid::Uuid,
        account_id: i32,
        name: String,
        email: String,
    },
    /// End this computer's sign-in, on the server and here.
    SignOut,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalResponse {
    pub ok: bool,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub body: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
}

impl LocalResponse {
    pub fn ok(status: u16, body: Value, unread: Option<u32>) -> Self {
        Self {
            ok: true,
            status,
            body,
            unread,
            problem: None,
        }
    }

    pub fn err(p: Problem) -> Self {
        Self {
            ok: false,
            status: p.status,
            body: Value::Null,
            unread: None,
            problem: Some(p),
        }
    }
}

/// What a listener gets back from API-LOCAL-010.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WaitReply {
    /// Messages to print; `None` when the listener should end quietly
    /// (replaced, withdrawn, or the session already has one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Another listener is already waiting for this session.
    #[serde(default)]
    pub already: bool,
}

/// API-LOCAL-011.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListenerStatus {
    pub listening: bool,
    /// The session's last 3 listeners each ended within 60 s without
    /// handing over anything: stop asking the agent to start another.
    #[serde(default)]
    pub stalled: bool,
    /// A listener has handed over messages since this was last asked.
    #[serde(default)]
    pub handed: bool,
}

/// How an ask ended; `None` leaves it to the tool's own prompt.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<bool>,
}

/// How an ask with the tool's own prompt beside it ended: with neither,
/// nobody can answer it any more.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskEnd {
    /// The tool took the owner's answer.
    #[serde(default)]
    pub heard: bool,
    /// What was answered at the tool's prompt.
    #[serde(default)]
    pub allow: Option<bool>,
}

/// What a session is at, all of it each time.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct At {
    pub busy: bool,
    /// Since when it is, or isn't.
    pub since: DateTime<Utc>,
    /// The turn waits for the person at the computer.
    #[serde(default)]
    pub waits: bool,
    /// The newest one of the turn.
    #[serde(default)]
    pub step: Option<AtStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AtStep {
    /// The tool's own name for it, and what it is given.
    pub name: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub ended: Option<DateTime<Utc>>,
}

/// What the daemon wants of a tool's window. Helpers from before an update
/// stay until their window closes, so this only ever gets more.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Errand {
    /// Say what models there are to go on with.
    List { id: uuid::Uuid },
    /// Go on with these; what is left out stays.
    Set {
        id: uuid::Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// Compact the context; only to a plugin that said it `compacts`. With
    /// `later` in the answer it was at a turn, and nothing was done.
    Compact { id: uuid::Uuid },
    /// Another helper is there now: end.
    Leave,
}

/// What a window runs on, said by itself or in answer to an `Errand`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RunsOn {
    /// The errand's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<uuid::Uuid>,
    /// What it goes on with from here, by the tool's own names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The turn it is at ends as it began.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub later: bool,
    /// The errand came to nothing, in the tool's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its plugin takes a `Compact`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacts: bool,
    /// To `List`: the models as the tool lists them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offers: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResumeKey {
    pub tool: String,
    pub session_id: String,
}

/// Whether a closed session can go on in a terminal window: when `no` is
/// left out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CanResume {
    pub tool: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no: Option<NoResume>,
}

/// Why a session can't go on in a terminal window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoResume {
    /// One of [`NO_RESUME`].
    pub reason: String,
    pub why: String,
}

/// `system`: this computer isn't a Mac. `tool`: Imbo can't do it for this
/// tool. `program`: the tool isn't installed. `record`: the tool has no
/// record of the session here. `folder`: its folder is gone. `online`: it is
/// open and connected to Imbo. `window`: it is open somewhere that isn't.
/// `waking`: Imbo is opening it in the background. `opening`: a terminal
/// window is coming up for it, or its tool is starting there. `ticket`: the
/// window came too late, or a second time. `other`: see `why`.
pub const NO_RESUME: [&str; 11] = [
    "system", "tool", "program", "record", "folder", "online", "window", "waking", "opening",
    "ticket", "other",
];

impl NoResume {
    pub fn new(reason: &str, why: impl Into<String>) -> Self {
        debug_assert!(NO_RESUME.contains(&reason), "{reason}");
        Self {
            reason: reason.into(),
            why: why.into(),
        }
    }
}

/// What goes on with a session, run in `folder`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResumeCommand {
    pub argv: Vec<String>,
    pub folder: PathBuf,
    /// Environment to add, and to take out.
    pub set: Vec<(String, PathBuf)>,
    pub unset: Vec<String>,
}

/// A tool installed on this computer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LocalTool {
    pub tool: String,
    pub name: String,
    /// Sessions open now.
    pub sessions: u32,
    pub connected: bool,
    /// Why Imbo doesn't work with the version here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<String>,
    pub changes: Vec<ToolChange>,
    /// Its App is here and its command isn't.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app_only: bool,
    /// The App with `app_only`, as people know it: `VS Code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Imbo can't connect that App; it can the tool's command, which this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_cli: Option<String>,
    /// The connected tool whose command starts this one now, by ID, while
    /// this one isn't connected: `cursor`. Sessions opened with that command
    /// no longer reach Imbo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// The folders it keeps its settings in, in the order to list them: new
    /// ones first, copies last. Empty for a tool with one place for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub homes: Vec<ToolHome>,
}

/// A folder a tool keeps its settings in, sessions and all: a person can
/// have one for each of their accounts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolHome {
    /// With `~` for the home folder.
    pub path: String,
    /// The one the tool uses when nothing says otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub connected: bool,
    /// Sessions open now.
    #[serde(default)]
    pub sessions: u32,
    /// Whole days since it was last used, when that can be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_days: Option<u32>,
    /// Named like a copy someone put aside.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub backup: bool,
    /// Not there when the person last chose among this tool's folders.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new: bool,
    /// Folders with the very same settings file, connected and disconnected
    /// along with this one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same: Vec<String>,
    /// Why it can't be connected as it is now, as `ToolConnected::Failed`
    /// says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// A file or folder connecting a tool changes, and what in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolChange {
    /// With `~` for the home folder.
    pub path: String,
    pub what: String,
}

/// A setting of a tool that changes more than Imbo, asked about on its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MoreChange {
    pub path: String,
    pub line: String,
    /// The tool is connected without it too.
    pub optional: bool,
}

/// What came of connecting a tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ToolConnected {
    Connected {
        /// A step that failed, and how to do it by hand.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
        /// Still to be asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        more: Option<MoreChange>,
        /// Sessions are open that Imbo doesn't see until they are opened
        /// again.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reopen: bool,
        /// The App that is open, like `ChatGPT`: its sessions work with
        /// Imbo once it is quit and opened again.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restart: Option<String>,
        /// The programs that ask whether to allow Imbo the first time a
        /// session opens in them, like `VS Code`: the person picks what
        /// allows it for good.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        allow_in: Vec<String>,
    },
    /// Not connected before there is an answer to this.
    Asks {
        more: MoreChange,
    },
    /// The answer was no.
    Skipped,
    /// Not installed any more.
    Missing,
    Unsupported {
        why: String,
    },
    Failed {
        why: String,
    },
}

/// What came of disconnecting a tool. Its sessions that are open get no more
/// messages from then on.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolDisconnected {
    /// Still connected in some folder: another, or one in `left`.
    #[serde(default)]
    pub connected: bool,
    /// Empty when all of it is gone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<ToolLeft>,
}

/// A file Imbo couldn't be taken out of.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolLeft {
    /// The one of `LocalTool::homes` it's in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// With `~` for the home folder.
    pub path: String,
    /// What to delete in it by hand.
    pub what: String,
    /// As `ToolConnected::Failed` says it.
    pub why: String,
}

/// `imbo status` payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub pid: u32,
    pub server: String,
    pub logged_in: bool,
    /// Who is signed in, for the desktop App to offer.
    #[serde(default)]
    pub account: Option<crate::api::Account>,
    #[serde(default)]
    pub device_id: Option<uuid::Uuid>,
    pub connected: bool,
    #[serde(default)]
    pub last_error: Option<String>,
    pub sessions: Vec<LocalSession>,
    #[serde(default)]
    pub notices: Vec<crate::frames::Notice>,
    /// The newest released version the daemon found (REQ-046).
    #[serde(default)]
    pub latest_version: Option<String>,
    /// The server's minimum client version, when this one is older (REQ-048).
    #[serde(default)]
    pub min_version: Option<String>,
    /// Folders whose sessions no longer ask first.
    #[serde(default)]
    pub free_folders: Vec<PathBuf>,
    /// The account's owner may open sessions here from elsewhere.
    #[serde(default)]
    pub phone: bool,
    /// Tools new sessions can be opened of here, whether or not `phone`.
    #[serde(default)]
    pub opens: Vec<SpawnTool>,
    /// IDs of the tools connected here. `None` from daemons that don't say.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub folder_asks: Vec<FolderAsk>,
}

/// Someone wants to open a session from elsewhere in a folder nobody has
/// used before.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FolderAsk {
    pub id: uuid::Uuid,
    /// As people write it, `~/code/shop`.
    pub path: String,
    pub tool: String,
    /// `app`, `web` or `desktop`, and then which computer.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The first message to it.
    pub first: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalSession {
    pub tool: String,
    pub session_id: String,
    pub short_id: String,
    pub title: String,
    pub online: bool,
    /// `inject`, `listen`, `prompt_hook`, `queue` or `none`.
    pub channel: String,
}

/// Result of API-LOCAL-009, one entry per attachment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FetchResponse {
    pub files: Vec<LocalFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalFile {
    pub id: uuid::Uuid,
    pub name: String,
    pub size: u64,
    /// Absolute local path once downloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why it isn't here: `expired`, `not-found`, `disk-full`, `slow` or
    /// `failed: <reason>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
