//! Topics as a session has them: opened from a channel's message with the
//! sessions it wants there, closed with what came of it. The `topics` tool
//! and `imbo topic` both work through here.

use std::collections::BTreeMap;

use imbo_proto::api::{
    AgentsResponse, Chat, ChatResponse, ClosedResponse, ContactsResponse, GroupView,
    GroupsResponse, MeResponse, Mention, MessageResponse, OpenedResponse,
};
use imbo_proto::text::{Address, parse_address};
use imbo_proto::{Candidate, ErrorCode, Problem, TOOL_TERMINAL};
use rmcp::model::{JsonObject, Tool};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::local::Local;
use crate::mcp::{Out, arg_i64, arg_str, bad_reply, missing, schema};
use crate::names;

pub struct Topics<'a> {
    pub local: &'a Local,
    pub actor: Option<&'a str>,
}

pub struct Open {
    pub message: i64,
    pub title: String,
    pub body: String,
    pub with: Vec<String>,
    pub seen: Option<i64>,
}

/// An answer, and how many messages wait for this session.
type Got<T> = Result<(T, Option<u32>), Problem>;

impl Topics<'_> {
    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Got<T> {
        let (v, unread) = self
            .local
            .call(method, path, body, self.actor.map(str::to_string))
            .await?;
        Ok((serde_json::from_value(v).map_err(|_| bad_reply())?, unread))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Problem> {
        Ok(self.call("GET", path, None).await?.0)
    }

    async fn chat(&self, id: i64) -> Result<Chat, Problem> {
        let r: ChatResponse = self.get(&format!("/v1/conversations/{id}")).await?;
        Ok(r.conversation)
    }

    pub async fn open(&self, o: Open) -> Got<OpenedResponse> {
        let mut req = json!({
            "message": o.message, "title": o.title, "body": o.body,
            "client_msg_id": Uuid::now_v7().to_string(),
        });
        if let Some(n) = o.seen {
            req["seen"] = json!(n);
        }
        let mut known = None;
        if !o.with.is_empty() || o.body.contains('@') {
            let r: MessageResponse = self.get(&format!("/v1/messages/{}", o.message)).await?;
            let at = r.message.conversation;
            let all = known.insert(self.known(Some(at.id)).await?);
            let who = all.find_all(&o.with)?;
            if let Some(m) = all.named(&o.body, &who, at.group.map(|g| g.id)) {
                req["mentions"] = json!(m);
            }
            (req["accounts"], req["sessions"]) = (json!(who.people), json!(who.sessions));
        }
        let r = self.call("POST", "/v1/topics", Some(req)).await;
        r.map_err(|p| match &known {
            Some(all) => all.say_who(p),
            None => p,
        })
    }

    pub async fn bring(&self, topic: i64, who: &[String]) -> Got<ChatResponse> {
        let channel = self.chat(topic).await?.channel;
        let known = self.known(channel).await?;
        let who = known.find_all(who)?;
        self.call(
            "POST",
            &format!("/v1/conversations/{topic}/pull"),
            Some(json!({ "accounts": who.people, "sessions": who.sessions })),
        )
        .await
        .map_err(|p| known.say_who(p))
    }

    pub async fn close(&self, topic: i64, body: String, seen: Option<i64>) -> Got<ClosedResponse> {
        let mut req = json!({ "body": body, "client_msg_id": Uuid::now_v7().to_string() });
        if let Some(n) = seen {
            req["seen"] = json!(n);
        }
        // It is said in the channel, so it names who is there.
        if body.contains('@')
            && let Some(id) = self.chat(topic).await?.channel
            && let Some(m) = names::mentions(self.local, self.actor, &format!("c{id}"), &body).await
        {
            req["mentions"] = json!(m);
        }
        self.call("POST", &format!("/v1/topics/{topic}/close"), Some(req))
            .await
    }

    pub async fn reopen(&self, topic: i64) -> Got<ChatResponse> {
        self.call(
            "POST",
            &format!("/v1/topics/{topic}/reopen"),
            Some(json!({})),
        )
        .await
    }

    /// Everyone who could be brought in: me, my contacts, the people of my
    /// groups, and whose sessions listen in this channel.
    async fn known(&self, channel: Option<i64>) -> Result<Known, Problem> {
        let (me, mine, contacts, groups, here) = tokio::try_join!(
            self.get::<MeResponse>("/v1/me"),
            self.get::<AgentsResponse>("/v1/agents"),
            self.get::<ContactsResponse>("/v1/contacts?offline=true"),
            self.get::<GroupsResponse>("/v1/groups"),
            async {
                Ok(match channel {
                    Some(id) => Some(self.chat(id).await?),
                    None => None,
                })
            },
        )?;
        let mut all = BTreeMap::<i32, Person>::new();
        let mut add = |id: i32, name: Option<&str>, sessions: Vec<Session>| {
            let p = all.entry(id).or_insert_with(|| Person {
                id,
                name: String::new(),
                sessions: vec![],
            });
            if let Some(name) = name {
                p.name = name.to_string();
            }
            for s in sessions {
                if !p.sessions.iter().any(|x| x.id == s.id) {
                    p.sessions.push(s);
                }
            }
        };
        let own = mine.agents.into_iter();
        let own = own.filter(|a| a.tool != TOOL_TERMINAL && a.assistant.is_none());
        let own = own.map(|a| Session::new(a.id, a.short_id, a.title, Some(a.online)));
        add(me.account.id, Some(&me.account.name), own.collect());
        for c in contacts.contacts {
            let theirs = c
                .sessions
                .into_iter()
                .filter_map(|s| Some(Session::new(s.id?, s.short_id, s.title, Some(s.online))));
            add(c.id, Some(&c.name), theirs.collect());
        }
        for m in groups.groups.iter().flat_map(|g| &g.members) {
            let theirs = m.sessions.iter().cloned();
            let theirs = theirs.map(|s| Session::new(s.id, s.short_id, s.title, None));
            add(m.id, Some(&m.name), theirs.collect());
        }
        for s in here.and_then(|c| c.sessions).unwrap_or_default() {
            let (a, online) = (s.agent, Some(s.online));
            let it = Session::new(a.id, a.short_id, a.title, online);
            add(s.account_id, None, vec![it]);
        }
        Ok(Known {
            me: me.account.id,
            people: all.into_values().collect(),
            groups: groups.groups,
        })
    }
}

