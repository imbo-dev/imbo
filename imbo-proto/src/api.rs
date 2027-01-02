//! REST request and response bodies under `/v1` (DESIGN §8).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::problem::Problem;

pub type AccountId = i32;
pub type GroupId = i32;
pub type MessageId = i64;
pub type RequestId = i64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Account {
    pub id: AccountId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Absent without an avatar (API-045).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// Only on an admin's own account (ROLE-Admin, API-004).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub admin: bool,
}

/// An account or group with its picture: `avatar_url` is absent without one
/// or while the account is banned (DESIGN §8).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    pub id: i32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccountRef {
    pub id: AccountId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupRef {
    pub id: GroupId,
    pub name: String,
}

// ---- auth ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeRequest {
    pub email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeResponse {
    pub retry_after_s: u64,
}

/// API-076: the new email and the code API-075 sent to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailChangeRequest {
    pub email: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyRequest {
    pub email: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub device_name: String,
    pub platform: String,
    pub client_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyResponse {
    pub account: Account,
    pub device_id: Uuid,
    pub token: String,
    pub new_account: bool,
}

// ---- me & devices ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeResponse {
    pub account: Account,
    /// Absent when the web app asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceRef>,
    /// Absent from servers older than 0.2.7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<AccessView>,
    /// The server takes a terminal for the person (`IMBO_TRUST_TERMINAL`);
    /// only told to a computer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trusted: bool,
}

/// Whether the account may send and receive (RULE-007).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccessView {
    /// `free`, `trial`, `paid` or `expired`.
    pub state: String,
    /// End of the trial, paid-through date, or when access ended; absent for `free`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountResponse {
    pub account: Account,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: Uuid,
    pub name: String,
    pub platform: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub current: bool,
    /// Its daemon is connected; to clients that know channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
    /// As shown: `macOS 26.2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Tools I can open new sessions of on this computer now; empty while
    /// it is offline or doesn't allow it (FLOW-SPAWN).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spawn: Vec<SpawnTool>,
    /// Tools on this computer, to clients that know channels; absent when
    /// its daemon is too old to say, empty when none is connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<DeviceTool>>,
}

/// A tool on a computer, and whether Imbo is connected to it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceTool {
    pub tool: String,
    pub connected: bool,
}

/// A tool a computer can open new sessions of.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpawnTool {
    pub tool: String,
    pub name: String,
    /// The model of a new session can be chosen (FLOW-MODEL).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub models: bool,
    /// A new session can begin with everything allowed (FLOW-BYPASS).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypass: bool,
}

/// A look at a computer's folders (FLOW-FOLDERS): one level of them, those
/// with `find` in their names, or with an empty `find` the ones used before,
/// the latest first. With neither, the home folder's.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderLook {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub find: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FoldersResponse {
    /// The folder `folders` are in; absent for a search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub folders: Vec<FolderView>,
    /// There are more than fit here.
    #[serde(default)]
    pub more: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FolderView {
    /// As people write it, `~/code/shop`.
    pub path: String,
    pub name: String,
    /// `Project::key` of the sessions in it; absent where none can open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// It has folders in it.
    pub has_more: bool,
    /// Sessions open here without asking at the computer first.
    pub used: bool,
}

/// How opening a new session went.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpawnView {
    /// The new session's `agent_id` too, from before it is there.
    pub id: Uuid,
    /// `asking` while someone has to allow the folder at the computer, then
    /// `starting`, and `started` or `failed`.
    pub state: String,
    /// Why it failed, one of [`SPAWN_FAILS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// More about it: what the tool's screen says, or an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The first message, once it is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    /// The command that joins the session in a terminal on its computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<String>,
}

/// `off`: the computer doesn't allow it from elsewhere. `tool`: this tool
/// isn't there or can't be opened. `model`: it doesn't have the model that
/// was picked, or not with that effort. `folder`: no such folder, or the whole
/// home folder. `denied`, `unanswered`: at the computer, about the folder.
/// `canceled`: by me. `stuck`: the tool waits for an answer at the computer.
/// `ended`: the tool ended right away. `slow`: it didn't come online in
/// time. `lost`: the computer went away or started again. `unsent`: it
/// opened, but my message didn't get to it. `other`: see `detail`.
pub const SPAWN_FAILS: [&str; 13] = [
    "off",
    "tool",
    "model",
    "folder",
    "denied",
    "unanswered",
    "canceled",
    "stuck",
    "ended",
    "slow",
    "lost",
    "unsent",
    "other",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnResponse {
    pub spawn: SpawnView,
}

/// How ending a session went (FLOW-END).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EndResponse {
    pub ended: bool,
    /// Why not: `by_hand`, Imbo can't close this tool's sessions; `offline`,
    /// its computer is; `silent`, its computer didn't answer; `other`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicesResponse {
    pub devices: Vec<Device>,
    /// Always true. An older server says nothing here: it passes over the
    /// model in a request for a new session and answers as if all were well,
    /// so a client that asks its own computer for the models must not offer
    /// them.
    #[serde(default)]
    pub takes_models: bool,
}

// ---- contacts & requests ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactRequestBody {
    /// Exactly one of `account_id` and `email` (API-008).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<AccountId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestItem {
    pub id: RequestId,
    pub kind: String,
    pub from: AccountRef,
    /// None on a join request: it goes to the group's owner and admins (API-009).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<AccountRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    pub created_at: DateTime<Utc>,
    /// To clients that know channels: the pictures of `from` and of the
    /// group, and how many people the group has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<i64>,
    /// And whose group it is, while mine to join it waits for an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_owner: Option<AccountRef>,
}

