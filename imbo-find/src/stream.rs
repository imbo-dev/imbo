//! Every message one after another, a byte and a code per letter or character, gone through from
//! the newest back. There is no index: a message costs three bytes a character and nothing else,
//! and any search costs about the same.
//!
//! [`Stream`] takes messages in; [`Part`] is what a search goes through, one in memory or one that
//! was written out and mapped back; [`Parts`] searches several at once.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use crate::fold::{self, BREAK, END};
use crate::query::{EXACT, Fit, INSIDE, Mark, Query, Start, Word, bare};
use crate::simd::{self, Pair, Set};
use crate::table;

/// What is known of a message besides its words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Entry {
    pub id: i64,
    pub chat: u32,
    pub from: u32,
    /// Seconds
    pub at: u32,
    /// Whatever the caller sorts them by: text, picture, file
    pub kind: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Doc {
    e: Entry,
    start: u32,
    // No byte of it is left unset, for writing it out
    rest: u32,
}

/// A stretch of messages, wherever its bytes are.
#[derive(Clone, Copy)]
pub struct Part<'a> {
    class: &'a [u8],
    code: &'a [u16],
    docs: &'a [Doc],
    often: &'a [u32],
}

/// At the head of one written out; the last digit goes up when what follows changes.
const MAGIC: u64 = u64::from_le_bytes(*b"imbofnd1");
const HEAD: usize = 24 + 256 * 4;

/// Several stretches searched as one.
pub struct Parts<'a> {
    parts: Vec<Part<'a>>,
    often: Vec<u64>,
    all: usize,
}

#[derive(Clone, Default)]
pub struct Stream {
    class: Vec<u8>,
    code: Vec<u16>,
    docs: Vec<Doc>,
    /// How often each class comes, for picking the rarest place to look
    often: Vec<u32>,
}

/// Whether a word fits at a place of a part, given its codes up to the end of the message.
type Fits<'a> = dyn Fn(&Word, &Plan, &Part, &[u16], usize) -> Option<(usize, Fit)> + Sync + 'a;

/// How much to look for, and among what.
pub struct Want<'a> {
    pub most: usize,
    pub keep: &'a (dyn Fn(&Entry) -> bool + Sync),
    /// Seconds by which what was said in a chat counts as newer than it is
    pub boost: &'a (dyn Fn(u32) -> u32 + Sync),
    pub threads: usize,
    /// Set by another thread when nobody waits for the answer any more
    pub stop: Option<&'a AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub entry: Entry,
    pub grade: u8,
}

/// With fewer than this found, slips are forgiven too
const FEW: usize = 10;
/// Room after the last message for a load past its end
const TAIL: usize = 80;
/// Units a thread takes at a time
const BLOCK: usize = 1 << 18;

fn class(code: u16) -> u8 {
    match bare(code) {
        c @ (END | BREAK) => c as u8,
        c @ 48..=57 => (c - 48) as u8 + 28,
        c @ 97..=122 => (c - 97) as u8 + 2,
        c => table::class(c).unwrap_or(38 + (c % 9) as u8),
    }
}

