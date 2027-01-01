//! Phone notifications through Expo's push service (ADR-034, FLOW-APP-PUSH).
//! Whether one goes out, and how loud, is up to [`crate::quiet`].

use serde_json::{Value, json};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::Config;
use crate::jobs::with_session;
use crate::quiet::{self, Kind, Thing};
use crate::rooms::{self, COUNT, PICK, WAITING};
use crate::routes::contacts::HANDLES_JOIN;
use crate::state::St;

const EXPO_PUSH_URL: &str = "https://exp.host/--/api/v2/push/send";
const PREVIEW_CHARS: usize = 100;

/// Notify the recipients' phones about these new messages, in the background.
pub fn messages(st: &St, ids: Vec<i64>) {
    if ids.is_empty() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        for id in ids {
            if let Err(e) = message(&st, id, None).await {
                warn!(error = %e, message_id = id, "push");
            }
        }
    });
}

/// What they missed at a computer they have left, if it still matters.
pub async fn missed(st: &St, account: i32, thing: Thing) -> Result<(), sqlx::Error> {
    match thing {
        Thing::Message(id) => message(st, id, Some(account)).await,
        Thing::Request(id) => asked_in(st, id, Some(account)).await,
        Thing::Ask(id) => ask(st, id).await,
        Thing::Job(id, channels) => job(st, id, channels).await,
    }
}

/// One of a person's phones.
#[derive(sqlx::FromRow)]
struct Phone {
    /// Its App sign-in.
    id: Uuid,
    push_token: String,
    /// The App's language.
    locale: Option<String>,
    /// It is night there, and theirs are quiet.
    night: bool,
    /// Its App knows channels. One that doesn't never takes a number off its
    /// icon again.
    channels: bool,
    /// It knows assistants.
    assistants: bool,
}

/// Phones that get the same.
struct Alike {
    locale: Option<String>,
    /// As in [`Note`].
    quiet: bool,
    /// With the number on the App's icon.
    badge: bool,
    /// Which counts assistants.
    assistants: bool,
    phones: Vec<(Uuid, String)>,
}

#[derive(sqlx::FromRow)]
struct Recipient {
    account_id: i32,
    from_account: i32,
    from_name: String,
    from_avatar: Option<Uuid>,
    body: String,
    /// How many messages it forwards.
    forwarded: i64,
    conversation_id: i64,
    message_id: i64,
    kind: String,
    /// What the channel, topic or huddle is called.
    room: Option<String>,
    session: Option<Uuid>,
    assistant: bool,
    session_short: Option<String>,
    session_title: Option<String>,
    computer: Option<String>,
    /// Which bot said it, when several share the assistant's connection.
    bot: Option<String>,
    group_id: Option<i32>,
    group_name: Option<String>,
    group_avatar: Option<Uuid>,
    /// A group message whose `@` named this person (RULE-015).
    mention: bool,
    /// How much of the conversation rings for them: `all` or `mentions`.
    level: String,
    /// Nobody said it: only an App from before events rings.
    event: bool,
}

#[derive(Debug, PartialEq)]
struct Note {
    title: String,
    body: String,
    data: Value,
    /// Into the list without a sound or lighting the screen.
    quiet: bool,
    /// The number on the App's icon.
    badge: Option<i64>,
}

impl Note {
    fn new(title: String, body: String, data: Value) -> Self {
        Self {
            title,
            body,
            data,
            quiet: false,
            badge: None,
        }
    }
}

impl Recipient {
    fn kind(&self) -> Kind {
        match self.kind.as_str() {
            "direct" if self.from_account == self.account_id => Kind::Reply,
            "direct" => Kind::Direct,
            _ if self.level == "mentions" => Kind::Mention,
            _ => Kind::Room,
        }
    }
}