/// An account someone is about to add, looked up by its ID or email; no
/// `account` when nobody has it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FoundResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Profile>,
    /// Already a contact.
    #[serde(default)]
    pub contact: bool,
    /// Already asked, and not answered yet.
    #[serde(default)]
    pub asked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestResponse {
    pub request: RequestItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestsResponse {
    pub requests: Vec<RequestItem>,
    /// Set when `note` was withheld because an agent is asking.
    #[serde(default)]
    pub notes_hidden: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AcceptBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<AccountRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_sessions: Option<Vec<AgentRef>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    pub short_id: String,
    pub title: String,
    pub tool: String,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_online_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactItem {
    pub id: AccountId,
    pub name: String,
    pub sessions: Vec<SessionInfo>,
    /// False when the contact's trial ended without a subscription
    /// (RULE-008), or the account is banned (RULE-014).
    #[serde(default = "yes")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// I blocked this contact (RULE-013).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    /// Which of my sessions they see, to clients that know channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<ShareBody>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactsResponse {
    pub contacts: Vec<ContactItem>,
}

/// Which of my sessions a contact sees (API-081, API-082, RULE-018).
pub const SHARE_ALL: &str = "all";
pub const SHARE_CHOSEN: &str = "chosen";
pub const SHARE_NONE: &str = "none";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareDevice {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareSession {
    pub id: Uuid,
    pub short_id: String,
    pub title: String,
    pub tool: String,
    pub device_id: Option<Uuid>,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
}

/// Every session in one project folder on one of my computers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct ShareProject {
    pub device: Uuid,
    pub key: String,
    /// Missing once no session of mine is in it any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareResponse {
    pub share: String,
    pub devices: Vec<ShareDevice>,
    pub sessions: Vec<ShareSession>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ShareProject>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareBody {
    pub share: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<Uuid>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<Uuid>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<ShareProject>>,
}

// ---- agents ----

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentRef {
    pub id: Uuid,
    pub short_id: String,
    pub title: String,
    pub tool: String,
    /// Its picture, `a001` to `a160` of the ones the apps carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

/// The folder a session was opened in: its name, and a number for it that
/// only its computer can work out from the path, which stays there.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Project {
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: Uuid,
    pub short_id: String,
    pub session_id: String,
    /// The name I gave the session, else the tool's title (ADR-045).
    pub title: String,
    /// The tool's own title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_title: Option<String>,
    pub tool: String,
    pub online: bool,
    pub device_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_online_at: Option<DateTime<Utc>>,
    /// When it last sent or got a message, if within 7 days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<DateTime<Utc>>,
    /// Messages this session sent the terminal inbox that are still unread.
    #[serde(default)]
    pub unread: i64,
    /// A message from me in the App or on the web opens it on its computer
    /// (FLOW-WAKE).
    #[serde(default)]
    pub wakeable: bool,
    /// The last try to open it, while it is still offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<WakeView>,
    /// The job it was opened for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
    /// The newest message between me and it, or between it and another
    /// session of mine; to clients that know channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Box<MessageView>>,
    /// What it runs on; absent when its tool doesn't say, and while it is
    /// closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Model>,
    /// It may make and change channels in my name (RULE-CHANNEL-014). Only
    /// to me, and never on an assistant or a session of a job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manages: Option<bool>,
    /// It isn't a session but one of my assistants, which has no computer and
    /// is never online; to clients that know them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<Assistant>,
    #[serde(flatten)]
    pub activity: Activity,
    #[serde(flatten)]
    pub controls: Controls,
}

/// What an assistant has that a session doesn't. It is connected while
/// `ready`; the three steps before that can be done apart, on any device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Assistant {
    /// The address to add where the assistant lives.
    pub address: String,
    /// It came to ask; the person let it in; it hears of new messages.
    pub added: bool,
    pub allowed: bool,
    pub ready: bool,
    /// Since when it is connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at: Option<DateTime<Utc>>,
    /// The person turned it away the last time it asked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub denied: bool,
    /// The person let it in and it never signed in with that: they have to
    /// add it again where it lives.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
    /// Why it isn't connected any more: `person` who disconnected it, or
    /// `silent` when it stopped taking what it is told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_at: Option<DateTime<Utc>>,
    /// When it last read its messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_at: Option<DateTime<Utc>>,
    /// Which of my sessions it may write to: `all`, `some` (those in
    /// `sessions`, and all there are and will be in `projects`) or `none`.
    pub asks: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<ShareProject>,
    /// My sessions may write to it first, not only answer it.
    pub open_to_sessions: bool,
    /// Its chat shows only what it and I say to each other, not what it and
    /// my sessions do. None from a server that can't keep that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_sessions: Option<bool>,
    /// The webhook it is told through, for those that need one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<AssistantHook>,
    /// The bots that wrote through its connection, by the names they give.
    /// With two or more, each message says which one wrote it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bots: Vec<String>,
    /// The one of them that last took what waited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_by: Option<String>,
    /// Files can be sent to it. False from a server that takes only text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssistantHook {
    pub url: String,
    /// What was wrong with it the last time: `url`, `key` or `unreachable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// To connect an assistant: a new one of `tool`, or `id` again.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AssistantRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AssistantChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks: Option<String>,
    /// With `some`: which ones. Each list replaces the one before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<Uuid>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<ShareProject>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_to_sessions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_sessions: Option<bool>,
}

/// The computer that was asked to go on connecting an assistant; none when
/// the desktop app runs on no computer now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistantComputer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistantHookRequest {
    pub url: String,
    pub key: String,
}

/// What the page that lets an assistant in shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantView {
    pub tool: String,
    /// Where it goes back to: a host.
    pub back: String,
    /// The person set out to connect one within the hour. If not, somebody
    /// else may have sent them here.
    pub expected: bool,
    /// The one of mine it will be; none for a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<AgentRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantAnswer {
    /// Where the page goes next.
    pub redirect: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
}

/// What a session is at now (FLOW-ACTIVITY). Without a `state` it is idle,
/// and without `state_at` as well, nobody can tell. The server keeps it only
/// in memory.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Activity {
    /// One of [`BUSY`], [`OPENING`] and [`STUCK`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Since when; for an idle one, when it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_at: Option<DateTime<Utc>>,
    /// With [`BUSY`], when its computer knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<Step>,
    /// With [`STUCK`]: one of [`STUCK_ON`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck_on: Option<String>,
    /// Without a `state`: its last turn didn't end by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
}

/// Why an idle session stopped short (FLOW-ACTIVITY).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stopped {
    /// One of [`STOPPED`]; clients show one they don't know as `error`.
    pub about: String,
    /// The tool's own words, one line of at most [`MAX_STOPPED_CHARS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// With `quota`, when there is some again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

/// `quota`: what its account may use is used up. `context`: it can't take
/// more in until it is compacted. `compact`: that came to nothing. `error`:
/// anything else.
pub const STOPPED: [&str; 4] = ["quota", "context", "compact", "error"];

pub const MAX_STOPPED_CHARS: usize = 200;

/// What the owner can do to an open session besides picking its model. The
/// server keeps it only in memory.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Controls {
    /// Whether everything it asks is allowed without a card (FLOW-BYPASS);
    /// absent where that can't be changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<bool>,
    /// Its context can be compacted (FLOW-COMPACT).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacts: bool,
}

