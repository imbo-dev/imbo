//! FLOW-QUIET: what of the news reaches a person's phones. They turn kinds
//! of it off for the whole account. While they are at a computer that shows
//! it, the phones hold still, and once they leave are told what they missed.
//! At night where the phone is, only what waits for a yes or no makes a
//! sound.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::State as With;
use axum::{Extension, Json};
use imbo_proto::api::{Alerts, AlertsPatch, AlertsResponse};
use tracing::warn;
use uuid::Uuid;

use crate::auth::Caller;
use crate::error::ApiResult;
use crate::routes::Body;
use crate::state::St;

/// A computer says so every minute; one that has gone to sleep stops.
const HOLDS: Duration = Duration::from_secs(90);
/// Its connection may drop and come back.
const COMES_BACK: Duration = Duration::from_secs(30);
/// Messages older than this when they leave are left for them to find.
const MISSED: Duration = Duration::from_secs(180);
/// What came this close to the last key they pressed may have gone unseen.
const JUST_BEFORE: Duration = Duration::from_secs(10);
/// Kept for one person. The oldest goes first, what waits for them last.
const HELD_MAX: usize = 200;
const SWEEP: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// It waits for a yes or no.
    Ask,
    /// One of their own sessions wrote back.
    Reply,
    Mention,
    Direct,
    /// Someone wants to be a contact, to join, or to have them in a group.
    Request,
    /// Said where they chose to hear it all, whether it names them or not.
    Room,
}

impl Kind {
    fn on(self, a: &Alerts) -> bool {
        match self {
            Kind::Ask => a.ask,
            Kind::Reply => a.reply,
            Kind::Mention => a.mention,
            Kind::Direct => a.direct,
            Kind::Request => a.request,
            Kind::Room => true,
        }
    }
}

/// What a phone may still have to be told.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Thing {
    Message(i64),
    Request(i64),
    Ask(Uuid),
    /// And which phones, as in [`crate::push::job_asks`].
    Job(Uuid, Option<bool>),
}

impl Thing {
    /// It goes on waiting for them however long ago it came.
    fn waits(self) -> bool {
        matches!(self, Thing::Ask(_) | Thing::Job(..))
    }

    /// The two as one, if they are the same thing. A job that asks again is:
    /// what it waits for is looked up when the phones are told.
    fn with(self, other: Thing) -> Option<Thing> {
        match (self, other) {
            (Thing::Job(a, to), Thing::Job(b, also)) if a == b => {
                Some(Thing::Job(a, to.filter(|_| to == also)))
            }
            _ => (self == other).then_some(self),
        }
    }
}

/// Someone at one or more of their computers.
#[derive(Default)]
struct Person {
    /// By computer: the connection that said so, and until when it holds.
    at: HashMap<Uuid, (u64, Instant)>,
    /// The last key or movement at any of them.
    touched: Option<Instant>,
    held: Vec<(Instant, Thing)>,
}

impl Person {
    fn here(&self, now: Instant) -> bool {
        self.at.values().any(|(_, until)| *until > now)
    }

    /// They last touched one of them `idle` ago.
    fn touch(&mut self, idle: Duration, now: Instant) {
        self.touched = self.touched.max(now.checked_sub(idle));
    }

    fn hold(&mut self, thing: Thing, now: Instant) {
        let mut held = self.held.iter().enumerate();
        let thing = match held.find_map(|(i, (_, t))| Some((i, t.with(thing)?))) {
            Some((i, both)) => {
                self.held.remove(i);
                both
            }
            None => {
                if self.held.len() == HELD_MAX {
                    let past = self.held.iter().position(|(_, t)| !t.waits());
                    self.held.remove(past.unwrap_or(0));
                }
                thing
            }
        };
        self.held.push((now, thing));
    }
}

#[derive(Default)]
struct People(HashMap<i32, Person>);

impl People {
    fn at(&mut self, account: i32, computer: Uuid, conn: u64, idle: Duration, now: Instant) {
        let p = self.0.entry(account).or_default();
        p.at.insert(computer, (conn, now + HOLDS));
        p.touch(idle, now);
        p.held
            .retain(|(t, thing)| thing.waits() || now.duration_since(*t) < MISSED);
    }