/// `missed`: only to this one, if they haven't read it since.
async fn message(st: &St, id: i64, missed: Option<i32>) -> Result<(), sqlx::Error> {
    // What lands in a terminal inbox, and what is said in a channel, a topic
    // or a huddle for everyone in it (ADR-046), minus what the person sent
    // themselves from a terminal, the web or the App and what someone they
    // block sent. How much of it rings is up to the person: for each
    // conversation, and for a whole group over that (ADR-057, API-085).
    let recipients: Vec<Recipient> = sqlx::query_as(
        "SELECT r.account_id, m.from_account, coalesce(pr.name, fa.name) AS from_name,
                CASE WHEN pr.id IS NULL THEN fa.avatar_id ELSE pr.avatar_id END AS from_avatar, m.body, m.conversation_id, m.id AS message_id, cv.kind,
                (SELECT count(*) FROM forward_items i WHERE i.forward_id = m.forward_id) AS forwarded,
                nullif(coalesce(cv.name, cv.title), '') AS room,
                m.from_agent_id AS session, coalesce(imbo_assistant(ag.tool), false) AS assistant, ag.short_id AS session_short,
                coalesce(ag.custom_title, ag.title) AS session_title, dv.name AS computer,
                (SELECT m.from_bot FROM assistants x WHERE x.id = ag.id AND cardinality(x.bots) > 1) AS bot,
                g.id AS group_id, g.name AS group_name, g.avatar_id AS group_avatar, n.mention, n.level,
                m.event IS NOT NULL AS event
         FROM messages m
         JOIN conversations cv ON cv.id = m.conversation_id
         CROSS JOIN LATERAL (
           SELECT d.account_id FROM deliveries d JOIN agents t ON t.id = d.agent_id AND t.tool = 'terminal'
           WHERE cv.kind = 'direct' AND d.message_id = m.id
           UNION ALL
           SELECT gm.account_id FROM group_members gm
           WHERE cv.kind IN ('group', 'channel') AND gm.group_id = cv.in_group
             AND (NOT cv.limited OR gm.role IN ('owner', 'admin')
                  OR EXISTS (SELECT 1 FROM channel_viewers v
                             WHERE v.conversation_id = cv.id AND v.account_id = gm.account_id))
           UNION ALL
           SELECT p.account_id FROM channel_people p
           WHERE cv.kind IN ('topic', 'temp') AND p.conversation_id = cv.id) r
         JOIN accounts fa ON fa.id = m.from_account
         LEFT JOIN chat_groups g ON g.id = cv.in_group
         LEFT JOIN agents ag ON ag.id = m.from_agent_id
         LEFT JOIN programs pr ON pr.id = m.from_program
         LEFT JOIN devices dv ON dv.id = ag.device_id
         LEFT JOIN conversation_prefs cp ON cp.account_id = r.account_id AND cp.conversation_id = cv.id
         LEFT JOIN group_prefs gp ON gp.account_id = r.account_id AND gp.group_id = cv.in_group
         CROSS JOIN LATERAL (
           SELECT imbo_notify_level(cv.kind, cp.notify, coalesce(cp.muted, false)) AS level,
                  EXISTS (SELECT 1 FROM message_mentions mm
                          WHERE mm.message_id = m.id AND mm.account_id = r.account_id AND mm.agent_id IS NULL) AS mention) n
         WHERE m.id = $1
           AND NOT (m.from_account = r.account_id AND m.from_agent_id IS NULL AND m.from_program IS NULL)
           AND (cv.kind = 'direct' OR NOT EXISTS (
                SELECT 1 FROM blocks b WHERE b.account_id = r.account_id AND b.blocked_id = m.from_account))
           AND NOT coalesce(gp.muted, false)
           AND (n.level = 'all' OR (n.level = 'mentions' AND n.mention))
           AND ($2::integer IS NULL OR (
                r.account_id = $2 AND coalesce(cp.read_up_to, 0) < m.id AND NOT EXISTS (
                  SELECT 1 FROM deliveries d JOIN agents t ON t.id = d.agent_id AND t.tool = 'terminal'
                  WHERE d.message_id = m.id AND t.account_id = $2 AND d.state NOT IN ('pending', 'pushed'))))",
    )
    .bind(id)
    .bind(missed)
    .fetch_all(&st.db)
    .await?;
    if recipients.is_empty() {
        return Ok(());
    }
    let files: Vec<String> =
        sqlx::query_scalar("SELECT name FROM files WHERE message_id = $1 ORDER BY created_at, id")
            .bind(id)
            .fetch_all(&st.db)
            .await?;
    for r in recipients {
        // An App from before channels knows only these two.
        let which = match r.kind.as_str() {
            _ if r.event => Some(false),
            "direct" | "group" => None,
            _ => Some(true),
        };
        let mut phones = phones(st, r.account_id, which).await?;
        phones.retain(|p| p.assistants || !r.assistant);
        // Only a mention or a forward adds words of our own, in each App's
        // language.
        if !r.mention && r.forwarded == 0 {
            phones.iter_mut().for_each(|p| p.locale = None);
        }
        let write = |locale: Option<&str>| note(&st.cfg, &r, &files, locale);
        let to = (r.account_id, phones);
        tell(st, to, r.kind(), Thing::Message(id), write).await?;
    }
    Ok(())
}

/// Tells these phones of theirs, unless they turned the kind off or are at
/// a computer.
async fn tell(
    st: &St,
    (account, phones): (i32, Vec<Phone>),
    kind: Kind,
    thing: Thing,
    write: impl Fn(Option<&str>) -> Note,
) -> Result<(), sqlx::Error> {
    if phones.is_empty() || !quiet::passes(st, account, kind, thing).await? {
        return Ok(());
    }
    let message = match thing {
        Thing::Message(id) => Some(id),
        _ => None,
    };
    ring(st, message, (account, phones), kind, write).await
}

async fn ring(
    st: &St,
    message: Option<i64>,
    (account, phones): (i32, Vec<Phone>),
    kind: Kind,
    write: impl Fn(Option<&str>) -> Note,
) -> Result<(), sqlx::Error> {
    let phones = alike(phones, kind);
    let mut badges = [None; 2];
    for a in &phones {
        let n = &mut badges[a.assistants as usize];
        if a.badge && n.is_none() {
            *n = Some(badge(st, account, a.assistants).await?);
        }
    }
    for a in phones {
        let mut n = write(a.locale.as_deref());
        let badge = badges[a.assistants as usize];
        (n.quiet, n.badge) = (a.quiet, badge.filter(|_| a.badge));
        send(st, message, account, &a.phones, &n).await?;
    }
    Ok(())
}

fn alike(phones: Vec<Phone>, kind: Kind) -> Vec<Alike> {
    let mut out: Vec<Alike> = vec![];
    for p in phones {
        let quiet = p.night && kind != Kind::Ask;
        let same = |a: &&mut Alike| {
            (&a.locale, a.quiet, a.badge, a.assistants)
                == (&p.locale, quiet, p.channels, p.assistants)
        };
        match out.iter_mut().find(same) {
            Some(a) => a.phones.push((p.id, p.push_token)),
            None => out.push(Alike {
                locale: p.locale,
                quiet,
                badge: p.channels,
                assistants: p.assistants,
                phones: vec![(p.id, p.push_token)],
            }),
        }
    }
    out
}

