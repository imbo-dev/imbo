//! What the desktop app does now, and an SQLite full-text index in its place.

use std::fs;
use std::time::Instant;

use imbo_find::{Query, table};
use rusqlite::{Connection, params};

use crate::data::{self, Msg};
use crate::time;

fn open(dir: &str, name: &str, list: &[Msg]) -> Connection {
    let path = format!("{dir}/{name}.db");
    for end in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{path}{end}"));
    }
    let c = Connection::open(&path).unwrap();
    c.pragma_update(None, "journal_mode", "WAL").unwrap();
    c.pragma_update(None, "synchronous", "NORMAL").unwrap();
    c.execute_batch(
        "CREATE TABLE messages (id INTEGER PRIMARY KEY, chat INTEGER, json TEXT, text TEXT); BEGIN",
    )
    .unwrap();
    let mut put = c
        .prepare("INSERT INTO messages VALUES (?1, ?2, ?3, ?4)")
        .unwrap();
    for m in list {
        // The app keeps the whole message as JSON beside the words
        let json = format!(
            "{{\"id\":{},\"body\":{:?},\"rest\":\"{}\"}}",
            m.id,
            m.body,
            "x".repeat(400)
        );
        put.execute(params![m.id, m.chat, json, m.body.to_lowercase()])
            .unwrap();
    }
    drop(put);
    c.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    c
}

fn size(dir: &str, name: &str) -> f64 {
    fs::metadata(format!("{dir}/{name}.db")).unwrap().len() as f64 / 1e6
}

pub fn like(dir: &str) {
    let c = open(dir, "like", &data::load(dir));
    println!("instr: {:.0} MB", size(dir, "like"));
    let mut find = c
        .prepare("SELECT json FROM messages WHERE instr(text, ?1) > 0 ORDER BY id DESC LIMIT 50")
        .unwrap();
    time(&data::load_asks(dir), |ask| {
        let rows = find
            .query_map([ask.typed.to_lowercase()], |r| r.get::<_, String>(0))
            .unwrap();
        rows.count()
    });
}

fn is_han(c: u16) -> bool {
    table::way(c).is_some()
}

fn letter(c: u16) -> char {
    char::from_u32(u32::from(c)).unwrap_or('?')
}

/// The first letters something may be typed with.
fn keys(c: u16) -> Vec<char> {
    match table::way(c) {
        Some(w) => {
            let mut k: Vec<char> = table::syllables(w)
                .map(|s| s.chars().next().unwrap())
                .collect();
            k.sort_unstable();
            k.dedup();
            k
        }
        None => vec![letter(c)],
    }
}