    fn computer(&self, account: i32, now: Instant) -> Option<Uuid> {
        let at = self.0.get(&account)?.at.iter();
        at.filter(|(_, (_, until))| *until > now)
            .max_by_key(|(_, (_, until))| *until)
            .map(|(computer, _)| *computer)
    }

    /// They left a computer they last touched `idle` ago, if it says. What
    /// they missed, unless they are at another.
    fn left(
        &mut self,
        account: i32,
        computer: Uuid,
        idle: Option<Duration>,
        now: Instant,
    ) -> Vec<Thing> {
        let Some(p) = self.0.get_mut(&account) else {
            return vec![];
        };
        p.at.remove(&computer);
        if let Some(idle) = idle {
            p.touch(idle, now);
        }
        if p.here(now) {
            return vec![];
        }
        let touched = idle.and(p.touched);
        self.missed(account, touched, now)
    }

    /// What someone at no computer any more has to be told: what waits for
    /// them, and of the rest what came since they `touched` one.
    fn missed(&mut self, account: i32, touched: Option<Instant>, now: Instant) -> Vec<Thing> {
        let held = self.0.remove(&account).map_or(vec![], |p| p.held);
        let unseen = |t: Instant| touched.is_none_or(|last| t + JUST_BEFORE > last);
        held.into_iter()
            .filter(|(t, thing)| thing.waits() || (now.duration_since(*t) < MISSED && unseen(*t)))
            .map(|(_, thing)| thing)
            .collect()
    }

    fn dropped(&mut self, account: i32, computer: Uuid, conn: u64, now: Instant) {
        if let Some(p) = self.0.get_mut(&account)
            && let Some((of, until)) = p.at.get_mut(&computer)
            && *of == conn
        {
            *until = (*until).min(now + COMES_BACK);
        }
    }

    /// Those whose computers all went quiet, with what they missed.
    fn expired(&mut self, now: Instant) -> Vec<(i32, Vec<Thing>)> {
        let gone: Vec<(i32, Option<Instant>)> = self
            .0
            .iter()
            .filter(|(_, p)| !p.here(now))
            .map(|(account, p)| (*account, p.touched))
            .collect();
        gone.into_iter()
            .map(|(account, touched)| (account, self.missed(account, touched, now)))
            .collect()
    }

    /// Whether the phones hold still for it.
    fn hold(&mut self, account: i32, thing: Thing, now: Instant) -> bool {
        let Some(p) = self.0.get_mut(&account).filter(|p| p.here(now)) else {
            return false;
        };
        p.hold(thing, now);
        true
    }

    /// If `gone` was still to be told, `thing` is in its place.
    fn instead(&mut self, account: i32, gone: Thing, thing: Thing, now: Instant) {
        if let Some(p) = self.0.get_mut(&account)
            && let Some(i) = p.held.iter().position(|(_, t)| *t == gone)
        {
            p.held.remove(i);
            p.hold(thing, now);
        }
    }
}

/// Who is at a computer now. Lost with a restart: the computers say it again
/// when they connect, and what was held till then isn't told.
#[derive(Default)]
pub struct Quiet(Mutex<People>);

impl Quiet {
    /// The computer someone is at now.
    pub fn computer(&self, account: i32) -> Option<Uuid> {
        self.0.lock().unwrap().computer(account, Instant::now())
    }
}

/// What a desktop App says of the person in front of it, on `/v1/events`.
#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Said {
    Here {
        here: bool,
        /// Since the last key or movement at it.
        idle_s: Option<u64>,
    },
}

/// Anything else a client sends there means nothing.
pub fn said(st: &St, c: &Caller, conn: u64, text: &str) {
    let Ok(Said::Here { here, idle_s }) = serde_json::from_str(text) else {
        return;
    };
    if !c.desktop() {
        return;
    }
    let now = Instant::now();
    let idle = idle_s.map(Duration::from_secs);
    let mut people = st.quiet.0.lock().unwrap();
    if here {
        let idle = idle.unwrap_or_default();
        return people.at(c.account_id, c.device_id, conn, idle, now);
    }
    let missed = people.left(c.account_id, c.device_id, idle, now);
    drop(people);
    tell(st, c.account_id, missed);
}