impl Stream {
    pub fn new() -> Self {
        Self {
            class: vec![0; TAIL],
            often: vec![0; 256],
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Bytes it takes.
    pub fn size(&self) -> usize {
        self.class.len() + self.code.len() * 2 + self.docs.len() * size_of::<Doc>()
    }

    /// Units it holds, a third of the bytes.
    pub fn units(&self) -> usize {
        self.code.len()
    }

    pub fn part(&self) -> Part<'_> {
        Part {
            class: &self.class,
            code: &self.code,
            docs: &self.docs,
            often: &self.often,
        }
    }

    /// Everything of `p` after what is here.
    pub fn append(&mut self, p: &Part) {
        let start = self.code.len();
        self.code.extend_from_slice(p.code);
        self.class.truncate(start);
        self.class.extend_from_slice(p.class);
        for (a, b) in self.often.iter_mut().zip(p.often) {
            *a += b;
        }
        self.docs.extend(p.docs.iter().map(|d| Doc {
            start: d.start + start as u32,
            ..*d
        }));
    }

    pub fn push(&mut self, e: Entry, text: &str) {
        let start = self.code.len();
        fold::codes(text, &mut self.code);
        self.code.push(END);
        self.class.truncate(start);
        for c in &self.code[start..] {
            let c = class(*c);
            self.often[usize::from(c)] += 1;
            self.class.push(c);
        }
        self.class.resize(self.code.len() + TAIL, 0);
        self.docs.push(Doc {
            start: start as u32,
            e,
            rest: 0,
        });
    }
}

/// The bytes of plain numbers.
fn raw<T: Copy>(list: &[T]) -> &[u8] {
    // SAFETY: only called for u8, u16, u32 and `Doc`, none of which has a byte left unset.
    unsafe { std::slice::from_raw_parts(list.as_ptr().cast(), size_of_val(list)) }
}

/// The first `n` of `T` in `bytes`, and what comes after.
fn cut<T: Copy>(bytes: &[u8], n: usize) -> Option<(&[T], &[u8])> {
    let (a, b) = bytes.split_at_checked(n.checked_mul(size_of::<T>())?)?;
    if a.as_ptr().align_offset(align_of::<T>()) != 0 {
        return None;
    }
    // SAFETY: as long and aligned as it has to be, and any bytes make a u8, u16, u32 or `Doc`.
    Some((
        unsafe { std::slice::from_raw_parts(a.as_ptr().cast(), n) },
        b,
    ))
}

impl<'a> Part<'a> {
    /// Written out for `read`, on the same kind of machine.
    pub fn write(&self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        let head = [MAGIC, self.docs.len() as u64, self.code.len() as u64];
        for n in head {
            out.write_all(&n.to_ne_bytes())?;
        }
        out.write_all(raw(self.often))?;
        out.write_all(raw(self.docs))?;
        out.write_all(raw(self.code))?;
        out.write_all(self.class)
    }

    /// `None` for bytes `write` didn't make in full. They start at a multiple of 8.
    pub fn read(bytes: &'a [u8]) -> Option<Self> {
        let (head, rest) = cut::<u64>(bytes, 3)?;
        let (docs, units) = (
            usize::try_from(head[1]).ok()?,
            usize::try_from(head[2]).ok()?,
        );
        let (often, rest) = cut::<u32>(rest, 256)?;
        let (docs, rest) = cut::<Doc>(rest, docs)?;
        let (code, class) = cut::<u16>(rest, units)?;
        let whole = head[0] == MAGIC
            && class.len() == units + TAIL
            && docs.first().is_none_or(|d| d.start == 0)
            && docs.windows(2).all(|d| d[0].start < d[1].start)
            && docs.last().is_none_or(|d| (d.start as usize) < units);
        whole.then_some(Self {
            class,
            code,
            docs,
            often,
        })
    }

    /// Bytes `write` makes.
    pub fn size(&self) -> usize {
        HEAD + size_of_val(self.docs) + size_of_val(self.code) + self.class.len()
    }

    pub fn units(&self) -> usize {
        self.code.len()
    }

    pub fn entries(&self) -> impl Iterator<Item = &'a Entry> {
        self.docs.iter().map(|d| &d.e)
    }

    fn end(&self, doc: usize) -> usize {
        self.docs
            .get(doc + 1)
            .map_or(self.code.len(), |d| d.start as usize)
    }

    /// The messages that start in one block, as places in `docs`.
    fn block(&self, n: usize) -> std::ops::Range<usize> {
        let at = |n: usize| {
            self.docs
                .partition_point(|d| (d.start as usize) < n * BLOCK)
        };
        at(n)..at(n + 1)
    }

