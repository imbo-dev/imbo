//! Whether the right message comes up: `asks.tsv` says for each query which of `texts.tsv` it is.

use std::collections::BTreeMap;

use imbo_find::{Entry, Parts, Query, Stream, Want};

#[test]
fn the_right_ones_come_first() {
    let texts: BTreeMap<i64, &str> = include_str!("texts.tsv")
        .lines()
        .map(|l| l.split_once('\t').unwrap())
        .map(|(id, text)| (id.parse().unwrap(), text))
        .collect();
    let mut stream = Stream::new();
    for (id, text) in &texts {
        let e = Entry {
            id: *id,
            at: *id as u32,
            ..Entry::default()
        };
        stream.push(e, text);
    }
    let parts = Parts::new(vec![stream.part()]);
    let want = Want {
        most: 10,
        keep: &|_| true,
        boost: &|_| 0,
        threads: 1,
        stop: None,
    };
    let mut score: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    let mut wrong = Vec::new();
    for line in include_str!("asks.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
    {
        let f: Vec<&str> = line.split('\t').collect();
        let ids = |s: &str| -> Vec<i64> {
            let all = s.trim_end_matches('!').split(',').filter(|s| !s.is_empty());
            all.map(|s| s.trim_end_matches('!').parse().unwrap())
                .collect()
        };
        let (wanted, never) = (ids(f[2]), ids(f.get(3).unwrap_or(&"")));
        let first = f[2].contains('!');
        let got: Vec<i64> = Query::new(f[1])
            .map(|q| parts.find(&q, &want, |e| Some(texts[&e.id].to_owned())))
            .unwrap_or_default()
            .iter()
            .map(|(e, _)| e.id)
            .collect();
        let right = if wanted.is_empty() && never.is_empty() {
            got.is_empty()
        } else {
            wanted.iter().all(|w| got.contains(w))
                && (!first || got.first() == wanted.first())
                && !never.iter().any(|n| got.contains(n))
        };
        let s = score.entry(f[0]).or_default();
        s.1 += 1;
        s.0 += u32::from(right);
        if !right {
            wrong.push(format!("{}\t{}\twanted {}\tgot {got:?}", f[0], f[1], f[2]));
        }
    }
    let (right, all) = score.values().fold((0, 0), |a, s| (a.0 + s.0, a.1 + s.1));
    println!("{right} of {all}: {score:?}\n{}", wrong.join("\n"));
    assert!(wrong.is_empty(), "{} of {all} wrong", wrong.len());
}
