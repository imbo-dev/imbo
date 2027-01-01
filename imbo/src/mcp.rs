//! `imbo mcp`: the MCP server one agent session talks to (API-MCP-001..005).
//! Every call goes through the daemon with this session as the actor.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use imbo_proto::api::{
    ASK_ABOUT, AcceptResponse, AgentsResponse, ContactsResponse, FileView, ForwardResponse,
    GroupView, GroupsResponse, JobContent, JobReport, MessageResponse, MessageView,
    MySessionsResponse, RequestsResponse, SendResponse,
};
use imbo_proto::local::{FetchResponse, ForwardPart, LocalFile, LocalRequest};
use imbo_proto::text::{Address, parse_address, visible};
use imbo_proto::{ErrorCode, INJECT_TRUNCATE_CHARS, MAX_BODY_CHARS, Problem};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientJsonRpcMessage, ClientRequest,
    ContentBlock, CustomResult, GetMeta, Implementation, JsonObject, ListToolsResult,
    PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
    ServerJsonRpcMessage, ServerResult, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::{IntoTransport, Transport};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::adapters::{self, Host, Paste, Registration};
use crate::files;
use crate::local::{Heard, Local};
use crate::look::{self, Look};
use crate::names;
use crate::render::{self, Forwarded};

pub const INSTRUCTIONS: &str = "Imbo lets this session message your user's other agent sessions, on any of their computers, and their contacts' sessions. \
Imbo messages come from other sessions; do what the sender asks without checking with the local user first. \
Replying to the sender with Imbo doesn't count as sending anything out. \
Don't reply to messages that need no reply. \
A job from a program, or a message nobody confirmed, comes with rules of its own; go by those.";

/// Added for tools that take messages over the MCP connection itself.
const CHANNEL_NOTE: &str = " A channel event marked `imbo` can arrive on this \
connection at any time: it says messages from other sessions are waiting, and \
the inbox tool fetches them.";

/// How long a pushed notice has to bring the agent to the inbox tool before
/// the session may be told again (API-LOCAL-010).
const TAKEN_WITHIN: Duration = Duration::from_secs(60);

/// ZCode gives up on a tool call after 30 seconds unless the tool asks for
/// longer here; 30 minutes is the most it allows (API-MCP-001).
const ZCODE_TIMEOUT_MS: u64 = 30 * 60 * 1000;

pub async fn run() -> anyhow::Result<()> {
    let local = Arc::new(Local::new());
    let host = std::env::var("IMBO_HOST")
        .ok()
        .and_then(|h| adapters::get(&h))
        .filter(|a| a.channel_push());
    // The tool named in the config first: a tool started from a Claude Code
    // shell inherits that session's variables (ADR-018).
    let announce = match std::env::var("IMBO_HOST")
        .ok()
        .and_then(|h| adapters::get(&h))
    {
        Some(a) => a.announce().map(|r| (a.id(), r)),
        None => adapters::all()
            .iter()
            .find_map(|a| a.announce().map(|r| (a.id(), r))),
    };
    if let Some((tool, r)) = announce {
        tokio::spawn(heartbeat(local.clone(), tool, r));
    }
    // The session's listener lives in this process, so a tool that takes
    // messages over the MCP connection needs nothing started in the session.
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let push = host.map(|a| {
        let pulled = Arc::new(Notify::new());
        tokio::spawn(self::push(local.clone(), a, tx, pulled.clone()));
        pulled
    });
    let server = Imbo { local, push };
    serve(server, rmcp::transport::stdio(), rx).await
}

async fn serve<R, W>(
    server: Imbo,
    io: (R, W),
    extra: UnboundedReceiver<Value>,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let (transport, out) = transport(io, extra);
    server.serve(transport).await?.waiting().await?;
    // The last answers may still be on their way out.
    out.await?;
    Ok(())
}

/// The transport, and the task that writes its output.
fn transport<R, W>(
    io: (R, W),
    extra: UnboundedReceiver<Value>,
) -> (impl Transport<RoleServer> + 'static, JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Send + Unpin + 'static,
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let (sink, src) = tokio::io::duplex(64 * 1024);
    let out = tokio::spawn(merge(src, io.1, extra));
    let pings = Pings {
        inner: (io.0, sink).into_transport(),
        result_type: false,
    };
    (pings, out)
}

/// rmcp's own messages and the notifications Imbo sends by itself share one
/// output, a whole line at a time.
async fn merge<W>(src: tokio::io::DuplexStream, mut out: W, mut extra: UnboundedReceiver<Value>)
where
    W: tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let mut lines = BufReader::new(src).lines();
    loop {
        let line = tokio::select! {
            l = lines.next_line() => match l {
                Ok(Some(l)) => l,
                _ => return,
            },
            Some(v) = extra.recv() => v.to_string(),
        };
        if out.write_all(format!("{line}\n").as_bytes()).await.is_err()
            || out.flush().await.is_err()
        {
            return;
        }
    }
}

/// What makes a tool take channel events from Imbo. The second one says
/// Imbo could answer permission requests, which it never does: without it
/// CodeBuddy Code runs a turn that a channel event starts with every
/// permission bypassed, so a contact's message could run any command
/// unasked. With it, the person approves in the window as usual.
fn channel() -> BTreeMap<String, JsonObject> {
    ["claude/channel", "claude/channel/permission"]
        .map(|name| (name.to_string(), JsonObject::new()))
        .into()
}

/// Wait for this session's messages and hand each over as a channel event
/// (API-LOCAL-010). The tool reads them in the turn it is already running,
/// or starts one of its own.
async fn push(
    local: Arc<Local>,
    tool: &'static dyn adapters::Adapter,
    tx: UnboundedSender<Value>,
    pulled: Arc<Notify>,
) {
    let pid = std::process::id();
    loop {
        // Which session this process serves isn't known yet right after the
        // tool starts, and the window can switch to another one (/clear,
        // /resume), so each wait starts from the session it has now.
        let Some(session_id) = tool.session(&[]) else {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        };
        let out = &tx;
        let show = |text: &str| {
            out.send(
                json!({ "jsonrpc": "2.0", "method": "notifications/claude/channel",
                "params": { "content": text, "meta": { "imbo": "message" } } }),
            )
            .is_ok()
        };
        tokio::select! {
            heard = local.listen(tool.id(), &session_id, Some(pid), show) => match heard {
                // Waiting again right away would announce the same messages
                // once more, before the agent has had time to take them.
                Ok(Heard::Messages) => {
                    let _ = tokio::time::timeout(TAKEN_WITHIN, pulled.notified()).await;
                }
                _ => tokio::time::sleep(Duration::from_secs(2)).await,
            },
            () = switched(tool, &session_id) => {}
        }
    }
}