fn tokens(text: &str) -> String {
    let u: Vec<u16> = imbo_find::units(text).iter().map(|u| u.code).collect();
    let mut all: Vec<String> = Vec::new();
    for (i, c) in u.iter().enumerate().filter(|(_, c)| **c > 1) {
        if is_han(*c) {
            all.push(letter(*c).to_string());
            if let Some((a, b)) = u
                .get(i + 1)
                .and_then(|n| table::way(*c).zip(table::way(*n)))
            {
                for a in table::syllables(a) {
                    all.extend(table::syllables(b).map(|b| format!("·{a}0{b}")));
                }
            }
        }
        if let Some([a, b, c]) = u.get(i..i + 3).filter(|w| w.iter().all(|c| *c > 1)) {
            for a in keys(*a) {
                for b in keys(*b) {
                    all.extend(keys(*c).into_iter().map(|c| format!("{a}{b}{c}")));
                }
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    all.join(" ")
}

#[derive(Clone)]
enum Step {
    Char(char),
    Key(char),
    Said(&'static str),
    Begun(String),
}

/// Each way to read a word, as what the index would hold for it.
fn paths(w: &[u16]) -> Vec<Vec<Step>> {
    let all: Vec<&'static str> = {
        let mut a: Vec<_> = (0..table::WAYS).flat_map(table::syllables).collect();
        a.sort_unstable();
        a.dedup();
        a
    };
    let mut out = Vec::new();
    fn go(w: &[u16], all: &[&'static str], path: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
        if out.len() >= 12 {
            return;
        }
        let Some(c) = w.first() else {
            return out.push(path.clone());
        };
        if is_han(*c) {
            path.push(Step::Char(letter(*c)));
            go(&w[1..], all, path, out);
            path.pop();
            return;
        }
        let run: String = w
            .iter()
            .map(|c| letter(*c))
            .take_while(char::is_ascii_lowercase)
            .collect();
        for s in all
            .iter()
            .rev()
            .filter(|s| s.len() > 1 && run.starts_with(**s))
        {
            path.push(Step::Said(s));
            go(&w[s.len()..], all, path, out);
            path.pop();
        }
        if run.len() == w.len()
            && run.len() > 1
            && all
                .iter()
                .any(|s| s.len() > run.len() && s.starts_with(&run))
        {
            path.push(Step::Begun(run.clone()));
            out.push(path.clone());
            path.pop();
        }
        path.push(Step::Key(letter(*c)));
        go(&w[1..], all, path, out);
        path.pop();
    }
    go(w, &all, &mut Vec::new(), &mut out);
    out
}

/// `None` when the index can't narrow it down.
fn ask(w: &[u16]) -> Option<String> {
    ask_as(w, false)
}

fn ask_as(w: &[u16], numbers: bool) -> Option<String> {
    let mut any = Vec::new();
    for path in paths(w) {
        let mut and: Vec<String> = Vec::new();
        let said = |s: &Step| match s {
            Step::Char(c) => table::way(*c as u16)
                .and_then(|w| table::syllables(w).next())
                .map(String::from),
            Step::Said(s) => Some((*s).to_owned()),
            _ => None,
        };
        for s in &path {
            if let Step::Char(c) = s {
                and.push(format!("\"{c}\""));
            }
        }
        for two in path.windows(2) {
            match (said(&two[0]), &two[1]) {
                (Some(a), Step::Begun(b)) if numbers => and.push(format!("\"·{a}0{}*\"", &b[..1])),
                (Some(a), Step::Key(b)) if numbers => and.push(format!("\"·{a}0{b}*\"")),
                (Some(a), Step::Begun(b)) => and.push(format!("\"·{a}0{b}\" *")),
                (Some(a), b) => and.extend(said(b).map(|b| format!("\"·{a}0{b}\""))),
                _ => {}
            }
        }
        for three in path.windows(3) {
            let k: String = three
                .iter()
                .map(|s| match s {
                    Step::Char(c) => keys(*c as u16)[0],
                    Step::Key(c) => *c,
                    Step::Said(s) => s.chars().next().unwrap(),
                    Step::Begun(s) => s.chars().next().unwrap(),
                })
                .collect();
            and.push(format!("\"{k}\""));
        }
        if and.is_empty() {
            return None;
        }
        any.push(format!("({})", and.join(" AND ")));
    }
    Some(format!("({})", any.join(" OR ")))
}

pub fn fts(dir: &str) {
    let list = data::load(dir);
    let c = open(dir, "fts", &list);
    let before = size(dir, "fts");
    c.execute_batch(
        "CREATE VIRTUAL TABLE words USING fts5(t, content='', contentless_delete=1, detail=none, tokenize='ascii');
         INSERT INTO words(words, rank) VALUES('secure-delete', 1); BEGIN",
    )
    .unwrap();
    let t = Instant::now();
    let mut put = c
        .prepare("INSERT INTO words(rowid, t) VALUES (?1, ?2)")
        .unwrap();
    let mut fold = 0.;
    for m in &list {
        let t = Instant::now();
        let w = tokens(&m.body);
        fold += t.elapsed().as_secs_f64();
        put.execute(params![m.id, w]).unwrap();
    }
    c.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let took = t.elapsed().as_secs_f64();
    println!(
        "fts5: built in {took:.1} s ({fold:.1} s of it making tokens), {:.0} MB on top of {before:.0} MB",
        size(dir, "fts") - before
    );
    let t = Instant::now();
    for m in &list[..200] {
        put.execute(params![m.id + 10_000_000, tokens(&m.body)])
            .unwrap();
    }
    println!(
        "one more message, each its own write: {:.0} us",
        t.elapsed().as_secs_f64() * 1e6 / 200.
    );
    c.execute("DELETE FROM words WHERE rowid >= 10000000", [])
        .unwrap();
    let mut by_word = c
        .prepare(
            "SELECT m.text, m.id FROM (SELECT rowid AS id FROM words WHERE words MATCH ?1
             ORDER BY rowid DESC LIMIT 3000) w CROSS JOIN messages m ON m.id = w.id",
        )
        .unwrap();
    let mut newest = c
        .prepare("SELECT text, id FROM messages ORDER BY id DESC")
        .unwrap();
    time(&data::load_asks(dir), |a| {
        let Some(q) = Query::new(&a.typed) else {
            return 0;
        };
        let parts: Vec<_> = q.words.iter().filter_map(|w| ask(&w.units)).collect();
        let mut rows = match parts.is_empty() {
            true => newest.query([]).unwrap(),
            false => by_word.query([parts.join(" AND ")]).unwrap(),
        };
        let mut n = 0;
        while let Some(r) = rows.next().unwrap() {
            n += usize::from(q.judge(r.get_ref(0).unwrap().as_str().unwrap()).is_some());
            if n == 200 {
                break;
            }
        }
        n
    });
}

/// What a Postgres index would hold: the tokens as numbers, and each query as a condition on them.
pub fn postgres(dir: &str) {
    use std::fmt::Write as _;
    use std::hash::{DefaultHasher, Hash, Hasher};
    let number = |t: &str| {
        let mut h = DefaultHasher::new();
        t.hash(&mut h);
        h.finish() as i32
    };
    let mut out = String::new();
    for m in data::load(dir) {
        let words = tokens(&m.body);
        let mut n: Vec<i32> = words
            .split(' ')
            .filter(|w| !w.is_empty())
            .map(number)
            .collect();
        // Arrays have no "begins with", so a syllable and the first letter after it are one more
        for w in words.split(' ').filter(|w| w.starts_with('·')) {
            let (a, b) = w.split_once('0').unwrap();
            n.push(number(&format!("{a}0{}*", &b[..1])));
        }
        n.sort_unstable();
        n.dedup();
        let n: Vec<String> = n.iter().map(i32::to_string).collect();
        let body = m
            .body
            .replace('\\', "\\\\")
            .replace('\n', "\\n")
            .replace('\t', " ");
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{{{}}}",
            m.id,
            m.chat,
            m.from,
            body,
            n.join(",")
        )
        .unwrap();
    }
    fs::write(format!("{dir}/pg.tsv"), out).unwrap();
    let mut sql = String::new();
    for a in data::load_asks(dir).iter().step_by(4) {
        let Some(q) = Query::new(&a.typed) else {
            continue;
        };
        let conds: Vec<String> = q
            .words
            .iter()
            .filter_map(|w| ask_as(&w.units, true))
            .map(|c| {
                // "a" AND "b" OR ... is already the shape query_int wants
                let mut o = String::new();
                for (i, part) in c.split('"').enumerate() {
                    if i % 2 == 1 {
                        write!(o, "{}", number(part)).unwrap();
                    } else {
                        o.push_str(&part.replace("AND", "&").replace("OR", "|").replace('*', ""));
                    }
                }
                o
            })
            .collect();
        writeln!(sql, "{}\t{}\t{}", a.kind, a.typed, conds.join(" & ")).unwrap();
    }
    fs::write(format!("{dir}/pg-asks.tsv"), sql).unwrap();
}
