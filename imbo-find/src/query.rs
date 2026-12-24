//! What was typed, and what counts as finding it.

use std::ops::Range;

use crate::fold::{self, BREAK, Unit};
use crate::table;

/// How well a word fits, best first.
pub type Grade = u8;
/// Letter by letter, from the start of a word
pub const EXACT: Grade = 0;
/// From inside a word of letters
pub const INSIDE: Grade = 1;
/// Whole syllables
pub const READ: Grade = 2;
/// The last syllable only begun
pub const BEGUN: Grade = 3;
/// First letters
pub const FIRST: Grade = 4;
/// Something wrong or missing, and one worse for each
pub const NEAR: Grade = 6;

const MOST: usize = 100;

/// Some ways of reading a character, a bit each
type Ways = [u64; table::WAYS.div_ceil(64)];

struct Read {
    ways: Ways,
    next: u8,
    grade: Grade,
}

pub struct Word {
    pub units: Vec<u16>,
    /// From each letter on: which characters it may stand for, and where that leaves us
    read: Vec<Vec<Read>>,
    /// Edits forgiven, 0 to 2
    pub near: u8,
    /// Which letters it has, a bit each
    letters: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    /// Units it takes in the text
    pub len: usize,
    pub grade: Grade,
}

impl Word {
    fn new(units: Vec<u16>) -> Self {
        let n = units.len();
        let letters: Vec<u8> = units
            .iter()
            .map(|u| {
                u8::try_from(*u)
                    .ok()
                    .filter(u8::is_ascii_lowercase)
                    .unwrap_or(0)
            })
            .collect();
        let read = (0..n).map(|i| reads(&letters, i)).collect();
        let latin = units.iter().all(|u| !fold::alone(*u));
        // Another digit is another number, not a slip
        let exact = |u: &u16| (48..58).contains(u) || (0x2100..0x2200).contains(u);
        let near = match n {
            _ if units.iter().any(exact) => 0,
            8.. if latin => 2,
            4.. if latin => 1,
            3.. if !latin => 1,
            _ => 0,
        };
        let letters = units.iter().fold(0, |m, c| m | 1u64 << (c & 63));
        Self {
            units,
            read,
            near,
            letters,
        }
    }

    /// Whether letters in it may be pinyin.
    pub fn spoken(&self) -> bool {
        self.read.iter().any(|r| !r.is_empty())
    }

    /// Whether it stands at `at`, as typed.
    pub fn stands(&self, text: &[u16], at: usize) -> bool {
        text.get(at..at + self.units.len())
            .is_some_and(|t| t.iter().zip(&self.units).all(|(t, u)| bare(*t) == *u))
    }

    /// The best way it fits the text from `at` on.
    pub fn fits(&self, text: &[u16], at: usize) -> Option<Fit> {
        if self.stands(text, at) {
            let head = text[at] >= 128 || !self.units[0].is_ascii_letter_or_digit();
            return Some(Fit {
                len: self.units.len(),
                grade: if head { EXACT } else { INSIDE },
            });
        }
        let mut now = States::one(0, EXACT);
        let mut best: Option<Fit> = None;
        for (len, t) in text[at..].iter().enumerate() {
            let mut then = States::default();
            let way = table::way(*t);
            for (i, grade) in now.list() {
                let i = usize::from(i);
                if bare(*t) == self.units[i] {
                    then.put(i as u8 + 1, grade);
                }
                let Some(way) = way else { continue };
                for r in &self.read[i] {
                    if r.ways[way / 64] >> (way % 64) & 1 == 1 {
                        then.put(r.next, grade.max(r.grade));
                    }
                }
            }
            if let Some(grade) = then.take(self.units.len() as u8)
                && best.is_none_or(|b| grade < b.grade)
            {
                best = Some(Fit {
                    len: len + 1,
                    grade,
                });
            }
            if then.n == 0 {
                break;
            }
            now = then;
        }
        best
    }