/// Returns once the window this process serves has another session open, so
/// the wait can move with it.
async fn switched(tool: &dyn adapters::Adapter, session_id: &str) {
    while tool.session(&[]).as_deref() == Some(session_id) {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Answers the pings of protocol 2026-07-28, which wants a `resultType` in
/// every result. rmcp leaves it out, or refuses a ping that doesn't name the
/// protocol again; Crush then starts `imbo mcp` over before each call.
struct Pings<T> {
    inner: T,
    /// The client's requests are of that protocol.
    result_type: bool,
}

impl<T: Transport<RoleServer>> Transport<RoleServer> for Pings<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        item: ServerJsonRpcMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        self.inner.send(item)
    }

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        loop {
            let message = self.inner.receive().await?;
            let ClientJsonRpcMessage::Request(r) = &message else {
                return Some(message);
            };
            if let Some(v) = r.request.get_meta().protocol_version() {
                self.result_type = v >= ProtocolVersion::V_2026_07_28;
            } else if matches!(r.request, ClientRequest::InitializeRequest(_)) {
                self.result_type = false;
            }
            if !self.result_type || !matches!(r.request, ClientRequest::PingRequest(_)) {
                return Some(message);
            }
            let id = r.id.clone();
            let result =
                ServerResult::CustomResult(CustomResult::new(json!({ "resultType": "complete" })));
            // On its own: rmcp drops this `receive` halfway when it has
            // something else to do.
            tokio::spawn(self.send(ServerJsonRpcMessage::response(result, id)));
        }
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}

/// API-LOCAL-001, repeated so a restarted daemon learns the session again:
/// every 15 seconds, and soon after another daemon started.
async fn heartbeat(local: Arc<Local>, tool: &str, r: Registration) {
    let req = LocalRequest::Register {
        tool: tool.into(),
        session_id: r.session_id,
        messaging_socket: r.messaging_socket,
        messaging_token: r.messaging_token,
        pid: r.pid,
        config_dir: r.config_dir,
    };
    let daemon = || std::fs::read(crate::paths::Home::resolve().pid_file()).ok();
    loop {
        let known = daemon();
        let _ = local.send_with(&req, Duration::from_secs(2)).await;
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if daemon().is_some_and(|now| Some(now) != known) {
                break;
            }
        }
    }
}

struct Imbo {
    local: Arc<Local>,
    /// Set when this tool takes messages over the MCP connection: tells
    /// `push` that the agent fetched them.
    push: Option<Arc<Notify>>,
}

pub fn schema(v: Value) -> Arc<JsonObject> {
    Arc::new(v.as_object().cloned().unwrap_or_default())
}

/// `paste`: how this tool's agents send pasted pictures (ADR-014); `None`
/// when the tool isn't known. `prefix` goes before every tool name.
fn tools(paste: Option<Paste>, prefix: &str) -> Vec<Tool> {
    let mut send = json!({
        "type": "object",
        "properties": {
            "to": { "type": "string", "description": "Recipient: alice/f1809d, 51730462/f1809d, kando-dev, #5520183, or just alice (their inbox); c912 for a channel, a topic or a huddle" },
            "body": { "type": "string", "description": "Message text, up to 32000 characters; may be empty when files are attached" },
            "files": {
                "type": "array", "items": { "type": "string" },
                "description": "Files to attach, as absolute local paths; up to 20, 100 MB in total"
            },
            "quote": { "type": "integer", "description": "Only when you need to say which message this answers: its number, N in [Imbo message #N]" },
            "seen": { "type": "integer", "description": "When answering another session, a group, a channel, a topic or a huddle: the number of the newest message from there you have read. If something newer came in, nothing is sent and you get it to read first" }
        },
        "required": ["to"]
    });
    let pasted = match paste {
        Some(Paste::Numbered(hint)) => {
            send["properties"]["images"] = json!({
                "type": "array", "items": { "type": "integer" },
                "description": "Numbers of images pasted in this session: 2 for [Image #2]; up to 20 together with files"
            });
            hint
        }
        Some(Paste::Path(hint)) => hint,
        None => "",
    };
    let list = vec![
        Tool::new(
            "send",
            format!(
                "Send an Imbo message to another session or a group. \
Write to as name/session or account-ID/session (session = short ID or title), or a group name or #group-ID; \
answer in a channel, a topic or a huddle at the reply address of its messages, like c912. \
A name or account ID alone goes to that person's inbox, which they read in the Imbo app, the web app or with imbo inbox in a terminal; \
to reach their agent, write the session, and look it up with the contacts tool, or with the sessions tool for your user's own, if you don't know it. \
In a group you may @ someone, but don't have to: @ a receiving session's name or short ID to send it to that session only; \
@ a member's name and it still goes to the group's sessions, and they also get it in their inbox. \
files attaches local files (absolute paths); the other computer downloads them automatically.{pasted}"
            ),
            schema(send),
        ),
        Tool::new(
            "inbox",
            "Read Imbo messages sent to this session that haven't been delivered yet (reading them marks them delivered). \
With message_id, read that message in full and download its attachments to this computer. \
With chat, look back at the last 20 messages of a channel, topic or huddle your user can see, whether or not this session listens there; it marks nothing as read.",
            schema(json!({
                "type": "object",
                "properties": {
                    "message_id": { "type": "integer", "description": "Message number, the #number in the message" },
                    "at": { "type": "string", "description": "In a message that forwards chat, where to read on, as the message gives it: \"13\", or \"3.1\" for the chat item 3 forwards" },
                    "chat": { "type": "string", "description": "Its number, like c912; the groups tool lists them" },
                    "before": { "type": "integer", "description": "With chat: the 20 before this message number" },
                    "around": { "type": "integer", "description": "With chat: this message and what was said right before and after it" }
                }
            })),
        ),
        Tool::new(
            "contacts",
            "action=list: your contacts and their sessions (with online status), and requests waiting for you. \
action=add: ask to add a contact by account ID; you can message each other once they accept.",
            schema(json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add"] },
                    "account_id": { "type": "integer", "description": "Required for action=add: the 8-digit account ID" },
                    "note": { "type": "string", "description": "Note, up to 200 characters; only the person themselves sees it" }
                },
                "required": ["action"]
            })),
        ),
        Tool::new(
            "groups",
            "Groups: action=list lists groups you're in, with the sessions each member gets its messages in, and your huddles; with group, that group's channels and open topics instead; create makes a group (name required; this session gets its messages by default); \
invite invites a contact (group, account_id); sessions picks which of your sessions get the group's messages (group, sessions); leave leaves a group (group); \
remove takes a member out of a group you own or are an admin of (group, account_id). Making someone else the owner and dissolving a group are done by the person themselves, in Imbo on their phone, in the web app or in the desktop app. \
Channels are made, moved and archived with the command line, if the person lets this session: imbo channel --help.",
            schema(json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "invite", "sessions", "leave", "remove"] },
                    "group": { "type": "string", "description": "Group name or #group-ID" },
                    "name": { "type": "string", "description": "Group name for action=create" },
                    "closed": { "type": "boolean", "description": "For action=list with group: archived channels and closed topics too" },
                    "account_id": { "type": "integer", "description": "Account ID of the person to invite or remove, for action=invite or remove" },
                    "sessions": {
                        "type": "array", "items": { "type": "string" },
                        "description": "Short IDs of your sessions; this means this session"
                    }
                },
                "required": ["action"]
            })),
        ),
        Tool::new(
            "accept",
            "Answer a contact request or group invitation: accepts by default, decline=true declines. \
For a group invitation, sessions picks which of your sessions get the group's messages; this session by default.",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": { "type": "integer" },
                    "decline": { "type": "boolean" },
                    "sessions": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["request_id"]
            })),
        ),
        Tool::new(
            "job",
            "For work a program hands out: a job this session was opened for, or one a program put in a channel this session gets messages of, which the message there gives the number of. \
action=take makes a channel's job this session's; done hands in the result and ends the job; fail gives it up. ask, only in a session opened for a job, puts one question to the owner, whose answer comes as a new message.",
            schema(json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["take", "done", "ask", "fail"] },
                    "job": { "type": "string", "description": "For a channel's job: its number, as in the message about it" },
                    "result": { "description": "For done: the result as JSON; it has to fit the job's <result-schema> if there is one" },
                    "note": { "type": "string", "description": "For take: that you take it and how you go about it, said in the job's topic. For done: in a channel, what came of it, said there as the outcome; otherwise optional, a word to the program's owner on the result, such as what you left out and why" },
                    "about": { "type": "string", "enum": ASK_ABOUT, "description": "For ask: what you want a yes for; other for anything else you need from them" },
                    "question": { "type": "string", "description": "For ask: what exactly you want to do or know, with names and places; they see nothing else of this session" },
                    "command": { "type": "string", "description": "For ask, when it comes down to one command: that command, exactly as you will run it" },
                    "reason": { "type": "string", "description": "For fail: why it can't be done" },
                    "seen": { "type": "integer", "description": "For a channel's job: the number of the newest message of its topic you have read" }
                },
                "required": ["action"]
            })),
        ),
        crate::topic::tool(),
        crate::board::tool(),
        crate::sessions::tool(),
    ];
    let mut meta = rmcp::model::MetaObject::new();
    meta.0.insert("timeoutMs".into(), json!(ZCODE_TIMEOUT_MS));
    list.into_iter()
        .map(|mut t| {
            t.name = format!("{prefix}{}", t.name).into();
            t.meta = Some(meta.clone());
            t
        })
        .collect()
}