    /// Goes through some of the messages.
    #[allow(clippy::too_many_arguments)]
    fn look(
        &self,
        q: &Query,
        plans: &[Plan],
        lead: usize,
        docs: std::ops::Range<usize>,
        want: &Want,
        fits: &Fits,
        found: &mut Vec<Found>,
    ) {
        let (from, to) = (self.docs[docs.start].start as usize, self.end(docs.end - 1));
        let mut doc = docs.start;
        let mut best: Option<(usize, Fit)> = None;
        let mut close = |doc: usize, best: &mut Option<(usize, Fit)>| {
            let Some((_, f)) = best.take() else { return };
            let e = self.docs[doc].e;
            let (from, to) = (self.docs[doc].start as usize, self.end(doc));
            let mut grade = f.grade;
            for (i, w) in q.words.iter().enumerate().filter(|(i, _)| *i != lead) {
                let mut least = None;
                plans[i].run(self.class, from, to, |at| {
                    if let Some((_, f)) = fits(w, &plans[i], self, &self.code[..to], at) {
                        least = Some(least.map_or(f.grade, |l: u8| l.min(f.grade)));
                        if f.grade == EXACT {
                            return to;
                        }
                    }
                    0
                });
                let Some(least) = least else { return };
                grade = grade.max(least);
            }
            found.push(Found { entry: e, grade });
        };
        plans[lead].run(self.class, from, to, |at| {
            if at >= self.end(doc) {
                close(doc, &mut best);
                while at >= self.end(doc) {
                    doc += 1;
                }
            }
            let end = self.end(doc);
            if !(want.keep)(&self.docs[doc].e) {
                return end;
            }
            let start = self.docs[doc].start as usize;
            if let Some((p, f)) = fits(&q.words[lead], &plans[lead], self, &self.code[..end], at)
                && p >= start
                && best.is_none_or(|b| f.grade < b.1.grade)
            {
                best = Some((p, f));
                if f.grade == EXACT {
                    return end;
                }
            }
            0
        });
        close(doc, &mut best);
    }
}

impl Want<'_> {
    /// When it counts as said.
    fn when(&self, e: &Entry) -> u64 {
        u64::from(e.at) + u64::from((self.boost)(e.chat))
    }
}

/// Which names of a list `q` finds, as places in it, best first and otherwise in the list's order.
/// A list is short, so one with a slip in it only counts when nothing is found as typed.
pub fn names<'a>(q: &Query, list: impl IntoIterator<Item = &'a str>) -> Vec<(usize, Mark)> {
    let list = list.into_iter().enumerate();
    let mut out: Vec<(usize, Mark)> = list.filter_map(|(i, n)| Some((i, q.judge(n)?))).collect();
    if out.iter().any(|(_, m)| !m.slipped()) {
        out.retain(|(_, m)| !m.slipped());
    }
    out.sort_by_key(|(i, m)| (m.rank, *i));
    out
}

/// `f` of each in a list, in order. Whichever of the threads is free takes the next.
pub fn each<T: Sync, R: Send>(threads: usize, list: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut out = Vec::new();
        loop {
            let i = next.fetch_add(1, Relaxed);
            let Some(x) = list.get(i) else { return out };
            out.push((i, f(x)));
        }
    };
    let mut out = std::thread::scope(|s| {
        let all: Vec<_> = (1..threads.min(list.len()))
            .map(|_| s.spawn(work))
            .collect();
        let mut out = work();
        for t in all {
            out.extend(t.join().expect("no thread panics"));
        }
        out
    });
    out.sort_unstable_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// Of what a search came up with, each once with what to light up in it, best first. Nothing once
/// it is stopped.
pub fn best(
    q: &Query,
    want: &Want,
    found: Vec<Found>,
    mut read: impl FnMut(&Entry) -> Option<String>,
) -> Vec<(Entry, Mark)> {
    let stopped = || want.stop.is_some_and(|s| s.load(Relaxed));
    let mut texts: Vec<(Entry, String)> = Vec::new();
    for Found { entry: e, .. } in found {
        if stopped() {
            return Vec::new();
        }
        if !texts.iter().any(|(o, _)| (o.id, o.kind) == (e.id, e.kind))
            && let Some(t) = read(&e)
        {
            texts.push((e, t));
        }
    }
    // With many found this takes as long as the search: each is gone through letter by letter
    let marks = each(want.threads, &texts, |(_, t)| {
        (!stopped()).then(|| q.judge(t)).flatten()
    });
    if stopped() {
        return Vec::new();
    }
    let out = texts.into_iter().zip(marks);
    let mut out: Vec<(Entry, Mark)> = out.filter_map(|((e, _), m)| Some((e, m?))).collect();
    out.sort_by_key(|(e, m)| (m.rank, std::cmp::Reverse((want.when(e), e.id))));
    out.truncate(want.most);
    out
}

