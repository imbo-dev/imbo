//! Jobs sessions on this computer took in a channel (FLOW-JOB-CHANNEL). The
//! session goes on being whoever's it is; kept here is what its result has
//! to fit, and that it hasn't handed one in yet.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use imbo_proto::api::{BUSY, JobReport, JobResponse};
use imbo_proto::local::LocalResponse;
use imbo_proto::{ErrorCode, Problem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};
use uuid::Uuid;

use super::jobs::{OVER, is_online, sent_back, tell, tool_name};
use super::{D, Key, consult};
use crate::adapters;
use crate::fit;
use crate::job;
use crate::paths::{Home, write_private};

/// A session at rest for this long with the job open is reminded, once.
const REST: i64 = 300;

#[derive(Clone, Serialize, Deserialize)]
struct One {
    tool: String,
    session: String,
    sheet: String,
    topic: Option<i64>,
    schema: Option<Value>,
    at: DateTime<Utc>,
    #[serde(default)]
    reminded: bool,
    /// Its last word is on the way to the server.
    #[serde(skip)]
    ending: bool,
}

impl One {
    fn key(&self) -> Key {
        (self.tool.clone(), self.session.clone())
    }
}

pub struct Taken {
    dir: PathBuf,
    all: HashMap<Uuid, One>,
    /// Those sessions are taking right now, and whether the server said
    /// meanwhile that it is over.
    taking: HashMap<(Uuid, Key), bool>,
}

impl Taken {
    pub fn load(home: &Home) -> Self {
        let dir = home.state().join("taken");
        let mut all = HashMap::new();
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = e.path();
            let id = path.file_stem().and_then(|s| s.to_str()?.parse().ok());
            let one = std::fs::read(&path).ok();
            let one = one.and_then(|b| serde_json::from_slice(&b).ok());
            if let (Some(id), Some(one)) = (id, one) {
                all.insert(id, one);
            }
        }
        Self {
            dir,
            all,
            taking: HashMap::new(),
        }
    }

    pub fn ids(&self) -> Vec<Uuid> {
        self.all.keys().copied().collect()
    }

    fn put(&mut self, id: Uuid, one: One) {
        let _ = std::fs::create_dir_all(&self.dir);
        let path = self.dir.join(format!("{id}.json"));
        if let Err(e) = write_private(&path, &serde_json::to_vec(&one).unwrap_or_default()) {
            warn!(job = %id, error = %e, "couldn't save the job");
        }
        self.all.insert(id, one);
    }

    fn drop_it(&mut self, id: Uuid) -> Option<One> {
        let _ = std::fs::remove_file(self.dir.join(format!("{id}.json")));
        self.all.remove(&id)
    }

    /// Forgets one that is over or was given back, and minds it for a session
    /// that is taking it.
    fn over(&mut self, id: Uuid, goes_on: bool) -> Option<One> {
        for ((job, _), over) in &mut self.taking {
            *over |= *job == id && !goes_on;
        }
        self.drop_it(id)
    }

    /// The one the session means: `id`, or the only one it has.
    fn meant(&self, key: &Key, id: Option<Uuid>) -> Result<(Uuid, One), String> {
        let its = self.all.iter().filter(|(_, o)| o.key() == *key);
        let its: Vec<(Uuid, One)> = its.map(|(id, o)| (*id, o.clone())).collect();
        let line = |(id, o): &(Uuid, One)| format!("\n- job={id}: {}", o.sheet);
        let list: String = its.iter().map(line).collect();
        let found = match id {
            Some(id) => its.into_iter().find(|(j, _)| *j == id),
            None if its.len() == 1 => its.into_iter().next(),
            None if its.is_empty() => return Err(OVER.into()),
            None => {
                return Err(format!(
                    "This session has several jobs open. Say which:{list}"
                ));
            }
        };
        found.ok_or_else(|| {
            let has = if list.is_empty() {
                String::new()
            } else {
                format!(" It has:{list}")
            };
            format!("This session doesn't have that job: it was never taken here, or is over.{has}")
        })
    }
}

/// `Report` from a session that wasn't opened for a job.
pub async fn report(d: &D, tool: &str, session: &str, mut r: JobReport) -> LocalResponse {
    let key = (tool.to_string(), session.to_string());
    let bad = |detail: String| LocalResponse::err(Problem::new(ErrorCode::InvalidRequest, detail));
    if r.action == "take" {
        return match r.job {
            Some(id) => take(d, &key, id, r).await,
            None => bad("Say which: job is the number the message about it gives.".into()),
        };
    }
    let meant = d.taken.lock().unwrap().meant(&key, r.job);
    let (id, one) = match meant {
        Ok(found) => found,
        Err(why) => return LocalResponse::err(Problem::new(ErrorCode::NotFound, why)),
    };
    match r.action.as_str() {
        "done" => {
            let result = r.content.result.take().unwrap_or(Value::Null);
            let checked = match &one.schema {
                Some(s) => fit::result(s, result).await,
                None => Ok(Ok(result)),
            };
            match checked {
                Ok(Ok(v)) => r.content.result = Some(v),
                Ok(Err(wrong)) => {
                    let (res, over) = sent_back(d, id, tool, session, wrong).await;
                    if over {
                        d.taken.lock().unwrap().drop_it(id);
                    }
                    return res;
                }
                Err(why) => return bad(format!("The result can't be checked: {why}")),
            }
        }
        "fail" => {}
        "ask" => {
            return bad(
                "Nobody answers for a program in a channel. Ask in the job's topic, or your own user in this session.".into(),
            );
        }
        _ => return bad("action must be take, done or fail.".into()),
    }
    // Before the server knows, or its `job_stop` comes as news.
    ending(d, id, true);
    let res = tell(d, id, tool, session, &r).await;
    let gone = |p: &Problem| p.is(ErrorCode::NotFound) || p.is(ErrorCode::RequestClosed);
    if res.problem.as_ref().is_none_or(gone) {
        d.taken.lock().unwrap().drop_it(id);
    } else {
        ending(d, id, false);
    }
    res
}