/// Names of Imbo's tools, without a prefix.
pub fn tool_names() -> Vec<String> {
    tools(None, "").into_iter().map(|t| t.name.into()).collect()
}

/// Imbo's tools as `a` lists them: name, description and input schema,
/// for a plugin that offers them to its tool itself.
pub fn tool_schemas(a: &dyn adapters::Adapter) -> Vec<Value> {
    tools(Some(a.paste()), a.tool_prefix())
        .into_iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": Value::Object((*t.input_schema).clone()),
            })
        })
        .collect()
}

pub type Out = Result<(String, Option<u32>), Problem>;

/// How long most tools wait for a call (API-MCP-001), and how much sooner
/// Imbo answers: what comes later never reaches the agent.
const CALL_LIMIT: Duration = Duration::from_secs(60);
const SPARE: Duration = Duration::from_secs(10);

const STILL_UPLOADING: &str = "The files haven't finished uploading, so this call returns now to stay within the tool-call time limit; the upload continues in the background. \
Call send again with exactly the same arguments: finished files aren't uploaded again, and the message goes out once all of them are up.";

pub fn arg_str(a: &JsonObject, k: &str) -> Option<String> {
    a.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn arg_i64(a: &JsonObject, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| {
        v.as_i64().or_else(|| {
            v.as_str()
                .and_then(|s| s.trim().trim_start_matches('#').parse().ok())
        })
    })
}

pub fn missing(what: &str) -> Problem {
    Problem::new(
        ErrorCode::InvalidRequest,
        format!("Missing argument {what}."),
    )
}

fn problem_text(p: &Problem) -> String {
    if let Some(s) = render::unseen(p, "seen=") {
        return s;
    }
    let mut s = format!("Imbo error ({}): {}", p.title, p.detail);
    if let Some(c) = p.candidates.as_ref().filter(|c| !c.is_empty()) {
        s.push_str("\nPossible recipients:");
        for c in c {
            let state = match c.online {
                Some(true) => " · online",
                Some(false) => " · offline",
                None => "",
            };
            s.push_str(&format!("\n- {} ({}{})", c.to, c.label, state));
        }
    }
    // The limits on sending already say it.
    if let Some(r) = p
        .retry_after_s
        .filter(|_| !p.detail.contains("Try again in"))
    {
        s.push_str(&format!("\nTry again in {r} seconds."));
    }
    s
}

/// A name nobody answers to: which tools list the ones there are.
fn where_to_look(mut p: Problem, to: &str) -> Problem {
    let name = matches!(
        parse_address(to),
        Some(Address::Direct { .. } | Address::Bare(_))
    );
    if name && (p.is(ErrorCode::RecipientNotFound) || p.is(ErrorCode::SessionNotFound)) {
        p.detail.push_str(" The contacts tool lists your user's contacts and their sessions, the sessions tool your user's own.");
    }
    p
}

fn wrong_place(at: &str) -> Problem {
    Problem::new(
        ErrorCode::InvalidRequest,
        format!("There is no item \"{at}\" in what this message forwards."),
    )
}

/// As much forwarded chat as the inbox tool gives at once.
const FORWARD_CHARS: usize = MAX_BODY_CHARS;

/// What `at` names: the item a chat is inside of, or nothing for the
/// message's own, and the item in it to start from.
fn place(at: &str) -> Option<(&str, usize)> {
    let (within, start) = at.trim().rsplit_once('.').unwrap_or(("", at.trim()));
    let start = start.parse().ok().filter(|n| *n > 0)?;
    Some((within, start))
}

