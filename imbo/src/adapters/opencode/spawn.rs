//! FLOW-SPAWN and FLOW-END for opencode. A window opens with the ID its
//! session will have and the owner's first message: opencode makes the
//! session as it sends that, with the person's own model and agent. Without
//! a terminal, or with a model picked for it, the session is made through the
//! background service.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use rusqlite::Connection;
use serde_json::{Value, json};
use uuid::Uuid;

use super::asks::place;
use super::{Info, Opencode, Service, answered, config_dir, id_tail, program, service_of, version};
use crate::adapters::models::Pick;
use crate::adapters::{Doing, clean_argv, env, run};
use crate::paths::{Home, write_private};

const START_WITHIN: Duration = Duration::from_secs(20);

/// Why no session can be opened with the opencode that is installed.
pub(super) fn too_old() -> Result<(), String> {
    let opencode = program().ok_or("opencode isn't on this computer.")?;
    match version(&run(&opencode, &["--version"])?) {
        // It opens no window for a session that isn't there yet.
        Some((2, 0)) => Err("Opening a session needs opencode 2.1 or later.".into()),
        _ => Ok(()),
    }
}

/// opencode's background service, started if it isn't running.
pub(super) async fn serve() -> Result<Service, String> {
    let settings = std::fs::read_to_string(config_dir().join("service.json")).unwrap_or_default();
    let settings: Value = serde_json::from_str(&settings).unwrap_or_default();
    if settings["disabled"] == true {
        return Err("opencode's background service is turned off on this computer, and Imbo reaches its sessions only through that.".into());
    }
    if let Some(s) = service_of(None) {
        return Ok(s);
    }
    let opencode = program().ok_or("opencode isn't on this computer.")?;
    let path = opencode.to_string_lossy();
    let path = shlex::try_quote(&path).map_err(|e| e.to_string())?;
    // Every window shares the service, and it takes the providers' keys from
    // the variables it is started with: those of the person's own shell, not
    // the few the daemon has.
    let shell = env("SHELL").unwrap_or("/bin/sh".into());
    let start = format!("exec {path} service start");
    let argv = clean_argv(&[], &[], &[&shell, "-ilc", &start]);
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(Stdio::null()).kill_on_drop(true);
    // Away from the daemon's terminal, if it has one: the shell would stop
    // to get hold of it.
    // SAFETY: setsid is safe to call between fork and exec.
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    let out = tokio::time::timeout(START_WITHIN, cmd.output()).await;
    // What the shell's own files start may hold it up after opencode is done.
    service_of(None).ok_or_else(|| {
        let why = match out {
            Ok(Ok(o)) => {
                let said = [o.stdout, o.stderr].concat();
                let said = String::from_utf8_lossy(&said).into_owned();
                said.trim()
                    .lines()
                    .last()
                    .unwrap_or("no reason given")
                    .into()
            }
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("not up within {} seconds", START_WITHIN.as_secs()),
        };
        format!("opencode's background service didn't start: {why}")
    })
}

/// opencode's session IDs count down, so that new ones come first.
pub(super) fn new_id() -> String {
    let time = (Utc::now().timestamp_millis() as u64) * 0x1000 + 1;
    let tail = id_tail(Uuid::new_v4().as_bytes());
    format!("ses_{:012x}{tail}", !time & 0xffff_ffff_ffff)
}

/// The command for a window that sends `first` as soon as it is up, in a new
/// session called `id`. A window takes no model: with a pick, the session is
/// there before it.
pub(super) fn opening(
    set: &[(&str, &Path)],
    opencode: &str,
    id: &str,
    first: &str,
    folder: &Path,
    pick: Option<&Pick>,
) -> Vec<String> {
    let window = ["--session", id, "--prompt", first];
    let make;
    let argv: &[&str] = match pick {
        None => &[opencode],
        Some(_) => {
            make = wanted(id, folder, pick).to_string();
            let run = r#"o=$1; "$o" api POST /api/session -d "$2" >/dev/null && shift 2 && exec "$o" "$@""#;
            &["/bin/sh", "-c", run, "sh", opencode, &make]
        }
    };
    clean_argv(set, &[], &[argv, &window].concat())
}