/// The number on the App's icon, counted as the clients do: sessions that
/// want them, what is unread in their direct conversations and huddles, and
/// in their groups what each channel is set to, jobs that wait, but for those
/// whose session counts for the same, and requests waiting for an answer
/// (API-012), muted groups' among them.
async fn badge(st: &St, me: i32, assistants: bool) -> Result<i64, sqlx::Error> {
    let with_session = with_session("$3");
    let sql = format!(
        "WITH c AS MATERIALIZED (
           {PICK} WHERE c.id IN (
             SELECT id FROM conversations WHERE account_lo = $1 AND account_hi <> $1
             UNION ALL SELECT id FROM conversations WHERE account_hi = $1 AND account_lo <> $1
             UNION ALL SELECT p.conversation_id FROM channel_people p WHERE p.account_id = $1 AND p.group_id IS NULL
             UNION ALL SELECT g.id FROM group_members gm JOIN conversations g ON g.in_group = gm.group_id
               LEFT JOIN conversations up ON up.id = g.channel_id
               LEFT JOIN group_prefs gp ON gp.group_id = gm.group_id AND gp.account_id = $1
               WHERE gm.account_id = $1 AND g.archived_at IS NULL AND g.closed_at IS NULL
                 AND up.archived_at IS NULL AND NOT coalesce(gp.muted, false)
                 AND (NOT g.limited OR imbo_reads(g, $1)))
             AND (c.last_id > coalesce(cp.read_up_to, 0) OR c.kind IN ('direct', 'group'))
         ), waiting AS ({WAITING}), wants AS (
           SELECT m.from_agent_id AS id FROM deliveries d JOIN messages m ON m.id = d.message_id
           WHERE d.agent_id = ANY (ARRAY(SELECT id FROM agents WHERE account_id = $1 AND tool = 'terminal'))
             AND d.state IN ('pending', 'pushed') AND m.from_account = $1
           UNION SELECT q.agent_id FROM asks q JOIN devices d ON d.id = q.device_id
           WHERE q.account_id = $1 AND q.answered_at IS NULL AND q.ended_at IS NULL AND d.revoked_at IS NULL
           UNION SELECT unnest($3::uuid[]))
         SELECT (coalesce((SELECT sum(CASE WHEN c.level = 'none' THEN 0
                                           WHEN c.level = 'mentions' AND c.kind IN ('group', 'channel') THEN n.at
                                           ELSE n.unread END)
                           FROM c
                           LEFT JOIN waiting w ON w.id = c.id
                           LEFT JOIN channel_people p ON p.conversation_id = c.id AND p.account_id = $1
                           CROSS JOIN LATERAL ({COUNT}) n), 0)
                 + (SELECT count(*) FROM agents a JOIN wants w ON w.id = a.id
                    WHERE a.account_id = $1 AND a.tool <> 'terminal'
                      AND (a.online OR a.last_online_at > now() - interval '7 days'
                           OR ($4 AND EXISTS (SELECT 1 FROM assistants x WHERE x.id = a.id
                                 AND (x.gone IS DISTINCT FROM 'person' OR x.gone_at > now() - interval '7 days'
                                      OR x.asked_at > x.gone_at)))))
                 + (SELECT count(*) FROM jobs j JOIN programs p ON p.id = j.program_id
                    WHERE p.account_id = $1 AND j.state = 'waiting' AND NOT {with_session})
                 + (SELECT count(*) FROM requests r WHERE r.status = 'pending'
                    AND (r.to_account = $1 OR (r.kind = 'join' AND {HANDLES_JOIN}))))::bigint"
    );
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(me)
        .bind(rooms::blocked(&st.db, me).await?)
        .bind(st.activities.stuck())
        .bind(assistants)
        .fetch_one(&st.db)
        .await
}

/// The phones an account is signed in on.
/// `channels`: only the ones whose App knows channels, or only the others.
async fn phones(st: &St, account: i32, channels: Option<bool>) -> Result<Vec<Phone>, sqlx::Error> {
    sqlx::query_as(
        "SELECT s.id, s.push_token, s.locale,
                coalesce(a.quiet_night, true)
                  AND coalesce(extract(hour FROM now() AT TIME ZONE s.tz) NOT BETWEEN 8 AND 22, false) AS night,
                coalesce(s.api >= $3, false) AS channels, coalesce(s.api >= $4, false) AS assistants
         FROM app_sessions s LEFT JOIN alerts a ON a.account_id = s.account_id
         WHERE s.account_id = $1 AND s.push_token IS NOT NULL AND s.revoked_at IS NULL AND s.expires_at > now()
           AND ($2 IS NULL OR coalesce(s.api >= $3, false) = $2)",
    )
    .bind(account)
    .bind(channels)
    .bind(imbo_proto::API_CHANNELS)
    .bind(imbo_proto::API_ASSISTANTS)
    .fetch_all(&st.db)
    .await
}

/// A job waits for its owner; what it asks is left to the App to fetch.
/// `channels` as in [`phones`]: those that know them can show cards too.
pub fn job_asks(st: &St, id: Uuid, channels: Option<bool>) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = job(&st, id, channels).await {
            warn!(error = %e, job = %id, "push");
        }
    });
}