impl<'a> Parts<'a> {
    pub fn new(parts: Vec<Part<'a>>) -> Self {
        let mut often = vec![0; 256];
        for p in &parts {
            for (a, b) in often.iter_mut().zip(p.often) {
                *a += u64::from(*b);
            }
        }
        let all = parts.iter().map(|p| p.code.len()).sum::<usize>().max(1);
        Self { parts, often, all }
    }

    /// Seconds by which each chat counts as newer for someone: two weeks where only they speak, and
    /// less the more others do.
    pub fn newer(&self, who: u32) -> HashMap<u32, u32> {
        let mut said: HashMap<u32, (u32, u32)> = HashMap::new();
        for e in self.parts.iter().flat_map(Part::entries) {
            let (own, all) = said.entry(e.chat).or_default();
            *own += u32::from(e.from == who);
            *all += 1;
        }
        let part = |(own, all)| (14. * 86_400. * f64::from(own) / f64::from(all)) as u32;
        said.into_iter().map(|(c, n)| (c, part(n))).collect()
    }

    /// The best and newest with what to light up in each, best first. `read` gives a text.
    pub fn find(
        &self,
        q: &Query,
        want: &Want,
        mut read: impl FnMut(&Entry) -> Option<String>,
    ) -> Vec<(Entry, Mark)> {
        best(q, want, self.hits(q, want), &mut read)
    }

    /// What `best` picks from. The text itself tells `user_id` from `userId`, so there are a few
    /// more than are shown.
    pub fn hits(&self, q: &Query, want: &Want) -> Vec<Found> {
        let wide = Want {
            most: want.most * 4,
            ..*want
        };
        let mut found = self.search(q, &wide);
        if found.len() < FEW {
            for f in self.nearly(q, &wide) {
                let same = |o: &Found| (o.entry.id, o.entry.kind) == (f.entry.id, f.entry.kind);
                if !found.iter().any(same) {
                    found.push(f);
                }
            }
        }
        found
    }

    /// The best and newest, best first.
    pub fn search(&self, q: &Query, want: &Want) -> Vec<Found> {
        let mut out = Vec::new();
        let plain: Vec<Plan> = q.words.iter().map(|w| self.plan(w, false)).collect();
        self.pass(q, &plain, false, want, &mut out);
        if q.words.iter().any(Word::spoken) && good(&out) < want.most {
            let loose: Vec<Plan> = q.words.iter().map(|w| self.plan(w, true)).collect();
            self.pass(q, &loose, true, want, &mut out);
        }
        self.sort(&mut out, want);
        out
    }

    /// The same, with a slip or two forgiven.
    pub fn nearly(&self, q: &Query, want: &Want) -> Vec<Found> {
        let mut out = Vec::new();
        let plans: Vec<Plan> = q.words.iter().map(|w| self.pieces(w)).collect();
        self.go(q, &plans, want, &mut out, &|w, p, _, code, at| {
            near(w, p, code, at)
        });
        self.sort(&mut out, want);
        out
    }

    fn sort(&self, out: &mut Vec<Found>, want: &Want) {
        out.sort_by_key(|f| {
            (
                f.grade,
                std::cmp::Reverse((want.when(&f.entry), f.entry.id)),
            )
        });
        let mut seen = std::collections::HashSet::new();
        out.retain(|f| seen.insert((f.entry.id, f.entry.kind)));
        out.truncate(want.most);
    }

