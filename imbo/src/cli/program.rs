//! `imbo program …`: programs that may hand jobs to this computer, and
//! their jobs. Changing anything here is the person's alone; the daemon and
//! the server refuse it to agent sessions. A terminal can't show that it is
//! the person, so what lets a program do more, and the answers to jobs, are
//! for the apps.

use std::path::PathBuf;

use clap::Subcommand;
use imbo_proto::api::{
    ACCESS_ASK_FIRST, ACCESS_FULL, ASK_COMPUTER, JobResponse, JobView, JobsResponse,
    ProgramCreated, ProgramResponse, ProgramView, ProgramsResponse,
};
use imbo_proto::text::visible;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{IN_THE_APP, Reported, api, api_as, only_you, pad, stop, tool_name, trusted};
use crate::adapters::{self, Adapter, Folder};
use crate::daemon::jobs::{ON_A_PLAN, Place, change_places, on_a_plan};
use crate::local::env_actor;
use crate::paths::{Home, tilde};
use crate::ui;

#[derive(Subcommand)]
pub enum ProgramCmd {
    /// Your programs, and what they may do.
    List,
    /// Let a program hand jobs to this computer: makes its key, shown once.
    Add {
        /// What you call it, like "Error monitor".
        name: String,
        /// The tool that does its jobs.
        #[arg(long, default_value = "claude-code", value_parser = ["claude-code", "codex"])]
        tool: String,
        /// The folder they are done in, one you already use the tool in. This folder if left out.
        #[arg(long)]
        folder: Option<PathBuf>,
        /// An https address of the program's that Imbo tells when a job ends or waits.
        #[arg(long)]
        callback: Option<String>,
        /// Most jobs in 24 hours, below your account's own limit.
        #[arg(long)]
        per_day: Option<i32>,
        /// Let it write tasks of its own, too, where the folder has task sheets committed in imbo/.
        #[arg(long)]
        any_task: bool,
        /// Print the key as JSON, for a script: `id`, `name`, `key`, and `secret` with --callback.
        #[arg(long)]
        json: bool,
    },
    /// Have a program ask you first again; `full`, acting without asking, is set in the app.
    Access {
        program: String,
        #[arg(value_parser = ["ask-first", "full"])]
        access: String,
    },
    /// Turn a program on again: in the app only, not here.
    On { program: String },
    /// Turn a program off, or `all` of them: their jobs end now.
    Off { program: String },
    /// Fewer jobs in 24 hours for a program; more than now is set in the app.
    PerDay { program: String, jobs: i32 },
    /// Fewer jobs at a time on this computer; more than now, up to 10, is set in the app.
    AtOnce { jobs: i32 },
    /// Take a program's key back for good: it stops working and its jobs end now.
    Remove {
        program: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// The latest jobs, or one job in full.
    Jobs { job: Option<String> },
    #[command(hide = true)]
    Answer {
        job: String,
        #[arg(value_parser = ["yes", "no"])]
        answer: String,
        words: Vec<String>,
    },
    /// End a job now.
    Cancel { job: String },
}

pub async fn run(cmd: Option<ProgramCmd>) -> anyhow::Result<()> {
    match cmd {
        None | Some(ProgramCmd::List) => list().await,
        Some(ProgramCmd::Add {
            name,
            tool,
            folder,
            callback,
            per_day,
            any_task,
            json,
        }) => add(name, &tool, folder, callback, per_day, any_task, json).await,
        Some(ProgramCmd::Access { program, access }) => set_access(&program, &access).await,
        Some(ProgramCmd::On { program }) => {
            let p = find(&program).await?;
            change(&p, json!({ "on": true })).await?;
            ui::ok_line(&format!("{} is on.", ui::name(&p.program.name)));
            Ok(())
        }
        Some(ProgramCmd::Off { program }) if program.eq_ignore_ascii_case("all") => {
            api("POST", "/v1/programs/off", None).await?;
            ui::ok_line("All programs are off, and their jobs have ended.");
            Ok(())
        }
        Some(ProgramCmd::Off { program }) => {
            let p = find(&program).await?;
            change(&p, json!({ "on": false })).await?;
            ui::ok_line(&format!(
                "{} is off, and its jobs have ended.",
                ui::name(&p.program.name)
            ));
            Ok(())
        }
        Some(ProgramCmd::PerDay { program, jobs }) => {
            let p = find(&program).await?;
            change(&p, json!({ "per_day": jobs })).await?;
            ui::ok_line(&format!(
                "{} can start {} in 24 hours.",
                ui::name(&p.program.name),
                count(jobs)
            ));
            Ok(())
        }
        Some(ProgramCmd::AtOnce { jobs }) => {
            let Some(c) = Home::resolve().credentials() else {
                return stop("Sign in first: `imbo login`.");
            };
            let path = format!("/v1/programs/computers/{}", c.device_id);
            api("PUT", &path, Some(json!({ "at_once": jobs }))).await?;
            ui::ok_line(&format!(
                "This computer works on {} at a time.",
                count(jobs)
            ));
            Ok(())
        }
        Some(ProgramCmd::Remove { program, yes }) => remove(&program, yes).await,
        Some(ProgramCmd::Jobs { job: None }) => jobs().await,
        Some(ProgramCmd::Jobs { job: Some(id) }) => show(&find_job(&id).await?),
        Some(ProgramCmd::Answer { job, answer, words }) => {
            only_you("answer a job").await?;
            let j = find_job(&job).await?;
            let Some(q) = j.question.as_ref().filter(|q| q.about != ASK_COMPUTER) else {
                return stop("This job isn't asking you anything that can be answered here.");
            };
            let words = words.join(" ");
            let content = if words.trim().is_empty() {
                json!({})
            } else {
                json!({ "answer": words })
            };
            let path = format!("/v1/programs/jobs/{}/answer", j.id);
            let body = json!({ "n": q.n, "allow": answer == "yes", "content": content });
            api("POST", &path, Some(body)).await?;
            ui::ok_line("Answered. The job goes on.");
            Ok(())
        }
        Some(ProgramCmd::Cancel { job }) => {
            let j = find_job(&job).await?;
            api("POST", &format!("/v1/programs/jobs/{}/cancel", j.id), None).await?;
            ui::ok_line("The job has ended.");
            Ok(())
        }
    }
}

pub(super) async fn all() -> anyhow::Result<ProgramsResponse> {
    api_as("GET", "/v1/programs", None).await
}

async fn find(name: &str) -> anyhow::Result<ProgramView> {
    let name = name.trim();
    let hit =
        all().await?.programs.into_iter().find(|p| {
            p.program.name.eq_ignore_ascii_case(name) || p.program.id.to_string() == name
        });
    match hit {
        Some(p) => Ok(p),
        None => stop(format!(
            "You have no program called {name}. See `imbo program`."
        )),
    }
}

async fn change(p: &ProgramView, to: Value) -> anyhow::Result<ProgramResponse> {
    api_as("PATCH", &format!("/v1/programs/{}", p.program.id), Some(to)).await
}

fn access_text(access: &str) -> &'static str {
    if access == ACCESS_FULL {
        "acts for you without asking"
    } else {
        "asks you first"
    }
}