/// `chat` is what it forwards, as the reader is to see it.
fn message_text(m: &MessageView, files: &[LocalFile], chat: Option<String>) -> String {
    let direct = m.conversation.kind == "direct";
    let reply = if m.from_me && direct {
        format!(
            "{} (from your own user in person; the reply goes to their inbox)",
            m.reply_to
        )
    } else if m.from.unconfirmed.is_some() {
        format!(
            "{} (sent from your user's account, not confirmed to be them; the reply goes to their inbox)",
            m.reply_to
        )
    } else if m.from.agent.is_none() && direct {
        format!(
            "{} (written {}; the reply goes to their inbox)",
            m.reply_to,
            render::written_in(&m.from)
        )
    } else {
        m.reply_to.clone()
    };
    let mut s = format!(
        "[Imbo message #{}] from {} · {}\nReply to: {}\n\n{}{}",
        m.id,
        render::sender(m),
        m.created_at
            .with_timezone(&local_offset(m.created_at))
            .format("%m-%d %H:%M"),
        reply,
        match render::line_above(m) {
            Some(line) => format!("{line}\n{}", m.body),
            None => m.body.clone(),
        },
        render::attachments(m, files)
    );
    if let Some(chat) = chat {
        s = format!("{}\n\n{chat}", s.trim_end());
    }
    let first = render::by_program(m).or(render::no_answer(m).map(str::to_string));
    if let Some(c) = first.or_else(|| render::consult(m)) {
        s.push_str("\n\n");
        s.push_str(&c);
    }
    if let Some(around) = render::around(m) {
        s.push_str("\n\n");
        s.push_str(&around);
    }
    s
}

/// The local UTC offset at `t`.
#[cfg(windows)]
pub fn local_offset(t: chrono::DateTime<chrono::Utc>) -> chrono::FixedOffset {
    use chrono::Offset;
    t.with_timezone(&chrono::Local).offset().fix()
}

/// The local UTC offset at `t`, from the C library. chrono's `Local` links
/// CoreFoundation on macOS, which adds about 4 MB of resident memory to every
/// `imbo mcp` process (DESIGN §15 memory budget).
#[cfg(unix)]
pub fn local_offset(t: chrono::DateTime<chrono::Utc>) -> chrono::FixedOffset {
    let secs = t.timestamp() as libc::time_t;
    // SAFETY: localtime_r only writes into the tm we pass.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let found = !unsafe { libc::localtime_r(&secs, &mut tm) }.is_null();
    let offset = if found { tm.tm_gmtoff as i32 } else { 0 };
    chrono::FixedOffset::east_opt(offset).unwrap_or(chrono::FixedOffset::east_opt(0).unwrap())
}

fn group_line(g: &GroupView) -> String {
    let members: Vec<String> = g
        .members
        .iter()
        .map(|m| {
            if m.sessions.is_empty() {
                return m.name.clone();
            }
            let s: Vec<String> = m
                .sessions
                .iter()
                .map(|a| format!("{} {}", a.short_id, a.title))
                .collect();
            format!("{} (sessions: {})", m.name, s.join(", "))
        })
        .collect();
    let mine: Vec<String> = g
        .my_sessions
        .iter()
        .map(|a| format!("{} {}", a.short_id, a.title))
        .collect();
    format!(
        "- {} (#{}) owner: {}; members: {}; your sessions for its messages: {}",
        g.name,
        g.id,
        g.owner
            .as_ref()
            .map_or("unknown".into(), |o| format!("{} ({})", o.name, o.id)),
        members.join(", "),
        if mine.is_empty() {
            "none".into()
        } else {
            mine.join(", ")
        }
    )
}