async fn job(st: &St, id: Uuid, channels: Option<bool>) -> Result<(), sqlx::Error> {
    let news: Option<ProgramNews> = sqlx::query_as(
        "SELECT p.account_id, p.id, p.name, p.avatar_id, j.id, q.about
         FROM jobs j JOIN programs p ON p.id = j.program_id JOIN job_questions q ON q.job_id = j.id
         WHERE j.id = $1 AND j.state = 'waiting' AND q.answered_at IS NULL ORDER BY q.n DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?;
    let Some(news) = news else {
        return Ok(());
    };
    // Put off twice, it may be for all phones while what it waits for now is
    // on a card, which rings by itself on the ones that can show it.
    let on_card: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM job_questions
           WHERE job_id = $1 AND answered_at IS NULL AND ask_id IS NOT NULL)",
    )
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    let channels = channels.or(on_card.then_some(false));
    let to = (news.0, phones(st, news.0, channels).await?);
    let write = |locale: Option<&str>| program_note(&st.cfg, &news, locale);
    tell(st, to, Kind::Ask, Thing::Job(id, channels), write).await
}

/// A program was set to work without asking first, at a computer. Whoever
/// did it may sit there still, so the phones ring whatever they are set to.
pub fn program_raised(st: &St, program: Uuid) {
    let st = st.clone();
    tokio::spawn(async move {
        let sent = async {
            let news: ProgramNews = sqlx::query_as(
                "SELECT account_id, id, name, avatar_id, NULL::uuid, 'raised' FROM programs WHERE id = $1",
            )
            .bind(program)
            .fetch_one(&st.db)
            .await?;
            let to = (news.0, phones(&st, news.0, None).await?);
            let write = |locale: Option<&str>| program_note(&st.cfg, &news, locale);
            ring(&st, None, to, Kind::Ask, write).await
        };
        if let Err(e) = sent.await {
            warn!(error = %e, %program, "push");
        }
    });
}

type ProgramNews = (i32, Uuid, String, Option<Uuid>, Option<Uuid>, String);

fn program_note(cfg: &Config, news: &ProgramNews, locale: Option<&str>) -> Note {
    let (_, program, name, avatar, job, what) = news;
    let (zh, en) = match what.as_str() {
        "send_out" => (
            "想往外发文件或数据，等你点头。",
            "Wants to send files or data out. Waiting for your OK.",
        ),
        "delete" => (
            "想删东西，等你点头。",
            "Wants to delete something. Waiting for your OK.",
        ),
        "spend" => (
            "想花钱，等你点头。",
            "Wants to spend money. Waiting for your OK.",
        ),
        "production" => (
            "想动线上环境，等你点头。",
            "Wants to change production. Waiting for your OK.",
        ),
        "computer" => (
            "卡在电脑上了，要你去电脑前处理。",
            "Needs you at the computer.",
        ),
        "raised" => (
            "现在做事不再先问你。这是在电脑上改的，不是你改的就马上调回去。",
            "No longer asks you first. This was set on a computer; if it wasn't you, set it back now.",
        ),
        _ => ("有个问题等你回答。", "Has a question for you."),
    };
    let mut data = json!({ "program_id": program });
    if let Some(job) = job {
        data["job_id"] = json!(job);
    }
    if let Some(url) = crate::avatar::url_of(cfg, *avatar) {
        data["avatar_url"] = json!(url);
    }
    let body = if locale == Some("zh-Hans") { zh } else { en };
    Note::new(name.clone(), body.into(), data)
}

/// A session waits for its owner's yes or no; what it wants to do is left
/// to the App to fetch. Apps from before channels have nowhere to show it.
pub fn session_asks(st: &St, id: Uuid) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = ask(&st, id).await {
            warn!(error = %e, ask = %id, "push");
        }
    });
}

async fn ask(st: &St, id: Uuid) -> Result<(), sqlx::Error> {
    let news: Option<AskNews> = sqlx::query_as(
        "SELECT q.account_id, q.agent_id, coalesce(a.custom_title, a.title), d.name, q.id, q.about
         FROM asks q JOIN agents a ON a.id = q.agent_id JOIN devices d ON d.id = q.device_id
         WHERE q.id = $1 AND q.answered_at IS NULL AND q.ended_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?;
    let Some(news) = news else {
        // Nobody heard of it after all: what the card was about may go on
        // waiting without it, or the card come back.
        sqlx::query(
            "UPDATE asks SET rung = false WHERE id = $1 AND ended_at IS NOT NULL AND answered_at IS NULL",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
        return Ok(());
    };
    let to = (news.0, phones(st, news.0, Some(true)).await?);
    let write = |locale: Option<&str>| ask_note(&news, locale);
    tell(st, to, Kind::Ask, Thing::Ask(id), write).await
}

type AskNews = (i32, Uuid, String, String, Uuid, String);

fn ask_note((_, agent, title, computer, ask, about): &AskNews, locale: Option<&str>) -> Note {
    let (zh, en) = match about.as_str() {
        "command" => (
            "想跑一条命令，等你点头。",
            "Wants to run a command. Waiting for your OK.",
        ),
        "edit" => (
            "想改文件，等你点头。",
            "Wants to change files. Waiting for your OK.",
        ),
        _ => ("停下来等你点头。", "Waiting for your OK."),
    };
    let body = if locale == Some("zh-Hans") { zh } else { en };
    let data = json!({ "agent_id": agent, "ask_id": ask });
    Note::new(format!("{title} · {computer}"), body.into(), data)
}

/// Someone wants them as a contact or in a group, or asks to join one they
/// run. Apps from before channels have nowhere to show it.
pub fn request(st: &St, id: i64) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = asked_in(&st, id, None).await {
            warn!(error = %e, request = id, "push");
        }
    });
}