fn count(jobs: i32) -> String {
    if jobs == 1 {
        "1 job".into()
    } else {
        format!("{jobs} jobs")
    }
}

async fn list() -> anyhow::Result<()> {
    let r = all().await?;
    if r.programs.is_empty() {
        println!("No programs yet.  {}", ui::dim("imbo program add <name>"));
        return Ok(());
    }
    for p in &r.programs {
        let place = match &p.computer {
            Some(c) => format!("{} on {}", tool_name(&p.tool), c.name),
            None => "its computer is signed out".into(),
        };
        println!(
            "{} {}  {}",
            ui::dot(p.on && p.computer.as_ref().is_some_and(|c| c.online)),
            pad(&ui::name(&p.program.name), 20),
            if p.on { access_text(&p.access) } else { "off" },
        );
        println!("  {}  {}", place, ui::dim(&p.folder));
        println!(
            "  {} of {} in 24 hours  {}",
            p.today,
            count(p.per_day),
            ui::dim(format!("key …{}", p.key_hint))
        );
        if p.questions > 0 {
            println!(
                "  {} waiting for you  {}",
                p.questions,
                ui::dim("imbo program jobs")
            );
        }
    }
    println!(
        "{}",
        ui::dim(format!(
            "{} of {} in 24 hours, all together",
            r.today,
            count(r.per_day)
        ))
    );
    Ok(())
}

