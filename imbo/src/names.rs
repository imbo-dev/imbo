//! Who an `@` in a message names, as numbers: the server is told these
//! instead of reading the message for them.

use imbo_proto::api::{Chat, ChatResponse, GroupView, GroupsResponse, Mention};
use imbo_proto::text::{Address, mentioned, parse_address};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::local::Local;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    Session(Uuid),
    Person(i32),
}

/// `None` when nobody is named, or when it can't be told who is where `to`
/// leads: the server then goes by the text.
pub async fn mentions(
    local: &Local,
    actor: Option<&str>,
    to: &str,
    body: &str,
) -> Option<Vec<Mention>> {
    if !body.contains('@') {
        return None;
    }
    let to = parse_address(to)?;
    let (chat, group) = match to {
        Address::Direct { .. } => return None,
        Address::Conversation(id) => {
            let chat = conversation(local, actor, id).await?;
            let group = match chat.group {
                Some(id) => groups(local, actor).await?.into_iter().find(|g| g.id == id),
                None => None,
            };
            (chat, group)
        }
        Address::Group(_) | Address::Bare(_) => {
            let mut hits = groups(local, actor)
                .await?
                .into_iter()
                .filter(|g| match &to {
                    Address::Group(id) => g.id == *id,
                    Address::Bare(name) => g.name == *name,
                    _ => false,
                });
            let group = hits.next().filter(|_| hits.next().is_none())?;
            (conversation(local, actor, group.main?).await?, Some(group))
        }
    };
    let sessions = chat.sessions.unwrap_or_default().into_iter();
    let sessions = sessions.map(|s| (s.agent.id, s.agent.short_id, s.agent.title));
    let people: Vec<(i32, String)> = match group {
        Some(g) => g.members.into_iter().map(|m| (m.id, m.name)).collect(),
        None => chat.people?.into_iter().map(|p| (p.id, p.name)).collect(),
    };
    among(body, sessions, people)
}

/// Which of these sessions (with short ID and title) and people the body
/// names; `None` for nobody.
pub fn among(
    body: &str,
    sessions: impl IntoIterator<Item = (Uuid, String, String)>,
    people: impl IntoIterator<Item = (i32, String)>,
) -> Option<Vec<Mention>> {
    let mut names = vec![];
    for (id, short_id, title) in sessions {
        names.push((Who::Session(id), short_id));
        names.push((Who::Session(id), title));
    }
    for (id, name) in people {
        names.push((Who::Person(id), name));
        names.push((Who::Person(id), id.to_string()));
    }
    let who: Vec<Mention> = mentioned(body, &names)
        .into_iter()
        .map(|w| match w {
            Who::Session(id) => Mention {
                session: Some(id),
                ..Default::default()
            },
            Who::Person(id) => Mention {
                account: Some(id),
                ..Default::default()
            },
        })
        .collect();
    (!who.is_empty()).then_some(who)
}

async fn conversation(local: &Local, actor: Option<&str>, id: i64) -> Option<Chat> {
    let r: ChatResponse = get(local, actor, &format!("/v1/conversations/{id}")).await?;
    Some(r.conversation)
}

async fn groups(local: &Local, actor: Option<&str>) -> Option<Vec<GroupView>> {
    let r: GroupsResponse = get(local, actor, "/v1/groups").await?;
    Some(r.groups)
}

async fn get<T: DeserializeOwned>(local: &Local, actor: Option<&str>, path: &str) -> Option<T> {
    let (v, _) = local
        .call("GET", path, None, actor.map(str::to_string))
        .await
        .ok()?;
    serde_json::from_value(v).ok()
}