    fn pass(&self, q: &Query, plans: &[Plan], loose: bool, want: &Want, out: &mut Vec<Found>) {
        self.go(q, plans, want, out, &|w, p, part, code, at| {
            let at = at.checked_sub(p.off)?;
            if loose {
                let may = p.sieve.as_ref().is_none_or(|s| s.lets(&part.class[at..]));
                return may.then(|| w.fits(code, at)).flatten().map(|f| (at, f));
            }
            let fit = |grade| Fit {
                len: w.units.len(),
                grade,
            };
            w.stands(code, at).then(|| {
                let inside = code[at] < 128 && w.units[0] < 128;
                (at, fit(if inside { INSIDE } else { EXACT }))
            })
        });
    }

    fn go(&self, q: &Query, plans: &[Plan], want: &Want, out: &mut Vec<Found>, fits: &Fits) {
        let Some(lead) = (0..plans.len()).min_by(|a, b| plans[*a].cost.total_cmp(&plans[*b].cost))
        else {
            return;
        };
        // Newest first, each with when its newest message counts as said
        let mut blocks: Vec<(u64, usize, std::ops::Range<usize>)> = Vec::new();
        let mut same = (0, (want.boost)(0));
        for (i, p) in self.parts.iter().enumerate() {
            for docs in (0..p.code.len().div_ceil(BLOCK)).map(|n| p.block(n)) {
                let when = p.docs[docs.clone()].iter().map(|d| {
                    // Mostly one chat after another
                    if same.0 != d.e.chat {
                        same = (d.e.chat, (want.boost)(d.e.chat));
                    }
                    u64::from(d.e.at) + u64::from(same.1)
                });
                if let Some(at) = when.max() {
                    blocks.push((at, i, docs));
                }
            }
        }
        blocks.sort_unstable_by_key(|b| std::cmp::Reverse((b.0, b.1, b.2.start)));
        let next = AtomicUsize::new(0);
        // When the newest found count as said, the oldest of them on top
        let newest = Mutex::new(std::collections::BinaryHeap::new());
        let most = want.most.saturating_mul(4);
        let work = || {
            let mut found: Vec<Found> = Vec::new();
            while let Some((at, part, docs)) = blocks.get(next.fetch_add(1, Relaxed)) {
                if want.stop.is_some_and(|s| s.load(Relaxed)) {
                    break;
                }
                let had = found.len();
                self.parts[*part].look(q, plans, lead, docs.clone(), want, fits, &mut found);
                let mut newest = newest.lock().expect("no search thread panics");
                for f in &found[had..] {
                    newest.push(std::cmp::Reverse(want.when(&f.entry)));
                    if newest.len() > most {
                        newest.pop();
                    }
                }
                let older = newest.peek().is_some_and(|o| o.0 >= *at);
                if newest.len() == most && older {
                    break;
                }
            }
            found
        };
        let threads = want.threads.min(blocks.len());
        if threads <= 1 {
            return out.extend(work());
        }
        std::thread::scope(|s| {
            let all: Vec<_> = (1..threads).map(|_| s.spawn(work)).collect();
            out.extend(work());
            for t in all {
                out.extend(t.join().expect("a search thread"));
            }
        });
    }

    fn share(&self, s: &Set) -> f64 {
        let n: u64 = (0..=255u8)
            .filter(|c| s.has(*c))
            .map(|c| self.often[usize::from(c)])
            .sum();
        n as f64 / self.all as f64
    }