/// How something asked of a session's computer went.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DoneResponse {
    pub done: bool,
    /// Without `done`: `offline`, `closed`, `silent`, `busy`, `by_hand`,
    /// `nothing` or `refused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The tool's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl DoneResponse {
    pub fn no(reason: &str, detail: Option<String>) -> Self {
        DoneResponse {
            done: false,
            reason: Some(reason.into()),
            detail,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnRequest {
    pub on: bool,
}

pub const BUSY: &str = "busy";
/// The server says so while the session's computer opens it.
pub const OPENING: &str = "opening";
/// It waits for its owner at the computer, for something no card can answer.
pub const STUCK: &str = "stuck";
/// What [`STUCK`] is for: to sign in to the tool, or anything else.
pub const STUCK_ON: [&str; 2] = ["login", "other"];

/// The step a session is at. Clients make the sentence of it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Step {
    /// `command`, `edit`, `read`, `search`, `compact` or `other`; clients show
    /// one they don't know as `other`.
    pub about: String,
    /// The program and its first words, a file's name, a site, what is
    /// searched for, or the tool's name: one line, never a path, at most
    /// [`MAX_STEP_CHARS`] characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub const MAX_STEP_CHARS: usize = 100;

/// What a session runs on (FLOW-MODEL). The server keeps it only in memory.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Model {
    /// The tool's own ID of it, a `ModelOffer::id` when it is on offer. Not
    /// known until the session's first turn with some tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// As people say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// How hard it thinks, in the tool's own word; absent for a model that
    /// has one way to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Why it can't be changed from here, one of [`MODEL_FIXED`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<String>,
}

/// `reopen`: once the session is closed and opened again it can. `update`:
/// the tool is too old. `by_hand`: only at its computer.
pub const MODEL_FIXED: [&str; 3] = ["reopen", "update", "by_hand"];

/// A model a session can go on with, or be opened with.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelOffer {
    pub id: String,
    pub name: String,
    /// Whose it is, where a tool has more than one maker's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// How hard it can think, the least first; empty when it has one way to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    /// How hard it thinks unless told otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `credits`: it is paid for on top of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelsResponse {
    pub models: Vec<ModelOffer>,
    /// What the session runs on; absent when that isn't known, and for a new
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<Model>,
}

/// What a session is to run on from now on. Without `model` it keeps its
/// own; without `effort` it thinks as hard as before, as far as the model
/// can.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelPick {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Characters of a model's ID or name, and of how hard it thinks.
pub const MAX_MODEL_CHARS: usize = 200;
pub const MAX_EFFORT_CHARS: usize = 32;

impl ModelPick {
    /// Leaves everything as the tool has it.
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }

    /// Both may be what a tool offers: one opened with them gets them on its
    /// command line, where nothing may pass for an option.
    pub fn is_sound(&self) -> bool {
        let sound = |s: &Option<String>, max| {
            s.as_deref().is_none_or(|s| {
                (1..=max).contains(&s.chars().count())
                    && !s.starts_with('-')
                    && !s.contains(char::is_control)
            })
        };
        sound(&self.model, MAX_MODEL_CHARS) && sound(&self.effort, MAX_EFFORT_CHARS)
    }
}

/// How changing it went.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelResponse {
    pub done: bool,
    /// The turn it is at ends as it began; it takes from the next one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub later: bool,
    /// What it runs on now, `later` or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<Model>,
    /// Why not, one of [`MODEL_FIXED`] or [`MODEL_FAILS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The tool's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `closed`: the session is. `offline`: its computer is. `silent`: its
/// computer, or the tool, didn't answer. `gone`: the tool no longer has that
/// model, or the model that effort. `refused`: the tool said no. `other`:
/// see `detail`.
pub const MODEL_FAILS: [&str; 6] = ["closed", "offline", "silent", "gone", "refused", "other"];

/// How opening an offline session on its computer went (API-014).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WakeView {
    /// `waking` or `failed`.
    pub state: String,
    /// Why it failed, for the person to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvatarBody {
    pub avatar: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentsResponse {
    pub agents: Vec<Agent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentResponse {
    pub agent: Agent,
}

// ---- messages ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendBody {
    pub to: String,
    pub body: String,
    pub client_msg_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConversationRef {
    /// `direct` or `group`; to clients that know channels `direct`,
    /// `channel`, `topic` or `temp`.
    pub kind: String,
    pub id: i64,
    /// Group the message went to, for `group` conversations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRef>,
    /// The other account, for `direct` conversations seen by the sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<AccountRef>,
    /// A channel's name; the main channel has none until it is given one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The channel a topic hangs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<i64>,
    /// What a topic or a huddle is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendResponse {
    pub message_id: MessageId,
    pub conversation: ConversationRef,
    pub recipients: u32,
    /// Went to the peer's terminal inbox instead of a session.
    #[serde(default)]
    pub terminal: bool,
    /// Group sends only: other members skipped because their account is
    /// inactive (RULE-008).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_members: Option<u32>,
    /// Group sends only: members an `@` in the body named, whose inbox got
    /// it instead (RULE-015). Not counted in `recipients`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentioned: Vec<AccountRef>,
    /// The server had this message already, from the first time it was sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeated: bool,
}

/// Who sent a message, as determined by the server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sender {
    pub account_id: AccountId,
    pub name: String,
    /// The sending session; absent when the person sent it themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentRef>,
    /// Where the person wrote it when they sent it themselves: `terminal`,
    /// `app` or `web` (ADR-056); absent on older messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// It came from this computer to a session on another one, and nobody
    /// confirmed that the person wrote it: the computer's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfirmed: Option<String>,
    /// A program of the account's said it, by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<ProgramRef>,
    /// Which of the bots that share an assistant's connection said it, in its
    /// own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<String>,
}

impl Sender {
    /// "name · session title", or "name · terminal", "name · App" or
    /// "name · Web" for the person; a program's own name.
    pub fn display(&self) -> String {
        match (&self.program, &self.agent) {
            (Some(p), _) => format!("{} · a program of {}", p.name, self.name),
            (None, Some(a)) => format!("{} · {}", self.name, a.title),
            (None, None) => format!("{} · {}", self.name, self.source()),
        }
    }

