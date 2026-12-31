//! `imbo tasks` and `imbo dev`: a project's own task sheets (FLOW-SHEET).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use imbo_proto::sheet::{FOLDER, Sheet};
use imbo_proto::{ErrorCode, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use uuid::Uuid;

use super::program::{all, make};
use super::{Reported, pad, stop};
use crate::adapters::{self, Adapter};
use crate::daemon::jobs::places;
use crate::net;
use crate::paths::{Credentials, Home, tilde, write_private};
use crate::sheets::{self, Written};
use crate::ui;

const EXAMPLE: &str = "---
use: claude-code, opus
returns:
  ok: boolean # whether last night's backup is there and can be read
  why: string? # if not, what is wrong
---

Check last night's database backup: that it is there, that it isn't much
smaller than the one before, and that it opens.
";

fn project() -> anyhow::Result<PathBuf> {
    let here = std::env::current_dir()?;
    if here.join(FOLDER).is_dir() {
        return Ok(here);
    }
    ui::error_line(&format!("There is no {FOLDER} folder here."));
    eprintln!("  Write your first task sheet, in {FOLDER}/check-backup.md:\n");
    for line in EXAMPLE.lines() {
        eprintln!("    {}", ui::dim(line));
    }
    eprintln!("\n  Then `imbo dev`, and in your code:\n");
    eprintln!(
        "    {}",
        ui::dim("const { ok, why } = await imbo(\"check-backup\");")
    );
    Err(Reported.into())
}

/// Prints what is wrong with those that can't be used; whether all can.
fn sound(all: &[Written]) -> bool {
    let mut good = true;
    for w in all {
        if let Err(wrong) = &w.sheet {
            ui::error_line(&format!("{FOLDER}/{}.md, {wrong}", w.name));
            good = false;
        }
    }
    good
}

fn usable(all: &[Written]) -> Vec<(&str, &str, &Sheet)> {
    let ok = |w: &'_ Written| w.sheet.is_ok();
    all.iter()
        .filter(|w| ok(w))
        .filter_map(|w| Some((w.name.as_str(), w.text.as_str(), w.sheet.as_ref().ok()?)))
        .collect()
}

/// `imbo tasks`.
pub fn tasks(check: bool) -> anyhow::Result<()> {
    let project = project()?;
    let all = sheets::read(&project);
    if !sound(&all) {
        return Err(Reported.into());
    }
    if all.is_empty() {
        return stop(format!(
            "There is no task sheet in {FOLDER} yet, like {FOLDER}/check-backup.md."
        ));
    }
    let good = usable(&all);
    let stale = sheets::write(&project, &good, check)?;
    if check && !stale.is_empty() {
        for path in &stale {
            ui::error_line(&format!("{} is out of date.", shown(&project, path)));
        }
        return stop("Run `imbo tasks` and commit what it writes.");
    }
    for (name, _, sheet) in &good {
        println!(
            "{}  {}",
            pad(&ui::name(name), 20),
            ui::dim(sheets::summary(sheet))
        );
    }
    for path in &stale {
        ui::ok_line(&format!("Wrote {}", shown(&project, path)));
    }
    Ok(())
}

fn shown(project: &Path, path: &Path) -> String {
    path.strip_prefix(project)
        .unwrap_or(path)
        .display()
        .to_string()
}

// ---- imbo dev ----

/// The program that stands for a project under development, in
/// `~/.imbo/dev/`.
#[derive(Serialize, Deserialize)]
struct Kept {
    folder: PathBuf,
    program: Uuid,
    key: String,
}

/// The project's own program, made the first time.
async fn key_for(home: &Home, project: &Path) -> anyhow::Result<String> {
    let name = hex::encode(Sha256::digest(project.to_string_lossy().as_bytes()));
    let path = home.dir.join("dev").join(format!("{}.json", &name[..16]));
    let kept: Option<Kept> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    if let Some(k) = kept {
        let here = places(home).get(&k.program).is_some_and(|p| p.dev);
        // Gone when it was removed, or this computer has another account now.
        let there = all()
            .await?
            .programs
            .into_iter()
            .find(|p| p.program.id == k.program);
        match there.filter(|_| here) {
            Some(p) if !p.on => {
                return stop(format!(
                    "{} is off. Turn it on again {}.",
                    ui::name(&p.program.name),
                    super::IN_THE_APP
                ));
            }
            Some(_) => return Ok(k.key),
            None => {}
        }
    }
    let jobs = ["claude-code", "codex"]
        .into_iter()
        .filter_map(adapters::get);
    let jobs: Vec<&dyn Adapter> = jobs.collect();
    let Some((a, folder)) = jobs.iter().find_map(|a| Some((*a, a.trusted(project)?))) else {
        return stop(format!(
            "You haven't used Claude Code or Codex in {} yet. Open one there once and trust the folder.",
            tilde(project)
        ));
    };
    let base = project.file_name().unwrap_or_default().to_string_lossy();
    let base: String = base.chars().take(30).collect();
    let made = make(a, folder, &format!("{base} (dev)"), None, None, true, true).await?;
    let kept = Kept {
        folder: project.into(),
        program: made.program.program.id,
        key: made.key,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private(&path, &serde_json::to_vec_pretty(&kept)?)?;
    Ok(kept.key)
}

struct Dev {
    project: PathBuf,
    port: u16,
    creds: Credentials,
    key: String,
    say: UnboundedSender<Line>,
}

enum Line {
    Started(Uuid, String),
    Now(Uuid, Value),
}

/// `imbo dev`: this project's jobs are done on this computer, by the sheets
/// as they are now, for as long as it runs.
pub async fn dev(port: u16) -> anyhow::Result<()> {
    let project = crate::paths::canonical(project()?)?;
    let home = Home::resolve();
    let Some(creds) = home.credentials() else {
        return stop("Sign in first: `imbo login`.");
    };
    let key = key_for(&home, &project).await?;
    let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await else {
        return stop(format!(
            "Something else uses port {port}. Is `imbo dev` running already? With another one, `imbo dev --port 4700`, your code needs IMBO_URL=http://127.0.0.1:4700."
        ));
    };
    let (say, mut lines) = unbounded_channel();
    let dev = std::sync::Arc::new(Dev {
        project: project.clone(),
        port,
        creds,
        key,
        say,
    });
    ui::ok_line(&format!(
        "Jobs from {} are done on this computer.",
        tilde(&project)
    ));
    println!(
        "  {}",
        ui::dim(format!("http://127.0.0.1:{port} · Ctrl-C to stop"))
    );
    let mut had: Option<Vec<(String, String)>> = None;
    let mut look = tokio::time::interval(Duration::from_secs(1));
    let mut open: HashMap<Uuid, (String, Instant, i64)> = HashMap::new();
    loop {
        tokio::select! {
            _ = look.tick() => {
                let all = sheets::read(&project);
                let now: Vec<_> = all.iter().map(|w| (w.name.clone(), w.text.clone())).collect();
                if had.as_ref() == Some(&now) {
                    continue;
                }
                had = Some(now);
                // The code goes on having one that is wrong for the moment, and
                // hears what is wrong from here.
                if !sound(&all) && project.join(FOLDER).join("index.js").exists() {
                    continue;
                }
                let good = usable(&all);
                let wrote = sheets::write(&project, &good, false)?;
                if !wrote.is_empty() {
                    let names: Vec<&str> = good.iter().map(|(n, ..)| *n).collect();
                    ui::ok_line(&format!("{FOLDER}/index.js has {}", names.join(", ")));
                }
            }
            came = listener.accept() => {
                let Ok((stream, _)) = came else { continue };
                tokio::spawn(serve(dev.clone(), stream));
            }
            Some(line) = lines.recv() => match line {
                Line::Started(id, name) => {
                    // Started again with its key, it is the same one.
                    open.entry(id).or_insert_with(|| {
                        println!("{}  {}", ui::name(&name), ui::dim("started"));
                        (name, Instant::now(), 0)
                    });
                }
                Line::Now(id, job) => show(&mut open, id, &job),
            },
        }
    }
}

fn show(open: &mut HashMap<Uuid, (String, Instant, i64)>, id: Uuid, job: &Value) {
    let Some((name, since, asked)) = open.get_mut(&id) else {
        return;
    };
    let content = &job["content"];
    let n = job["question"]["n"].as_i64().unwrap_or_default();
    if n > *asked {
        *asked = n;
        ui::warn_line(&format!(
            "{} waits for you: {}",
            ui::name(name),
            super::IN_THE_APP
        ));
        super::indented("    ", content["question"].as_str().unwrap_or_default());
    }
    if job["finished_at"].is_null() {
        return;
    }
    let took = format!("{} s", since.elapsed().as_secs());
    match job["state"].as_str() {
        Some(how @ ("done" | "canceled")) => {
            println!(
                "{}  {}",
                ui::name(name),
                ui::dim(format!("{how} after {took}"))
            );
        }
        _ => {
            let kind = job["error"].as_str().unwrap_or_default().replace('_', " ");
            ui::error_line(&format!("{}, after {took}:", ui::name(name)));
            super::indented("    ", content["reason"].as_str().unwrap_or(&kind));
        }
    }
    open.remove(&id);
}

/// One request: what isn't from a program on this computer is turned away.
async fn serve(dev: std::sync::Arc<Dev>, mut stream: TcpStream) {
    let asked = tokio::time::timeout(Duration::from_secs(10), read(&mut stream)).await;
    let Ok(Some(asked)) = asked else { return };
    let (status, body, wait) = match dev.answer(asked).await {
        Ok(v) => (200, v, None),
        Err(p) => (p.status, json!(p), p.retry_after_s),
    };
    let body = body.to_string();
    let wait = wait.map_or(String::new(), |s| format!("retry-after: {s}\r\n"));
    let head = format!(
        "HTTP/1.1 {status} \r\ncontent-type: application/json\r\ncontent-length: {}\r\n{wait}connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all((head + &body).as_bytes()).await;
    let _ = stream.shutdown().await;
}

struct Asked {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// The largest input, and its sheet, with room to spare.
const MOST: usize = 2_000_000;

async fn read(stream: &mut TcpStream) -> Option<Asked> {
    let mut r = BufReader::new(stream).take(MOST as u64);
    let mut line = String::new();
    r.read_line(&mut line).await.ok()?;
    let mut first = line.split_whitespace();
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        r.read_line(&mut line).await.ok()?;
        let Some((k, v)) = line.trim_end().split_once(':') else {
            break;
        };
        headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
    }
    let length = headers.get("content-length").and_then(|l| l.parse().ok());
    let length: usize = length.unwrap_or_default();
    if length > MOST {
        return None;
    }
    let mut body = vec![0; length];
    r.read_exact(&mut body).await.ok()?;
    Some(Asked {
        method,
        path,
        headers,
        body,
    })
}

impl Dev {
    async fn answer(&self, a: Asked) -> Result<Value, Problem> {
        let bad = |detail: String| Problem::new(ErrorCode::InvalidRequest, detail);
        let host = a
            .headers
            .get("host")
            .map(String::as_str)
            .unwrap_or_default();
        let here = [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
        ];
        // A web page can reach this port too, under a name of its own or
        // with an origin.
        if !here.iter().any(|h| h == host) || a.headers.contains_key("origin") {
            return Err(Problem::new(
                ErrorCode::Forbidden,
                "Only programs on this computer can start jobs here, not web pages.",
            ));
        }
        let path = a.path.split('?').next().unwrap_or_default();
        let mut body = None;
        match (a.method.as_str(), path.strip_prefix("/v1/jobs")) {
            ("POST", Some("")) => {
                let mut v: Value =
                    serde_json::from_slice(&a.body).map_err(|e| bad(e.to_string()))?;
                let name = v["content"]["sheet"]["name"].as_str().map(String::from);
                let name = name.ok_or_else(|| bad("content.sheet is missing.".into()))?;
                // As it is now, not as the running code still has it.
                let sheet = sheets::read(&self.project)
                    .into_iter()
                    .find(|w| w.name == name);
                let sheet = sheet.ok_or_else(|| bad(format!("There is no {FOLDER}/{name}.md.")))?;
                if let Err(w) = &sheet.sheet {
                    return Err(bad(format!("{FOLDER}/{name}.md, {w}")));
                }
                v["content"]["sheet"]["text"] = json!(sheet.text);
                v["content"]["dev"] = json!(true);
                body = Some(v);
            }
            ("GET", Some(p)) if p.starts_with('/') => {}
            ("POST", Some(p)) if p.starts_with('/') && p.ends_with("/cancel") => {}
            _ => return Err(Problem::new(ErrorCode::NotFound, "Nothing is here.")),
        }
        let r = net::request_job(
            &self.creds.server,
            &a.method,
            &a.path,
            &self.key,
            body.as_ref(),
        );
        let r = r.await?.body;
        if let Some(id) = r["job"]["id"].as_str().and_then(|i| i.parse().ok()) {
            if let Some(name) = body
                .as_ref()
                .and_then(|b| b["content"]["sheet"]["name"].as_str())
            {
                let _ = self.say.send(Line::Started(id, name.into()));
            }
            let _ = self.say.send(Line::Now(id, r["job"].clone()));
        }
        Ok(r)
    }
}