    fn plan(&self, w: &Word, loose: bool) -> Plan {
        if !loose {
            let c: Vec<u8> = w.units.iter().map(|u| class(*u)).collect();
            let rare = |i: usize| self.often[usize::from(c[i])] as f64 / self.all as f64;
            let two = (0..c.len() - 1)
                .min_by(|a, b| (rare(*a) * rare(*a + 1)).total_cmp(&(rare(*b) * rare(*b + 1))));
            return match two {
                Some(off) => Plan {
                    how: How::Both(c[off], c[off + 1]),
                    off,
                    cost: rare(off) * rare(off + 1),
                    span: 0,
                    sieve: None,
                },
                None => Plan {
                    how: How::Pairs(vec![Pair {
                        a: Set::of(c[0]),
                        b: None,
                    }]),
                    off: 0,
                    cost: rare(0),
                    span: 0,
                    sieve: None,
                },
            };
        }
        let set = |list: Vec<Start>| {
            let mut s = Set::default();
            for x in list {
                match x {
                    Start::Unit(u) => s.add(class(u)),
                    Start::Ways(w) => s.or(&spoken(&w)),
                }
            }
            s
        };
        let pairs: Vec<Pair> = w
            .openings()
            .into_iter()
            .map(|(a, b)| Pair {
                a: set(a),
                b: (!b.is_empty()).then(|| set(b)),
            })
            .filter(|p| !p.a.is_empty())
            .collect();
        let cost = pairs
            .iter()
            .map(|p| self.share(&p.a) * p.b.as_ref().map_or(1., |b| self.share(b)))
            .sum();
        Plan {
            how: How::Pairs(pairs),
            off: 0,
            cost,
            span: 0,
            sieve: Some(Sieve::new(w)),
        }
    }

    /// With one slip forgiven one half still stands as typed, with two one third.
    fn pieces(&self, w: &Word) -> Plan {
        if w.near == 0 {
            return self.plan(w, false);
        }
        let (n, k) = (w.units.len(), usize::from(w.near) + 1);
        let mut pairs = Vec::new();
        let mut cost = 0.;
        for i in 0..k {
            let (from, to) = (n * i / k, n * (i + 1) / k);
            let c = |i: usize| Set::of(class(w.units[i]));
            let b = (to - from > 1).then(|| c(from + 1));
            cost += self.share(&c(from)) * b.as_ref().map_or(1., |b| self.share(b));
            pairs.push(Pair { a: c(from), b });
        }
        Plan {
            how: How::Pairs(pairs),
            off: 0,
            cost,
            span: k,
            sieve: None,
        }
    }
}

fn good(out: &[Found]) -> usize {
    out.iter().filter(|f| f.grade <= INSIDE).count()
}

/// Finds which piece stands here, and from there whether the whole word nearly does.
fn near(w: &Word, p: &Plan, code: &[u16], at: usize) -> Option<(usize, Fit)> {
    if p.span == 0 {
        let at = at.checked_sub(p.off)?;
        return w.stands(code, at).then_some((
            at,
            Fit {
                len: w.units.len(),
                grade: EXACT,
            },
        ));
    }
    let (n, k) = (w.units.len(), usize::from(w.near));
    for i in 0..p.span {
        let (from, to) = (n * i / p.span, n * (i + 1) / p.span);
        let here = code.get(at..at + to - from);
        if !here.is_some_and(|t| {
            t.iter()
                .zip(&w.units[from..to])
                .all(|(t, u)| bare(*t) == *u)
        }) {
            continue;
        }
        let latin = !fold::alone(w.units[0]);
        for start in at.saturating_sub(from + k)..=(at + k).saturating_sub(from) {
            let c = code[start.min(code.len() - 1)];
            if start > at || c <= BREAK || latin && !(128..256).contains(&c) {
                continue;
            }
            if let Some(f) = w.near_at(code, start) {
                return Some((start, f));
            }
        }
    }
    None
}

/// The classes with a character read in one of these ways.
fn spoken(ways: &[u64]) -> Set {
    use std::sync::LazyLock;
    static BY_WAY: LazyLock<Vec<Set>> = LazyLock::new(|| {
        let mut all = vec![Set::default(); table::WAYS];
        for c in table::chars().filter(|c| table::simple(*c) == *c) {
            if let (Some(w), Some(k)) = (table::way(c), table::class(c)) {
                all[w].add(k);
            }
        }
        all
    });
    let mut s = Set::default();
    for (i, set) in BY_WAY.iter().enumerate() {
        if ways[i / 64] >> (i % 64) & 1 == 1 {
            s.or(set);
        }
    }
    s
}

enum How {
    Both(u8, u8),
    Pairs(Vec<Pair>),
}