#[derive(sqlx::FromRow)]
struct RequestNews {
    account_id: i32,
    id: i64,
    kind: String,
    note: Option<String>,
    from_account: i32,
    from_name: String,
    from_avatar: Option<Uuid>,
    group_id: Option<i32>,
    group_name: Option<String>,
}

async fn asked_in(st: &St, id: i64, missed: Option<i32>) -> Result<(), sqlx::Error> {
    let news: Vec<RequestNews> = sqlx::query_as(
        "SELECT t.account_id, r.id, r.kind, r.note, a.id AS from_account, a.name AS from_name,
                a.avatar_id AS from_avatar, g.id AS group_id, g.name AS group_name
         FROM requests r JOIN accounts a ON a.id = r.from_account LEFT JOIN chat_groups g ON g.id = r.group_id
         CROSS JOIN LATERAL (
           SELECT r.to_account AS account_id WHERE r.kind <> 'join'
           UNION ALL SELECT m.account_id FROM group_members m
           WHERE r.kind = 'join' AND m.group_id = r.group_id AND m.role IN ('owner', 'admin')
             AND NOT EXISTS (SELECT 1 FROM blocks b WHERE b.account_id = m.account_id AND b.blocked_id = r.from_account)) t
         WHERE r.id = $1 AND r.status = 'pending' AND ($2::integer IS NULL OR t.account_id = $2)",
    )
    .bind(id)
    .bind(missed)
    .fetch_all(&st.db)
    .await?;
    for r in news {
        let to = (r.account_id, phones(st, r.account_id, Some(true)).await?);
        let write = |locale: Option<&str>| request_note(&st.cfg, &r, locale);
        tell(st, to, Kind::Request, Thing::Request(id), write).await?;
    }
    Ok(())
}

fn request_note(cfg: &Config, r: &RequestNews, locale: Option<&str>) -> Note {
    let zh = locale == Some("zh-Hans");
    let group = r.group_name.as_deref().unwrap_or_default();
    let (what, says) = match (r.kind.as_str(), zh) {
        ("group", true) => ("invite", format!("请你进「{group}」")),
        ("group", false) => ("invite", format!("Invites you to {group}")),
        ("join", true) => ("join", format!("想进「{group}」")),
        ("join", false) => ("join", format!("Wants to join {group}")),
        (_, true) => ("contact", "想加你为联系人".into()),
        (_, false) => ("contact", "Wants to add you".into()),
    };
    let note = r.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let body = match (note, zh) {
        (Some(n), true) => format!("{says}：{n}"),
        (Some(n), false) => format!("{says}: {n}"),
        (None, _) => says,
    };
    let mut data = json!({
        "request": what, "request_id": r.id,
        "sender": who(cfg, r.from_account.into(), &r.from_name, r.from_avatar),
    });
    if let Some(id) = r.group_id {
        data["group_id"] = json!(id);
    }
    Note::new(
        r.from_name.clone(),
        body.chars().take(PREVIEW_CHARS).collect(),
        data,
    )
}

/// The sender, or the group, as the App shows it beside the notification (ADR-064).
fn who(cfg: &Config, id: i64, name: &str, avatar: Option<Uuid>) -> Value {
    let mut v = json!({ "id": id, "name": name });
    if let Some(url) = crate::avatar::url_of(cfg, avatar) {
        v["avatar_url"] = json!(url);
    }
    v
}

/// `locale` is the App's language (API-050), for a mention's words. `data`
/// carries where a reply typed on the notification goes (ADR-064).
fn note(cfg: &Config, r: &Recipient, files: &[String], locale: Option<&str>) -> Note {
    let mut body = if r.body.trim().is_empty() {
        files.join(", ")
    } else {
        r.body.chars().take(PREVIEW_CHARS).collect()
    };
    if r.forwarded > 0 {
        let n = r.forwarded;
        let what = match locale {
            Some("zh-Hans") => format!("[转发] {n} 条聊天记录"),
            _ if n == 1 => "[Forwarded] 1 message".into(),
            _ => format!("[Forwarded] {n} messages"),
        };
        body = format!("{body} {what}").trim_start().into();
    }
    let mut data = json!({
        "conversation_id": r.conversation_id,
        "message_id": r.message_id,
        "kind": crate::views::kind_for(&r.kind, true),
        "sender": who(cfg, r.from_account.into(), &r.from_name, r.from_avatar),
    });
    // What is said among several is titled by where, the sender up front.
    if r.kind != "direct" {
        let from = match &r.session_title {
            Some(t) => format!("{} · {t}", r.from_name),
            None => r.from_name.clone(),
        };
        let body = match (r.mention, locale) {
            (false, _) => format!("{from}: {body}"),
            (true, Some("zh-Hans")) => format!("{from} @了你：{body}"),
            (true, _) => format!("{from} mentioned you: {body}"),
        };
        data["to"] = json!(match r.group_id {
            Some(id) if r.kind == "group" => format!("#{id}"),
            _ => format!("c{}", r.conversation_id),
        });
        if let (Some(id), Some(name)) = (r.group_id, &r.group_name) {
            data["group"] = who(cfg, id.into(), name, r.group_avatar);
        }
        let room = r.room.as_ref().filter(|_| r.kind != "group");
        let title = match (&r.group_name, room) {
            (Some(group), Some(room)) => format!("{group} · {room}"),
            (Some(name), None) | (None, Some(name)) => name.clone(),
            (None, None) => r.from_name.clone(),
        };
        return Note::new(title, body, data);
    }
    // A reply from one of the person's own sessions is titled by the session.
    let own_session = r.from_account == r.account_id;
    let title = match (&r.session_title, &r.computer) {
        (Some(t), Some(c)) if own_session => format!("{t} · {c}"),
        (Some(t), None) if own_session => t.clone(),
        _ => r.from_name.clone(),
    };
    match (own_session, r.session, &r.session_short) {
        // A reply goes back to the session itself (API-043).
        (true, Some(s), _) => data["agent_id"] = json!(s),
        (false, Some(_), Some(short)) => data["to"] = json!(format!("{}/{short}", r.from_account)),
        _ => data["to"] = json!(r.from_account.to_string()),
    }
    let body = match &r.bot {
        Some(bot) => format!("{bot}: {body}"),
        None => body,
    };
    Note::new(title, body, data)
}