    /// What may stand at letter `i`, and where that leaves us.
    pub fn starts(&self, i: usize) -> Vec<(u8, Start)> {
        let own = (i as u8 + 1, Start::Unit(self.units[i]));
        let read = self.read[i].iter().map(|r| (r.next, Start::Ways(r.ways)));
        std::iter::once(own).chain(read).collect()
    }

    /// Classes that can start it with what may come next, for each way to read its first letters.
    pub fn openings(&self) -> Vec<(Vec<Start>, Vec<Start>)> {
        let mut out: Vec<(Vec<Start>, Vec<Start>)> = Vec::new();
        let starts = |i| self.starts(i);
        let mut nexts: Vec<u8> = starts(0).iter().map(|s| s.0).collect();
        nexts.sort_unstable();
        nexts.dedup();
        for next in nexts {
            let a = starts(0).into_iter().filter(|s| s.0 == next).map(|s| s.1);
            let b = if usize::from(next) < self.units.len() {
                starts(usize::from(next)).into_iter().map(|s| s.1).collect()
            } else {
                Vec::new()
            };
            out.push((a.collect(), b));
        }
        out
    }
}

pub enum Start {
    Unit(u16),
    Ways(Ways),
}

trait Ascii {
    fn is_ascii_letter_or_digit(&self) -> bool;
}

impl Ascii for u16 {
    fn is_ascii_letter_or_digit(&self) -> bool {
        *self < 128
    }
}

/// A letter that starts a word is kept 128 up in a stream.
pub fn bare(t: u16) -> u16 {
    if t < 256 { t & 127 } else { t }
}

/// Places reached in a word, each with its best grade.
#[derive(Default)]
struct States {
    n: usize,
    at: [(u8, Grade); 12],
}

impl States {
    fn one(i: u8, grade: Grade) -> Self {
        let mut s = Self::default();
        s.put(i, grade);
        s
    }

    fn put(&mut self, i: u8, grade: Grade) {
        for s in &mut self.at[..self.n] {
            if s.0 == i {
                s.1 = s.1.min(grade);
                return;
            }
        }
        if self.n < self.at.len() {
            self.at[self.n] = (i, grade);
            self.n += 1;
        }
    }

    fn list(&self) -> impl Iterator<Item = (u8, Grade)> {
        self.at[..self.n].iter().copied()
    }

    fn take(&mut self, i: u8) -> Option<Grade> {
        let k = self.at[..self.n].iter().position(|s| s.0 == i)?;
        let grade = self.at[k].1;
        self.n -= 1;
        self.at[k] = self.at[self.n];
        Some(grade)
    }
}

/// What the letters from `i` on can be read as.
fn reads(letters: &[u8], i: usize) -> Vec<Read> {
    let rest = &letters[i..];
    let run = rest.iter().take_while(|c| **c != 0).count();
    let rest = &rest[..run];
    let mut out: Vec<Read> = Vec::new();
    if rest.is_empty() {
        return out;
    }
    let mut put = |way: usize, len: usize, grade: Grade| {
        let next = (i + len) as u8;
        let k = out.iter().position(|r| r.next == next && r.grade == grade);
        let k = k.unwrap_or_else(|| {
            out.push(Read {
                ways: [0; _],
                next,
                grade,
            });
            out.len() - 1
        });
        out[k].ways[way / 64] |= 1 << (way % 64);
    };
    for way in 0..table::WAYS {
        for s in table::syllables(way) {
            let s = s.as_bytes();
            if s[0] != rest[0] {
                continue;
            }
            put(way, 1, FIRST);
            if s.len() > 2 && s[1] == b'h' && rest.get(1) == Some(&b'h') {
                put(way, 2, FIRST);
            }
            if s.len() > 1 && rest.starts_with(s) {
                put(way, s.len(), READ);
            } else if s.starts_with(rest) && rest.len() == letters.len() - i {
                let grade = match rest.len() {
                    1 => FIRST,
                    _ => BEGUN,
                };
                put(way, rest.len(), grade);
            }
        }
    }
    out
}