/// Where to look for a word.
struct Plan {
    how: How,
    /// How far into the word the place looked for is
    off: usize,
    /// About which share of all places comes up
    cost: f64,
    /// Pieces it was cut into, 0 for none
    span: usize,
    sieve: Option<Sieve>,
}

/// Every way to read the first letters of a word at once, on classes alone: a character's own code
/// is looked at only where this lets it through.
struct Sieve {
    /// For the letter reached and the class met, the letters reachable next, a bit each
    next: Vec<[u32; 256]>,
    /// Reaching any of these is enough
    done: u32,
}

impl Sieve {
    const DEEP: usize = 16;

    fn new(w: &Word) -> Self {
        let n = w.units.len().min(Self::DEEP);
        let bit = |i: u8| 1u32 << usize::from(i).min(Self::DEEP);
        let next = (0..n).map(|i| {
            let mut row = [0; 256];
            for (to, s) in w.starts(i) {
                match s {
                    Start::Unit(u) => row[usize::from(class(u))] |= bit(to),
                    Start::Ways(w) => {
                        let set = spoken(&w);
                        for c in (0..=255u8).filter(|c| set.has(*c)) {
                            row[usize::from(c)] |= bit(to);
                        }
                    }
                }
            }
            row
        });
        Self {
            next: next.collect(),
            done: 1 << n | 1 << Self::DEEP,
        }
    }

    fn lets(&self, class: &[u8]) -> bool {
        let mut now = 1u32;
        for c in class {
            let mut then = 0;
            while now != 0 {
                then |= self.next[now.trailing_zeros() as usize][usize::from(*c)];
                now &= now - 1;
            }
            if then & self.done != 0 {
                return true;
            }
            if then == 0 {
                return false;
            }
            now = then;
        }
        false
    }
}