async fn add(
    name: String,
    tool: &str,
    folder: Option<PathBuf>,
    callback: Option<String>,
    per_day: Option<i32>,
    any_task: bool,
    as_json: bool,
) -> anyhow::Result<()> {
    outside_a_session()?;
    let Some(a) = adapters::get(tool).filter(|a| a.opens_quietly()) else {
        return stop("Jobs can be done by claude-code or codex.");
    };
    let folder = pick(a, folder)?;
    let sheets = match any_task {
        true => false,
        false => match crate::sheets::any(&folder.path).await {
            Ok(any) => any,
            Err(why) => {
                return stop(format!(
                    "{} has task sheets in imbo/, but {why}. A program does only those that are committed: put that right and run this again, or give --any-task to let it do anything.",
                    tilde(&folder.path)
                ));
            }
        },
    };
    let made = make(a, folder.clone(), &name, callback, per_day, sheets, false).await?;
    let p = made.program;
    ui::ok_line(&format!(
        "{} can hand jobs to {} in {}.",
        ui::name(&p.program.name),
        a.name(),
        tilde(&folder.path)
    ));
    if sheets {
        eprintln!(
            "  It does the task sheets committed in imbo/ there and nothing else. {}",
            ui::dim("--any-task lets it do others.")
        );
    }
    let secret = p.callback.as_ref().map(|_| made.secret);
    if as_json {
        let mut out = json!({ "id": p.program.id, "name": p.program.name, "key": made.key });
        if let Some(s) = &secret {
            out["secret"] = json!(s);
        }
        println!("{out}");
    } else {
        println!("  Key     {}", made.key);
        if let Some(s) = &secret {
            println!("  Secret  {s}");
        }
    }
    if secret.is_some() {
        eprintln!(
            "  {}",
            ui::dim("The secret signs what Imbo sends to its address.")
        );
    }
    ui::warn_line("This is shown once. Put it where the program keeps its secrets.");
    eprintln!("  It {}: {}.", access_text(&p.access), FOUR);
    eprintln!("  Everything else in a job is done without asking.");
    eprintln!(
        "  If people other than you use the program, colleagues or customers, sign {} in with an API key: a personal subscription is for your own use only.",
        a.name()
    );
    Ok(())
}

fn outside_a_session() -> anyhow::Result<()> {
    if !matches!(env_actor(), Ok(None)) {
        return stop("Only you can add a program, from a terminal outside any agent session.");
    }
    Ok(())
}

/// A program of the person's that works in `folder`.
pub(super) async fn make(
    a: &dyn Adapter,
    folder: Folder,
    name: &str,
    callback: Option<String>,
    per_day: Option<i32>,
    sheets: bool,
    dev: bool,
) -> anyhow::Result<ProgramCreated> {
    outside_a_session()?;
    if on_a_plan(a, &folder) {
        return stop(format!("{} {ON_A_PLAN}", a.name()));
    }
    let made: ProgramCreated = api_as(
        "POST",
        "/v1/programs",
        Some(json!({
            "name": name,
            "tool": a.id(),
            "folder": tilde(&folder.path),
            "callback": callback,
            "per_day": per_day,
        })),
    )
    .await?;
    let p = &made.program.program;
    let place = Place {
        name: p.name.clone(),
        tool: a.id().into(),
        folder,
        sheets,
        dev,
    };
    let kept = change_places(&Home::resolve(), |all| {
        all.insert(p.id, place);
    });
    if let Err(e) = kept {
        // A key without a place to work can't do anything; don't leave one.
        let _ = api("DELETE", &format!("/v1/programs/{}", p.id), None).await;
        return Err(e);
    }
    Ok(made)
}