pub struct Query {
    pub words: Vec<Word>,
    /// As typed, separators kept, for telling what reads exactly like it
    typed: Vec<char>,
}

/// What was found in one text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// 0 is the best
    pub rank: u8,
    /// What to light up, in bytes, in order and apart from each other
    pub spans: Vec<Range<usize>>,
    /// How well each word fits
    grades: Vec<Grade>,
}

impl Mark {
    /// Whether a slip had to be forgiven.
    pub fn slipped(&self) -> bool {
        self.rank >= NEAR + 2
    }

    /// The spans as JavaScript counts: `text` is the one it was found in.
    pub fn utf16(&self, text: &str) -> Vec<(u32, u32)> {
        utf16(text, &self.spans)
    }
}

/// `spans` of `text`, in order and apart, as JavaScript counts.
pub fn utf16(text: &str, spans: &[Range<usize>]) -> Vec<(u32, u32)> {
    let (mut at, mut n) = (0, 0);
    let mut to = |end: usize| {
        n += text[at..end].encode_utf16().count() as u32;
        at = end;
        n
    };
    spans.iter().map(|s| (to(s.start), to(s.end))).collect()
}

impl Query {
    /// `None` when there is nothing in it to look for.
    pub fn new(typed: &str) -> Option<Self> {
        let mut words: Vec<Word> = Vec::new();
        let mut left = MOST;
        for part in typed.split_whitespace() {
            let units: Vec<u16> = fold::units(part).iter().map(|u| u.code).collect();
            for w in units.split(|u| *u == BREAK).filter(|w| !w.is_empty()) {
                let w = &w[..w.len().min(left)];
                left -= w.len();
                if !w.is_empty() && !words.iter().any(|o| o.units == w) {
                    words.push(Word::new(w.to_vec()));
                }
            }
        }
        let typed = fold::level(typed.trim());
        (!words.is_empty()).then_some(Self { words, typed })
    }

    /// What it finds in a text, if anything.
    pub fn judge(&self, text: &str) -> Option<Mark> {
        let units = fold::units(text);
        let codes: Vec<u16> = units.iter().map(Unit::kept).collect();
        let all: Vec<_> = self
            .words
            .iter()
            .map(|w| w.places(&codes, &units))
            .collect();
        let grades = all.iter().map(|l| l.iter().map(|f| f.1.grade).min());
        let grades: Vec<Grade> = grades.collect::<Option<_>>()?;
        let worst = grades.iter().copied().max().unwrap_or(EXACT);
        let written = worst <= INSIDE && has(&fold::level(text), &self.typed);
        let rank = match worst {
            EXACT if written => 0,
            EXACT => 1,
            INSIDE if written => 2,
            g => g + 2,
        };
        Some(Mark {
            rank,
            spans: spans(&units, all, &grades),
            grades,
        })
    }

    /// What to light up in a piece of the text `mark` is of: each word wherever it fits as well as
    /// it does in the whole.
    pub fn light(&self, mark: &Mark, piece: &str) -> Vec<Range<usize>> {
        let units = fold::units(piece);
        let codes: Vec<u16> = units.iter().map(Unit::kept).collect();
        let all = self
            .words
            .iter()
            .map(|w| w.places(&codes, &units))
            .collect();
        spans(&units, all, &mark.grades)
    }
}

/// Where to light up, in bytes, in order and apart. Written out inside a longer word is written out.
fn spans(units: &[Unit], all: Vec<Vec<(usize, Fit)>>, grades: &[Grade]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (found, best) in all.into_iter().zip(grades) {
        let well = |f: &(usize, Fit)| f.1.grade.max(INSIDE) == (*best).max(INSIDE);
        for (at, f) in found.into_iter().filter(well) {
            let (a, z) = (units[at], units[at + f.len - 1]);
            out.push(a.at as usize..z.at as usize + usize::from(z.len));
        }
    }
    out.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut apart: Vec<Range<usize>> = Vec::new();
    for s in out {
        match apart.last_mut() {
            Some(l) if s.start < l.end => l.end = l.end.max(s.end),
            _ => apart.push(s),
        }
    }
    apart
}