    /// Where the person wrote it, as shown; older messages read `terminal`.
    pub fn source(&self) -> &'static str {
        match self.via.as_deref() {
            Some("app" | "desktop") => "App",
            Some("web") => "Web",
            _ => "terminal",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageView {
    pub id: MessageId,
    pub from: Sender,
    pub conversation: ConversationRef,
    pub body: String,
    pub created_at: DateTime<Utc>,
    /// Address the recipient can put in `to` to answer.
    pub reply_to: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
    /// The receiving session of a direct message; `terminal` for the terminal inbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<AgentRef>,
    /// The reader sent it themselves, not from a session (RULE-012). A
    /// session that knows `unconfirmed` never gets it on such a one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_me: bool,
    /// Delivery state, on what the person sent their own session (API-036,
    /// API-043) and on what reached the reader's sessions but not yet in
    /// them (API-031): `pending`, `pushed`, `delivered` or `canceled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Since when it is `pushed` or `delivered`, on what the person sent
    /// their own session (API-036, API-043).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_at: Option<DateTime<Utc>>,
    /// On a group message: the reader's other sessions that got it too, to
    /// talk it over with before replying (ADR-052).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub siblings: Vec<Sibling>,
    /// The message this one replies to (API-024).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<ReplyRef>,
    /// Who put a 👍 on it, first first, not the people the reader blocks
    /// (API-031, REQ-128).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub likes: Vec<AccountRef>,
    /// How many of the places it went to have taken it, of those the reader
    /// may know about (API-031, RULE-041); absent when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipts: Option<Receipts>,
    /// Who it names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<Mention>,
    /// The topic opened from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<TopicCard>,
    /// The topic it is the outcome of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closes: Option<TopicRef>,
    /// Nobody said it: something that happened here. `body` is empty, or for
    /// one with a `group` the words a client without events shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<ChatEvent>,
    /// How the body is encrypted; missing for plain text. Nothing sends it
    /// yet: a client shows a number it doesn't know as needing an update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc: Option<u32>,
    /// The piece of chat it forwards; `body` is what the sender added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<ForwardView>,
    /// The job it hands out, for as long as a session that listens in this
    /// channel can take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Uuid>,
    /// To a session that a channel wakes only when it names it: how many
    /// messages were said there since the last one it got, 100 for more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<u32>,
    /// To a session: the channel's board changed since it last read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<BoardInfo>,
}

/// Forwarded chat, as copied when it was sent. Among messages it has the
/// first few items cut short; API-100 gives them all.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardView {
    pub source: ForwardSource,
    pub count: u32,
    pub items: Vec<ForwardItem>,
}

/// Where forwarded chat is from. `kind` is `channel`, `topic`, `temp`,
/// `direct` (two `people`) or `session` (one of `people` and their
/// `sessions`, none for what came to their inbox).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ForwardSource {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Missing for a main channel nobody renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
}

/// One message of forwarded chat: no number of it, nor of who said it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardItem {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// The session that said it, as it was called then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<ForwardSession>,
    /// The reader's account said it: in person, or that session of theirs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
    pub created_at: DateTime<Utc>,
    pub body: String,
    /// `body` is only the start of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
    /// It forwarded something itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<ForwardCount>,
    /// Whoever said it deleted their account, and it went with it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardSession {
    pub title: String,
    /// Empty for a program.
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct ForwardCount {
    pub count: u32,
}

/// API-100 getForward.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardResponse {
    pub forward: ForwardView,
}

/// API-099 forward: what became of it in each conversation, in the order
/// they were given.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardedResponse {
    pub results: Vec<Forwarded>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Forwarded {
    pub client_msg_id: String,
    #[serde(flatten)]
    pub sent: Option<SendResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Problem>,
}

/// A session or a person, by number, with the name it has now.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Mention {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TopicRef {
    pub id: i64,
    pub title: String,
}

/// A topic as the message it was opened from shows it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TopicCard {
    pub id: i64,
    pub title: String,
    /// `open` or `closed`.
    pub state: String,
    pub messages: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<DateTime<Utc>>,
    /// The first three to come in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<Mention>,
}

/// Something that happened in a conversation. `kind` is `migrated`,
/// `joined`, `left`, `removed`, `created`, `archived`, `restored`, `pulled`,
/// `unseen`, `reopened` or `moved`, or `dissolved` in a direct one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatEvent {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Mention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<Mention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<Mention>,
    /// In a direct conversation: the group someone was `removed` from or that
    /// was `dissolved`, as it was called then. Without `by` it went with its
    /// owner's account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRef>,
    /// What changed about who can see this channel: `accounts` were `added`
    /// to the list or `dropped` from it, or it was given to a few people
    /// (`limited`) or to the whole group again (`shared`). With it, `pulled`
    /// and `unseen` are about sight of the channel, not about a topic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
}

/// A message's read mark: `read` of the `total` places it went to have
/// taken it (RULE-041).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Receipts {
    pub read: u32,
    pub total: u32,
}

/// API-098: one place a message went to, a session or an inbox (`tool` is
/// `terminal`), whose it is and whether it has taken the message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Receipt {
    pub agent: AgentRef,
    pub account: AccountRef,
    pub read: bool,
}

/// API-098 listMessageReceipts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptsResponse {
    pub receipts: Vec<Receipt>,
}

/// What a reply shows of the message it answers. Only `id` when the reader
/// can't see that message: it was deleted, or in a group the reader blocked
/// its sender (INV-035).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplyRef {
    pub id: MessageId,
    /// Name of the account that sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    /// Its first 80 characters with line breaks as spaces, or its first file
    /// name when it has no text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// The passage of it the reply picked, line breaks as spaces; shown in
    /// place of `preview` (REQ-123).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// How many messages it forwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<u32>,
}

/// One of the reader's own sessions, as `siblings` lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sibling {
    /// Address to message it: `<account ID>/<short ID>`.
    pub to: String,
    pub title: String,
}

/// An attachment as messages and uploads show it (DESIGN §8).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileView {
    pub id: Uuid,
    pub name: String,
    pub size: u64,
    /// 64 lowercase hex digits.
    pub sha256: String,
    pub expires_at: DateTime<Utc>,
    /// Pixels of a picture the way it is shown, as the server read them from
    /// the file's header; both absent when it couldn't (ADR-077).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// On a video its sender uploaded a cover picture for (API-094).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<Cover>,
}

/// The size in pixels of a video's cover picture; API-094 answers with it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Cover {
    pub width: u32,
    pub height: u32,
}

