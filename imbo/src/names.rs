//! Who an `@` in a message names, as numbers: the server is told these
//! instead of reading the message for them.

use std::time::Duration;

use imbo_proto::api::{Chat, ChatResponse, GroupView, GroupsResponse, Mention};
use imbo_proto::text::{Address, mentioned, parse_address};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::local::Local;

/// The message doesn't wait longer than this to go out.
const LOOKUP: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    Session(Uuid),
    Person(i32),
}

/// `None` when nobody is named, or when it can't be told in time who is where
/// `to` leads: the server then goes by the text.
pub async fn mentions(
    local: &Local,
    actor: Option<&str>,
    to: &str,
    body: &str,
) -> Option<Vec<Mention>> {
    let named = tokio::time::timeout(LOOKUP, look_up(local, actor, to, body));
    named.await.ok().flatten()
}

async fn look_up(local: &Local, actor: Option<&str>, to: &str, body: &str) -> Option<Vec<Mention>> {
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
    let sessions = sessions.map(|s| (s.account_id, s.agent.id, s.agent.short_id, s.agent.title));
    let people: Vec<(i32, String)> = match group {
        Some(g) => g.members.into_iter().map(|m| (m.id, m.name)).collect(),
        None => chat.people?.into_iter().map(|p| (p.id, p.name)).collect(),
    };
    among(body, sessions, people)
}

/// Which of these sessions (with whose it is, short ID and title) and
/// people the body names; `None` for nobody. A session may also be named the
/// way a send's `to` has it, `@bob/api`, which doesn't name bob.
pub fn among(
    body: &str,
    sessions: impl IntoIterator<Item = (i32, Uuid, String, String)>,
    people: impl IntoIterator<Item = (i32, String)>,
) -> Option<Vec<Mention>> {
    let people: Vec<(i32, String)> = people.into_iter().collect();
    let mut names = vec![];
    for (owner, id, short_id, title) in sessions {
        let owner_name = people.iter().filter(|(p, _)| *p == owner);
        let owners = owner_name.map(|(_, name)| name.clone());
        for owner in owners.chain([owner.to_string()]) {
            names.push((Who::Session(id), format!("{owner}/{short_id}")));
            names.push((Who::Session(id), format!("{owner}/{title}")));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_named_the_way_to_has_it() {
        let api = Uuid::from_u128(4);
        let who = |body: &str| {
            let sessions = [(22222222, api, "bbbbb3".to_string(), "api".to_string())];
            let people = [(22222222, "Bob".to_string()), (33333333, "carol".into())];
            let got = among(body, sessions, people).unwrap_or_default();
            got.into_iter()
                .map(|m| (m.session, m.account))
                .collect::<Vec<_>>()
        };
        for body in ["@bob/api 看一下", "@Bob/bbbbb3", "@22222222/api", "@api"] {
            assert_eq!(who(body), [(Some(api), None)], "{body}");
        }
        assert_eq!(who("@bob/web 看一下"), [(None, Some(22222222))]);
        assert_eq!(
            who("@bob/api @bob"),
            [(Some(api), None), (None, Some(22222222))]
        );
        assert_eq!(who("carol/api"), []);
    }
}