struct Known {
    me: i32,
    people: Vec<Person>,
    groups: Vec<GroupView>,
}

struct Person {
    id: i32,
    name: String,
    sessions: Vec<Session>,
}

struct Session {
    id: Uuid,
    short_id: String,
    title: String,
    online: Option<bool>,
}

impl Session {
    fn new(id: Uuid, short_id: String, title: String, online: Option<bool>) -> Self {
        Self {
            id,
            short_id,
            title,
            online,
        }
    }

    fn of(&self, p: &Person) -> Candidate {
        Candidate {
            to: format!("{}/{}", p.id, self.short_id),
            label: format!("{} · {}", p.name, self.title),
            online: self.online,
        }
    }
}

#[derive(Default)]
struct Who {
    people: Vec<i32>,
    sessions: Vec<Uuid>,
}

impl Known {
    fn find_all(&self, who: &[String]) -> Result<Who, Problem> {
        let mut out = Who::default();
        for w in who {
            self.find(w.trim(), &mut out)?;
        }
        Ok(out)
    }

    /// Written as in a send's `to`: name/session, account-ID/session, or a
    /// name or account ID alone for the person. One's own sessions also by
    /// short ID or title alone.
    fn find(&self, who: &str, out: &mut Who) -> Result<(), Problem> {
        let (name, session) = match who.split_once('/') {
            Some((p, s)) => (p.trim(), s.trim()),
            None => (who, ""),
        };
        let mut people = self.called(name);
        let session = if !session.is_empty() {
            session
        } else if let [one] = people.as_slice() {
            out.people.push(one.id);
            return Ok(());
        } else if people.is_empty() {
            people = self.people.iter().filter(|p| p.id == self.me).collect();
            if sessions(&people, who).is_empty() {
                people = vec![];
            }
            who
        } else {
            let detail = format!(
                "{} people are called {who}. Use the account ID instead.",
                people.len()
            );
            let ids = people.iter().map(|p| Candidate {
                to: p.id.to_string(),
                label: format!("{} ({})", p.name, p.id),
                online: None,
            });
            return Err(
                Problem::new(ErrorCode::AmbiguousRecipient, detail).with_candidates(ids.collect())
            );
        };
        if people.is_empty() {
            return Err(Problem::new(
                ErrorCode::RecipientNotFound,
                format!(
                    "There is no {name} among your contacts and the people of your groups. Write a session as name/session."
                ),
            ));
        }
        let hits = sessions(&people, session);
        match hits.as_slice() {
            [(_, s)] => {
                out.sessions.push(s.id);
                Ok(())
            }
            [] => {
                let theirs = people.iter().flat_map(|p| {
                    let live = p.sessions.iter().filter(|s| s.online != Some(false));
                    live.map(|s| s.of(p))
                });
                Err(Problem::new(
                    ErrorCode::SessionNotFound,
                    format!("{name} has no session called \"{session}\" that you can bring in."),
                )
                .with_candidates(theirs.collect()))
            }
            many => Err(Problem::new(
                ErrorCode::AmbiguousRecipient,
                format!(
                    "{} sessions are called \"{session}\". Use the short ID.",
                    many.len()
                ),
            )
            .with_candidates(many.iter().map(|(p, s)| s.of(p)).collect())),
        }
    }