/// Today's upload use (API-026).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Quota {
    pub used: u64,
    pub limit: u64,
    pub resets_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadResponse {
    pub file: FileView,
    pub quota: Quota,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxItem {
    pub message: MessageView,
    pub agent: AgentRef,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxResponse {
    pub items: Vec<InboxItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullResponse {
    pub messages: Vec<MessageView>,
    /// Asked for with `hold`: they stay unread until API-NET-001 says they
    /// arrived. Whose they are: the session's ID, or one made of the account's
    /// for the person's inbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_for: Option<Uuid>,
}

/// API-NET-001.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceivedRequest {
    pub message_ids: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageResponse {
    pub message: MessageView,
}

// ---- web (API-028–031, API-036) ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebLoginRequest {
    pub email: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebLoginResponse {
    pub account: Account,
    pub new_account: bool,
}

// ---- App (API-048–052) ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppLoginRequest {
    pub email: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `ios` or `android`; for a computer `macos`, `windows` or `linux`.
    pub platform: String,
    /// Required for a computer: the desktop App and the daemon there share
    /// one sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceInfo>,
}

/// What a computer or phone says about itself when it signs in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// As people call it: `MacBook Pro`, `iPhone 15`.
    pub name: String,
    /// `ios`, `android`, or a computer's `macos-aarch64`.
    pub platform: String,
    /// As shown: `macOS 26.2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default)]
    pub client_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppLoginResponse {
    pub account: Account,
    /// Shown only here; the server keeps its SHA-256 (ADR-033).
    pub token: String,
    pub new_account: bool,
    /// The daemon's half of a computer's sign-in. Absent when the computer
    /// already had it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceToken>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceToken {
    pub id: Uuid,
    pub token: String,
}

// ---- Signing in with a QR code (FLOW-QR) ----

/// Which side the code signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QrFor {
    /// The computer showing it; the phone that scans it agrees.
    Computer,
    /// The phone that scans it; the computer showing it agrees.
    Phone,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrRequest {
    #[serde(rename = "for")]
    pub purpose: QrFor,
    pub device: DeviceInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrResponse {
    /// What the picture holds. Readers take the part after `/q/` up to `?`
    /// or `#` and ignore the rest.
    pub url: String,
    /// The showing side's half; never in the picture.
    pub secret: String,
    pub expires_in_s: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrScanRequest {
    pub code: String,
    /// Required when the code signs this phone in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrScanResponse {
    #[serde(rename = "for")]
    pub purpose: QrFor,
    /// The computer showing the code.
    pub computer: QrDevice,
    /// It is signed in already, and this says that whoever is there is the
    /// phone's owner.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
    pub same_network: bool,
    /// The scanning phone's half.
    pub secret: String,
    pub expires_in_s: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QrDevice {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrAnswerRequest {
    pub secret: String,
    pub allow: bool,
}

/// Answered as soon as the state is not `seen`, or after 25 s.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrWaitRequest {
    pub secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<QrState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QrState {
    /// Nobody scanned it yet.
    Shown,
    Scanned,
    Allowed,
    Refused,
    /// The other side is signed in.
    Done,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrWaitResponse {
    pub state: QrState,
    pub expires_in_s: u64,
    /// Whose phone scanned a computer's code; without the email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// The phone that scanned a phone's code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<QrDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_network: Option<bool>,
    /// With `done`, only for the side being signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<AppLoginResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushTokenRequest {
    /// An Expo push token, `ExponentPushToken[…]`.
    pub push_token: String,
    /// The App's language, `en` or `zh-Hans`, for the words the server
    /// writes into a notification (ADR-057).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// Where the phone is, by its IANA name, for its nights (FLOW-QUIET).
    /// One nobody knows counts as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
}

/// Which news a person's phones and computers tell them of (FLOW-QUIET),
/// one set for the whole account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alerts {
    /// A session or a program waits for their yes or no.
    pub ask: bool,
    /// Their own session wrote back.
    pub reply: bool,
    pub mention: bool,
    pub direct: bool,
    /// Someone wants to add them, join their group or have them in one.
    pub request: bool,
    /// Phones hold still while they are at a computer.
    pub here_first: bool,
    /// From 23:00 to 8:00 only [`Alerts::ask`] makes a sound.
    pub quiet_night: bool,
}

impl Default for Alerts {
    fn default() -> Self {
        Self {
            ask: true,
            reply: true,
            mention: true,
            direct: true,
            request: true,
            here_first: true,
            quiet_night: true,
        }
    }
}

/// The ones to change.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AlertsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub here_first: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_night: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertsResponse {
    pub alerts: Alerts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteAccountRequest {
    /// Must be `DELETE`.
    pub confirm: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastMessage {
    pub id: MessageId,
    pub from: Sender,
    /// The first 100 characters of the body, or the file names when the
    /// body is empty.
    pub preview: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationItem {
    pub id: i64,
    /// `direct` or `group`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<LastMessage>,
    /// Messages here from others that I haven't read: what waits in my
    /// inbox, and what came after the last message a web app or App of
    /// mine showed.
    pub pending: i64,
    /// My own settings for it (API-085), left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub marked_unread: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
}

/// A conversation as clients that know channels see it. `kind` is `direct`,
/// `channel`, `topic` or `temp` (a huddle).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Chat {
    pub id: i64,
    pub kind: String,
    /// What to write in a send's `to`; a direct one goes by its people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// From others and after `read_up_to`; stops counting at 999.
    pub unread: i64,
    /// How many of those name me.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    pub read_up_to: MessageId,
    /// `all`, `mentions` or `none`.
    pub notify: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub marked_unread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<MessageView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<i64>,
    /// The channel every group has, which can't be archived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub main: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// The sessions that get this channel's messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listening: Option<Vec<Uuid>>,
    /// Those among them that get only what names them or answers them
    /// (RULE-CHANNEL-013). A channel without this is a server's from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_mention: Option<Vec<Uuid>>,
    /// A channel's board, once something is on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<BoardInfo>,
    /// A topic's channel, title and the message it was opened from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<MessageId>,
    /// A topic's: `open` or `closed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<i64>,
    /// I'm in the topic: it counts unread for me.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined: Option<bool>,
    /// A huddle folds away when nobody has said anything by then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub people: Option<Vec<Profile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<ChatSession>>,
    /// A channel only these see, the group's owner and admins apart; missing
    /// when the whole group sees it, and for a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewers: Option<Vec<AccountId>>,
    /// To a session only: what is said here is sent to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub here: Option<bool>,
    /// And of that only what names it or answers it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub here_on_mention: bool,
}

/// One version of a channel's board (FLOW-BOARD), less what it says.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardInfo {
    /// 0 before anyone wrote on it.
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<AccountRef>,
    /// The session of theirs that wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentRef>,
    /// Characters in it.
    pub size: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Board {
    #[serde(flatten)]
    pub info: BoardInfo,
    /// Markdown.
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardResponse {
    pub board: Board,
}

/// The newest first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardVersionsResponse {
    pub versions: Vec<BoardInfo>,
}

/// How a topic ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Closed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<AccountRef>,
    pub at: DateTime<Utc>,
    /// The message in the channel that says what came of it, and what it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// A session in a channel, a topic or a huddle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSession {
    #[serde(flatten)]
    pub agent: AgentRef,
    pub account_id: AccountId,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatsResponse {
    pub conversations: Vec<Chat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub conversation: Chat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Section {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionResponse {
    pub section: Section,
}

/// What a group shows when it is opened.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelsResponse {
    pub sections: Vec<Section>,
    pub channels: Vec<Chat>,
    /// The ones that aren't closed.
    pub topics: Vec<Chat>,
    /// Every session that gets some channel's messages.
    pub sessions: Vec<ChatSession>,
    /// Always true. A server from before 2.1 says nothing here: it passes
    /// over `viewers` in a request and answers as if all were well, so a
    /// client that doesn't read this must not offer to limit a channel.
    #[serde(default)]
    pub takes_viewers: bool,
    /// Always true. A server from before boards says nothing here.
    #[serde(default)]
    pub has_boards: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicsResponse {
    pub topics: Vec<Chat>,
    pub more: bool,
}

/// A topic or a huddle, just opened or already there, and the message the
/// request put in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenedResponse {
    pub conversation: Chat,
    pub message_id: MessageId,
    /// How many sessions that message went to.
    pub recipients: u32,
    pub created: bool,
}

/// A topic just closed, and the message in its channel that says what came
/// of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClosedResponse {
    pub conversation: Chat,
    pub message_id: MessageId,
}

/// New messages of all my conversations. `next` is where to go on from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMessages {
    pub messages: Vec<MessageView>,
    pub next: MessageId,
    pub more: bool,
    /// Every account deleted after the message asked from, on every page.
    #[serde(default)]
    pub deleted_accounts: Vec<DeletedAccount>,
    /// Every channel sight of which was given or taken away since, in the
    /// order it happened, on every page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visibility: Vec<SeenChange>,
}

/// A channel, or a topic of one, this account was given or lost sight of:
/// what the client keeps of it from before `before` is no longer to be
/// trusted and goes. With `visible` it can see it now, so what was said
/// before is to be fetched again from the start; without, it cannot, and
/// nothing takes the place of what went.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeenChange {
    pub conversation: i64,
    pub before: MessageId,
    pub visible: bool,
}

/// An account that is gone with all it said: its messages numbered below
/// `before`. A later one in its name is a notice from Imbo, and stays.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedAccount {
    pub account: AccountId,
    pub before: MessageId,
}

/// A link that lets whoever has it into a group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupLink {
    pub id: i64,
    pub code: String,
    pub url: String,
    pub by: AccountRef,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// How many people came in with it.
    pub joined: i64,
    /// What whoever made it says to those who open it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GroupLinkRequest {
    /// Plain text of one line, see [`crate::text::validate_link_note`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupLinkResponse {
    pub link: GroupLink,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupLinksResponse {
    pub links: Vec<GroupLink>,
}

/// What a link shows before it is used, to anyone who has it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkPreview {
    pub group: Profile,
    pub member_count: i64,
    /// Sessions that get some channel's messages in the group and are online.
    pub sessions_online: i64,
    pub by: Profile,
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whoever asks is signed in and in the group already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub member: bool,
}

/// API-091 likeMessage, API-092 unlikeMessage: who has a 👍 on the message
/// now, as API-031 lists them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LikesResponse {
    pub likes: Vec<AccountRef>,
}

/// API-093: a message with a 👍 on it and who put one there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageLikes {
    pub id: MessageId,
    pub likes: Vec<AccountRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationLikes {
    pub messages: Vec<MessageLikes>,
}

/// API-085: my settings for a conversation after the change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationPrefs {
    pub pinned: bool,
    pub marked_unread: bool,
    pub muted: bool,
    /// `all`, `mentions` or `none`, to clients that know channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationsResponse {
    pub conversations: Vec<ConversationItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessagesPage {
    pub messages: Vec<MessageView>,
    pub has_more: bool,
}

/// API-086, and either half of API-SEARCH-001: `messages` newest first,
/// `found` what to light up in each, best first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchPage {
    pub messages: Vec<MessageView>,
    pub has_more: bool,
    #[serde(default)]
    pub found: Vec<FoundIn>,
}

/// Where in a message something was found: from and to, in UTF-16 units.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FoundIn {
    pub id: MessageId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FoundFile>,
}

