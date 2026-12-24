//! Measures ways of searching on the same messages and the same queries.
//!
//!   find-lab gen <corpus dir> <out dir> <messages>    make up messages as long as the real ones
//!   find-lab ask <out dir>                            make up queries from them
//!   find-lab scan <out dir> <threads> [kind]          time this library
//!   find-lab like|fts <out dir>                       time another way

mod data;
mod fts;

use std::time::Instant;

use data::{Ask, Msg};
use imbo_find::{Entry, Parts, Query, Stream, Want};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| a.get(i).map_or("", String::as_str);
    match arg(0) {
        "gen" => data::generate(arg(1), arg(2), arg(3).parse().unwrap()),
        "ask" => data::asks(arg(1)),
        "scan" => scan(arg(1), arg(2).parse().unwrap_or(4), arg(3)),
        "like" => fts::like(arg(1)),
        "fts" => fts::fts(arg(1)),
        x => panic!("{x}?"),
    }
}

fn scan(dir: &str, threads: usize, kind: &str) {
    let list = data::load(dir);
    let mut s = Stream::new();
    let (t, before) = (Instant::now(), used());
    for m in &list {
        s.push(entry(m), &m.body);
    }
    let took = std::time::Duration::from_secs_f64((used() - before) / 1e3);
    let _ = t;
    println!(
        "stream: {} messages, built in {:.0} ms, {:.1} MB, {:.1} us a message",
        s.len(),
        took.as_secs_f64() * 1e3,
        s.size() as f64 / 1e6,
        took.as_secs_f64() * 1e6 / list.len() as f64
    );
    let all = Parts::new(vec![s.part()]);
    let mut asks = data::load_asks(dir);
    asks.retain(|a| a.kind.starts_with(kind));
    for threads in if threads > 1 {
        vec![1, threads]
    } else {
        vec![1]
    } {
        println!("-- {threads} thread(s)");
        let want = Want {
            most: 200,
            keep: &|_| true,
            boost: &|_| 0,
            threads,
            stop: None,
        };
        time(&asks, |ask| {
            let Some(q) = Query::new(&ask.typed) else {
                return 0;
            };
            let mut f = all.search(&q, &want);
            if f.len() < 10 {
                f.extend(all.nearly(&q, &want));
            }
            // What is shown is judged on the text itself, which also gives what to light up
            let shown = f
                .iter()
                .take(50)
                .filter(|f| q.judge(&list[f.entry.id as usize].body).is_some());
            shown.count()
        });
    }
}

pub fn entry(m: &Msg) -> Entry {
    Entry {
        id: m.id,
        chat: m.chat,
        from: m.from,
        at: m.at,
        kind: 0,
    }
}

#[repr(C)]
struct Spec(i64, i64);

unsafe extern "C" {
    fn clock_gettime(clock: i32, to: *mut Spec) -> i32;
}

/// Milliseconds of processor this process has used: what a query costs however busy the machine is.
fn used() -> f64 {
    let mut t = Spec(0, 0);
    // CLOCK_PROCESS_CPUTIME_ID
    unsafe { clock_gettime(if cfg!(target_os = "macos") { 12 } else { 2 }, &mut t) };
    t.0 as f64 * 1e3 + t.1 as f64 / 1e6
}

/// Runs the queries for up to half a minute and prints how long each kind took.
pub fn time(asks: &[Ask], mut run: impl FnMut(&Ask) -> usize) {
    for ask in asks.iter().step_by(171) {
        run(ask); // warm up
    }
    let mut kinds: Vec<(&str, Vec<f64>, usize)> = Vec::new();
    let (mut all, mut wall) = (Vec::new(), Vec::new());
    let mut worst = (0., String::new());
    let begun = Instant::now();
    for ask in asks {
        if begun.elapsed().as_secs() >= 30 {
            println!("(stopped after {} of {})", all.len(), asks.len());
            break;
        }
        let (t, cpu) = (Instant::now(), used());
        let n = run(ask);
        let ms = used() - cpu;
        wall.push(t.elapsed().as_secs_f64() * 1e3);
        all.push(ms);
        if ms > worst.0 {
            worst = (ms, format!("{} {}", ask.kind, ask.typed));
        }
        let k = kinds
            .iter()
            .position(|k| k.0 == ask.kind)
            .unwrap_or_else(|| {
                kinds.push((&ask.kind, Vec::new(), 0));
                kinds.len() - 1
            });
        kinds[k].1.push(ms);
        kinds[k].2 += usize::from(n > 0);
    }
    let line = |name: &str, v: &mut Vec<f64>, hit: usize| {
        v.sort_by(f64::total_cmp);
        let p = |q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)];
        println!(
            "{name:<14} {:>4} asked {hit:>4} found   p50 {:>8.2}  p95 {:>8.2}  max {:>8.2} ms",
            v.len(),
            p(0.5),
            p(0.95),
            p(1.)
        );
    };
    let hits = kinds.iter().map(|k| k.2).sum();
    for (name, v, hit) in &mut kinds {
        line(name, v, *hit);
    }
    line("ALL, processor", &mut all, hits);
    line("ALL, clock", &mut wall, hits);
    println!("slowest: {:.2} ms {}", worst.0, worst.1);
}