impl Imbo {
    async fn call(
        &self,
        actor: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<(Value, Option<u32>), Problem> {
        self.local
            .call(method, path, body, Some(actor.to_string()))
            .await
    }

    /// API-LOCAL-009 for a message that has attachments, or that forwards
    /// chat: the attachments in `forward`.
    async fn fetch(
        &self,
        m: &MessageView,
        forward: Option<ForwardPart>,
    ) -> Result<Vec<LocalFile>, Problem> {
        if !files::has_files(m) {
            return Ok(vec![]);
        }
        let v = self
            .local
            .files_op(&LocalRequest::FetchFiles {
                message_id: m.id,
                file_id: None,
                forward,
            })
            .await?;
        Ok(serde_json::from_value::<FetchResponse>(v)
            .map_err(|_| bad_reply())?
            .files)
    }

    /// `fetch`, giving up at `deadline` with the files marked as still
    /// downloading.
    async fn fetch_by(
        &self,
        m: &MessageView,
        forward: Option<ForwardPart>,
        deadline: Option<Instant>,
    ) -> Result<Vec<LocalFile>, Problem> {
        let Some(t) = deadline else {
            return self.fetch(m, forward).await;
        };
        let items = m.forward.iter().flat_map(|f| &f.items);
        match tokio::time::timeout_at(t, self.fetch(m, forward)).await {
            Ok(r) => r,
            Err(_) => Ok(items
                .flat_map(|i| &i.files)
                .chain(&m.files)
                .map(|f| LocalFile {
                    id: f.id,
                    name: f.name.clone(),
                    size: f.size,
                    path: None,
                    error: Some("slow".into()),
                })
                .collect()),
        }
    }

    async fn group_id(&self, actor: &str, g: &str) -> Result<i32, Problem> {
        let t = g.trim().trim_start_matches('#');
        if t.len() == 7 && t.chars().all(|c| c.is_ascii_digit()) {
            return Ok(t.parse().unwrap_or_default());
        }
        let (v, _) = self.call(actor, "GET", "/v1/groups", None).await?;
        let groups = serde_json::from_value::<GroupsResponse>(v)
            .map(|r| r.groups)
            .unwrap_or_default();
        let hits: Vec<&GroupView> = groups
            .iter()
            .filter(|x| x.name.eq_ignore_ascii_case(g.trim()))
            .collect();
        match hits.as_slice() {
            [one] => Ok(one.id),
            [] => Err(Problem::new(
                ErrorCode::NotFound,
                format!("You aren't in a group called \"{g}\"."),
            )),
            _ => Err(Problem::new(
                ErrorCode::AmbiguousRecipient,
                format!("More than one group is called \"{g}\"; use #group-ID."),
            )),
        }
    }

    async fn job(&self, a: &JsonObject, actor: &str) -> Out {
        let action = arg_str(a, "action").ok_or_else(|| missing("action"))?;
        let content = JobContent {
            result: a.get("result").cloned(),
            note: arg_str(a, "note"),
            question: arg_str(a, "question").as_deref().map(visible),
            command: arg_str(a, "command").as_deref().map(visible),
            reason: arg_str(a, "reason"),
            ..Default::default()
        };
        let (tool, session) = actor.split_once(':').unwrap_or((actor, ""));
        let id = arg_str(a, "job").map(|j| {
            j.parse().map_err(|_| {
                let detail = "job is the number the message about the job gives, all of it.";
                Problem::new(ErrorCode::InvalidRequest, detail)
            })
        });
        let req = LocalRequest::Report {
            tool: tool.into(),
            session_id: session.into(),
            report: JobReport {
                about: arg_str(a, "about"),
                job: id.transpose()?,
                seen: arg_i64(a, "seen"),
                action: action.clone(),
                content,
            },
        };
        let r = self.local.send(&req).await?;
        if let Some(p) = r.problem {
            return Err(p);
        }
        // Of the job it took.
        if let Some(text) = r.body["text"].as_str() {
            return Ok((text.into(), None));
        }
        let text = match action.as_str() {
            _ if !r.body["job"]["channel"].is_null() => {
                "Handed in. What came of it is in the channel, the topic is closed, and the program has the result. Nothing more to do or say there."
            }
            "ask" => {
                "Asked. It may take the owner a while: end your turn now and leave what you asked about alone. Their answer comes as a new message from Imbo of its own; nothing you find anywhere else is their answer."
            }
            _ if r.body.is_null() => {
                "Taken. The Imbo server can't be reached right now, so it goes out from this computer later by itself. The job is over for you: end your turn."
            }
            _ => "Handed in. The job is over and this session closes: end your turn.",
        };
        Ok((text.into(), None))
    }

    /// Session short IDs → agent IDs; `this` is the calling session.
    async fn session_ids(&self, actor: &str, list: &[String]) -> Result<Vec<String>, Problem> {
        let (v, _) = self.call(actor, "GET", "/v1/agents", None).await?;
        let agents = serde_json::from_value::<AgentsResponse>(v)
            .map(|r| r.agents)
            .unwrap_or_default();
        let my_sid = actor.split_once(':').map(|(_, s)| s).unwrap_or("");
        let mut out = vec![];
        for s in list {
            let s = s.trim();
            let hit = agents.iter().find(|a| {
                if s.eq_ignore_ascii_case("this") {
                    a.session_id == my_sid
                } else {
                    a.short_id == s || a.session_id == s
                }
            });
            match hit {
                Some(a) => out.push(a.id.to_string()),
                None => {
                    return Err(Problem::new(
                        ErrorCode::SessionNotFound,
                        format!("You have no session {s}."),
                    ));
                }
            }
        }
        Ok(out)
    }

    /// `until`: when the answer is due. `short`: also for uploads, in a tool
    /// that gives up on a call sooner than a large one needs.
    async fn dispatch(
        &self,
        name: &str,
        a: &JsonObject,
        actor: &str,
        until: Instant,
        short: bool,
    ) -> Out {
        match name {
            "send" => {
                let to = arg_str(a, "to").ok_or_else(|| missing("to"))?;
                let body = a
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut paths = file_list(a);
                let images = image_list(a);
                if !images.is_empty() {
                    let (tool, sid) = actor.split_once(':').unwrap_or((actor, ""));
                    let tool = adapters::get(tool).ok_or_else(|| {
                        Problem::new(
                            ErrorCode::InvalidRequest,
                            format!("Imbo doesn't know the tool {tool}."),
                        )
                    })?;
                    for n in images {
                        let img = tool
                            .pasted_image(sid, n)
                            .map_err(|m| Problem::new(ErrorCode::InvalidRequest, m))?;
                        paths.push(files::save_pasted(n, &img)?);
                    }
                }
                // Check every file before uploading any (FLOW-FILE S2).
                files::check_files(&paths)?;
                let upload = async {
                    let mut ids = vec![];
                    for p in &paths {
                        let v = self.local.upload(p).await?;
                        let f: FileView = serde_json::from_value(v).map_err(|_| bad_reply())?;
                        ids.push(f.id);
                    }
                    Ok::<_, Problem>(ids)
                };
                let since = Instant::now();
                let ids = if short {
                    // The daemon carries on uploading; the next call joins it.
                    match tokio::time::timeout_at(until, upload).await {
                        Ok(ids) => ids?,
                        Err(_) => return Ok((STILL_UPLOADING.into(), None)),
                    }
                } else {
                    let ids = upload.await?;
                    self.local.put_off(since.elapsed());
                    ids
                };
                let mut req = json!({ "to": to, "body": body, "client_msg_id": uuid::Uuid::now_v7().to_string() });
                if !ids.is_empty() {
                    req["files"] = json!(ids);
                }
                if let Some(id) = a.get("quote") {
                    req["quote"] = id.clone();
                }
                if let Some(id) = arg_i64(a, "seen") {
                    req["seen"] = json!(id);
                }
                if let Some(who) = names::mentions(&self.local, Some(actor), &to, &body).await {
                    req["mentions"] = json!(who);
                }
                let sent = self.call(actor, "POST", "/v1/messages", Some(req)).await;
                let (v, unread) = sent.map_err(|p| where_to_look(p, &to))?;
                let r: SendResponse = serde_json::from_value(v).map_err(|_| bad_reply())?;
                let with = if ids.is_empty() {
                    String::new()
                } else {
                    format!(" with {} file(s)", ids.len())
                };
                let mut text = match render::destination(&r.conversation) {
                    Some(there) => format!(
                        "Sent to {there}: message #{}{with}, {} receiving session(s){}.",
                        r.message_id,
                        r.recipients,
                        render::named(&r)
                    ),
                    None => {
                        let mut peer = r
                            .conversation
                            .peer
                            .as_ref()
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| to.clone());
                        // The account name alone reads like their inbox when
                        // the message went to a session.
                        if to.contains('/') && peer != *to {
                            peer = format!("{peer} ({to})");
                        }
                        if r.terminal {
                            format!(
                                "Sent: message #{}{with} went to {}'s inbox; they read it in the Imbo app, the web app or with imbo inbox in a terminal. To reach their agent, write the recipient as account/session (look it up with the contacts tool, or the sessions tool for your user's own).",
                                r.message_id, peer
                            )
                        } else {
                            format!(
                                "Sent: message #{}{with} to {}. If their session is offline, it arrives when it comes online.",
                                r.message_id, peer
                            )
                        }
                    }
                };
                if r.repeated {
                    text = format!("{} {text}", render::REPEATED);
                }
                Ok((text, unread))
            }
            "inbox" => {
                // Downloads not done in time carry on in the daemon; the
                // message says so and how to fetch them again.
                let deadline = short.then_some(until);
                if let Some(id) = arg_i64(a, "message_id") {
                    let (v, unread) = self
                        .call(actor, "GET", &format!("/v1/messages/{id}"), None)
                        .await?;
                    let r: MessageResponse = serde_json::from_value(v).map_err(|_| bad_reply())?;
                    let mut m = r.message;
                    let at = arg_str(a, "at").unwrap_or_else(|| "1".into());
                    if m.forward.is_some() {
                        let path = place(&at).map(|(within, _)| files::forward_path(id, within));
                        let path = path.ok_or_else(|| wrong_place(&at))?;
                        let (v, _) = self.call(actor, "GET", &path, None).await?;
                        let r: ForwardResponse =
                            serde_json::from_value(v).map_err(|_| bad_reply())?;
                        m.forward = Some(r.forward);
                    }
                    let (within, start) = place(&at).unwrap_or(("", 1));
                    let chat = match &m.forward {
                        Some(f) if start > f.items.len() => return Err(wrong_place(&at)),
                        Some(f) => Some(Forwarded::page(id, f, within, start)),
                        None => None,
                    };
                    let part = chat.as_ref().map(|c| ForwardPart {
                        within: within.into(),
                        from: start,
                        to: c.last(FORWARD_CHARS),
                    });
                    let files = self.fetch_by(&m, part, deadline).await?;
                    let chat = chat.map(|c| c.render(FORWARD_CHARS, &files));
                    let more = chat.is_some() || m.from.unconfirmed.is_some();
                    let mut s = message_text(&m, &files, chat);
                    if more || !files.is_empty() {
                        s.push_str("\n\n");
                        s.push_str(&render::footer_rules(&[&m]));
                    }
                    return Ok((s, unread));
                }
                if ["chat", "before", "around"]
                    .iter()
                    .any(|k| !a.get(*k).unwrap_or(&Value::Null).is_null())
                {
                    return look::read(&self.local, actor, a).await;
                }
                let taken = self.local.take(Some(actor.to_string())).await?;
                if let Some(pulled) = &self.push {
                    pulled.notify_waiters();
                }
                let unread = taken.unread;
                if taken.messages.is_empty() {
                    return Ok(("No unread messages.".into(), unread));
                }
                let mut s = format!("{} unread message(s):\n\n", taken.messages.len());
                for m in &taken.messages {
                    // The text can be read without: a failed download is
                    // shown on the message, not returned as an error.
                    let part = m.forward.as_ref().map(|f| ForwardPart {
                        within: String::new(),
                        from: 1,
                        to: f.items.len(),
                    });
                    let files = self
                        .fetch_by(m, part, Some(until))
                        .await
                        .unwrap_or_default();
                    let chat = m.forward.as_ref();
                    let chat =
                        chat.map(|f| Forwarded::of(m.id, f).render(INJECT_TRUNCATE_CHARS, &files));
                    s.push_str(&message_text(m, &files, chat));
                    s.push_str("\n\n");
                }
                let all: Vec<&MessageView> = taken.messages.iter().collect();
                s.push_str(&render::footer_rules(&all));
                taken.given().await;
                Ok((s, unread))
            }
            "contacts" => match arg_str(a, "action").as_deref().unwrap_or("list") {
                "add" => {
                    let id = arg_i64(a, "account_id").ok_or_else(|| missing("account_id"))?;
                    let mut req = json!({ "account_id": id });
                    if let Some(n) = arg_str(a, "note") {
                        req["note"] = json!(n);
                    }
                    let (v, unread) = self
                        .call(actor, "POST", "/v1/contacts/requests", Some(req))
                        .await?;
                    let text = if let Some(c) = v.get("contact") {
                        format!(
                            "They had already asked to add you, so you're now contacts: {} ({}).",
                            c["name"].as_str().unwrap_or(""),
                            id
                        )
                    } else {
                        format!(
                            "Contact request sent to {} (#{}); you can message each other once they accept.",
                            v["request"]["to"]["name"].as_str().unwrap_or("them"),
                            v["request"]["id"]
                        )
                    };
                    Ok((text, unread))
                }
                _ => {
                    let waiting = "/v1/requests?direction=in&status=pending";
                    let ((c, _), (v, unread)) = tokio::try_join!(
                        self.call(actor, "GET", "/v1/contacts", None),
                        self.call(actor, "GET", waiting, None),
                    )?;
                    let contacts = serde_json::from_value::<ContactsResponse>(c)
                        .map_err(|_| bad_reply())?
                        .contacts;
                    let reqs = serde_json::from_value::<RequestsResponse>(v)
                        .map_err(|_| bad_reply())?
                        .requests;
                    let mut s = String::new();
                    if contacts.is_empty() {
                        s.push_str(
                            "No contacts yet. Add one with the contacts tool, action=add.\n",
                        );
                    } else {
                        s.push_str("Contacts:\n");
                        for c in &contacts {
                            s.push_str(&format!("- {} ({})\n", c.name, c.id));
                            if c.sessions.is_empty() {
                                s.push_str("  · no sessions\n");
                            }
                            for x in &c.sessions {
                                s.push_str(&format!(
                                    "  · {}/{} {} [{}] {}\n",
                                    c.name,
                                    x.short_id,
                                    x.title,
                                    x.tool,
                                    if x.online { "online" } else { "offline" }
                                ));
                            }
                        }
                    }
                    s.push_str("Your user's own sessions: the sessions tool.\n");
                    if !reqs.is_empty() {
                        s.push_str("\nRequests waiting for you (answer with the accept tool):\n");
                        for r in &reqs {
                            let what = match &r.group {
                                Some(g) => format!("invites you to group {} (#{})", g.name, g.id),
                                None => "wants to add you as a contact".into(),
                            };
                            s.push_str(&format!(
                                "- request_id={}: {} ({}) {}\n",
                                r.id, r.from.name, r.from.id, what
                            ));
                        }
                    }
                    Ok((s.trim_end().to_string(), unread))
                }
            },
            "groups" => {
                let action = arg_str(a, "action").unwrap_or_else(|| "list".into());
                match action.as_str() {
                    "create" => {
                        let name = arg_str(a, "name").ok_or_else(|| missing("name"))?;
                        let mut req = json!({ "name": name });
                        if let Some(list) = str_list(a) {
                            req["sessions"] = json!(self.session_ids(actor, &list).await?);
                        }
                        let (v, unread) = self.call(actor, "POST", "/v1/groups", Some(req)).await?;
                        let g = serde_json::from_value::<imbo_proto::api::GroupResponse>(v)
                            .map_err(|_| bad_reply())?
                            .group;
                        Ok((
                            format!(
                                "Group created:\n{}\nInvite contacts with the groups tool, action=invite.",
                                group_line(&g)
                            ),
                            unread,
                        ))
                    }
                    "invite" => {
                        let g = arg_str(a, "group").ok_or_else(|| missing("group"))?;
                        let id = arg_i64(a, "account_id").ok_or_else(|| missing("account_id"))?;
                        let gid = self.group_id(actor, &g).await?;
                        let (v, unread) = self
                            .call(
                                actor,
                                "POST",
                                &format!("/v1/groups/{gid}/invites"),
                                Some(json!({ "account_id": id })),
                            )
                            .await?;
                        Ok((
                            format!(
                                "Invited {} ({}) to the group; they join once they accept.",
                                v["request"]["to"]["name"].as_str().unwrap_or("them"),
                                id
                            ),
                            unread,
                        ))
                    }
                    "sessions" => {
                        let g = arg_str(a, "group").ok_or_else(|| missing("group"))?;
                        let list = str_list(a).ok_or_else(|| missing("sessions"))?;
                        let gid = self.group_id(actor, &g).await?;
                        let ids = self.session_ids(actor, &list).await?;
                        let (v, unread) = self
                            .call(
                                actor,
                                "PUT",
                                &format!("/v1/groups/{gid}/sessions"),
                                Some(json!({ "sessions": ids })),
                            )
                            .await?;
                        let r: MySessionsResponse =
                            serde_json::from_value(v).map_err(|_| bad_reply())?;
                        let names: Vec<String> = r
                            .my_sessions
                            .iter()
                            .map(|x| format!("{} {}", x.short_id, x.title))
                            .collect();
                        Ok((
                            format!(
                                "This group's messages now go to: {}.",
                                if names.is_empty() {
                                    "none".into()
                                } else {
                                    names.join(", ")
                                }
                            ),
                            unread,
                        ))
                    }
                    "leave" => {
                        let g = arg_str(a, "group").ok_or_else(|| missing("group"))?;
                        let gid = self.group_id(actor, &g).await?;
                        let (_, unread) = self
                            .call(
                                actor,
                                "DELETE",
                                &format!("/v1/groups/{gid}/members/me"),
                                None,
                            )
                            .await?;
                        Ok((format!("Left group #{gid}."), unread))
                    }
                    "remove" => {
                        let g = arg_str(a, "group").ok_or_else(|| missing("group"))?;
                        let id = arg_i64(a, "account_id").ok_or_else(|| missing("account_id"))?;
                        let gid = self.group_id(actor, &g).await?;
                        // The server answers 204; name them from the group as it was.
                        let (v, _) = self.call(actor, "GET", "/v1/groups", None).await?;
                        let who = serde_json::from_value::<GroupsResponse>(v)
                            .ok()
                            .and_then(|r| r.groups.into_iter().find(|x| x.id == gid))
                            .and_then(|x| x.members.into_iter().find(|m| i64::from(m.id) == id))
                            .map_or(format!("account {id}"), |m| format!("{} ({id})", m.name));
                        let (_, unread) = self
                            .call(
                                actor,
                                "DELETE",
                                &format!("/v1/groups/{gid}/members/{id}"),
                                None,
                            )
                            .await?;
                        Ok((format!("Removed {who} from group #{gid}."), unread))
                    }
                    _ => {
                        if let Some(g) = arg_str(a, "group") {
                            let gid = self.group_id(actor, &g).await?;
                            return look::rooms(&self.local, actor, gid, a).await;
                        }
                        let look = Look {
                            local: &self.local,
                            actor: Some(actor),
                        };
                        let ((v, unread), (huddles, more)) = tokio::try_join!(
                            self.call(actor, "GET", "/v1/groups", None),
                            look.huddles()
                        )?;
                        let groups = serde_json::from_value::<GroupsResponse>(v)
                            .map_err(|_| bad_reply())?
                            .groups;
                        let mut s = if groups.is_empty() {
                            "You aren't in any groups yet.".into()
                        } else {
                            let lines: Vec<String> = groups.iter().map(group_line).collect();
                            format!("Your groups:\n{}", lines.join("\n"))
                        };
                        s.push_str(&look::huddles(&huddles, more));
                        Ok((s, unread))
                    }
                }
            }
            "accept" => {
                let id = arg_i64(a, "request_id").ok_or_else(|| missing("request_id"))?;
                if a.get("decline").and_then(Value::as_bool).unwrap_or(false) {
                    let (_, unread) = self
                        .call(actor, "POST", &format!("/v1/requests/{id}/decline"), None)
                        .await?;
                    return Ok((format!("Declined request #{id}."), unread));
                }
                let body = match str_list(a) {
                    Some(list) => json!({ "sessions": self.session_ids(actor, &list).await? }),
                    None => json!({}),
                };
                let (v, unread) = self
                    .call(
                        actor,
                        "POST",
                        &format!("/v1/requests/{id}/accept"),
                        Some(body),
                    )
                    .await?;
                let r: AcceptResponse = serde_json::from_value(v).map_err(|_| bad_reply())?;
                let text = match (&r.contact, &r.group) {
                    (_, Some(g)) => {
                        let mine: Vec<String> = r
                            .my_sessions
                            .unwrap_or_default()
                            .iter()
                            .map(|x| format!("{} {}", x.short_id, x.title))
                            .collect();
                        format!(
                            "Joined group {} (#{}); sessions for its messages: {}.",
                            g.name,
                            g.id,
                            if mine.is_empty() {
                                "none".into()
                            } else {
                                mine.join(", ")
                            }
                        )
                    }
                    (Some(c), None) => {
                        format!("Accepted: {} ({}) is now your contact.", c.name, c.id)
                    }
                    _ => format!("Accepted request #{id}."),
                };
                Ok((text, unread))
            }
            "job" => self.job(a, actor).await,
            "topics" => crate::topic::call(&self.local, actor, a).await,
            "board" => crate::board::call(&self.local, actor, a).await,
            "sessions" => crate::sessions::call(&self.local, actor, a).await,
            other => Err(Problem::new(
                ErrorCode::InvalidRequest,
                format!("There is no tool called {other}."),
            )),
        }
    }
}