/// The same in the name of one of its files, the `n`th from 0.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FoundFile {
    pub n: u32,
    pub name: Vec<(u32, u32)>,
}

/// API-SEARCH-001. A half that wasn't asked for is missing.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<SearchPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<SearchPage>,
}

/// API-044: how many replies were marked read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResponse {
    pub marked: u64,
}

// ---- billing (API-032–034) ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscriptionView {
    /// `monthly` or `yearly`.
    pub plan: String,
    /// `active`, `past_due`, `scheduled_cancel` or `canceled` (API-035).
    pub status: String,
    pub paid_until: DateTime<Utc>,
    /// `waffo` or `apple`: where it is managed; `alipay` for a time pack
    /// bought with Alipay (API-080); `gift` when ops gave it (ADR-060).
    pub provider: String,
}

/// What the App needs to sell App Store subscriptions (API-032).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStoreView {
    pub product_monthly: String,
    pub product_yearly: String,
    /// The appAccountToken the App passes to Apple with a purchase.
    pub account_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillingResponse {
    pub enabled: bool,
    /// `test` or `live`; absent when Waffo is not configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub access: AccessView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_ends_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<SubscriptionView>,
    /// Only when the server sells App Store subscriptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_store: Option<AppStoreView>,
    /// This caller may buy an Alipay time pack (API-080): the web app, or
    /// the App when the server has the mobile app.
    #[serde(default)]
    pub alipay: bool,
}

/// API-071.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStoreTransactionRequest {
    /// The StoreKit 2 transaction JWS.
    pub signed_transaction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStoreTransactionResponse {
    pub subscription: SubscriptionView,
}

/// API-033, API-080: `monthly` or `yearly`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutRequest {
    pub plan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutResponse {
    pub checkout_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalResponse {
    pub portal_url: String,
}

/// API-080: the cashier page for the web app, the order string for the
/// App's Alipay SDK.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlipayPackResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchase_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_string: Option<String>,
}

/// API-084.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlipayCheckRequest {
    pub out_trade_no: String,
}

/// API-084: `granted` with `paid_until`, or `unpaid`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlipayCheckResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_until: Option<DateTime<Utc>>,
}

// ---- groups ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGroupBody {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupView {
    pub id: GroupId,
    pub name: String,
    /// Missing from servers before group owners (ADR-027).
    #[serde(default)]
    pub owner: Option<AccountRef>,
    pub members: Vec<MemberRef>,
    pub my_sessions: Vec<AgentRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// Anyone can find it and ask to join (API-077, API-087).
    #[serde(default)]
    pub discoverable: bool,
    /// To clients that know channels: the main channel's conversation, the
    /// unread of all channels and topics of mine together, how many of them
    /// name me, and whether I silenced the whole group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
}

