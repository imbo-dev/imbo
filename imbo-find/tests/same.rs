//! The stream must find what looking at every text one by one finds, no more and no less. Only a
//! text tells where a clause ends, so here a comma is read as the space it is in a stream.

use std::collections::BTreeSet;

use imbo_find::{Entry, Parts, Query, Stream, Want};

const BITS: &[&str] = &[
    "灰", "度", "发", "發", "布", "会", "行", "长", "重", "庆", "还", "单", "的", "了", "家", "女",
    "绿", "户", "话", "hui", "du", "h", "d", "fa", "user", "id", "Id", "_", " ", "-", "。", "，",
    "\n", "3", "00", "%", "Ａ", "é", "👍", "zh", "ch", "an", "g", "x", "i", "The ", "test", "tset",
];

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn text(&mut self, most: usize) -> String {
        (0..=self.below(most))
            .map(|_| BITS[self.below(BITS.len())])
            .collect()
    }
}

#[test]
fn the_stream_finds_what_reading_each_finds() {
    let mut d = Dice(0x9e37_79b9_7f4a_7c15);
    let (mut exactly, mut nearly) = (0, 0);
    for round in 0..20 {
        let texts: Vec<String> = (0..300).map(|_| d.text(30)).collect();
        // As one stretch, and as several in no order
        let mut streams: Vec<Stream> = (0..1 + round % 4).map(|_| Stream::new()).collect();
        for (i, t) in texts.iter().enumerate() {
            let e = Entry {
                id: i as i64,
                at: i as u32,
                ..Entry::default()
            };
            let n = streams.len();
            streams[d.below(n)].push(e, t);
        }
        let parts = Parts::new(streams.iter().map(Stream::part).collect());
        let want = Want {
            most: usize::MAX / 8,
            keep: &|_| true,
            boost: &|_| 0,
            threads: 1 + round % 3,
            stop: None,
        };
        for _ in 0..60 {
            let typed = d.text(4);
            let Some(q) = Query::new(&typed) else {
                continue;
            };
            let one_by_one = |slips: bool| -> BTreeSet<i64> {
                let ids = texts.iter().enumerate().filter(|(_, t)| {
                    q.judge(&t.replace('，', " "))
                        .is_some_and(|m| slips || !m.slipped())
                });
                ids.map(|(i, _)| i as i64).collect()
            };
            let ids =
                |f: Vec<imbo_find::Found>| f.iter().map(|f| f.entry.id).collect::<BTreeSet<_>>();
            let exact = ids(parts.search(&q, &want));
            assert_eq!(exact, one_by_one(false), "{typed:?}");
            // Forgiving slips word by word, reading each may take a word as pinyin and the next with a
            // slip; the stream looks for slips in all of them, so only what it finds is checked here
            let near = ids(parts.nearly(&q, &want));
            assert!(near.is_subset(&one_by_one(true)), "{typed:?}");
            (exactly, nearly) = (exactly + exact.len(), nearly + near.len());
        }
    }
    println!("{exactly} found as typed, {nearly} through a slip");
    assert!(exactly > 10_000 && nearly > 100);
}