/// A session to make.
fn wanted(id: &str, folder: &Path, pick: Option<&Pick>) -> Value {
    let mut v = json!({ "id": id, "location": { "directory": folder } });
    if let Some(p) = pick {
        v["model"] = model(p);
    }
    v
}

/// A pick as opencode takes it. A model's ID may have slashes, a provider's
/// has none.
pub(super) fn model(pick: &Pick) -> Value {
    let (provider, id) = pick.model.id.split_once('/').unwrap_or_default();
    let mut v = json!({ "providerID": provider, "id": id });
    if let Some(e) = &pick.effort {
        v["variant"] = json!(e);
    }
    v
}

/// The folders people opened sessions in, the latest used first. A session
/// that was moved since counts for where it began, as `asks::opened` has it.
pub(super) fn folders(db: &Connection) -> Vec<PathBuf> {
    let sql = "SELECT CASE WHEN m.data IS NULL THEN s.directory \
               ELSE json_extract(m.data, '$.previous.location.directory') END AS folder \
               FROM session_v2 s LEFT JOIN session_message m ON m.session_id = s.id \
               AND m.type = 'location-switched' AND m.seq = (SELECT min(seq) \
               FROM session_message WHERE session_id = s.id AND type = 'location-switched') \
               WHERE coalesce(s.parent_id, '') = '' \
               GROUP BY folder ORDER BY max(s.time_updated) DESC";
    let read = || -> rusqlite::Result<Vec<PathBuf>> {
        let mut q = db.prepare(sql)?;
        let rows = q.query_map([], |r| r.get::<_, Option<String>>(0))?;
        let folders = rows.flatten().flatten();
        Ok(folders.map(|f| place("/", &f)).collect())
    };
    read().unwrap_or_default()
}

pub(super) async fn create(
    s: &Service,
    id: &str,
    folder: &Path,
    pick: Option<&Pick>,
) -> Result<(), String> {
    let body = wanted(id, folder, pick);
    match s.call("POST", "/api/session", Some(&body)).await? {
        (200..=299, _) => Ok(()),
        (status, v) => Err(answered(status, &v)),
    }
}

pub(super) async fn tell(s: &Service, id: &str, text: &str) -> Result<(), String> {
    let path = format!("/api/session/{id}/prompt");
    let body = json!({ "text": text });
    match s.call("POST", &path, Some(&body)).await? {
        (200..=299, _) => Ok(()),
        (status, v) => Err(answered(status, &v)),
    }
}