fn ending(d: &D, id: Uuid, now: bool) {
    if let Some(one) = d.taken.lock().unwrap().all.get_mut(&id) {
        one.ending = now;
    }
}

async fn take(d: &D, key: &Key, id: Uuid, r: JobReport) -> LocalResponse {
    let this = (id, key.clone());
    d.taken.lock().unwrap().taking.insert(this.clone(), false);
    let res = tell(d, id, &key.0, &key.1, &r).await;
    let job = match res.problem {
        None => serde_json::from_value(res.body.clone()).ok(),
        Some(_) => None,
    };
    // Held until it is kept: what the server says next finds it one way or
    // the other.
    let mut taken = d.taken.lock().unwrap();
    let over = taken.taking.remove(&this);
    let Some(JobResponse { job }) = job else {
        return res;
    };
    if over == Some(true) {
        return LocalResponse::err(Problem::new(
            ErrorCode::RequestClosed,
            "It was canceled, or its time ran out, just as you took it. Don't work on it.",
        ));
    }
    info!(job = %id, session = %key.1, "job taken");
    let one = One {
        tool: key.0.clone(),
        session: key.1.clone(),
        sheet: job.sheet.clone().unwrap_or_default(),
        topic: job.channel.as_ref().and_then(|c| c.topic),
        schema: job.content.schema.clone(),
        at: Utc::now(),
        reminded: false,
        ending: false,
    };
    taken.put(id, one);
    drop(taken);
    let name = adapters::get(&key.0).map_or("job".into(), tool_name);
    LocalResponse::ok(200, json!({ "text": job::taken(&job, &name) }), None)
}

/// The server says it is over, or no longer this session's: news to the
/// session unless it said so.
pub fn stop(d: &D, id: Uuid, goes_on: bool) {
    let one = d.taken.lock().unwrap().over(id, goes_on);
    let Some(one) = one.filter(|o| !o.ending) else {
        return;
    };
    info!(job = %id, session = %one.session, goes_on, "a taken job is over here");
    if !is_online(d, &one.key()) {
        return;
    }
    tokio::spawn(async move {
        let name = adapters::get(&one.tool).map_or("job".into(), tool_name);
        let text = match goes_on {
            true => job::let_go(id, &one.sheet, one.topic, &name),
            false => job::dropped(&one.sheet, one.topic),
        };
        if let Err(e) = consult::put_in(&one.key(), text).await {
            warn!(job = %id, error = %e, "couldn't tell the session its job is over");
        }
    });
}

pub async fn watch(d: D) {
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let now = Utc::now();
        let mut due = vec![];
        for (id, one) in &d.taken.lock().unwrap().all {
            if one.reminded || one.ending || (now - one.at).num_seconds() < REST {
                continue;
            }
            let at = adapters::get(&one.tool).and_then(|a| a.activity(&one.session));
            // Not every tool says when it stopped.
            let Some(at) = at.filter(|a| a.state.as_deref() != Some(BUSY)) else {
                continue;
            };
            let rested =
                at.state.is_none() && at.state_at.is_some_and(|t| (now - t).num_seconds() >= REST);
            if rested {
                due.push((*id, one.clone()));
            }
        }
        for (id, mut one) in due {
            if !is_online(&d, &one.key()) {
                continue;
            }
            let name = adapters::get(&one.tool).map_or("job".into(), tool_name);
            let text = job::open_still(id, &one.sheet, one.topic, &name);
            if let Err(e) = consult::put_in(&one.key(), text).await {
                warn!(job = %id, error = %e, "couldn't remind the session");
                continue;
            }
            info!(job = %id, "reminded the session of the job it took");
            one.reminded = true;
            let mut taken = d.taken.lock().unwrap();
            if taken.all.contains_key(&id) {
                taken.put(id, one);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_canceled_while_it_is_taken_is_known_to_be_over() {
        let mut t = Taken {
            dir: std::env::temp_dir().join("imbo-taken-none"),
            all: HashMap::new(),
            taking: HashMap::new(),
        };
        let (id, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let key = ("codex".to_string(), "a".to_string());
        t.taking.insert((id, key.clone()), false);
        // Another's news, and that it was somebody else's before.
        t.over(other, false);
        t.over(id, true);
        assert!(!t.taking[&(id, key.clone())]);
        t.over(id, false);
        assert!(t.taking[&(id, key)]);
    }
}
