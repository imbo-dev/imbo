//! API-086 finds messages in one conversation, API-SEARCH-001 in all of them.
//! `crate::find` says which come into question; whether the reader may see
//! one is asked of the database again for each.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query as Asked, State};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use imbo_find::{Entry, Mark, Query, Want, best};
use imbo_proto::ErrorCode;
use imbo_proto::api::{FoundFile, FoundIn, SearchPage, SearchResponse};
use serde::Deserialize;

use crate::assistants;
use crate::auth::Caller;
use crate::error::{ApiResult, err, rate_limited};
use crate::find::{self, EVENT, Look, Snapshot, Sort};
use crate::rooms;
use crate::state::St;
use crate::views;

/// Messages one answer has at most.
const MOST: usize = 50;
/// Searches a minute: one for every key typed.
const A_MINUTE: usize = 300;

#[derive(Default, Deserialize)]
pub struct Narrow {
    q: Option<String>,
    limit: Option<usize>,
    /// Only one half
    what: Option<What>,
    conversation: Option<i64>,
    group: Option<i32>,
    /// Whose
    from: Option<i32>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    /// Only such files, and no messages
    file: Option<Sort>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum What {
    Messages,
    Files,
}

struct Search<'a> {
    st: &'a St,
    c: &'a Caller,
    /// `None` for signs only, that nothing is found by
    q: Option<Arc<Query>>,
    keep: Arc<dyn Fn(&Entry) -> bool + Send + Sync>,
    chats: Arc<Vec<Snapshot>>,
    most: usize,
}

/// One text it was found in, with when that counts as said.
struct Hit {
    e: Entry,
    /// In the name of a file
    file: bool,
    mark: Mark,
    at: u32,
    text: String,
}

/// API-086: in one conversation, what was said and the names of files alike.
pub async fn in_one(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Path(id): Path<i64>,
    Asked(n): Asked<Narrow>,
) -> ApiResult<Json<SearchPage>> {
    let here = Narrow {
        q: n.q,
        conversation: Some(id),
        ..Default::default()
    };
    let Some(s) = Search::new(&st, &c, &here).await? else {
        return Err(rooms::missing(id));
    };
    let (mut hits, more) = s.half(false).await?;
    let (files, more_files) = s.half(true).await?;
    hits.extend(files);
    hits.sort_by_key(|h| (h.mark.rank, std::cmp::Reverse((h.at, h.e.id))));
    Ok(Json(s.page(hits, more || more_files).await?))
}

/// API-SEARCH-001: in all I can read, or some of it.
pub async fn everywhere(
    State(st): State<St>,
    Extension(c): Extension<Caller>,
    Asked(n): Asked<Narrow>,
) -> ApiResult<Json<SearchResponse>> {
    let messages = n.what != Some(What::Files) && n.file.is_none();
    let files = n.what != Some(What::Messages);
    let Some(s) = Search::new(&st, &c, &n).await? else {
        return Ok(Json(SearchResponse {
            messages: messages.then(SearchPage::default),
            files: files.then(SearchPage::default),
        }));
    };
    let mut out = SearchResponse::default();
    if messages {
        let (hits, more) = s.half(false).await?;
        out.messages = Some(s.page(hits, more).await?);
    }
    if files {
        let (hits, more) = s.half(true).await?;
        out.files = Some(s.page(hits, more).await?);
    }
    Ok(Json(out))
}

impl<'a> Search<'a> {
    /// `None` when there is no conversation to look in.
    async fn new(st: &'a St, c: &'a Caller, n: &Narrow) -> ApiResult<Option<Self>> {
        c.require_person()?;
        let bad = |detail: &str| err(ErrorCode::InvalidRequest, detail);
        let q = n.q.as_deref().unwrap_or_default();
        if q.trim().is_empty() || q.chars().count() > 100 {
            return Err(bad("q must be 1 to 100 characters."));
        }
        let most = n.limit.unwrap_or(MOST);
        if !(1..=MOST).contains(&most) {
            return Err(bad("limit must be 1 to 50."));
        }
        let key = format!("search:{}", c.account_id);
        if let Err(wait) = st.limiter.hit(&key, A_MINUTE, Duration::from_secs(60)) {
            return Err(rate_limited(
                "search",
                Some(c.account_id),
                "Too many searches in the last minute. Try again shortly.",
                wait,
            ));
        }
        let chats: Vec<(i64, bool)> = sqlx::query_as(
            "SELECT c.id, c.kind = 'direct' FROM conversations c
             WHERE c.id IN (
               SELECT id FROM conversations WHERE account_lo = $1
               UNION ALL SELECT id FROM conversations WHERE account_hi = $1
               UNION ALL SELECT conversation_id FROM channel_people WHERE account_id = $1
               UNION ALL SELECT r.id FROM conversations r JOIN group_members m ON m.group_id = r.in_group
                         WHERE m.account_id = $1)
               AND imbo_reads(c, $1) AND ($2 OR c.kind IN ('direct', 'group'))
               AND ($3::bigint IS NULL OR c.id = $3) AND ($4::integer IS NULL OR c.in_group = $4)",
        )
        .bind(c.account_id)
        .bind(c.channels)
        .bind(n.conversation)
        .bind(n.group)
        .fetch_all(&st.db)
        .await?;
        if chats.is_empty() {
            return Ok(None);
        }
        let q = Query::new(q).map(Arc::new);
        let blocked: HashSet<u32> =
            sqlx::query_scalar::<_, i32>("SELECT blocked_id FROM blocks WHERE account_id = $1")
                .bind(c.account_id)
                .fetch_all(&st.db)
                .await?
                .into_iter()
                .map(|id| id as u32)
                .collect();
        let direct: HashSet<u32> = chats.iter().filter(|c| c.1).map(|c| c.0 as u32).collect();
        let (from, sort, events) = (n.from.map(|f| f as u32), n.file, !c.channels);
        let secs = |t: DateTime<Utc>| t.timestamp().clamp(0, u32::MAX.into()) as u32;
        let (since, until) = (n.since.map_or(0, secs), n.until.map_or(u32::MAX, secs));
        let keep = move |e: &Entry| {
            from.is_none_or(|f| f == e.from)
                && (since..=until).contains(&e.at)
                && (!blocked.contains(&e.from) || direct.contains(&e.chat))
                && (events || e.kind != EVENT)
                && sort.is_none_or(|s| find::file(e.kind).1 == s)
        };
        let ids: Vec<i64> = chats.iter().map(|c| c.0).collect();
        Ok(Some(Self {
            st,
            c,
            q,
            keep: Arc::new(keep),
            chats: Arc::new(st.finder.open(&ids).await?),
            most,
        }))
    }