/// Stop what the session is doing. Messages it hasn't taken yet stay where
/// they are.
pub(super) async fn stop(s: &Service, id: &str) -> Result<(), String> {
    let path = format!("/api/session/{id}/interrupt");
    match s.call("POST", &path, None).await? {
        (200..=299, _) => {}
        (404, _) => return Ok(()),
        (status, v) => return Err(answered(status, &v)),
    }
    for _ in 0..50 {
        if active(s, id).await == Some(false) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("opencode didn't stop within 5 seconds.".into())
}

/// Delete the session if nothing was ever said in it.
pub(super) async fn drop_unused(s: &Service, id: &str) {
    let path = format!("/api/session/{id}");
    for said in ["message?limit=1", "inbox"] {
        let list = s.get(&format!("{path}/{said}")).await;
        if list.is_none_or(|l| l.as_array().is_none_or(|l| !l.is_empty())) {
            return;
        }
    }
    let _ = s.call("DELETE", &path, None).await;
}

async fn active(s: &Service, id: &str) -> Option<bool> {
    Some(s.get("/api/session/active").await?.get(id).is_some())
}

pub(super) async fn doing(s: &Service, id: &str) -> Option<Doing> {
    let path = format!("/api/session/{id}");
    match s.call("GET", &path, None).await.ok()? {
        (404, _) => return Some(Doing::Gone),
        (200, v) if v["time"]["archived"].is_number() => return Some(Doing::Gone),
        (200, _) => {}
        _ => return None,
    }
    if !active(s, id).await? {
        return Some(Doing::Idle);
    }
    let asked = s.get(&format!("{path}/permission")).await?;
    if let Some(action) = asked[0]["action"].as_str() {
        return Some(Doing::Waiting(format!("waiting for approval: {action}")));
    }
    let form = s.get(&format!("{path}/form")).await?;
    Some(match form[0].is_object() {
        true => Doing::Waiting("waiting for an answer to its question".into()),
        false => Doing::Working,
    })
}

/// The session in `opencode --session <id>`. A window with a server of its
/// own wouldn't show what the shared service puts in.
pub(super) fn named(args: &[String]) -> Option<String> {
    let own = |a: &String| a == "--standalone" || a == "--server" || a.starts_with("--server=");
    if args.iter().any(own) {
        return None;
    }
    let mut args = args.iter();
    while let Some(a) = args.next() {
        if a == "--session" || a == "-s" {
            return args.next().cloned();
        }
        if let Some(id) = a.strip_prefix("--session=") {
            return Some(id.into());
        }
    }
    None
}

impl Opencode {
    /// Whether the owner ended it and it did nothing since. A window may
    /// still show it: windows are the person's, and none says which session
    /// it is at.
    pub(super) fn ended(&self, s: &Info, busy: bool) -> bool {
        let mut ended = self.ended.lock().unwrap();
        let Some(at) = ended.get(&s.id) else {
            return false;
        };
        let again = busy || s.idle.is_some_and(|t| t > *at);
        if again {
            ended.remove(&s.id);
        }
        !again
    }
}

/// Sessions opened without a terminal, an ID a line. Nothing else shows a
/// restarted daemon that they are open.
fn quiet_path() -> PathBuf {
    Home::resolve().state().join("opencode-quiet")
}

pub(super) fn quiet() -> BTreeSet<String> {
    let known = std::fs::read_to_string(quiet_path()).unwrap_or_default();
    known.lines().map(str::to_string).collect()
}

pub(super) fn note_quiet(id: &str, open: bool) -> Result<(), String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let mut ids = quiet();
    let changed = match open {
        true => ids.insert(id.into()),
        false => ids.remove(id),
    };
    if !changed {
        return Ok(());
    }
    let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
    write_private(&quiet_path(), text.as_bytes()).map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    #[test]
    fn a_window_opens_with_its_session_and_first_message() {
        let id = new_id();
        assert_eq!(id.len(), 4 + 12 + 14);
        std::thread::sleep(Duration::from_millis(2));
        assert!(new_id() < id, "newer ones come first");

        let first = "[from me] fix the tests\n--session x";
        let set = [("OPENCODE_DB", Path::new("/d/my db"))];
        let argv = opening(&set, "/b/opencode", &id, first, Path::new("/w/pay"), None);
        assert_eq!(argv[0], "/usr/bin/env");
        let clean = argv.windows(2).any(|a| a == ["-u", "OPENCODE_SESSION_ID"]);
        assert!(clean, "{argv:?}");
        let at = argv.iter().position(|a| a == "/b/opencode").unwrap();
        assert_eq!(argv[at - 1], "OPENCODE_DB=/d/my db");
        assert_eq!(argv[at + 1..], ["--session", &id, "--prompt", first]);
        assert_eq!(named(&argv[at..]), Some(id));
    }

    #[cfg(unix)]
    fn picked(id: &str, effort: Option<&str>) -> Pick {
        Pick {
            model: imbo_proto::api::ModelOffer {
                id: id.into(),
                ..Default::default()
            },
            effort: effort.map(String::from),
        }
    }

    /// With `echo` for opencode: what it is run with, a line each time.
    #[cfg(unix)]
    #[test]
    fn a_session_with_a_model_is_there_before_its_window() {
        let folder = Path::new("/w/it's \"here\"");
        let first = "fix $HOME\n`the` tests";
        let run = |opencode: &str, pick: &Pick| {
            let argv = opening(&[], opencode, "ses_1", first, folder, Some(pick));
            let out = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let pick = picked("router/meta/llama", Some("high"));
        let window = format!("--session ses_1 --prompt {first}\n");
        assert_eq!(run("/bin/echo", &pick), window);
        assert_eq!(run("/usr/bin/false", &pick), "", "no window without it");

        let made = wanted("ses_1", folder, Some(&pick));
        assert_eq!(made["location"]["directory"], "/w/it's \"here\"");
        let model = json!({ "providerID": "router", "id": "meta/llama", "variant": "high" });
        assert_eq!(made["model"], model);
        let made = wanted("ses_1", folder, Some(&picked("lab/plain", None)));
        assert_eq!(made["model"], json!({ "providerID": "lab", "id": "plain" }));
    }

    #[test]
    fn windows_name_their_session_in_each_form() {
        let of = |line: &str| named(&shlex::split(line).unwrap());
        assert_eq!(of("opencode -s ses_1").as_deref(), Some("ses_1"));
        assert_eq!(of("opencode --session=ses_1").as_deref(), Some("ses_1"));
        assert_eq!(of("opencode --continue /w"), None);
        assert_eq!(of("opencode --session"), None);
        assert_eq!(of("opencode --standalone -s ses_1"), None);
    }

    #[cfg(unix)]
    #[test]
    fn folders_are_where_people_opened_sessions() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            r#"
            CREATE TABLE session_v2 (id TEXT, parent_id TEXT, directory TEXT, time_updated INTEGER);
            CREATE TABLE session_message (session_id TEXT, type TEXT, seq INTEGER, data TEXT);
            INSERT INTO session_v2 VALUES
              ('ses_1', NULL, '/w/shop', 10),
              ('ses_2', NULL, '/w/pay', 20),
              ('ses_3', NULL, '/w/shop', 30),
              ('ses_4', 'ses_3', '/w/sub', 40),
              ('ses_5', NULL, '/w/pay-tree', 25),
              ('ses_6', NULL, '/w/unknown', 50);
            INSERT INTO session_message VALUES
              ('ses_2', 'user', 1, '{"text":"hi"}'),
              ('ses_5', 'location-switched', 9, '{"previous":{"location":{"directory":"/w/middle"}}}'),
              ('ses_5', 'location-switched', 4, '{"previous":{"location":{"directory":"/w/docs"}}}'),
              ('ses_6', 'location-switched', 2, '{}');
            "#,
        )
        .unwrap();
        let paths = ["/w/shop", "/w/docs", "/w/pay"].map(PathBuf::from);
        assert_eq!(folders(&db), paths);
    }

    #[test]
    fn an_ended_session_is_back_once_something_happens_in_it() {
        let opencode = Opencode {
            called: Default::default(),
            posted: Default::default(),
            heard: Default::default(),
            opening: Default::default(),
            ended: Default::default(),
            models: Default::default(),
            names: Default::default(),
        };
        let at = |s: i64| DateTime::from_timestamp(1_797_987_600 + s, 0);
        let info = |idle| Info {
            id: "ses_1".into(),
            parent: None,
            title: String::new(),
            archived: false,
            revert: false,
            folder: None,
            idle,
            model: None,
        };
        let end = || {
            opencode
                .ended
                .lock()
                .unwrap()
                .insert("ses_1".into(), at(5).unwrap())
        };
        assert!(!opencode.ended(&info(at(4)), false));
        end();
        assert!(opencode.ended(&info(at(4)), false));
        // A turn came and went between two looks.
        assert!(!opencode.ended(&info(at(6)), false));
        assert!(!opencode.ended(&info(at(4)), false));
        end();
        assert!(!opencode.ended(&info(at(4)), true));
    }

    /// Answers with `pages` by path, and passes on whatever isn't a GET.
    async fn service(pages: Value) -> (Service, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, sent) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req = vec![0; 8192];
                let n = s.read(&mut req).await.unwrap();
                let req = String::from_utf8_lossy(&req[..n]).into_owned();
                let mut line = req.split(' ');
                let (method, path) = (line.next().unwrap(), line.next().unwrap());
                let (status, page) = match pages.get(path) {
                    _ if method != "GET" => {
                        let body = req.split_once("\r\n\r\n").unwrap().1;
                        tx.send(format!("{method} {path} {body}")).unwrap();
                        (204, String::new())
                    }
                    Some(p) => (200, json!({ "data": p }).to_string()),
                    None => (404, "{}".into()),
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n",
                    page.len()
                );
                s.write_all((head + &page).as_bytes()).await.unwrap();
            }
        });
        let service = Service {
            url,
            pid: 7,
            password: None,
            version: None,
        };
        (service, sent)
    }

    #[tokio::test]
    async fn only_a_session_nothing_was_said_in_is_deleted() {
        let pages = json!({
            "/api/session/active": {},
            "/api/session/ses_new/message?limit=1": [],
            "/api/session/ses_new/inbox": [],
            "/api/session/ses_said/message?limit=1": [{ "id": "msg_1", "type": "user" }],
            "/api/session/ses_said/inbox": [],
            "/api/session/ses_next/message?limit=1": [],
            "/api/session/ses_next/inbox": [{ "id": "msg_2" }],
        });
        let (s, mut sent) = service(pages).await;
        create(&s, "ses_new", Path::new("/w/pay"), None)
            .await
            .unwrap();
        for id in ["ses_said", "ses_next", "ses_unknown", "ses_new"] {
            stop(&s, id).await.unwrap();
            drop_unused(&s, id).await;
        }
        drop(s);
        let mut all = vec![];
        while let Ok(line) = sent.try_recv() {
            all.push(line);
        }
        assert_eq!(
            all,
            [
                r#"POST /api/session {"id":"ses_new","location":{"directory":"/w/pay"}}"#,
                "POST /api/session/ses_said/interrupt ",
                "POST /api/session/ses_next/interrupt ",
                "POST /api/session/ses_unknown/interrupt ",
                "POST /api/session/ses_new/interrupt ",
                "DELETE /api/session/ses_new ",
            ]
        );
    }

    #[tokio::test]
    async fn the_service_tells_what_a_session_is_doing() {
        let pages = json!({
            "/api/session/active": { "ses_works": {}, "ses_asks": {}, "ses_form": {} },
            "/api/session/ses_idle": { "id": "ses_idle", "time": {} },
            "/api/session/ses_put_away": { "id": "ses_put_away", "time": { "archived": 1_797_987_600_000_i64 } },
            "/api/session/ses_works": { "id": "ses_works", "time": {} },
            "/api/session/ses_works/permission": [],
            "/api/session/ses_works/form": [],
            "/api/session/ses_asks": { "id": "ses_asks", "time": {} },
            "/api/session/ses_asks/permission": [{ "id": "per_1", "action": "shell", "resources": ["make"] }],
            "/api/session/ses_form": { "id": "ses_form", "time": {} },
            "/api/session/ses_form/permission": [],
            "/api/session/ses_form/form": [{ "id": "frm_1", "fields": [] }],
        });
        let (s, _sent) = service(pages).await;
        let waits = |what: &str| Some(Doing::Waiting(what.into()));
        assert_eq!(doing(&s, "ses_idle").await, Some(Doing::Idle));
        assert_eq!(doing(&s, "ses_put_away").await, Some(Doing::Gone));
        assert_eq!(doing(&s, "ses_deleted").await, Some(Doing::Gone));
        assert_eq!(doing(&s, "ses_works").await, Some(Doing::Working));
        assert_eq!(
            doing(&s, "ses_asks").await,
            waits("waiting for approval: shell")
        );
        assert_eq!(
            doing(&s, "ses_form").await,
            waits("waiting for an answer to its question")
        );
    }
}
