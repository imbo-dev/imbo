//! FLOW-MODEL on the computer: what its sessions run on, and having one go
//! on with something else, for its owner from the App, the web or the
//! desktop App.

use std::sync::Mutex;

use imbo_proto::api::{MODEL_FIXED, Model, ModelOffer, ModelPick, ModelResponse, ModelsResponse};
use imbo_proto::frames::{ClientFrame, ModelItem};
use imbo_proto::local::{Errand, RunsOn};
use imbo_proto::socket::{OwnedReadHalf, OwnedWriteHalf};
use imbo_proto::{ErrorCode, Problem};
use tokio::io::{AsyncWriteExt, BufReader, Lines};
use tracing::info;

use super::sessions::Key;
use super::{D, folders};
use crate::adapters::models::{NoModel, Pick, settle, tidy};
use crate::adapters::{self, Adapter, Folder};

/// Tell the server what has changed since it was told.
pub fn tell(d: &D) {
    /// What was looked at last is told last.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    let told = d.sessions.lock().unwrap().told();
    let item = |(tool, session_id): Key| ModelItem {
        model: adapters::get(&tool).and_then(|a| a.model(&session_id)),
        tool,
        session_id,
    };
    let now = told.into_iter().map(item).collect();
    let mut sessions = d.sessions.lock().unwrap();
    // Between a `hello` and its connection being there, it would be taken
    // for told and never heard of.
    if d.out.lock().unwrap().is_none() {
        return;
    }
    let sessions = sessions.models_now(now);
    if !sessions.is_empty() {
        d.send_frame(ClientFrame::Models { sessions });
    }
}

pub fn says(d: &D, tool: &str, pid: u32, says: RunsOn) {
    if let Some(mods) = adapters::get(tool).and_then(|a| a.mods()) {
        mods.says(pid, says);
        tell(d);
    }
}

/// Imbo's helper beside a window: what is wanted of it goes out, what it
/// says comes in.
pub async fn attend(
    d: &D,
    tool: String,
    pid: u32,
    mut lines: Lines<BufReader<OwnedReadHalf>>,
    mut w: OwnedWriteHalf,
) {
    let Some(mods) = adapters::get(&tool).and_then(|a| a.mods()) else {
        return;
    };
    let (id, mut errands) = mods.attend(pid);
    tell(d);
    loop {
        tokio::select! {
            Some(e) = errands.recv() => {
                let mut out = serde_json::to_vec(&e).unwrap_or_default();
                out.push(b'\n');
                if w.write_all(&out).await.is_err() || e == Errand::Leave {
                    break;
                }
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break };
                if let Ok(s) = serde_json::from_str(&line) {
                    says(d, &tool, pid, s);
                }
            }
        }
    }
    mods.left(pid, id);
    tell(d);
}

/// The adapter of an open session that can go on with another model, and
/// which ones it could.
async fn open(d: &D, key: &Key) -> Result<(&'static dyn Adapter, Vec<ModelOffer>), NoModel> {
    let online = d
        .sessions
        .lock()
        .unwrap()
        .get(key)
        .is_some_and(|e| e.online);
    let a = adapters::get(&key.0).filter(|_| online);
    let a = a.ok_or(NoModel("closed", None))?;
    let fixed = a.model(&key.1).and_then(|n| n.fixed);
    if let Some(why) = MODEL_FIXED.iter().find(|f| fixed.as_deref() == Some(**f)) {
        return Err(NoModel(why, None));
    }
    Ok((a, tidy(a.models(&key.1).await?)))
}

fn problem(no: NoModel) -> Problem {
    let reason = match no.0 {
        // Without a word from the tool there is nothing to quote.
        "refused" if no.words().is_none() => "other",
        reason => reason,
    };
    let mut p = Problem::new(ErrorCode::Unavailable, no.said());
    p.extra.insert("reason".into(), reason.into());
    p
}