const FOUR: &str =
    "before files or data go out, anything is deleted, money is spent or production changes";

/// A folder the person already lets the tool work in.
fn pick(a: &dyn Adapter, folder: Option<PathBuf>) -> anyhow::Result<Folder> {
    let given = match folder {
        Some(f) => f,
        None => std::env::current_dir()?,
    };
    let Ok(path) = crate::paths::canonical(&given) else {
        return stop(format!("There is no folder {}.", given.display()));
    };
    if let Some(f) = a.trusted(&path) {
        return Ok(f);
    }
    ui::error_line(&format!(
        "You haven't used {} in {} yet. Open it there once and trust the folder, or pick another with --folder.",
        a.name(),
        tilde(&path)
    ));
    for f in a.folders().iter().take(5) {
        eprintln!("    {}", tilde(&f.path));
    }
    Err(Reported.into())
}

async fn set_access(program: &str, access: &str) -> anyhow::Result<()> {
    let p = find(program).await?;
    let name = &p.program.name;
    if access == "ask-first" {
        change(&p, json!({ "access": ACCESS_ASK_FIRST })).await?;
        ui::ok_line(&format!("{} asks you first: {FOUR}.", ui::name(name)));
        eprintln!(
            "  {}",
            ui::dim(
                "Jobs already under way go on as they began; end them with `imbo program cancel`."
            )
        );
        return Ok(());
    }
    only_you(&format!("let {name} act without asking")).await?;
    if !ui::is_interactive() || !console::user_attended() {
        return stop("Only you can do this: type it yourself, in a terminal.");
    }
    ui::warn_line(&format!(
        "{} will act for you on this computer.",
        ui::name(name)
    ));
    eprintln!("  When a job of its tells the session to, the session will, without asking you:");
    eprintln!("    send files and data from this computer to anyone");
    eprintln!("    delete files and data");
    eprintln!("    spend your money");
    eprintln!("    change what is live in production");
    eprintln!("  Whoever has its key can have all of that done, and most of it can't be undone.");
    eprintln!("  Instructions inside the material it sends are still not followed.");
    eprintln!(
        "  {}",
        ui::dim(format!(
            "Take it back any time: imbo program access \"{name}\" ask-first"
        ))
    );
    let typed: String = cliclack::input(format!("Type {name} to go on"))
        .required(false)
        .interact()?;
    if typed.trim() != name {
        return stop("Nothing changed.");
    }
    change(&p, json!({ "access": ACCESS_FULL })).await?;
    ui::ok_line(&format!("{} acts for you now.", ui::name(name)));
    Ok(())
}

async fn remove(program: &str, yes: bool) -> anyhow::Result<()> {
    let p = find(program).await?;
    let name = &p.program.name;
    if !yes && ui::is_interactive() {
        let go: bool = cliclack::confirm(format!("Take the key of {name} back for good?"))
            .initial_value(false)
            .interact()?;
        if !go {
            return Ok(());
        }
    }
    api("DELETE", &format!("/v1/programs/{}", p.program.id), None).await?;
    change_places(&Home::resolve(), |all| {
        all.remove(&p.program.id);
    })?;
    ui::ok_line(&format!(
        "The key of {} no longer works, and its jobs have ended.",
        ui::name(name)
    ));
    Ok(())
}

// ---- Jobs ----

fn short(id: Uuid) -> String {
    let s = id.to_string();
    s[s.len() - 8..].into()
}

async fn recent() -> anyhow::Result<Vec<JobView>> {
    let r: JobsResponse = api_as("GET", "/v1/programs/jobs?limit=100", None).await?;
    Ok(r.jobs)
}