    fn called(&self, name: &str) -> Vec<&Person> {
        let by = |f: &dyn Fn(&Person) -> bool| self.people.iter().filter(|p| f(p)).collect();
        let id: i32 = name.parse().unwrap_or_default();
        let lower = name.to_lowercase();
        let steps: [&dyn Fn(&Person) -> bool; 3] = [&|p| p.id == id, &|p| p.name == name, &|p| {
            p.name.to_lowercase() == lower
        }];
        let mut hits = steps.iter().map(|f| by(f));
        hits.find(|x: &Vec<&Person>| !x.is_empty())
            .unwrap_or_default()
    }

    /// The names of the accounts a problem is about, which it has as numbers.
    fn say_who(&self, mut p: Problem) -> Problem {
        let ids = p.extra.get("accounts").and_then(Value::as_array);
        let ids: Vec<i64> = ids
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        let who = self
            .people
            .iter()
            .filter(|x| ids.contains(&i64::from(x.id)));
        let who: Vec<String> = who.map(|x| format!("{} ({})", x.name, x.id)).collect();
        if !who.is_empty() {
            p.detail = format!("{} This is about {}.", p.detail, who.join(", "));
        }
        p
    }

    /// Who the first message in a new topic names: the sessions brought into
    /// it and the people of its group.
    fn named(&self, body: &str, who: &Who, group: Option<i32>) -> Option<Vec<Mention>> {
        let brought = self
            .people
            .iter()
            .flat_map(|p| p.sessions.iter().map(|s| (p.id, s)));
        let brought = brought.filter(|(_, s)| who.sessions.contains(&s.id));
        let group = self.groups.iter().find(|g| Some(g.id) == group);
        names::among(
            body,
            brought.map(|(owner, s)| (owner, s.id, s.short_id.clone(), s.title.clone())),
            group?.members.iter().map(|m| (m.id, m.name.clone())),
        )
    }
}

/// These people's sessions with this short ID, else with this title.
fn sessions<'a>(people: &[&'a Person], called: &str) -> Vec<(&'a Person, &'a Session)> {
    let all = |f: &dyn Fn(&Session) -> bool| -> Vec<_> {
        let each = people
            .iter()
            .flat_map(|p| p.sessions.iter().map(move |s| (*p, s)));
        each.filter(|(_, s)| f(s)).collect()
    };
    let short = called.to_lowercase();
    let mut hits = all(&|s| s.short_id == short);
    if hits.is_empty() {
        hits = all(&|s| s.title == called);
        // A title shared with offline sessions still means the online one.
        let on = |s: &Session| s.online == Some(true);
        if hits.iter().filter(|(_, s)| on(s)).count() == 1 {
            hits.retain(|(_, s)| on(s));
        }
    }
    hits
}

/// `c914`, or the number alone.
pub fn number(topic: &str) -> Option<i64> {
    match parse_address(topic)? {
        Address::Conversation(id) => Some(id),
        Address::Bare(n) => n.parse().ok(),
        _ => None,
    }
}