fn has(text: &[char], part: &[char]) -> bool {
    text.windows(part.len().max(1)).any(|w| w == part)
}

impl Word {
    /// Everywhere it fits, with slips only when it fits nowhere without. First letters read within
    /// a clause: in 21 分钟：错误率, `zc` is nothing.
    fn places(&self, text: &[u16], units: &[Unit]) -> Vec<(usize, Fit)> {
        let across = |at: usize, f: &Fit| {
            f.grade == FIRST && units[at + 1..at + f.len].iter().any(|u| u.clause)
        };
        let mut out: Vec<(usize, Fit)> = Vec::new();
        let mut at = 0;
        while at < text.len() {
            match self.fits(text, at).filter(|f| !across(at, f)) {
                Some(f) => {
                    out.push((at, f));
                    at += if f.grade <= INSIDE { f.len } else { 1 };
                }
                None => at += 1,
            }
        }
        if out.is_empty() {
            out = self.nearly(text);
        }
        out
    }

    /// Where it stands but for a slip or two, best first.
    pub fn nearly(&self, text: &[u16]) -> Vec<(usize, Fit)> {
        let mut out = Vec::new();
        if self.near == 0 {
            return out;
        }
        let latin = !fold::alone(self.units[0]);
        let mut at = 0;
        while at < text.len() {
            let starts = text[at] > BREAK && (!latin || text[at] >= 128);
            match starts.then(|| self.near_at(text, at)).flatten() {
                Some(f) => {
                    out.push((at, f));
                    at += f.len;
                }
                None => at += 1,
            }
        }
        out
    }

    /// Letters swapped, wrong, missing or too many; the text must start where the word does.
    pub fn near_at(&self, text: &[u16], at: usize) -> Option<Fit> {
        let (m, k) = (self.units.len(), usize::from(self.near));
        let end = text.len().min(at + m + k);
        let end = (at..end).find(|i| text[*i] <= BREAK).unwrap_or(end);
        let t = &text[at..end];
        if t.len() + k < m {
            return None;
        }
        // Most places fall here: more of its letters are nowhere near than slips could explain
        let bit = |c: u16| 1u64 << (c & 63);
        let there = t.iter().fold(0, |m, c| m | bit(bare(*c)));
        if (self.letters & !there).count_ones() as usize > k {
            return None;
        }
        const W: usize = MOST + 1;
        let far = (k + 1) as u8;
        let (mut two, mut one, mut row) = ([far; W], [far; W], [far; W]);
        for (j, x) in one[..=m.min(k)].iter_mut().enumerate() {
            *x = j as u8;
        }
        let mut best: Option<(u8, usize)> = None;
        for i in 1..=t.len() {
            let c = bare(t[i - 1]);
            row[0] = (i as u8).min(far);
            let (from, to) = (i.saturating_sub(k).max(1), (i + k).min(m));
            if from > 1 {
                row[from - 1] = far;
            }
            let mut least = row[0];
            for j in from..=to {
                let q = self.units[j - 1];
                let mut d = one[j - 1] + u8::from(c != q);
                d = d.min(one[j] + 1).min(row[j - 1] + 1);
                if i > 1 && j > 1 && c == self.units[j - 2] && bare(t[i - 2]) == q {
                    d = d.min(two[j - 2] + 1);
                }
                row[j] = d.min(far);
                least = least.min(row[j]);
            }
            if to < m {
                row[to + 1] = far;
            }
            if to == m && row[m] < far && best.is_none_or(|b| row[m] < b.0) {
                best = Some((row[m], i));
            }
            if least >= far {
                break;
            }
            (two, one, row) = (one, row, two);
        }
        // The whole word it stands in, not `receiv` of `receive`
        best.map(|(d, len)| Fit {
            len,
            grade: NEAR + d - 1,
        })
    }
}
