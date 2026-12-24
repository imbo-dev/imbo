//! Every message one after another, a byte and a code per letter or character, gone through from
//! the newest back. There is no index: a message costs three bytes a character and nothing else,
//! and any search costs about the same.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::fold::{self, BREAK, END};
use crate::query::{EXACT, Fit, INSIDE, Mark, Query, Start, Word, bare};
use crate::simd::{self, Pair, Set};
use crate::table;

/// What is known of a message besides its words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub id: i64,
    pub chat: u32,
    pub from: u32,
    /// Seconds
    pub at: u32,
    /// Whatever the caller sorts them by: text, picture, file
    pub kind: u8,
}

#[derive(Clone, Copy)]
struct Doc {
    start: u32,
    e: Entry,
}

#[derive(Default)]
pub struct Stream {
    class: Vec<u8>,
    code: Vec<u16>,
    docs: Vec<Doc>,
    /// How often each class comes, for picking the rarest place to look
    often: Vec<u32>,
}

/// How much to look for, and among what.
pub struct Want<'a> {
    pub most: usize,
    pub keep: &'a (dyn Fn(&Entry) -> bool + Sync),
    /// Seconds by which a message counts as newer than it is
    pub boost: &'a (dyn Fn(&Entry) -> u32 + Sync),
    pub threads: usize,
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

    /// Messages come in the order they were said.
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
        });
    }

    fn end(&self, doc: usize) -> usize {
        self.docs
            .get(doc + 1)
            .map_or(self.code.len(), |d| d.start as usize)
    }

    /// The best and newest with what to light up in each, best first. `read` gives a text.
    pub fn find(
        &self,
        q: &Query,
        want: &Want,
        mut read: impl FnMut(&Entry) -> Option<String>,
    ) -> Vec<(Entry, Mark)> {
        // The text itself tells `user_id` from `userId`, so look at a few more than are shown
        let wide = Want {
            most: want.most * 4,
            ..*want
        };
        let mut found = self.search(q, &wide);
        if found.len() < FEW {
            found.extend(self.nearly(q, &wide));
        }
        let mut out: Vec<(Entry, Mark)> = Vec::new();
        for f in found {
            if !out.iter().any(|o| o.0.id == f.entry.id)
                && let Some(m) = read(&f.entry).and_then(|t| q.judge(&t))
            {
                out.push((f.entry, m));
            }
        }
        out.sort_by_key(|(e, m)| (m.rank, std::cmp::Reverse((e.at + (want.boost)(e), e.id))));
        out.truncate(want.most);
        out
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
        self.go(q, &plans, want, &mut out, &|w, p, code, at| {
            near(w, p, code, at)
        });
        self.sort(&mut out, want);
        out
    }

    fn sort(&self, out: &mut Vec<Found>, want: &Want) {
        let when = |f: &Found| u64::from(f.entry.at) + u64::from((want.boost)(&f.entry));
        out.sort_by_key(|f| (f.grade, std::cmp::Reverse((when(f), f.entry.id))));
        let mut seen = std::collections::HashSet::new();
        out.retain(|f| seen.insert(f.entry.id));
        out.truncate(want.most);
    }

    fn pass(&self, q: &Query, plans: &[Plan], loose: bool, want: &Want, out: &mut Vec<Found>) {
        self.go(q, plans, want, out, &|w, p, code, at| {
            let at = at.checked_sub(p.off)?;
            if loose {
                let may = p.sieve.as_ref().is_none_or(|s| s.lets(&self.class[at..]));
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

    fn go(
        &self,
        q: &Query,
        plans: &[Plan],
        want: &Want,
        out: &mut Vec<Found>,
        fits: &(dyn Fn(&Word, &Plan, &[u16], usize) -> Option<(usize, Fit)> + Sync),
    ) {
        let Some(lead) = (0..plans.len()).min_by(|a, b| plans[*a].cost.total_cmp(&plans[*b].cost))
        else {
            return;
        };
        let blocks = self.code.len().div_ceil(BLOCK);
        let (next, enough) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let work = || {
            let mut found = Vec::new();
            loop {
                let n = next.fetch_add(1, Relaxed);
                if n >= blocks || enough.load(Relaxed) >= want.most * 4 {
                    return found;
                }
                let had = found.len();
                self.block(q, plans, lead, blocks - 1 - n, want, fits, &mut found);
                enough.fetch_add(found.len() - had, Relaxed);
            }
        };
        let threads = want.threads.min(blocks);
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

    /// The messages that start in one block.
    #[allow(clippy::too_many_arguments)]
    fn block(
        &self,
        q: &Query,
        plans: &[Plan],
        lead: usize,
        n: usize,
        want: &Want,
        fits: &(dyn Fn(&Word, &Plan, &[u16], usize) -> Option<(usize, Fit)> + Sync),
        found: &mut Vec<Found>,
    ) {
        let first = self
            .docs
            .partition_point(|d| (d.start as usize) < n * BLOCK);
        let last = self
            .docs
            .partition_point(|d| (d.start as usize) < (n + 1) * BLOCK);
        if first == last {
            return;
        }
        let (from, to) = (self.docs[first].start as usize, self.end(last - 1));
        let mut doc = first;
        let mut best: Option<(usize, Fit)> = None;
        let mut close = |doc: usize, best: &mut Option<(usize, Fit)>| {
            let Some((_, f)) = best.take() else { return };
            let e = self.docs[doc].e;
            let (from, to) = (self.docs[doc].start as usize, self.end(doc));
            let mut grade = f.grade;
            for (i, w) in q.words.iter().enumerate().filter(|(i, _)| *i != lead) {
                let mut least = None;
                plans[i].run(&self.class, from, to, |at| {
                    if let Some((_, f)) = fits(w, &plans[i], &self.code[..to], at) {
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
        plans[lead].run(&self.class, from, to, |at| {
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
            if let Some((p, f)) = fits(&q.words[lead], &plans[lead], &self.code[..end], at)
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

    fn share(&self, s: &Set) -> f64 {
        let n: u64 = (0..=255u8)
            .filter(|c| s.has(*c))
            .map(|c| u64::from(self.often[usize::from(c)]))
            .sum();
        n as f64 / self.code.len().max(1) as f64
    }

    fn plan(&self, w: &Word, loose: bool) -> Plan {
        if !loose {
            let c: Vec<u8> = w.units.iter().map(|u| class(*u)).collect();
            let rare =
                |i: usize| f64::from(self.often[usize::from(c[i])]) / self.code.len().max(1) as f64;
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
        };
        let q = Query::new(typed).unwrap();
        s.search(&q, &want).iter().map(|f| f.entry.id).collect()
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
}
