//! Herdr Core (`hc`), the terminal host new sessions open in when it is
//! installed (FLOW-SPAWN). Speaks its JSON-RPC protocol through `hc
//! connect`, which finds the running core or starts it.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use chrono::DateTime;
use imbo_proto::api::{Activity, BUSY, STUCK};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::paths::{user_home, which};

const CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn find() -> Option<PathBuf> {
    which("hc").or_else(|| {
        let p = user_home().join(".local/bin/hc");
        p.is_file().then_some(p)
    })
}

/// A terminal `run` started.
pub struct Terminal {
    /// `t7`: this terminal forever on this core.
    pub address: String,
    pub name: String,
    /// Its program.
    pub pid: Option<u32>,
}

/// How a terminal is doing.
pub enum State {
    Running,
    /// Its program waits for an answer at the computer.
    Blocked,
    Ended,
}

async fn call(method: &str, params: Value) -> Result<Value, String> {
    let hc = find().ok_or("Herdr Core isn't installed")?;
    let mut child = tokio::process::Command::new(hc)
        .arg("connect")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Herdr Core: {e}"))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("Herdr Core: no pipe".into());
    };
    let ask = async {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|e| format!("Herdr Core: {e}"))?;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            let Ok(v) = serde_json::from_str::<Value>(&l) else {
                continue;
            };
            if v["id"] != 1 {
                continue;
            }
            return match v.get("error") {
                Some(e) => Err(format!(
                    "Herdr Core: {}",
                    e["message"].as_str().unwrap_or("it refused")
                )),
                None => Ok(v["result"].clone()),
            };
        }
        Err("Herdr Core closed the connection".into())
    };
    tokio::time::timeout(CALL_TIMEOUT, ask)
        .await
        .map_err(|_| "Herdr Core didn't answer within 10 seconds".to_string())?
}

/// Start `argv` in a new terminal that belongs to no other one.
pub async fn run(argv: &[String], folder: &str, name: &str) -> Result<Terminal, String> {
    let r = call(
        "terminal.run",
        json!({
            "argv": argv,
            "cwd": folder,
            "name": name,
            "labels": { "imbo": "spawn" },
            "no_parent": true,
        }),
    )
    .await?;
    Ok(Terminal {
        address: r["address"]
            .as_str()
            .ok_or("Herdr Core gave the terminal no address")?
            .into(),
        name: name.into(),
        pid: r["pid"].as_u64().map(|p| p as u32),
    })
}

pub async fn state(t: &Terminal) -> Result<State, String> {
    let r = call("terminal.get", json!({ "terminal": t.address })).await?;
    Ok(if r["state"] == "finished" {
        State::Ended
    } else if r["status"]["state"] == "blocked" {
        State::Blocked
    } else {
        State::Running
    })
}

/// What the tool in a live terminal is at, as Herdr Core makes it out from
/// the screen: enough for a tool that doesn't tell Imbo.
pub async fn activity(address: &str) -> Option<Activity> {
    let r = call("terminal.get", json!({ "terminal": address }));
    let r = r.await.ok().filter(|r| r["state"] != "finished")?;
    let since = r["status_ms"].as_i64();
    let mut a = Activity {
        state_at: since.and_then(DateTime::from_timestamp_millis),
        ..Default::default()
    };
    match r["status"]["state"].as_str()? {
        "working" => a.state = Some(BUSY.into()),
        "blocked" => {
            a.state = Some(STUCK.into());
            a.stuck_on = Some("other".into());
        }
        _ => {}
    }
    Some(a)
}

/// The text on the terminal's screen, a few lines of it.
pub async fn screen(t: &Terminal) -> String {
    let r = call("terminal.read", json!({ "terminal": t.address }))
        .await
        .unwrap_or_default();
    let text = r["text"].as_str().unwrap_or_default();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| l.chars().any(char::is_alphanumeric))
        .collect();
    lines[..lines.len().min(6)].join(" / ")
}

/// Types `text` into a live terminal, with Enter after it. Herdr Core waits
/// until nobody has been typing there for a moment.
pub async fn send(address: &str, text: &str) -> Result<(), String> {
    call(
        "terminal.send",
        json!({ "terminal": address, "text": text }),
    )
    .await
    .map(|_| ())
}

pub async fn kill(address: &str) {
    let _ = call("terminal.kill", json!({ "terminal": address })).await;
}