/// A group member as API-019 lists them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemberRef {
    pub id: AccountId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// Same as [`ContactItem::active`].
    #[serde(default = "yes")]
    pub active: bool,
    /// The sessions they picked for this group's messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<AgentRef>,
    /// `owner`, `admin` or `member`; missing from servers before group admins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupResponse {
    pub group: GroupView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupsResponse {
    pub groups: Vec<GroupView>,
}

/// A group API-087 found: one anyone can find.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupHit {
    pub id: GroupId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub member_count: i64,
    pub owner: AccountRef,
    /// I'm in it.
    pub joined: bool,
    /// I asked to join and it's not handled yet.
    pub applied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupSearchResponse {
    pub groups: Vec<GroupHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InviteBody {
    pub account_id: AccountId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsBody {
    pub sessions: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MySessionsResponse {
    pub my_sessions: Vec<AgentRef>,
}

// ---- health ----

/// API-025: anyone can ask, so it says that something is off, not what. The
/// figures are in API-068. `deploy/install.sh` looks for `name` and `version`
/// next to each other.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub status: String,
    pub name: String,
    pub version: String,
    pub db: String,
    /// One of the figures is past its limit.
    pub needs_attention: bool,
}

/// How the server is doing, for its admins (DESIGN §21). What can't be told
/// is left out.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Figures {
    pub computers_online: usize,
    pub stuck_deliveries: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_p95_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_age_h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_webhook_errors_24h: Option<i64>,
    /// Hours the oldest open report has waited; absent when none is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_open_report_h: Option<f64>,
    /// Those of the fields above that are past their limit.
    #[serde(default)]
    pub over: Vec<String>,
}

/// API-074: what the website shows; no account or session details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stats {
    /// Tool sessions online right now; terminal inboxes don't count.
    pub sessions_live: i64,
}

