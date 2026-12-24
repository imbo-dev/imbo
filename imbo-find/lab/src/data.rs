//! Messages made of public text, as long as the real ones are and as mixed: the lengths are the
//! percentiles read from the hosted database on 2026-12-24, over a third of the characters Chinese.

use std::fmt::Write as _;
use std::fs;

use imbo_find::table;

pub struct Msg {
    pub id: i64,
    pub chat: u32,
    pub from: u32,
    pub at: u32,
    pub body: String,
}

pub struct Ask {
    pub kind: String,
    pub typed: String,
}

pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

const LENGTHS: [(f64, f64); 9] = [
    (0., 2.),
    (0.1, 34.),
    (0.25, 91.),
    (0.5, 232.),
    (0.75, 497.),
    (0.9, 929.),
    (0.95, 1387.),
    (0.99, 3042.),
    (1., 17191.),
];

fn length(d: &mut Dice) -> usize {
    let u = d.unit();
    let i = LENGTHS
        .iter()
        .rposition(|l| l.0 <= u)
        .unwrap()
        .min(LENGTHS.len() - 2);
    let ((a, x), (b, y)) = (LENGTHS[i], LENGTHS[i + 1]);
    (x.ln() + (y.ln() - x.ln()) * (u - a) / (b - a)).exp() as usize
}

pub fn generate(corpus: &str, out: &str, count: usize) {
    let read = |name: &str| -> Vec<String> {
        let text = fs::read_to_string(format!("{corpus}/{name}.txt")).unwrap();
        let clean = |l: &str| {
            l.replace("\\n", " ")
                .replace(['|', '\t'], " ")
                .trim()
                .to_owned()
        };
        text.lines()
            .map(clean)
            .filter(|l| l.chars().count() > 3)
            .collect()
    };
    let from = [read("docs"), read("wiki"), read("cmn"), read("eng")];
    let mut d = Dice::new(0x1234_5678_9abc_def1);
    let mut file = String::new();
    let (mut chars, mut han) = (0usize, 0usize);
    // A few chats have most of the messages
    let chat = |d: &mut Dice| (d.unit().powi(3) * 400.) as u32;
    for id in 0..count {
        let want = length(&mut d);
        let mut body = String::new();
        let mut n = 0;
        while n < want {
            let lines = &from[[0, 0, 0, 3, 3, 1, 2, 3][d.below(8)]];
            let line = &lines[d.below(lines.len())];
            let part: String = line.chars().take(want - n).collect();
            n += part.chars().count() + 1;
            if !body.is_empty() {
                body.push(if d.below(3) == 0 { '\u{1}' } else { ' ' });
            }
            body.push_str(&part);
        }
        chars += body.chars().count();
        han += body.chars().filter(|c| ('一'..='龥').contains(c)).count();
        let at = 1_700_000_000 + id as u32 * 150;
        writeln!(
            file,
            "{id}\t{}\t{}\t{at}\t{body}",
            chat(&mut d),
            d.below(30)
        )
        .unwrap();
    }
    fs::create_dir_all(out).unwrap();
    fs::write(format!("{out}/messages.tsv"), file).unwrap();
    println!(
        "{count} messages, {} characters each, {:.0}% Chinese",
        chars / count,
        han as f64 / chars as f64 * 100.
    );
}

pub fn load(dir: &str) -> Vec<Msg> {
    let text = fs::read_to_string(format!("{dir}/messages.tsv")).unwrap();
    text.lines()
        .map(|l| {
            let mut f = l.splitn(5, '\t');
            let mut next = || f.next().unwrap();
            Msg {
                id: next().parse().unwrap(),
                chat: next().parse().unwrap(),
                from: next().parse().unwrap(),
                at: next().parse().unwrap(),
                body: next().replace('\u{1}', "\n"),
            }
        })
        .collect()
}

pub fn load_asks(dir: &str) -> Vec<Ask> {
    let text = fs::read_to_string(format!("{dir}/asks.tsv")).unwrap();
    let ask = |l: &str| {
        let (kind, typed) = l.split_once('\t').unwrap();
        Ask {
            kind: kind.into(),
            typed: typed.into(),
        }
    };
    text.lines().map(ask).collect()
}

fn is_han(c: char) -> bool {
    ('一'..='龥').contains(&c)
}

fn said(c: char) -> Option<&'static str> {
    table::syllables(table::way(table::simple(c as u16))?).next()
}

pub fn asks(dir: &str) {
    let list = load(dir);
    let mut d = Dice::new(0xfeed_beef_1234_5677);
    let mut out = String::new();
    let mut run = |d: &mut Dice, n: usize, ok: fn(char) -> bool| -> String {
        loop {
            let text: Vec<char> = list[d.below(list.len())].body.chars().collect();
            let at = d.below(text.len());
            let part: Vec<char> = text[at..]
                .iter()
                .copied()
                .take_while(|c| ok(*c))
                .take(n)
                .collect();
            let head = at == 0 || is_han(text[at]) || !ok(text[at - 1]);
            if part.len() == n && head {
                return part.into_iter().collect();
            }
        }
    };
    let word = |d: &mut Dice| loop {
        let text = &list[d.below(list.len())].body;
        let words: Vec<&str> = text.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        let w = words[d.below(words.len())];
        if (3..=14).contains(&w.len()) {
            return w.to_owned();
        }
    };
    let slip = |d: &mut Dice, w: &str| {
        let mut w: Vec<char> = w.chars().collect();
        let i = 1 + d.below(w.len() - 2);
        match d.below(4) {
            0 => w.swap(i, i + 1),
            1 => drop(w.remove(i)),
            2 => w[i] = (b'a' + d.below(26) as u8) as char,
            _ => w.insert(i, (b'a' + d.below(26) as u8) as char),
        }
        w.into_iter().collect::<String>()
    };
    let mut put = |kind: &str, typed: String| writeln!(out, "{kind}\t{typed}").unwrap();
    for i in 0..100 {
        let d = &mut d;
        put("1 char", run(d, 1, is_han));
        put("2 chars", run(d, 2, is_han));
        put("4 chars", run(d, 4, is_han));
        let mut full = |d: &mut Dice, n| loop {
            let w = run(d, n, is_han);
            if let Some(s) = w.chars().map(said).collect::<Option<Vec<_>>>() {
                return s;
            }
        };
        put("pinyin 2", full(d, 2).concat());
        put("pinyin 4", full(d, 4).concat());
        let first = |s: Vec<&str>| s.iter().map(|s| &s[..1]).collect::<String>();
        put("initials 2", first(full(d, 2)));
        put("initials 3", first(full(d, 3)));
        put("initials 4", first(full(d, 4)));
        let half = full(d, 2);
        put("half", format!("{}{}", half[0], &half[1][..1]));
        let w = run(d, 2, is_han);
        let s = w.chars().nth(1).and_then(said).unwrap_or("de");
        put("mixed", format!("{}{s}", w.chars().next().unwrap()));
        put("word", word(d));
        put("two words", format!("{} {}", word(d), run(d, 2, is_han)));
        let long = loop {
            let w = word(d);
            if w.len() >= 6 {
                break w;
            }
        };
        put("typing", long[..1 + i % 6].to_owned());
        put("word slip", slip(d, &long));
        let w = run(d, 4, is_han);
        let mut c: Vec<char> = w.chars().collect();
        c.remove(1 + d.below(2));
        put("char missing", c.into_iter().collect());
        put(
            "none",
            format!("{}{}", run(d, 2, is_han), run(d, 3, is_han)),
        );
    }
    fs::write(format!("{dir}/asks.tsv"), out).unwrap();
}