/// The notification as Expo gets it, less the phone: a reply action on it, the
/// sender's picture beside it, a chat's notifications stacked together
/// (ADR-064). A program's have no reply action and stack by program, and
/// what a session asks by session.
///
/// An iPhone is quiet by the level, an Android phone by the channel. One
/// that doesn't have the channel shows nothing, so it goes only to Apps that
/// said where they are, which make it first (FLOW-QUIET).
fn expo(n: &Note) -> Value {
    let text = |k: &str| n.data[k].as_str().map(String::from);
    let (category, thread) = match (text("program_id"), text("ask_id")) {
        (Some(p), _) => ("program", p),
        (_, Some(_)) => ("ask", text("agent_id").unwrap_or_default()),
        _ if text("request").is_some() => ("request", "request".into()),
        _ => ("message", n.data["conversation_id"].to_string()),
    };
    let mut v = json!({
        "title": n.title, "body": n.body, "data": n.data,
        "categoryId": category, "mutableContent": true, "threadId": thread,
    });
    if n.quiet {
        v["interruptionLevel"] = json!("passive");
        v["channelId"] = json!("quiet");
    } else {
        v["sound"] = json!("default");
    }
    if let Some(badge) = n.badge {
        v["badge"] = json!(badge);
    }
    v
}

async fn send(
    st: &St,
    message: Option<i64>,
    account: i32,
    phones: &[(Uuid, String)],
    n: &Note,
) -> Result<(), sqlx::Error> {
    if st.cfg.push_log_only {
        let sessions: Vec<String> = phones.iter().map(|(id, _)| id.to_string()).collect();
        info!(
            event = "push_logged",
            message_id = message,
            account_id = account,
            sessions = sessions.join(","),
            title = ?n.title,
            body = ?n.body,
            data = %n.data,
            expo = %expo(n),
            "push (log only)"
        );
        return Ok(());
    }
    let batch: Vec<Value> = phones
        .iter()
        .map(|(_, to)| {
            let mut m = expo(n);
            m["to"] = json!(to);
            m
        })
        .collect();
    let mut req = st.http.post(EXPO_PUSH_URL).json(&batch);
    if let Some(t) = &st.cfg.expo_access_token {
        req = req.bearer_auth(t);
    }
    // One try, 10 seconds; the message is in the App either way (ADR-034).
    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(error = %e, message_id = message, "push: Expo unreachable");
            return Ok(());
        }
    };
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        warn!(%status, message_id = message, "push: Expo refused");
        return Ok(());
    }
    let tokens: Vec<&str> = phones.iter().map(|(_, t)| t.as_str()).collect();
    let failed = v["data"]
        .as_array()
        .map_or(0, |t| t.iter().filter(|t| t["status"] == "error").count());
    let gone = unregistered(&v, &tokens);
    if !gone.is_empty() {
        sqlx::query("UPDATE app_sessions SET push_token = NULL WHERE push_token = ANY($1)")
            .bind(&gone)
            .execute(&st.db)
            .await?;
    }
    info!(
        event = "push_sent",
        message_id = message,
        account_id = account,
        tokens = phones.len(),
        failed,
        "push"
    );
    Ok(())
}