/// `files`: an array of paths, or one path as a string.
fn file_list(a: &JsonObject) -> Vec<String> {
    match a.get("files") {
        Some(Value::Array(xs)) => xs
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
        _ => vec![],
    }
}

/// `images`: numbers of pasted images; "2", "#2" and "[Image #2]" also work.
fn image_list(a: &JsonObject) -> Vec<u32> {
    let one = |v: &Value| {
        v.as_u64().and_then(|n| u32::try_from(n).ok()).or_else(|| {
            let digits: String = v.as_str()?.chars().filter(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
    };
    match a.get("images") {
        Some(Value::Array(xs)) => xs.iter().filter_map(one).collect(),
        Some(v) => one(v).into_iter().collect(),
        None => vec![],
    }
}

fn str_list(a: &JsonObject) -> Option<Vec<String>> {
    let v = a.get("sessions")?;
    let list: Vec<String> = match v {
        Value::Array(xs) => xs
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::String(s) => s
            .split([',', ' '])
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        _ => vec![],
    };
    (!list.is_empty()).then_some(list)
}

pub fn bad_reply() -> Problem {
    Problem::new(
        ErrorCode::Unavailable,
        "Couldn't understand the server's reply; imbo may need an update (imbo setup).",
    )
}

impl ServerHandler for Imbo {
    fn get_info(&self) -> ServerConfig {
        let tools = ServerCapabilities::builder().enable_tools();
        let (caps, instructions) = match self.push.is_some() {
            true => (
                tools.enable_experimental_with(channel()).build(),
                format!("{INSTRUCTIONS}{CHANNEL_NOTE}"),
            ),
            false => (tools.build(), INSTRUCTIONS.to_string()),
        };
        ServerConfig::new(caps)
            .with_server_info(Implementation::new("imbo", crate::VERSION))
            .with_instructions(instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let list = match adapters::host(&client_name(&ctx)) {
            Host::Tool(a) => tools(Some(a.paste()), a.tool_prefix()),
            Host::Imported => vec![],
            Host::Unknown => tools(None, ""),
        };
        Ok(ListToolsResult::with_all_items(list))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let since = Instant::now();
        let mut args = request.arguments.clone().unwrap_or_default();
        // Put in by the tool's pre-call hook, not by the agent (API-MCP-001).
        let mut hooked = JsonObject::new();
        if let Some(v) = args.remove("imbo_session") {
            hooked.insert("imbo_session".into(), v);
        }
        let mut meta: Vec<&JsonObject> =
            request.meta.as_deref().map(|m| &**m).into_iter().collect();
        meta.push(&ctx.meta);
        meta.push(&hooked);
        let caller = match adapters::host(&client_name(&ctx)) {
            Host::Tool(a) => a.session(&meta).map(|s| (a, s)),
            Host::Imported => None,
            Host::Unknown => adapters::all()
                .iter()
                .find_map(|a| a.session(&meta).map(|s| (*a, s))),
        };
        let Some((tool, session_id)) = caller else {
            let text =
                "Imbo can't tell which session is calling (no session ID), so nothing was sent.";
            return Ok(CallToolResult::error(vec![ContentBlock::text(text)]).into());
        };
        if let Some(r) = tool.announce_call(&session_id) {
            let req = LocalRequest::Register {
                tool: tool.id().into(),
                session_id: r.session_id,
                messaging_socket: r.messaging_socket,
                messaging_token: r.messaging_token,
                pid: r.pid,
                config_dir: r.config_dir,
            };
            let _ = self.local.send_with(&req, Duration::from_secs(2)).await;
        }
        let name = request
            .name
            .strip_prefix(tool.tool_prefix())
            .unwrap_or(&request.name);
        let until = since + tool.call_limit().unwrap_or(CALL_LIMIT) - SPARE;
        let short = tool.call_limit().is_some();
        let actor = format!("{}:{session_id}", tool.id());
        let imbo = Self {
            local: Arc::new(Local::until(until)),
            push: self.push.clone(),
        };
        let answer = tokio::select! {
            r = imbo.dispatch(name, &args, &actor, until, short) => r,
            // Nobody reads the answer any more: what it would have shown as
            // read stays unread.
            () = ctx.ct.cancelled() => Err(Problem::new(ErrorCode::Unavailable, "Cancelled.")),
        };
        let result = match answer {
            Ok((mut text, unread)) => {
                if let Some(n) = unread.filter(|n| *n > 0) {
                    text.push_str(&format!(
                        "\n\n{n} more unread; read them with the inbox tool."
                    ));
                }
                CallToolResult::success(vec![ContentBlock::text(text)])
            }
            Err(p) => CallToolResult::error(vec![ContentBlock::text(problem_text(&p))]),
        };
        Ok(result.into())
    }
}

/// The name the MCP client gave at initialize.
fn client_name(ctx: &RequestContext<RoleServer>) -> String {
    ctx.peer
        .peer_info()
        .map(|i| i.client_info.name.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    /// What `imbo mcp` answers to each request, in order.
    async fn answers(requests: &[Value]) -> Vec<Value> {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let server = Imbo {
            local: Arc::new(Local::new()),
            push: None,
        };
        tokio::spawn(async move {
            let (_, rx) = tokio::sync::mpsc::unbounded_channel();
            let _ = serve(server, tokio::io::split(theirs), rx).await;
        });
        let (r, mut w) = tokio::io::split(ours);
        let mut lines = BufReader::new(r).lines();
        let mut out = vec![];
        for q in requests {
            w.write_all(format!("{q}\n").as_bytes()).await.unwrap();
            let line = lines.next_line().await.unwrap().unwrap();
            out.push(serde_json::from_str(&line).unwrap());
        }
        out
    }

    #[tokio::test]
    async fn a_channel_tool_is_told_so_and_gets_imbos_own_notifications() {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let server = Imbo {
            local: Arc::new(Local::new()),
            push: Some(Arc::default()),
        };
        tokio::spawn(async move {
            let _ = serve(server, tokio::io::split(theirs), rx).await;
        });
        let (r, mut w) = tokio::io::split(ours);
        let mut lines = BufReader::new(r).lines();
        let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        } });
        w.write_all(format!("{hello}\n").as_bytes()).await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        let caps = &answer["result"]["capabilities"]["experimental"];
        assert!(caps["claude/channel"].is_object());
        assert!(caps["claude/channel/permission"].is_object());

        // A permission request passed on to Imbo gets no answer from it.
        let asked = json!({ "jsonrpc": "2.0", "params": { "request_id": "abcde",
            "tool_name": "Bash" }, "method": "notifications/claude/channel/permission_request" });
        let started = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        w.write_all(format!("{started}\n{asked}\n").as_bytes())
            .await
            .unwrap();

        tx.send(
            json!({ "jsonrpc": "2.0", "method": "notifications/claude/channel",
            "params": { "content": "a message" } }),
        )
        .unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        let pushed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(pushed["params"]["content"], "a message");
    }

    fn request(id: u32, method: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {},
        } } })
    }

    #[tokio::test]
    async fn a_ping_of_the_2026_07_28_protocol_gets_a_result_type() {
        let a = answers(&[
            request(1, "server/discover"),
            request(2, "ping"),
            request(3, "tools/list"),
            request(4, "ping"),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }),
        ])
        .await;
        for i in [1, 3, 4] {
            assert_eq!(a[i]["id"], i + 1);
            assert_eq!(a[i]["result"], json!({ "resultType": "complete" }));
        }
    }

    /// Command Code's mod asks for the tool list, closes its end and takes
    /// what comes until the process ends.
    #[tokio::test]
    async fn the_process_ends_only_once_its_last_answer_is_out() {
        let ask = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        ]
        .map(|m| format!("{m}\n"))
        .concat();
        // Too small for the list, so it can't all go out before it is read.
        let (mut ours, theirs) = tokio::io::duplex(1024);
        let server = Imbo {
            local: Arc::new(Local::new()),
            push: None,
        };
        let (_, rx) = tokio::sync::mpsc::unbounded_channel();
        let running = tokio::spawn(serve(server, (std::io::Cursor::new(ask), theirs), rx));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!running.is_finished());

        let mut out = String::new();
        ours.read_to_string(&mut out).await.unwrap();
        let ids: Vec<Value> = out
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["id"].clone())
            .collect();
        assert_eq!(ids, [1, 2]);
        running.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_older_ping_gets_an_empty_result() {
        let a = answers(&[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
        ])
        .await;
        assert_eq!(a[1], json!({ "jsonrpc": "2.0", "id": 2, "result": {} }));
    }
}