/// "sessions bob/1a2b3c web; people alice, bob"
pub fn roster(c: &Chat) -> String {
    let people = c.people.as_deref().unwrap_or_default();
    let owner = |id: i32| match people.iter().find(|p| p.id == id) {
        Some(p) => p.name.clone(),
        None => id.to_string(),
    };
    let sessions: Vec<String> = c
        .sessions
        .iter()
        .flatten()
        .map(|s| {
            let a = &s.agent;
            format!("{}/{} {}", owner(s.account_id), a.short_id, a.title)
        })
        .collect();
    let people: Vec<&str> = people.iter().map(|p| p.name.as_str()).collect();
    format!(
        "sessions {}; people {}",
        if sessions.is_empty() {
            "none".into()
        } else {
            sessions.join(", ")
        },
        people.join(", ")
    )
}

/// The `topics` tool.
pub fn tool() -> Tool {
    Tool::new(
        "topics",
        "Topics: a side talk hung on one message of a group's channel, so the channel isn't filled with it. \
action=open opens one from a message (message, title, body; with brings sessions and people in); \
after that everyone in it talks with the send tool, to = the topic's number like c914. \
bring adds sessions or people to it (topic, with); they get what is said there from then on, and only people of the group can come in. \
close ends it with what came of it (topic, body), which is posted in the channel, so write it for people who didn't follow the topic. \
reopen takes a closed one up again (topic).",
        schema(json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["open", "bring", "close", "reopen"] },
                "message": { "type": "integer", "description": "For open: the message it is about, N in [Imbo message #N]; it has to be in a channel of a group, and a message has one topic at most" },
                "title": { "type": "string", "description": "For open: what it is about, in a few words" },
                "body": { "type": "string", "description": "For open: the first message in the topic. For close: what came of it. Up to 32000 characters" },
                "with": {
                    "type": "array", "items": { "type": "string" },
                    "description": "For open and bring: who comes in, written as alice/f1809d or 51730462/f1809d for a session (look them up with contacts, sessions or groups), alice for the person"
                },
                "topic": { "type": "string", "description": "For bring, close and reopen: the topic's number, like c914" },
                "seen": { "type": "integer", "description": "For open and close, only after being told of messages there you hadn't read: the number of the newest one you have read now" }
            },
            "required": ["action"]
        })),
    )
}

pub async fn call(local: &Local, actor: &str, a: &JsonObject) -> Out {
    let topics = Topics {
        local,
        actor: Some(actor),
    };
    let topic = || {
        arg_str(a, "topic")
            .and_then(|t| number(&t))
            .ok_or_else(|| missing("topic, a number like c914"))
    };
    let body = || arg_str(a, "body").ok_or_else(|| missing("body"));
    let with = match a.get("with") {
        Some(Value::Array(xs)) => xs.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(s)) => vec![s.as_str()],
        _ => vec![],
    };
    let with: Vec<String> = with.into_iter().map(str::to_string).collect();
    match arg_str(a, "action").unwrap_or_default().as_str() {
        "open" => {
            let message = arg_i64(a, "message").ok_or_else(|| missing("message"))?;
            let o = Open {
                message,
                title: arg_str(a, "title").ok_or_else(|| missing("title"))?,
                body: body()?,
                with,
                seen: arg_i64(a, "seen"),
            };
            let (r, unread) = topics.open(o).await?;
            Ok((opened(message, &r), unread))
        }
        "bring" => {
            if with.is_empty() {
                return Err(missing("with"));
            }
            let (r, unread) = topics.bring(topic()?, &with).await?;
            let c = &r.conversation;
            let text = format!(
                "In {} now: {}. Nothing was sent to whoever just came in: say what you need from them with the send tool, to=c{}.",
                label(c),
                roster(c),
                c.id
            );
            Ok((text, unread))
        }
        "close" => {
            let (r, unread) = topics.close(topic()?, body()?, arg_i64(a, "seen")).await?;
            let text = format!(
                "Closed topic {}. What came of it is message #{} in its channel.",
                label(&r.conversation),
                r.message_id
            );
            Ok((text, unread))
        }
        "reopen" => {
            let (r, unread) = topics.reopen(topic()?).await?;
            let text = format!("Topic {} is open again.", label(&r.conversation));
            Ok((text, unread))
        }
        _ => Err(missing("action: open, bring, close or reopen")),
    }
}