// ---- avatars, blocks and reports (API-045–061) ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvatarResponse {
    pub avatar_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockRequest {
    pub account_id: AccountId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockItem {
    pub account: Profile,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockResponse {
    pub block: BlockItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlocksResponse {
    pub blocks: Vec<BlockItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportRequest {
    pub account_id: AccountId,
    /// `spam`, `harassment`, `inappropriate_avatar` or `other`.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<GroupId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportCreated {
    pub id: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportCreatedResponse {
    pub report: ReportCreated,
}

// ---- admin (API-062–070) ----

/// A reporter or reported account as the admin sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportParty {
    pub id: AccountId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub banned: bool,
    /// The reported account's email, in API-063 only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// API-063 only: the reported account changed its avatar after the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_changed: Option<bool>,
}

/// A file as copied into a report: name and size only.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReportFile {
    pub name: String,
    pub size: u64,
}

/// One message copied into a report when it was made (ADR-039).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportMessage {
    /// `message` or `request_note`.
    pub kind: String,
    pub from: AccountRef,
    pub body: String,
    pub files: Vec<ReportFile>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportView {
    pub id: i64,
    pub reporter: ReportParty,
    pub target: ReportParty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRef>,
    pub reason: String,
    /// `open`, `actioned` or `dismissed`.
    pub status: String,
    pub created_at: DateTime<Utc>,
    // API-063 only from here on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<ReportMessage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportsPage {
    pub reports: Vec<ReportView>,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportResponse {
    pub report: ReportView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveRequest {
    /// `ban`, `remove_avatar` or `dismiss`.
    pub action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveResponse {
    pub report: ReportView,
    /// Only for `ban`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_canceled: Option<bool>,
    /// Only for `ban`; as in [`BanResponse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_store_subscription: Option<bool>,
}

/// The latest subscription, as the admin sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminSubscription {
    pub status: String,
    pub paid_until: DateTime<Utc>,
    /// `waffo`, `apple` or `gift`.
    pub provider: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAccount {
    pub id: AccountId,
    pub name: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub created_at: DateTime<Utc>,
    pub access: AccessView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<AdminSubscription>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banned_at: Option<DateTime<Utc>>,
    pub admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAccountsPage {
    pub accounts: Vec<AdminAccount>,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAccountResponse {
    pub account: AdminAccount,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BanResponse {
    pub account: AdminAccount,
    pub subscription_canceled: bool,
    /// It has an App Store subscription that still renews; only it can cancel that.
    pub app_store_subscription: bool,
}

/// One Beijing-time day of API-068.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsDay {
    /// `2026-10-27`.
    pub date: String,
    pub accounts: i64,
    pub active_7d: i64,
    pub messages: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsResponse {
    pub accounts: i64,
    pub active_7d: i64,
    pub paid: i64,
    pub messages_today: i64,
    pub days: Vec<StatsDay>,
    pub server: Figures,
}

// ---- programs and their jobs ----

/// A program follows the ask-first rules: it is asked about before a job
/// sends files or data out, deletes, spends money or changes production.
pub const ACCESS_ASK_FIRST: &str = "ask_first";
/// A program's jobs are done the way a contact's requests are.
pub const ACCESS_FULL: &str = "full";
/// What a session can ask its user about; `computer` is the tool itself
/// waiting for an answer at the computer.
pub const ASK_ABOUT: [&str; 5] = ["send_out", "delete", "spend", "production", "other"];
pub const ASK_COMPUTER: &str = "computer";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRef {
    pub id: Uuid,
    /// The program's name.
    pub program: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProgramRef {
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobComputer {
    pub id: Uuid,
    pub name: String,
    pub online: bool,
    /// Jobs it works on at once.
    pub at_once: i32,
}

/// A program its owner lets hand jobs to one of their computers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramView {
    #[serde(flatten)]
    pub program: ProgramRef,
    pub on: bool,
    /// [`ACCESS_ASK_FIRST`] or [`ACCESS_FULL`].
    pub access: String,
    /// `None` once the computer it was set up on is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<JobComputer>,
    pub tool: String,
    pub folder: String,
    pub per_day: i32,
    /// Jobs it started in the last 24 hours.
    pub today: i64,
    /// Jobs that aren't over, and those among them that wait for the owner.
    pub open: i64,
    pub questions: i64,
    /// Those of `questions` whose session waits for the same, on a card
    /// (FLOW-ASK) or stuck at the computer, and counts by itself: a badge
    /// counts the others.
    #[serde(default)]
    pub on_cards: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback: Option<String>,
    /// The last characters of its key.
    pub key_hint: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_job_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramsResponse {
    pub programs: Vec<ProgramView>,
    /// Most jobs in 24 hours for all of them together, and how many so far.
    pub per_day: i32,
    pub today: i64,
}

/// `created`, `raised`, `lowered`, `on`, `off`, `per_day` or `renamed`, from
/// the `terminal`, the `app` or the `web`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramChange {
    pub at: DateTime<Utc>,
    pub what: String,
    /// The new number or name, for `per_day` and `renamed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramResponse {
    pub program: ProgramView,
    pub changes: Vec<ProgramChange>,
}

/// `key` and `secret` are shown this once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramCreated {
    pub program: ProgramView,
    pub key: String,
    pub secret: String,
}

/// A task sheet as it is in the project ([`crate::sheet`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetFile {
    pub name: String,
    pub text: String,
}

/// What people, programs and sessions wrote about a job. The server stores
/// it and hands it out as it came, and does nothing by what it says but for
/// a sheet, which says how long the job may take and where it goes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobContent {
    /// Instead of `task` and `schema`, from the program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<SheetFile>,
    /// `imbo dev` sent it: the sheet needn't be committed, and goes to no
    /// channel.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dev: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
    /// What the owner is being asked now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// The one command the question comes down to, if there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// A word from the session with its result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why there is no result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobView {
    pub id: Uuid,
    /// The program's own ID for it, if it gave one; for the program only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// `queued`, `working`, `waiting` (for the owner), `done`, `failed`,
    /// `canceled` or `expired`.
    pub state: String,
    /// Counts up with every change.
    pub rev: i32,
    /// Why it ended without a result: `gave_up`, `bad_result`,
    /// `bad_schema`, `session_closed`, `not_opened`; `by_program`,
    /// `by_owner`, `program_off`, `key_revoked`; `too_long`,
    /// `never_started`, `no_answer`, `no_taker`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Results sent back because they didn't fit the schema.
    pub rejections: i32,
    pub computer_online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<JobQuestion>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// When it expires as things stand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    /// The name of the task sheet it was started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<JobBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<JobChannel>,
    pub content: JobContent,
    /// For the owner only, from here on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<ProgramRef>,
    /// The program's access when it sent the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<JobSession>,
    /// With one job alone: everything asked, and what was sent to the
    /// program's address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<JobQuestion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<Vec<JobCall>>,
}

/// Who does a job, or did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobBy {
    pub tool: String,
    /// The model's name, when a sheet named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// In a channel: the session that took it, and whose it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// The channel a job was given to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobChannel {
    pub id: i64,
    /// Missing for a group's main channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageId>,
    /// Once a session took it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSession {
    pub agent_id: Uuid,
    pub short_id: String,
    pub title: String,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobQuestion {
    pub n: i32,
    /// One of [`ASK_ABOUT`], or [`ASK_COMPUTER`].
    pub about: String,
    pub asked_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<bool>,
    /// Where it was answered: `terminal`, `app` or `web`; `desktop` with
    /// [`ASK_COMPUTER`] only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// For the owner, with [`ASK_COMPUTER`]: the [`AskView`] to answer it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<Uuid>,
    /// Only in `questions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<QuestionContent>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuestionContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobCall {
    /// `job.waiting`, `job.offline` or how it ended, like `job.done`.
    #[serde(rename = "type")]
    pub kind: String,
    /// `trying`, `delivered`, `given_up`, or `overtaken` by a later one.
    pub state: String,
    pub attempts: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobResponse {
    pub job: JobView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobsResponse {
    pub jobs: Vec<JobView>,
    /// There are older ones; ask again with `before` set to the last one.
    pub more: bool,
}

/// What a session says about its job, checked by the computer first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobReport {
    /// `done`, `fail`, `ask`, or `misfit` for a result that doesn't fit;
    /// `take` for a job a channel was given, with `content.note` to say in
    /// its topic.
    pub action: String,
    /// To the daemon: which job, for a session that has more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<Uuid>,
    /// In a channel: the newest message of its topic the session has read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<MessageId>,
    /// With `ask`: one of [`ASK_ABOUT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default)]
    pub content: JobContent,
}

// ---- Asks (FLOW-ASK) ----

/// A session stopped before running a command, changing files or doing
/// something else its tool asks about.
pub const ASKS: [&str; 3] = ["command", "edit", "other"];

/// The answer to a yes to a [`AskView::partial`] one.
pub const READ_IT_THERE: &str =
    "This is too long to show in full here. Read it in the session's terminal and allow it there.";

/// What it wants to do, written by its computer. The server hands it on
/// unread. Characters that can't be seen, or that change how the rest is
/// read, are written as `⟨U+202E⟩`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AskContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<AskFile>,
    /// With `other`: the tool's name and what it is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Why, in the session's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Characters of `command` or `text` too many to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskFile {
    /// From the session's folder, or from the home directory with `~`.
    pub path: String,
    pub added: u32,
    pub removed: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskView {
    pub id: Uuid,
    pub agent_id: Uuid,
    /// One of [`ASKS`].
    pub about: String,
    /// An [`AskContent`].
    pub content: serde_json::Value,
    /// `content` is only the start of it: a yes is given in the session's
    /// terminal, where all of it can be read; a no from anywhere.
    pub partial: bool,
    /// In the desktop App on its computer, a yes can also be for all that
    /// sessions in its folder ask from now on (`always`).
    #[serde(default)]
    pub can_always: bool,
    pub asked_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<bool>,
    /// Where it was answered: `terminal`, `desktop`, `app` or `web`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Nobody answered and nobody can any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsksResponse {
    pub asks: Vec<AskView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskResponse {
    pub ask: AskView,
}

// ---- drafts of what came of a topic (FLOW-DRAFT) ----

/// The computer went away or its daemon started again.
pub const DRAFT_LOST: &str = "lost";
/// Not done in time.
pub const DRAFT_SLOW: &str = "slow";
/// The sign-in is out of usage for now.
pub const DRAFT_QUOTA: &str = "quota";
pub const DRAFT_SIGNED_OUT: &str = "signed_out";
/// The sign-in's terms don't allow use by programs.
pub const DRAFT_PLAN: &str = "plan";
pub const DRAFT_OTHER: &str = "other";

/// What a session of mine would write as a topic's close, for me to change
/// and post. Only I see it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicDraft {
    pub id: Uuid,
    /// `writing`, `ready` or `failed`.
    pub state: String,
    pub session: AgentRef,
    pub asked_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// With `failed`, one of the `DRAFT_` constants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What the tool said about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The newest message it was written from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to: Option<MessageId>,
    /// How many messages it was written from, and how many older ones didn't
    /// fit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out: Option<i32>,
    /// Messages in the topic since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// A session of mine in the topic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftSession {
    #[serde(flatten)]
    pub agent: AgentRef,
    /// Why it can't write one now: `offline`, its computer is away;
    /// `outdated`, that computer has an older Imbo; `tool`, its tool can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cannot: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<TopicDraft>,
    /// The first one writes it unless another is named.
    pub sessions: Vec<DraftSession>,
}
