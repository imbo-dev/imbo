//! `imbo`: terminal commands, the per-computer daemon, and the per-session
//! MCP process, in one binary.

mod adapters;
mod board;
mod bundle;
mod cli;
mod daemon;
mod files;
mod fit;
mod hc;
mod job;
mod local;
mod look;
mod mcp;
mod names;
mod net;
mod paths;
mod person;
mod procs;
mod render;
mod service;
mod sessions;
mod sheets;
mod topic;
mod ui;
mod update;

use clap::{Parser, Subcommand};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What `imbo --version` says after the name.
const LABEL: &str = if cfg!(windows) {
    concat!(env!("CARGO_PKG_VERSION"), " Windows preview")
} else {
    VERSION
};

#[derive(Parser)]
#[command(
    name = "imbo",
    version = LABEL,
    about = "Messages between AI agent sessions, across people and computers.",
    after_help = "Docs: https://imbo.dev"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign in, start the background daemon, and connect your AI coding tools.
    Setup(cli::setup::SetupArgs),
    /// Disconnect the tools, stop the daemon and sign this computer out.
    Uninstall(cli::setup::UninstallArgs),
    /// Sign in with an email code.
    Login(cli::login::LoginArgs),
    /// Sign this computer out.
    Logout,
    /// Show your name and account ID.
    Whoami,
    /// Change your name.
    Rename { name: String },
    /// Computers signed in to your account.
    #[command(subcommand)]
    Device(cli::account::DeviceCmd),
    /// Your own sessions on all your computers, and their names.
    Session {
        #[command(subcommand)]
        cmd: Option<cli::session::SessionCmd>,
    },
    /// Contacts and contact requests.
    #[command(subcommand)]
    Contact(cli::contact::ContactCmd),
    /// Groups.
    #[command(subcommand)]
    Group(cli::group::GroupCmd),
    /// Send a message: imbo send <to> <message> [--file <path>]... [--reply <message-ID>]
    Send {
        /// name/session, account-ID/session, a group name or #group-ID, or c912 for a channel, a topic or a huddle; a name or account ID alone goes to their inbox.
        to: String,
        /// The message; may be left out when sending files.
        body: Vec<String>,
        /// A file to attach (repeat for more: up to 20, 100 MB together).
        #[arg(long = "file", short = 'f', value_name = "PATH")]
        files: Vec<std::path::PathBuf>,
        /// Reply to this message, in the same chat or group.
        #[arg(long = "reply", value_name = "MESSAGE_ID")]
        reply: Option<i64>,
        /// The newest message from there you have read; when something newer came in, it is shown and nothing is sent.
        #[arg(long, value_name = "MESSAGE_ID")]
        seen: Option<i64>,
    },
    /// Topics opened from a channel's message.
    #[command(subcommand)]
    Topic(cli::topic::TopicCmd),
    /// A group's channels and sections, and which of your sessions get each one's messages.
    #[command(subcommand)]
    Channel(cli::channel::ChannelCmd),
    /// A channel's board: the page everyone in it keeps up to date together.
    #[command(subcommand)]
    Board(cli::board::BoardCmd),
    /// Download a message's files to ~/.imbo/files/<message-ID>/.
    Get { message_id: i64 },
    /// New inbox messages (shown once), then messages not yet delivered to your sessions; give an ID to read one.
    Inbox {
        message_id: Option<i64>,
        /// Include delivered messages.
        #[arg(long)]
        all: bool,
        /// Look back at a channel, a topic or a huddle instead: its number, like c912. Nothing is marked as read.
        #[arg(long, value_name = "NUMBER", conflicts_with_all = ["message_id", "all"])]
        chat: Option<String>,
        /// With --chat: the 20 before this message.
        #[arg(long, value_name = "MESSAGE_ID", requires = "chat")]
        before: Option<i64>,
        /// With --chat: this message and what was said right before and after it.
        #[arg(
            long,
            value_name = "MESSAGE_ID",
            requires = "chat",
            conflicts_with = "before"
        )]
        around: Option<i64>,
    },
    /// Let yourself open new sessions on this computer from the App or the web: on, off, or how it stands.
    Spawn {
        #[command(subcommand)]
        cmd: Option<cli::spawn::SpawnCmd>,
    },
    /// Programs that may hand jobs to this computer, and their jobs.
    Program {
        #[command(subcommand)]
        cmd: Option<cli::program::ProgramCmd>,
    },
    /// Check this project's task sheets (imbo/*.md) and write the code that calls them, imbo/index.js.
    Tasks {
        /// Write nothing; fail when something is wrong or out of date. For CI.
        #[arg(long)]
        check: bool,
    },
    /// Try this project's task sheets: its code calls them, and their jobs are done on this computer.
    #[command(args_conflicts_with_subcommands = true)]
    Dev {
        /// The port its code finds this at.
        #[arg(long, default_value_t = 4626)]
        port: u16,
        #[command(subcommand)]
        cmd: Option<cli::dev::DevCmd>,
    },
    /// Daemon, connection and sessions on this computer.
    Status,
    /// Download and install the latest version, keeping your sign-in and tools.
    Update,
    /// Run the background daemon (started by launchd/systemd).
    #[command(hide = true)]
    Daemon,
    /// Keep the background daemon running, without questions (run by the
    /// desktop App).
    #[command(hide = true)]
    Start,
    /// Put this program where the command line lives (run by the desktop App's
    /// installer on Windows).
    #[command(hide = true)]
    Place,
    /// Go on with a closed session in this terminal window (run by the file
    /// the daemon opens it with).
    #[command(hide = true)]
    Resume { ticket: uuid::Uuid },
    /// Run the MCP server for one agent session (started by the tool).
    #[command(hide = true)]
    Mcp,
    /// Wait for this session's next messages (run in the background by
    /// MiniMax Code, ZCode and Kimi Code agents).
    #[command(hide = true)]
    Wait,
    /// Check a job's result against its schema, for the daemon.
    #[command(hide = true)]
    Fit,
    /// Hook entry points: `imbo hook prompt` (Claude Code), `imbo hook <tool> <event>`.
    #[command(hide = true)]
    Hook { args: Vec<String> },
}