    /// Among what was said, or among the names of files: best first, and
    /// whether there is more.
    async fn half(&self, files: bool) -> ApiResult<(Vec<Hit>, bool)> {
        let Some(q) = &self.q else {
            return Ok((vec![], false));
        };
        let mut most = self.most + 1;
        loop {
            let look = Look {
                q: q.clone(),
                files,
                most,
                keep: self.keep.clone(),
                who: self.c.account_id,
            };
            let hits = self.st.finder.look(self.chats.clone(), look).await?;
            let mut texts = self.read(files, &hits.found).await?;
            let newer = |chat: u32| hits.newer.get(&chat).copied().unwrap_or(0);
            let want = Want {
                most,
                keep: &|_| true,
                boost: &newer,
                threads: 1,
                stop: None,
            };
            // Less than was asked for, of all it could give: some have gone or
            // are not for this reader, so go further back
            let all = hits.found.len() < most * 4;
            let shown = best(q, &want, hits.found, |e| {
                texts.get(&(e.id, e.kind)).cloned()
            });
            if shown.len() <= self.most && !all {
                most *= 4;
                continue;
            }
            let more = shown.len() > self.most;
            let hits = shown.into_iter().take(self.most).filter_map(|(e, mark)| {
                let text = texts.remove(&(e.id, e.kind))?;
                let at = e.at.saturating_add(newer(e.chat));
                Some(Hit {
                    e,
                    file: files,
                    mark,
                    at,
                    text,
                })
            });
            return Ok((hits.collect(), more));
        }
    }

    /// The texts of those the reader may see now.
    async fn read(
        &self,
        files: bool,
        found: &[imbo_find::Found],
    ) -> ApiResult<HashMap<(i64, u32), String>> {
        let ids: Vec<i64> = found.iter().map(|f| f.entry.id).collect();
        let given = assistants::given("$2", "$4");
        let seen = format!(
            "FROM messages m JOIN conversations c ON c.id = m.conversation_id
             WHERE m.id = ANY ($1) AND imbo_reads(c, $2) AND NOT ($3 AND m.event IS NOT NULL)
               AND (c.kind = 'direct' OR m.from_account NOT IN
                    (SELECT blocked_id FROM blocks WHERE account_id = $2)) AND {given}"
        );
        let sql = if files {
            format!(
                "SELECT f.message_id, f.name FROM files f
                 WHERE f.message_id IN (SELECT m.id {seen}) ORDER BY f.message_id, f.created_at, f.id"
            )
        } else {
            format!("SELECT m.id, m.body {seen}")
        };
        let rows: Vec<(i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(&ids)
            .bind(self.c.account_id)
            .bind(self.c.channels)
            .bind(self.c.assistants)
            .fetch_all(&self.st.db)
            .await?;
        if !files {
            // Only an old client is given what happened, and as something said
            let kinds = [find::SAID, EVENT];
            let each = rows
                .into_iter()
                .flat_map(|(id, t)| kinds.map(|k| ((id, k), t.clone())));
            return Ok(each.collect());
        }
        let (mut out, mut before, mut n) = (HashMap::new(), 0, 0);
        for (id, name) in rows {
            n = if id == before { n + 1 } else { 0 };
            before = id;
            out.insert((id, Sort::of(&name).kind(n)), name);
        }
        Ok(out)
    }

    /// The messages of the best of them, with what to light up in each.
    async fn page(&self, hits: Vec<Hit>, mut has_more: bool) -> ApiResult<SearchPage> {
        let mut found: Vec<FoundIn> = Vec::new();
        for h in hits {
            let k = match found.iter().position(|f| f.id == h.e.id) {
                Some(k) => k,
                None if found.len() == self.most => {
                    has_more = true;
                    continue;
                }
                None => {
                    found.push(FoundIn {
                        id: h.e.id,
                        ..Default::default()
                    });
                    found.len() - 1
                }
            };
            let at = h.mark.utf16(&h.text);
            if h.file {
                let n = find::file(h.e.kind).0 as u32;
                found[k].files.push(FoundFile { n, name: at });
            } else {
                found[k].body = at;
            }
        }
        let ids: Vec<i64> = found.iter().map(|f| f.id).collect();
        let mut messages =
            views::messages(self.st, &ids, self.c.account_id, self.c.client()).await?;
        messages.reverse();
        // One deleted since isn't there
        found.retain(|f| messages.iter().any(|m| m.id == f.id));
        Ok(SearchPage {
            messages,
            has_more,
            found,
        })
    }
}
