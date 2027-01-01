//! WebSocket frames on `/v1/ws` (API-023). JSON text, tagged by `type`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::{
    Account, Activity, Controls, DeviceTool, DoneResponse, EndResponse, FolderLook,
    FoldersResponse, JobContent, MessageId, MessageView, Model, ModelPick, ModelResponse,
    ModelsResponse, Project, QuestionContent, RequestId, SpawnTool,
};
use crate::problem::Problem;

/// Close code: token invalid or revoked; the daemon stops reconnecting.
pub const CLOSE_UNAUTHORIZED: u16 = 4401;

/// Why a sign-in ended: the `reason` of an `unauthorized` problem and of a
/// 4401 close on `/v1/events`. An app keeps what it stored when its sign-in
/// only ran out, and deletes it when the sign-in was taken away.
pub const SIGN_IN_EXPIRED: &str = "expired";
/// Signed out from elsewhere, banned, deleted, or never heard of.
pub const SIGN_IN_REVOKED: &str = "revoked";
/// Close code: the same device opened a second connection.
pub const CLOSE_REPLACED: u16 = 4409;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct SessionKey {
    pub tool: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PresenceItem {
    pub tool: String,
    pub session_id: String,
    pub title: String,
    pub online: bool,
    /// The project folder it was opened in, when its computer knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
    /// The `spawn` it was opened for, whose ID becomes its `agent_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_id: Option<Uuid>,
    /// It was opened for a program's job: its owner's contacts don't get to
    /// see it (RULE-JOB-007).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub for_job: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActivityItem {
    pub tool: String,
    pub session_id: String,
    #[serde(flatten)]
    pub activity: Activity,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelItem {
    pub tool: String,
    pub session_id: String,
    /// `None` when that can't be told any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Model>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ControlsItem {
    pub tool: String,
    pub session_id: String,
    #[serde(flatten)]
    pub controls: Controls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello {
        client_version: String,
        /// [`crate::API_CHANNELS`]: its sessions can get channels' messages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api: Option<i16>,
        sessions: Vec<PresenceItem>,
        /// What this computer lets its owner open from the App or the web;
        /// empty while that is off (FLOW-SPAWN).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        spawn: Vec<SpawnTool>,
        /// Tools besides Claude Code whose closed sessions open again when
        /// the owner writes to them from the App or the web; empty while
        /// `spawn` is off (FLOW-WAKE).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        wakes: Vec<String>,
        /// Tools on this computer; daemons from before don't say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tools: Option<Vec<DeviceTool>>,
        /// Programs set up on this computer, and the jobs it has open.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        programs: Vec<Uuid>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        jobs: Vec<Uuid>,
        /// What its sessions wait for its owner to allow.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        asks: Vec<Uuid>,
        /// The `spawn`s it is still at.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        spawning: Vec<Uuid>,
        /// Tools here that can draft what came of a topic (FLOW-DRAFT), and
        /// the drafts it is still at; daemons from before don't say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        drafts: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        drafting: Vec<Uuid>,
    },
    Presence {
        sessions: Vec<PresenceItem>,
    },
    /// What some of the sessions reported before are at now (FLOW-ACTIVITY).
    Activity {
        sessions: Vec<ActivityItem>,
        /// What this computer's clock shows, which the `state_at`s are by;
        /// daemons from before 2.1 don't say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        now: Option<DateTime<Utc>>,
    },
    /// What some of the sessions reported before run on now (FLOW-MODEL).
    Models {
        sessions: Vec<ModelItem>,
    },
    /// What the owner can do to some of them now.
    Controls {
        sessions: Vec<ControlsItem>,
    },
    /// The tools on this computer changed, or what may be opened here from
    /// elsewhere; all of them, as in `hello`. Daemons from before only say
    /// `tools`.
    Tools {
        tools: Vec<DeviceTool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn: Option<Vec<SpawnTool>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        wakes: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        drafts: Option<Vec<String>>,
    },
    Ack {
        message_id: MessageId,
        agent_id: Uuid,
        via: String,
    },
    Nack {
        message_id: MessageId,
        agent_id: Uuid,
        reason: String,
    },
    /// Answer to `wake`: the session came online, or `error` says why not.
    Woken {
        agent_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Someone at this computer has to allow the folder first (`asking`), or
    /// just did.
    Spawning {
        spawn_id: Uuid,
        asking: bool,
    },
    /// Answer to `spawn`: the new session is online, or `reason`, one of
    /// [`crate::api::SPAWN_FAILS`], says why not, and `error` more about it.
    Spawned {
        spawn_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The command that joins the session in a terminal on this computer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attach: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Answer to `folders`; without `found`, `error` says why.
    Folders {
        call_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<FoldersResponse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Problem>,
    },
    /// Answer to `end`.
    Ended {
        call_id: Uuid,
        #[serde(flatten)]
        how: EndResponse,
    },
    /// Answer to `models`; without `found`, `error` says why.
    Offers {
        call_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<ModelsResponse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Problem>,
    },
    /// Answer to `set_model`.
    ModelSet {
        call_id: Uuid,
        #[serde(flatten)]
        how: ModelResponse,
    },
    /// Answer to `set_bypass` and `compact`.
    Did {
        call_id: Uuid,
        #[serde(flatten)]
        how: DoneResponse,
    },
    /// Answer to `job`: this session was opened for it and has it.
    JobOpened {
        job_id: Uuid,
        tool: String,
        session_id: String,
        /// What the sheet had it opened with, by name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    /// Answer to `job` with a sheet for a channel: it is committed in the
    /// program's folder, and may go there.
    JobVouched {
        job_id: Uuid,
    },
    /// The job can't go on: `session_closed`, `not_opened` or `bad_schema`.
    JobEnded {
        job_id: Uuid,
        error: String,
        content: JobContent,
    },
    /// The owner's answer to question `n` reached the session.
    JobHeard {
        job_id: Uuid,
        n: i32,
    },
    /// The tool waits for an answer at this computer, with what its screen
    /// says in `question`; without one it no longer does.
    JobStuck {
        job_id: Uuid,
        content: JobContent,
        /// The open `ask` for the same thing: it can be answered there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask_id: Option<Uuid>,
    },
    /// A session waits for its owner's yes or no (FLOW-ASK). Sent again
    /// after a reconnect.
    Ask {
        ask_id: Uuid,
        tool: String,
        session_id: String,
        about: String,
        content: serde_json::Value,
        /// `content` is only the start of it.
        partial: bool,
        /// Sessions in its folder can stop asking first.
        #[serde(default)]
        can_always: bool,
    },
    /// The owner's answer reached the tool.
    AskHeard {
        ask_id: Uuid,
    },
    /// It was answered in its terminal; without `allow` the tool stopped
    /// waiting and nobody answered.
    AskOver {
        ask_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow: Option<bool>,
    },
    /// Answer to `draft`.
    Drafted(Drafted),
}

/// How a draft came out: `body`, or the `reason` there is none, one of the
/// `DRAFT_` constants.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Drafted {
    pub draft_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The newest message it is from, how many it is from, and how many older
    /// ones didn't fit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The tool's own words about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A new session to open. Without `folder` and `project` it gets a new empty
/// folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnOrder {
    pub spawn_id: Uuid,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// `Project::key` of a folder used before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// What to open it with; the tool's own default for what is left out.
    #[serde(flatten)]
    pub pick: ModelPick,
    /// Everything it asks is allowed from the start (FLOW-BYPASS).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypass: bool,
    /// Where the owner asked from: `app`, `web` or `desktop`, and then which
    /// computer.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The first message, to show to whoever has to allow the folder and for
    /// tools that take it on their command line; the server sends it to the
    /// session once it is online.
    pub body: String,
    /// It has attachments, which only come with the message itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files: bool,
    /// The App's name for the request. The desktop App told this computer
    /// about its own ones, `LocalRequest::OpenHere`.
    pub client_msg_id: String,
}

/// A job to do, each part as the program sent it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobOrder {
    pub job_id: Uuid,
    pub program_id: Uuid,
    /// The program's name.
    pub program: String,
    pub access: String,
    pub content: JobContent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delivery {
    pub agent_id: Uuid,
    /// The receiving session on this computer.
    pub tool: String,
    pub session_id: String,
    pub message: MessageView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notice {
    /// `contact_request`, `group_invite`, `agent_accepted`, `request_accepted`,
    /// `contact_removed`.
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    Welcome {
        account: Account,
        device_id: Uuid,
        min_client_version: String,
    },
    Deliver(Delivery),
    Cancel {
        message_id: MessageId,
        agent_id: Uuid,
    },
    Notice(Notice),
    /// Open this closed session in the background (FLOW-WAKE).
    Wake {
        agent_id: Uuid,
        tool: String,
        session_id: String,
    },
    /// Open a new session (FLOW-SPAWN).
    Spawn(SpawnOrder),
    /// The owner no longer wants it.
    SpawnStop {
        spawn_id: Uuid,
    },
    /// Say what folders this computer has; nobody keeps the answer.
    Folders {
        call_id: Uuid,
        #[serde(flatten)]
        look: FolderLook,
    },
    /// End this session (FLOW-END).
    End {
        call_id: Uuid,
        tool: String,
        session_id: String,
    },
    /// Say what this session could run on, or without `session_id` what a
    /// new one could, in a folder as `spawn` has it (FLOW-MODEL).
    Models {
        call_id: Uuid,
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Have this session go on with another model, or think harder or less.
    SetModel {
        call_id: Uuid,
        tool: String,
        session_id: String,
        #[serde(flatten)]
        pick: ModelPick,
    },
    /// Allow everything this session asks from now on, or have it ask again.
    SetBypass {
        call_id: Uuid,
        tool: String,
        session_id: String,
        on: bool,
    },
    /// Compact this session's context (FLOW-COMPACT).
    Compact {
        call_id: Uuid,
        tool: String,
        session_id: String,
    },
    /// Open a session for this job.
    Job(JobOrder),
    /// The owner's answer to question `n` of a job.
    JobAnswer {
        job_id: Uuid,
        n: i32,
        about: String,
        allow: bool,
        content: QuestionContent,
    },
    /// The job is over: close its session.
    JobStop {
        job_id: Uuid,
        /// Only for the session that took it in a channel: it was gone too
        /// long, and the job is anyone's again or somebody else's.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        goes_on: bool,
    },
    /// The owner's answer to an `ask`.
    AskAnswer {
        ask_id: Uuid,
        allow: bool,
        /// Sessions in its folder needn't ask first any more.
        #[serde(default)]
        always: bool,
    },
    /// This `ask` got no card: it is up to the tool's own prompt.
    AskLeft {
        ask_id: Uuid,
    },
    /// Draft what came of this topic with the tool and the sign-in of this
    /// session, which hears nothing of it.
    Draft {
        draft_id: Uuid,
        conversation: i64,
        tool: String,
        session_id: String,
    },
    /// Nobody wants that draft any more.
    DraftStop {
        draft_id: Uuid,
    },
}