impl Plan {
    fn run(&self, class: &[u8], from: usize, to: usize, see: impl FnMut(usize) -> usize) {
        match &self.how {
            How::Both(a, b) => simd::both(class, from, to, (*a, *b), see),
            How::Pairs(p) => simd::pairs(class, from, to, p, see),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(texts: &[&str], typed: &str) -> Vec<i64> {
        let mut s = Stream::new();
        for (i, t) in texts.iter().enumerate() {
            let e = Entry {
                id: i as i64,
                at: i as u32,
                ..Entry::default()
            };
            s.push(e, t);
        }
        let want = Want {
            most: 50,
            keep: &|_| true,
            boost: &|_| 0,
            threads: 1,
            stop: None,
        };
        let q = Query::new(typed).unwrap();
        Parts::new(vec![s.part()])
            .search(&q, &want)
            .iter()
            .map(|f| f.entry.id)
            .collect()
    }

    #[test]
    fn pinyin_in_every_mixture() {
        let texts = [
            "今天灰度发布",
            "灰色的度量",
            "thread",
            "huidu.dev 上线",
            "回答一下",
        ];
        assert_eq!(found(&texts, "灰度"), [0]);
        assert_eq!(found(&texts, "huidu"), [3, 0]);
        assert_eq!(found(&texts, "huid"), [3, 4, 0]);
        assert_eq!(found(&texts, "hdfb"), [0]);
        assert_eq!(found(&texts, "灰du"), [0]);
        assert_eq!(found(&texts, "fabu 灰"), [0]);
        assert_eq!(found(&["重庆行长"], "chongqing"), [0]);
        assert_eq!(found(&["重庆行长"], "zhongqing"), [0]);
        assert_eq!(found(&["重庆行长"], "hangzhang"), [0]);
    }

    #[test]
    fn written_out_and_read_back() {
        let mut s = Stream::new();
        for (i, t) in ["今天灰度发布", "回答一下", "灰色的度量"]
            .iter()
            .enumerate()
        {
            let e = Entry {
                id: i as i64,
                at: i as u32,
                ..Entry::default()
            };
            s.push(e, t);
        }
        let mut bytes = Vec::new();
        s.part().write(&mut bytes).unwrap();
        assert_eq!(bytes.len(), s.part().size());
        // A map starts at a page
        let mut page = vec![0u64; bytes.len() / 8 + 1];
        let n = bytes.len();
        // SAFETY: as many bytes as were asked for, all of them set.
        let page = unsafe {
            std::slice::from_raw_parts_mut(page.as_mut_ptr().cast::<u8>(), page.len() * 8)
        };
        page[..n].copy_from_slice(&bytes);
        let back = Part::read(&page[..n]).expect("all of it");
        assert!(back.entries().eq(s.part().entries()));
        assert_eq!((back.code, back.class), (&s.code[..], &s.class[..]));
        for cut in [0, 8, HEAD, n - 1] {
            assert!(Part::read(&page[..cut]).is_none(), "{cut} bytes of {n}");
        }
        page[0] ^= 1;
        assert!(Part::read(&page[..n]).is_none());
        let mut both = Stream::new();
        both.append(&s.part());
        both.append(&s.part());
        assert_eq!(
            (both.len(), both.part().docs[4].start),
            (6, s.code.len() as u32 + s.docs[1].start)
        );
        assert_eq!(both.class.len(), both.code.len() + TAIL);
    }

    #[test]
    fn stops_only_when_nothing_older_can_come_before() {
        // Chat 1 is older by a day and counts as newer by two; both fill more than one block
        let mut parts = [Stream::new(), Stream::new()];
        let long = "灰度".repeat(BLOCK / 64);
        for i in 0..400u32 {
            let chat = i % 2;
            let e = Entry {
                id: i64::from(i),
                chat,
                at: 1_000_000 + i - chat * 86_400,
                ..Entry::default()
            };
            parts[chat as usize].push(e, &long);
        }
        let want = Want {
            most: 5,
            keep: &|_| true,
            boost: &|chat| chat * 2 * 86_400,
            threads: 1,
            stop: None,
        };
        let q = Query::new("灰度").unwrap();
        let found = Parts::new(parts.iter().map(Stream::part).collect()).search(&q, &want);
        let ids: Vec<i64> = found.iter().map(|f| f.entry.id).collect();
        assert_eq!(ids, [399, 397, 395, 393, 391]);
    }

    #[test]
    fn each_is_done_once_and_kept_in_order() {
        let list: Vec<u64> = (0..300).collect();
        let twice: Vec<u64> = list.iter().map(|n| n * 2).collect();
        let slow = |n: &u64| {
            if n.is_multiple_of(50) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            n * 2
        };
        for threads in [0, 1, 3, 8] {
            assert_eq!(each(threads, &list, slow), twice);
        }
        assert_eq!(each(4, &list[..0], slow), []);
    }

    #[test]
    fn stopped_while_picking_it_reads_no_further() {
        let q = Query::new("灰度").unwrap();
        let entry = |id| Entry {
            id,
            ..Entry::default()
        };
        let found = || {
            (0..200).map(|id| Found {
                entry: entry(id),
                grade: EXACT,
            })
        };
        let stop = AtomicBool::new(false);
        let want = Want {
            most: 50,
            keep: &|_| true,
            boost: &|_| 0,
            threads: 4,
            stop: Some(&stop),
        };
        let mut read = 0;
        let mut pick = |halt_at| {
            read = 0;
            stop.store(false, Relaxed);
            let out = best(&q, &want, found().collect(), |_| {
                read += 1;
                stop.store(read == halt_at, Relaxed);
                Some("今天灰度发布".into())
            });
            (out.len(), read)
        };
        assert_eq!(pick(0), (50, 200));
        assert_eq!(pick(3), (0, 3));
        assert_eq!(pick(200), (0, 200));
    }

    #[test]
    fn a_name_with_a_slip_only_when_there_is_no_other() {
        let list = ["rest", "Test bot", "张三", "tset"];
        let found = |typed: &str| -> Vec<usize> {
            let q = Query::new(typed).unwrap();
            names(&q, list).into_iter().map(|(i, _)| i).collect()
        };
        assert_eq!(found("test"), [1]);
        assert_eq!(found("zs"), [2]);
        assert_eq!(found("yest"), [0, 1]);
        assert_eq!(found("wang"), [0; 0]);
    }
}