/// The connection it was said on is gone.
pub fn dropped(st: &St, c: &Caller, conn: u64) {
    let mut people = st.quiet.0.lock().unwrap();
    people.dropped(c.account_id, c.device_id, conn, Instant::now());
}

pub fn spawn_sweeper(st: St) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP);
        loop {
            tick.tick().await;
            let expired = st.quiet.0.lock().unwrap().expired(Instant::now());
            for (account, missed) in expired {
                tell(&st, account, missed);
            }
        }
    });
}

fn tell(st: &St, account: i32, missed: Vec<Thing>) {
    if missed.is_empty() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        for thing in missed {
            if let Err(e) = crate::push::missed(&st, account, thing).await {
                warn!(error = %e, account, ?thing, "push");
            }
        }
    });
}

/// Whether to tell their phones of it now. If they are at a computer, that
/// is put off until they leave.
pub async fn passes(st: &St, account: i32, kind: Kind, thing: Thing) -> Result<bool, sqlx::Error> {
    let a = alerts(st, account).await?;
    if !kind.on(&a) {
        return Ok(false);
    }
    let held = a.here_first && {
        let mut people = st.quiet.0.lock().unwrap();
        people.hold(account, thing, Instant::now())
    };
    Ok(!held)
}

/// `gone` no longer waits for them, but `thing`, which it was about, does.
/// Phones that haven't heard of the one yet hear of the other.
pub fn instead(st: &St, account: i32, gone: Thing, thing: Thing) {
    let mut people = st.quiet.0.lock().unwrap();
    people.instead(account, gone, thing, Instant::now());
}

type Switches = (bool, bool, bool, bool, bool, bool, bool);

fn view((ask, reply, mention, direct, request, here_first, quiet_night): Switches) -> Alerts {
    Alerts {
        ask,
        reply,
        mention,
        direct,
        request,
        here_first,
        quiet_night,
    }
}

async fn alerts(st: &St, account: i32) -> Result<Alerts, sqlx::Error> {
    let row: Option<Switches> = sqlx::query_as(
        "SELECT ask, reply, mention, direct, request, here_first, quiet_night FROM alerts WHERE account_id = $1",
    )
    .bind(account)
    .fetch_optional(&st.db)
    .await?;
    Ok(row.map_or_else(Alerts::default, view))
}

/// `GET /v1/me/alerts`.
pub async fn get(
    With(st): With<St>,
    Extension(c): Extension<Caller>,
) -> ApiResult<Json<AlertsResponse>> {
    let alerts = alerts(&st, c.account_id).await?;
    Ok(Json(AlertsResponse { alerts }))
}