pub async fn of_session(d: &D, key: Key) -> Result<ModelsResponse, Problem> {
    let (a, mut models) = open(d, &key).await.map_err(problem)?;
    // The list may have another name for what it runs on.
    tell(d);
    let now = a.model(&key.1);
    with_its_own(&mut models, now.as_ref());
    Ok(ModelsResponse { models, now })
}

/// A session may run on one that isn't on offer, started with it by hand or
/// before the tool dropped it: it is there to see all the same.
fn with_its_own(models: &mut Vec<ModelOffer>, now: Option<&Model>) {
    let Some(id) = now.and_then(|n| n.id.clone()) else {
        return;
    };
    if !models.iter().any(|m| m.id == id) {
        let name = now.and_then(|n| n.name.clone());
        let own = ModelOffer {
            name: name.unwrap_or_else(|| id.clone()),
            id,
            ..Default::default()
        };
        models.insert(0, own);
    }
}

pub async fn of_new(
    d: &D,
    tool: &str,
    folder: Option<String>,
    project: Option<String>,
) -> Result<ModelsResponse, Problem> {
    let by_hand = || problem(NoModel("by_hand", None));
    let a = adapters::get(tool)
        .filter(|a| a.picks())
        .ok_or_else(by_hand)?;
    let path = match (folder, project) {
        (Some(f), _) => adapters::openable(folders::written(&f)),
        (_, Some(key)) => folders::of_project(d, &key),
        // Next to the others made for one.
        _ => adapters::openable(folders::written("~/Imbo")),
    };
    let folder = path.and_then(|p| adapters::settled_in(a, p));
    let models = a.models_for_new(folder.as_ref()).await.map_err(problem)?;
    Ok(ModelsResponse {
        models: tidy(models),
        now: None,
    })
}

/// What to open a new session with; `None` leaves it to the tool.
pub async fn picked(
    a: &dyn Adapter,
    folder: &Folder,
    want: &ModelPick,
) -> Result<Option<Pick>, NoModel> {
    if want.is_empty() {
        return Ok(None);
    }
    let offers = tidy(a.models_for_new(Some(folder)).await?);
    settle(&offers, None, want).map(Some)
}

pub async fn set(d: &D, key: Key, want: ModelPick) -> ModelResponse {
    let done = change(d, &key, &want).await;
    info!(tool = %key.0, session = %key.1, ?want, ?done, "model");
    tell(d);
    let now = adapters::get(&key.0).and_then(|a| a.model(&key.1));
    match done {
        Ok(later) => ModelResponse {
            done: true,
            later,
            now,
            ..Default::default()
        },
        Err(no) => ModelResponse {
            now,
            reason: Some(no.0.into()),
            detail: no.words(),
            ..Default::default()
        },
    }
}