fn main() {
    #[cfg(windows)]
    service::keep_stdio();
    let cli = Cli::parse();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let code = match cli.cmd {
        Cmd::Daemon => {
            // SAFETY: nothing else runs yet.
            unsafe { std::env::set_var("PATH", paths::path()) };
            run_async(daemon::run())
        }
        Cmd::Fit => fit::child(),
        Cmd::Mcp => run_current(mcp::run()),
        Cmd::Hook { mut args } => {
            // Where no shell runs the hook to set it.
            let home = args.last().and_then(|a| a.strip_prefix("IMBO_HOME="));
            if let Some(home) = home.map(str::to_string) {
                // SAFETY: nothing else runs yet.
                unsafe { std::env::set_var("IMBO_HOME", home) };
                args.pop();
            }
            run_current(cli::hook::hook(args))
        }
        cmd => {
            // Output piped into `head` or `grep -q`: end quietly when the reader
            // goes away instead of panicking on the next print (TC-048).
            #[cfg(unix)]
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL)
            };
            #[cfg(windows)]
            end_with_the_reader();
            ui::init();
            run_current(cli::dispatch(cmd))
        }
    };
    std::process::exit(code);
}

/// Printing for nobody is a panic, which has no name but its text.
#[cfg(windows)]
fn end_with_the_reader() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let said = p.payload_as_str().unwrap_or_default();
        if said.starts_with("failed printing to stdout") {
            std::process::exit(0);
        }
        usual(p);
    }));
}

fn finish(r: anyhow::Result<()>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            if !e.is::<cli::Reported>() {
                ui::error_line(&format!("{e:#}"));
            }
            1
        }
    }
}

fn run_current(f: impl Future<Output = anyhow::Result<()>>) -> i32 {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    finish(rt.block_on(f))
}

fn run_async(f: impl Future<Output = anyhow::Result<()>>) -> i32 {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    finish(rt.block_on(f))
}