/// `PATCH /v1/me/alerts`: the ones named change.
pub async fn patch(
    With(st): With<St>,
    Extension(c): Extension<Caller>,
    Body(p): Body<AlertsPatch>,
) -> ApiResult<Json<AlertsResponse>> {
    let row: Switches = sqlx::query_as(
        "INSERT INTO alerts AS a (account_id, ask, reply, mention, direct, request, here_first, quiet_night)
         VALUES ($1, coalesce($2, true), coalesce($3, true), coalesce($4, true), coalesce($5, true),
                 coalesce($6, true), coalesce($7, true), coalesce($8, true))
         ON CONFLICT (account_id) DO UPDATE SET
           ask = coalesce($2, a.ask), reply = coalesce($3, a.reply), mention = coalesce($4, a.mention),
           direct = coalesce($5, a.direct), request = coalesce($6, a.request),
           here_first = coalesce($7, a.here_first), quiet_night = coalesce($8, a.quiet_night)
         RETURNING ask, reply, mention, direct, request, here_first, quiet_night",
    )
    .bind(c.account_id)
    .bind(p.ask)
    .bind(p.reply)
    .bind(p.mention)
    .bind(p.direct)
    .bind(p.request)
    .bind(p.here_first)
    .bind(p.quiet_night)
    .fetch_one(&st.db)
    .await?;
    st.events.send(c.account_id, "alerts");
    Ok(Json(AlertsResponse { alerts: view(row) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: i32 = 1;
    const MAC: Uuid = Uuid::from_u128(1);
    const STUDIO: Uuid = Uuid::from_u128(2);

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_phone_holds_still_only_while_its_owner_is_at_a_computer() {
        let (mut p, t) = (People::default(), Instant::now());
        assert!(!p.hold(ME, Thing::Message(1), t));
        p.at(ME, MAC, 1, s(0), t);
        assert!(p.hold(ME, Thing::Message(2), t));
        assert!(!p.hold(2, Thing::Message(3), t));
        // It went to sleep without a word.
        assert!(p.hold(ME, Thing::Message(4), t + s(89)));
        assert!(!p.hold(ME, Thing::Message(5), t + s(90)));
        assert_eq!(p.expired(t + s(89)), []);
        let missed = vec![Thing::Message(2), Thing::Message(4)];
        assert_eq!(p.expired(t + s(92)), [(ME, missed)]);
        assert!(p.0.is_empty());
    }

    #[test]
    fn the_computer_someone_is_at_is_the_one_that_said_so_last() {
        let (mut p, t) = (People::default(), Instant::now());
        assert_eq!(p.computer(ME, t), None);
        p.at(ME, MAC, 1, s(0), t);
        p.at(ME, STUDIO, 2, s(0), t + s(10));
        assert_eq!(p.computer(ME, t + s(20)), Some(STUDIO));
        p.at(ME, MAC, 1, s(0), t + s(60));
        assert_eq!(p.computer(ME, t + s(61)), Some(MAC));
        assert_eq!(p.computer(ME, t + s(151)), None);
    }

    #[test]
    fn what_came_while_they_still_typed_was_seen_there() {
        let (mut p, t) = (People::default(), Instant::now());
        let ask = Thing::Ask(Uuid::nil());
        p.at(ME, MAC, 1, s(0), t);
        p.hold(ME, ask, t);
        p.hold(ME, Thing::Message(1), t + s(10));
        p.at(ME, MAC, 1, s(0), t + s(60));
        p.hold(ME, Thing::Message(2), t + s(110));
        // Last touched at 100: the first was before that, the ask still waits.
        let missed = p.left(ME, MAC, Some(s(40)), t + s(140));
        assert_eq!(missed, [ask, Thing::Message(2)]);
        // Told once.
        assert_eq!(p.left(ME, MAC, Some(s(40)), t + s(141)), []);
    }

    #[test]
    fn messages_from_long_before_they_left_are_not_told_again() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        p.hold(ME, Thing::Message(1), t);
        for n in 1..=4 {
            p.at(ME, MAC, 1, s(0), t + s(60 * n));
        }
        assert_eq!(p.left(ME, MAC, Some(s(9999)), t + s(240)), []);
    }

    #[test]
    fn at_another_of_their_computers_they_are_still_here() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        p.at(ME, STUDIO, 2, s(0), t);
        p.hold(ME, Thing::Request(1), t);
        assert_eq!(p.left(ME, MAC, Some(s(0)), t), []);
        assert!(p.hold(ME, Thing::Message(1), t));
        let missed = vec![Thing::Request(1), Thing::Message(1)];
        assert_eq!(p.left(ME, STUDIO, Some(s(0)), t), missed);
    }

    #[test]
    fn a_connection_that_comes_back_soon_changes_nothing() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        p.at(ME, MAC, 2, s(0), t + s(1));
        // The old one's end is noticed late.
        p.dropped(ME, MAC, 1, t + s(2));
        assert!(p.hold(ME, Thing::Message(1), t + s(60)));
        p.dropped(ME, MAC, 2, t + s(60));
        assert!(p.hold(ME, Thing::Message(2), t + s(89)));
        assert!(!p.hold(ME, Thing::Message(3), t + s(91)));
    }

    #[test]
    fn whichever_computer_they_touched_last_counts() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        p.at(ME, STUDIO, 2, s(50), t);
        p.hold(ME, Thing::Message(1), t + s(5));
        // They typed on at the one, then locked it.
        assert_eq!(p.left(ME, MAC, Some(s(2)), t + s(42)), []);
        p.hold(ME, Thing::Message(2), t + s(60));
        // The other finds nobody there since long before.
        let missed = p.left(ME, STUDIO, Some(s(120)), t + s(70));
        assert_eq!(missed, [Thing::Message(2)]);
    }

    #[test]
    fn what_was_seen_before_the_lid_closed_is_not_told_again() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        p.hold(ME, Thing::Message(1), t + s(20));
        // Within ten seconds of the last key, and after it.
        p.hold(ME, Thing::Message(2), t + s(50));
        p.at(ME, MAC, 1, s(5), t + s(60));
        p.hold(ME, Thing::Message(3), t + s(70));
        let missed = vec![Thing::Message(2), Thing::Message(3)];
        assert_eq!(p.expired(t + s(151)), [(ME, missed)]);
    }

    #[test]
    fn a_computer_that_does_not_say_how_long_it_was_idle_goes_by_three_minutes() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        p.hold(ME, Thing::Message(1), t);
        p.hold(ME, Thing::Message(2), t + s(20));
        p.at(ME, MAC, 1, s(0), t + s(60));
        p.at(ME, MAC, 1, s(0), t + s(120));
        assert_eq!(p.left(ME, MAC, None, t + s(190)), [Thing::Message(2)]);
    }

    #[test]
    fn a_job_that_asks_again_is_told_once() {
        let (mut p, t) = (People::default(), Instant::now());
        let (a, b) = (Uuid::from_u128(7), Uuid::from_u128(8));
        let mut told = |things: &[Thing]| {
            p.at(ME, MAC, 1, s(0), t);
            things.iter().for_each(|thing| {
                p.hold(ME, *thing, t);
            });
            p.left(ME, MAC, Some(s(0)), t)
        };
        let (all, new, old) = (None, Some(true), Some(false));
        // By when it last asked.
        assert_eq!(
            told(&[Thing::Job(a, all), Thing::Message(1), Thing::Job(a, all)]),
            [Thing::Message(1), Thing::Job(a, all)]
        );
        // The phones of both.
        let both = [Thing::Job(a, old), Thing::Job(a, new)];
        assert_eq!(told(&both), [Thing::Job(a, all)]);
        let same = [Thing::Job(a, new), Thing::Job(a, new)];
        assert_eq!(told(&same), [Thing::Job(a, new)]);
        let two = [Thing::Job(a, old), Thing::Job(b, new)];
        assert_eq!(told(&two), two);
    }

    #[test]
    fn a_card_taken_back_leaves_what_it_was_about_to_be_told() {
        let (mut p, t) = (People::default(), Instant::now());
        let (card, job) = (Thing::Ask(Uuid::from_u128(7)), Uuid::from_u128(8));
        let there = Thing::Job(job, Some(true));
        p.at(ME, MAC, 1, s(0), t);
        p.hold(ME, Thing::Job(job, Some(false)), t);
        // The phones have heard of this one.
        p.instead(ME, card, there, t);
        p.hold(ME, card, t);
        assert_eq!(p.0[&ME].held.len(), 2);
        p.instead(ME, card, there, t);
        let missed = p.left(ME, MAC, Some(s(0)), t);
        assert_eq!(missed, [Thing::Job(job, None)]);
        p.instead(ME, card, there, t);
        assert!(p.0.is_empty());
    }

    #[test]
    fn a_long_day_keeps_the_newest() {
        let (mut p, t) = (People::default(), Instant::now());
        p.at(ME, MAC, 1, s(0), t);
        for n in 0..300 {
            p.hold(ME, Thing::Message(n), t);
        }
        let missed = p.left(ME, MAC, Some(s(0)), t);
        assert_eq!(missed.len(), HELD_MAX);
        assert_eq!(missed[0], Thing::Message(100));
    }

    #[test]
    fn what_waits_for_them_is_the_last_to_go() {
        let (mut p, t) = (People::default(), Instant::now());
        let ask = |n: u128| Thing::Ask(Uuid::from_u128(n));
        p.at(ME, MAC, 1, s(0), t);
        p.hold(ME, ask(0), t);
        for n in 0..300 {
            p.hold(ME, Thing::Message(n), t);
        }
        let missed = p.left(ME, MAC, Some(s(0)), t);
        assert_eq!(missed.len(), HELD_MAX);
        assert_eq!(missed[..2], [ask(0), Thing::Message(101)]);

        p.at(ME, MAC, 1, s(0), t);
        for n in 0..=HELD_MAX as u128 {
            p.hold(ME, ask(n), t);
        }
        let missed = p.left(ME, MAC, Some(s(0)), t);
        assert_eq!((missed.len(), missed[0]), (HELD_MAX, ask(1)));
    }
}