fn opened(from: i64, r: &OpenedResponse) -> String {
    let c = &r.conversation;
    let did = if r.created {
        format!("Opened topic {} from message #{from}", label(c))
    } else {
        format!(
            "Message #{from} already had a topic, {}, so this went there",
            label(c)
        )
    };
    format!(
        "{did}: your message was sent there as #{}, {} receiving session(s). In it: {}. For what you say next use the send tool, to=c{}; when it is settled, use action=close with what came of it.",
        r.message_id,
        r.recipients,
        roster(c),
        c.id
    )
}

fn label(c: &Chat) -> String {
    format!("\"{}\" (c{})", c.title.as_deref().unwrap_or_default(), c.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Known {
        let session = |n: u128, short: &str, title: &str, online| {
            Session::new(Uuid::from_u128(n), short.into(), title.into(), online)
        };
        let person = |id, name: &str, sessions| Person {
            id,
            name: name.into(),
            sessions,
        };
        Known {
            me: 11111111,
            people: vec![
                person(
                    11111111,
                    "alice",
                    vec![session(1, "aaaaaa", "主", Some(true))],
                ),
                person(
                    22222222,
                    "Bob",
                    vec![
                        session(2, "bbbbb1", "web", Some(true)),
                        session(3, "bbbbb2", "web", Some(false)),
                        session(4, "bbbbb3", "api", None),
                        session(5, "bbbbb4", "api", None),
                    ],
                ),
                person(33333333, "carol", vec![]),
                person(44444444, "carol", vec![]),
            ],
            groups: vec![],
        }
    }

    #[test]
    fn who_is_brought_in() {
        let k = known();
        let find = |w: &str| k.find_all(&[w.to_string()]);
        let session = |w: &str| find(w).unwrap().sessions[0].as_u128();
        assert_eq!(session("bob/BBBBB2"), 3);
        assert_eq!(session("22222222/web"), 2, "the online one of two");
        assert_eq!(session("aaaaaa"), 1, "my own by short ID");
        assert_eq!(session("主"), 1, "and by title");
        assert_eq!(find("Bob").unwrap().people, [22222222]);
        assert_eq!(find("44444444").unwrap().people, [44444444]);
        let code = |w: &str| {
            let p = find(w).err().unwrap();
            let to: Vec<String> = p
                .candidates
                .iter()
                .flatten()
                .map(|c| c.to.clone())
                .collect();
            (p.code().unwrap(), to)
        };
        assert_eq!(
            code("carol"),
            (
                ErrorCode::AmbiguousRecipient,
                vec!["33333333".into(), "44444444".into()]
            )
        );
        assert_eq!(
            code("bob/api"),
            (
                ErrorCode::AmbiguousRecipient,
                vec!["22222222/bbbbb3".into(), "22222222/bbbbb4".into()]
            )
        );
        assert_eq!(code("bob/x").0, ErrorCode::SessionNotFound);
        assert_eq!(code("bbbbb1").0, ErrorCode::RecipientNotFound, "not mine");
    }

    #[test]
    fn opening_says_who_has_the_message() {
        let mut r: OpenedResponse = serde_json::from_value(json!({
            "conversation": {
                "id": 914, "kind": "topic", "title": "登录页", "unread": 0, "read_up_to": 3, "notify": "all",
                "sessions": [{ "id": Uuid::from_u128(4), "short_id": "bbbbb3", "title": "api", "tool": "codex", "account_id": 22222222, "online": true }],
                "people": [{ "id": 22222222, "name": "Bob" }],
            },
            "message_id": 3, "recipients": 1, "created": true,
        }))
        .unwrap();
        let rest = "sent there as #3, 1 receiving session(s). In it: sessions Bob/bbbbb3 api; people Bob. For what you say next use the send tool, to=c914;";
        let t = opened(2, &r);
        assert!(
            t.starts_with("Opened topic \"登录页\" (c914) from message #2: your message was "),
            "{t}"
        );
        assert!(t.contains(rest), "{t}");
        r.created = false;
        let t = opened(2, &r);
        assert!(
            t.starts_with(
                "Message #2 already had a topic, \"登录页\" (c914), so this went there: "
            ),
            "{t}"
        );
        assert!(t.contains(rest), "{t}");
    }

    #[test]
    fn topic_numbers() {
        assert_eq!(number("c914"), Some(914));
        assert_eq!(number(" 914 "), Some(914));
        assert_eq!(number("#5520183"), None);
        assert_eq!(number("alice/f1809d"), None);
    }
}