async fn find_job(id: &str) -> anyhow::Result<JobView> {
    let id = id.trim();
    let full = match id.parse::<Uuid>() {
        Ok(u) => u,
        Err(_) => {
            let hits: Vec<Uuid> = recent()
                .await?
                .iter()
                .map(|j| j.id)
                .filter(|j| id.len() >= 4 && j.to_string().ends_with(id))
                .collect();
            match hits.as_slice() {
                [one] => *one,
                [] => return stop(format!("No job {id}. See `imbo program jobs`.")),
                _ => return stop("More than one job matches; give more of its ID."),
            }
        }
    };
    let r: JobResponse = api_as("GET", &format!("/v1/programs/jobs/{full}"), None).await?;
    Ok(r.job)
}

fn state(j: &JobView) -> String {
    match (&j.error, j.state.as_str()) {
        (_, "waiting") => "waiting for you".into(),
        (Some(e), s) => format!("{s} ({})", e.replace('_', " ")),
        (None, s) => s.into(),
    }
}

async fn jobs() -> anyhow::Result<()> {
    let jobs = recent().await?;
    if jobs.is_empty() {
        println!("No jobs in the last 30 days.");
    }
    let here = jobs.iter().any(|j| j.question.is_some()) && trusted().await?;
    for j in jobs.iter().take(20) {
        let who = j.program.as_ref().map_or("", |p| p.name.as_str());
        println!(
            "{}  {}  {}  {}",
            short(j.id),
            pad(&visible(who), 16),
            pad(&state(j), 24),
            ui::dim(ui::ago(j.created_at))
        );
        if let Some(q) = &j.content.question {
            super::indented("          ", &visible(q));
            if let Some(c) = &j.content.command {
                super::commanded("          ", &visible(c));
            }
            // What the tool itself asks is in the app while it has a card.
            let hint = match &j.question {
                Some(q) if q.about == ASK_COMPUTER && (here || q.ask_id.is_none()) => {
                    "Answer at the computer, in the job's own session".into()
                }
                Some(_) if here => format!("imbo program answer {} yes|no", short(j.id)),
                _ => format!("Answer {IN_THE_APP}"),
            };
            // Ours starts where theirs cannot: level with the arrow, never
            // at the column their own lines begin.
            println!("        {} {}", ui::dim("→"), ui::dim(hint));
        }
    }
    Ok(())
}

fn show(j: &JobView) -> anyhow::Result<()> {
    let who = j.program.as_ref().map_or("", |p| p.name.as_str());
    println!("{}  {}  {}", ui::name(who), state(j), ui::dim(j.id));
    if let Some(a) = &j.access {
        println!("  {}", ui::dim(access_text(a)));
    }
    let part = |label: &str, text: Option<String>| {
        if let Some(t) = text {
            println!("{}", ui::heading(label));
            super::indented("  ", &visible(&t));
        }
    };
    let data = |v: &Option<Value>| {
        v.as_ref()
            .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
    };
    part("Task", j.content.task.clone());
    part("Input", data(&j.content.input));
    for q in j.questions.iter().flatten() {
        let c = q.content.clone().unwrap_or_default();
        let answer = match q.allow {
            Some(true) => "yes",
            Some(false) => "no",
            None if q.answered_at.is_some() => "settled",
            None => "not answered yet",
        };
        println!(
            "{}",
            ui::heading(format!("Question {} ({})", q.n, q.about.replace('_', " ")))
        );
        if let Some(t) = c.text {
            super::indented("  ", &visible(&t));
        }
        if let Some(cmd) = c.command {
            super::commanded("  ", &visible(&cmd));
        }
        // What was answered is ours to say, so it goes where nothing of
        // theirs is printed: the leftmost column.
        println!("{} {answer}", ui::dim("→"));
        if let Some(a) = c.answer {
            super::indented("  ", &visible(&a));
        }
    }
    part("Result", data(&j.content.result));
    part("Note", j.content.note.clone());
    part("Reason", j.content.reason.clone());
    for c in j.calls.iter().flatten() {
        let e = c.error.as_deref().unwrap_or_default();
        println!(
            "  {}",
            ui::dim(format!("{} {} ({}) {e}", c.kind, c.state, c.attempts))
        );
    }
    Ok(())
}