/// One at a time for each session: the next one starts from what this one
/// left.
async fn change(d: &D, key: &Key, want: &ModelPick) -> Result<bool, NoModel> {
    let one = {
        let mut locks = d.model_locks.lock().unwrap();
        locks.retain(|_, l| std::sync::Arc::strong_count(l) > 1);
        locks.entry(key.clone()).or_default().clone()
    };
    let _one = one.lock().await;
    let (a, offers) = open(d, key).await?;
    let now = a.model(&key.1);
    let pick = settle(&offers, now.as_ref(), want)?;
    let same = |n: &Model| n.id.as_ref() == Some(&pick.model.id) && n.effort == pick.effort;
    if now.as_ref().is_some_and(same) {
        return Ok(false);
    }
    a.set_model(&key.1, &pick).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use uuid::Uuid;

    use super::*;
    use crate::adapters::Registration;
    use crate::daemon::{Daemon, sessions::Sessions};
    use crate::paths::Home;

    /// Claude Code in process `window`, whose helper just came.
    fn with_window(window: u32) -> (D, Key, UnboundedReceiver<Errand>) {
        let dir = std::env::temp_dir().join(format!("imbo-models-{window}"));
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let d = Arc::new(Daemon::new(Home { dir: dir.clone() }));
        let key = (
            imbo_proto::TOOL_CLAUDE.to_string(),
            Uuid::new_v4().to_string(),
        );
        let a = adapters::get(&key.0).unwrap();
        let found = a.register(Registration {
            session_id: key.1.clone(),
            messaging_socket: None,
            messaging_token: None,
            pid: window,
            config_dir: Some(dir.to_string_lossy().into_owned()),
        });
        let mut sessions = d.sessions.lock().unwrap();
        sessions.apply(&key.0, found.into_iter().collect());
        drop(sessions);
        d.told(Sessions::hello);
        let (_, errands) = a.mods().unwrap().attend(window);
        (d, key, errands)
    }

    fn on(id: Option<Uuid>, offers: Option<Value>) -> RunsOn {
        RunsOn {
            id,
            model: Some("claude-opus-5-6".into()),
            offers,
            ..Default::default()
        }
    }

    fn told(rx: &mut UnboundedReceiver<ClientFrame>) -> Option<String> {
        let Ok(ClientFrame::Models { sessions }) = rx.try_recv() else {
            panic!("the server wasn't told")
        };
        sessions[0].model.as_ref()?.name.clone()
    }

    #[test]
    fn a_window_that_comes_back_while_connecting_is_told_once_connected() {
        let window = std::process::id();
        let (d, (tool, _), _errands) = with_window(window);
        says(&d, &tool, window, on(None, None));
        let (tx, mut rx) = unbounded_channel();
        *d.out.lock().unwrap() = Some(tx);
        tell(&d);
        assert_eq!(told(&mut rx).as_deref(), Some("Opus 5.6"));
        std::fs::remove_dir_all(&d.home.dir).unwrap();
    }

    #[tokio::test]
    async fn the_name_a_list_brings_is_told_with_it() {
        let window = crate::procs::my_parent();
        let (d, key, mut errands) = with_window(window);
        let (tx, mut rx) = unbounded_channel();
        *d.out.lock().unwrap() = Some(tx);
        says(&d, &key.0, window, on(None, None));
        assert_eq!(told(&mut rx).as_deref(), Some("Opus 5.6"));
        let plugin = async {
            while let Some(e) = errands.recv().await {
                let says_so = match e {
                    Errand::List { id } => {
                        let long =
                            json!({ "value": "opus", "resolvedModel": "claude-opus-5-6[1m]" });
                        on(Some(id), Some(json!([long])))
                    }
                    Errand::Set { id, .. } => on(Some(id), None),
                    Errand::Leave | Errand::Compact { .. } => break,
                };
                says(&d, &key.0, window, says_so);
            }
        };
        let found = tokio::select! {
            found = of_session(&d, key.clone()) => found.unwrap(),
            () = plugin => unreachable!(),
        };
        let name = found.now.and_then(|n| n.name);
        assert_eq!(name.as_deref(), Some("Opus 5.6 1M"));
        assert_eq!(told(&mut rx), name);
        std::fs::remove_dir_all(&d.home.dir).unwrap();
    }

    #[test]
    fn what_a_session_runs_on_is_among_its_models() {
        let offer = |id: &str| ModelOffer {
            id: id.into(),
            name: id.to_uppercase(),
            ..Default::default()
        };
        let on = |id: Option<&str>, name: Option<&str>| Model {
            id: id.map(String::from),
            name: name.map(String::from),
            ..Default::default()
        };
        let ids = |now: Option<&Model>| {
            let mut models = vec![offer("a"), offer("b")];
            with_its_own(&mut models, now);
            let names = models.into_iter().map(|m| m.name);
            names.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(ids(Some(&on(Some("b"), None))), "A B");
        assert_eq!(ids(Some(&on(Some("c"), Some("See")))), "See A B");
        assert_eq!(ids(Some(&on(Some("c"), None))), "c A B");
        assert_eq!(ids(Some(&on(None, Some("See")))), "A B");
        assert_eq!(ids(None), "A B");
    }
}