/// Tokens Expo answered `DeviceNotRegistered` for; tickets come back in
/// the order the messages were sent.
fn unregistered(v: &Value, tokens: &[&str]) -> Vec<String> {
    let Some(tickets) = v["data"].as_array() else {
        return vec![];
    };
    tickets
        .iter()
        .zip(tokens)
        .filter(|(t, _)| t["status"] == "error" && t["details"]["error"] == "DeviceNotRegistered")
        .map(|(_, token)| token.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipient(from_account: i32, body: &str) -> Recipient {
        Recipient {
            account_id: 1,
            from_account,
            from_name: "bob".into(),
            from_avatar: None,
            body: body.into(),
            forwarded: 0,
            conversation_id: 7,
            message_id: 70,
            kind: "direct".into(),
            room: None,
            session: Some(Uuid::nil()),
            assistant: false,
            session_short: Some("0a1b2c".into()),
            session_title: Some("checkout".into()),
            computer: Some("MacBook".into()),
            bot: None,
            group_id: None,
            group_name: None,
            group_avatar: None,
            mention: false,
            event: false,
            level: "all".into(),
        }
    }

    fn cfg() -> Config {
        Config {
            domain: Some("api.imbo.dev".into()),
            ..Config::default()
        }
    }

    fn group(mut r: Recipient) -> Recipient {
        r.kind = "group".into();
        r.group_id = Some(1234567);
        r.group_name = Some("release".into());
        r
    }

    #[test]
    fn contact_message_is_titled_by_the_sender() {
        let n = note(&cfg(), &recipient(2, "lunch?"), &[], None);
        assert_eq!(n.title, "bob");
        assert_eq!(n.body, "lunch?");
        assert_eq!(
            n.data,
            json!({ "conversation_id": 7, "message_id": 70, "kind": "direct",
                    "sender": { "id": 2, "name": "bob" }, "to": "2/0a1b2c" })
        );
        // The contact themselves, from the web, the App or a terminal: their inbox.
        let mut r = recipient(2, "lunch?");
        r.session = None;
        r.session_short = None;
        assert_eq!(note(&cfg(), &r, &[], None).data["to"], json!("2"));
    }

    #[test]
    fn sender_and_group_pictures_ride_along_unless_missing() {
        let mut r = group(recipient(2, "hi"));
        r.from_avatar = Some(Uuid::nil());
        let d = note(&cfg(), &r, &[], None).data;
        assert_eq!(
            d["sender"]["avatar_url"],
            json!(format!(
                "https://api.imbo.dev/v1/avatars/{}.jpg",
                Uuid::nil()
            ))
        );
        assert_eq!(d["group"], json!({ "id": 1234567, "name": "release" }));
    }

    #[test]
    fn own_session_reply_is_titled_by_session_and_computer() {
        let n = note(&cfg(), &recipient(1, "412 tests pass"), &[], None);
        assert_eq!(n.title, "checkout · MacBook");
        assert_eq!(n.data["agent_id"], json!(Uuid::nil()));
        assert_eq!(n.data.get("to"), None);
    }

    #[test]
    fn group_message_is_titled_by_the_group_with_the_sender_up_front() {
        let n = note(&cfg(), &group(recipient(2, "build is green")), &[], None);
        assert_eq!(n.title, "release");
        assert_eq!(n.body, "bob · checkout: build is green");
        assert_eq!(n.data["to"], json!("#1234567"));
        // The person's own session in the group, sent without a session title.
        let mut r = group(recipient(1, "done"));
        r.session_title = None;
        assert_eq!(note(&cfg(), &r, &[], None).body, "bob: done");
        assert_eq!(note(&cfg(), &r, &[], None).data["to"], json!("#1234567"));
        assert_eq!(note(&cfg(), &r, &[], None).data.get("agent_id"), None);
    }

    #[test]
    fn mention_says_so_in_the_apps_language() {
        let mut r = group(recipient(2, "@alice 看下发布单"));
        r.mention = true;
        let zh = note(&cfg(), &r, &[], Some("zh-Hans"));
        assert_eq!(zh.title, "release");
        assert_eq!(zh.body, "bob · checkout @了你：@alice 看下发布单");
        assert_eq!(
            note(&cfg(), &r, &[], Some("en")).body,
            "bob · checkout mentioned you: @alice 看下发布单"
        );
        assert_eq!(
            note(&cfg(), &r, &[], None).body,
            "bob · checkout mentioned you: @alice 看下发布单"
        );
    }

    #[test]
    fn body_is_cut_to_100_characters_or_names_the_files() {
        let long = "字".repeat(150);
        assert_eq!(
            note(&cfg(), &recipient(2, &long), &[], None)
                .body
                .chars()
                .count(),
            100
        );
        let files = ["a.png".to_string(), "b.log".to_string()];
        assert_eq!(
            note(&cfg(), &recipient(2, " "), &files, None).body,
            "a.png, b.log"
        );
    }

    #[test]
    fn expo_gets_the_reply_category_and_the_chat_as_thread() {
        let n = note(&cfg(), &recipient(2, "lunch?"), &[], None);
        let v = expo(&n);
        assert_eq!(v["categoryId"], json!("message"));
        assert_eq!(v["mutableContent"], json!(true));
        assert_eq!(v["threadId"], json!("7"));
        assert_eq!(v["data"], n.data);
    }

    #[test]
    fn a_program_says_what_it_wants_but_not_its_words() {
        let id = Uuid::nil();
        let mut news = (
            1,
            id,
            "报错监控".to_string(),
            None,
            Some(id),
            "delete".into(),
        );
        let n = program_note(&cfg(), &news, Some("zh-Hans"));
        assert_eq!(
            (n.title.as_str(), n.body.as_str()),
            ("报错监控", "想删东西，等你点头。")
        );
        assert_eq!(n.data, json!({ "program_id": id, "job_id": id }));
        let v = expo(&n);
        assert_eq!(v["categoryId"], json!("program"));
        assert_eq!(v["threadId"], json!(id));
        news.4 = None;
        news.5 = "raised".into();
        let n = program_note(&cfg(), &news, None);
        assert!(n.body.starts_with("No longer asks"), "{}", n.body);
        assert_eq!(n.data, json!({ "program_id": id }));
    }

    #[test]
    fn a_session_says_it_waits_but_not_for_what() {
        let (agent, ask) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let news = (
            1,
            agent,
            "支付重构".to_string(),
            "Studio".to_string(),
            ask,
            "command".to_string(),
        );
        let n = ask_note(&news, Some("zh-Hans"));
        assert_eq!(
            (n.title.as_str(), n.body.as_str()),
            ("支付重构 · Studio", "想跑一条命令，等你点头。")
        );
        assert_eq!(n.data, json!({ "agent_id": agent, "ask_id": ask }));
        let v = expo(&n);
        assert_eq!(v["categoryId"], json!("ask"));
        assert_eq!(v["threadId"], json!(agent));
        assert!(ask_note(&news, None).body.starts_with("Wants to run"));
    }

    #[test]
    fn a_request_says_who_wants_what_and_where_it_is_answered() {
        let mut r = RequestNews {
            account_id: 1,
            id: 5,
            kind: "contact".into(),
            note: Some("  一起做发布 ".into()),
            from_account: 2,
            from_name: "bob".into(),
            from_avatar: None,
            group_id: None,
            group_name: None,
        };
        let n = request_note(&cfg(), &r, Some("zh-Hans"));
        assert_eq!(
            (n.title.as_str(), n.body.as_str()),
            ("bob", "想加你为联系人：一起做发布")
        );
        let sender = json!({ "id": 2, "name": "bob" });
        assert_eq!(
            n.data,
            json!({ "request": "contact", "request_id": 5, "sender": sender })
        );
        let v = expo(&n);
        assert_eq!(
            (&v["categoryId"], &v["threadId"]),
            (&json!("request"), &json!("request"))
        );
        (r.kind, r.note) = ("join".into(), None);
        (r.group_id, r.group_name) = (Some(1234567), Some("release".into()));
        let n = request_note(&cfg(), &r, None);
        assert_eq!(n.body, "Wants to join release");
        assert_eq!(
            (&n.data["request"], &n.data["group_id"]),
            (&json!("join"), &json!(1234567))
        );
        r.kind = "group".into();
        let n = request_note(&cfg(), &r, None);
        assert_eq!(n.body, "Invites you to release");
        assert_eq!(n.data["request"], json!("invite"));
    }

    #[test]
    fn at_night_only_what_waits_for_a_yes_makes_a_sound() {
        let phone = |n: u128, locale: &str, night| Phone {
            id: Uuid::from_u128(n),
            push_token: n.to_string(),
            locale: Some(locale.into()),
            night,
            channels: true,
            assistants: true,
        };
        let phones = || {
            vec![
                phone(1, "en", true),
                phone(2, "en", false),
                phone(3, "en", true),
            ]
        };
        let got = alike(phones(), Kind::Direct);
        let ids = |v: &[(Uuid, String)]| v.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>();
        let (night, day) = (&got[0], &got[1]);
        assert_eq!(
            (night.quiet, ids(&night.phones)),
            (true, vec!["1".into(), "3".into()])
        );
        assert_eq!(
            (day.quiet, ids(&day.phones)),
            (false, vec!["2".to_string()])
        );
        let got = alike(phones(), Kind::Ask);
        assert_eq!((got.len(), got[0].quiet), (1, false));

        let mut n = note(&cfg(), &recipient(2, "lunch?"), &[], None);
        assert_eq!(expo(&n)["sound"], json!("default"));
        assert_eq!(expo(&n).get("badge"), None);
        (n.quiet, n.badge) = (true, Some(3));
        let v = expo(&n);
        assert_eq!(v.get("sound"), None);
        assert_eq!(v["interruptionLevel"], json!("passive"));
        assert_eq!(v["channelId"], json!("quiet"));
        assert_eq!(v["badge"], json!(3));
    }

    #[test]
    fn only_apps_that_take_the_number_off_their_icon_get_one() {
        let phone = |n: u128, api| Phone {
            id: Uuid::from_u128(n),
            push_token: n.to_string(),
            locale: None,
            night: false,
            channels: api >= imbo_proto::API_CHANNELS,
            assistants: api >= imbo_proto::API_ASSISTANTS,
        };
        let phones = vec![phone(1, 3), phone(2, 1), phone(3, 2), phone(4, 4)];
        let got = alike(phones, Kind::Direct);
        let got: Vec<_> = got
            .iter()
            .map(|a| (a.badge, a.assistants, a.phones.len()))
            .collect();
        // The number differs with what the App counts.
        assert_eq!(got, [(true, false, 2), (false, false, 1), (true, true, 1)]);
    }

    #[test]
    fn each_message_goes_by_the_switch_it_belongs_to() {
        assert_eq!(recipient(2, "").kind(), Kind::Direct);
        assert_eq!(recipient(1, "").kind(), Kind::Reply);
        // Where all of it rings, being named makes no difference.
        let mut r = group(recipient(2, ""));
        assert_eq!(r.kind(), Kind::Room);
        r.mention = true;
        assert_eq!(r.kind(), Kind::Room);
        r.level = "mentions".into();
        assert_eq!(r.kind(), Kind::Mention);
    }

    #[test]
    fn device_not_registered_tokens_are_picked_out() {
        let v = json!({ "data": [
            { "status": "ok", "id": "x" },
            { "status": "error", "message": "gone", "details": { "error": "DeviceNotRegistered" } },
            { "status": "error", "details": { "error": "MessageRateExceeded" } },
        ]});
        let tokens = [
            "ExponentPushToken[a]",
            "ExponentPushToken[b]",
            "ExponentPushToken[c]",
        ];
        assert_eq!(unregistered(&v, &tokens), vec!["ExponentPushToken[b]"]);
        assert!(unregistered(&Value::Null, &tokens).is_empty());
    }
}
