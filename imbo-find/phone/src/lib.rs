//! [`imbo_find`] behind one function that takes JSON and gives JSON, so that Swift and Kotlin each
//! need a dozen lines and all else is written once. The app reads its own database: it hands over
//! rows to look through, gets back which ones to read again, and hands those over for what to light
//! up. Positions are in UTF-16 units, as JavaScript counts.
//!
//! ```c
//! void *imbo_find_open(void);
//! char *imbo_find_call(void *finder, const char *json); // give it to imbo_find_free afterwards
//! void imbo_find_free(char *json);
//! void imbo_find_close(void *finder);
//! ```
//!
//! | Sent | Answered |
//! | --- | --- |
//! | `{"do":"add","rows":[[id,chat,from,at,kind,text],…]}` | `{"count":…,"bytes":…}` |
//! | `{"do":"find","q":…,"most":50,"me":…,"kinds":[…],"chats":[…],"from":[…],"not":[…],"direct":[…],"since":…,"until":…}` | `{"rows":[[id,kind],…]}`, more than `most` |
//! | `{"do":"mark","q":…,"most":50,"me":…,"rows":[[id,chat,at,kind,text],…]}` | `{"rows":[[id,kind,[[from,to],…],rank],…]}`, best first |
//! | `{"do":"names","q":…,"names":[…]}` | `{"rows":[[place,[[from,to],…]],…]}`, best first |
//! | `{"do":"light","q":…,"text":…,"pieces":[…]}` | `{"rows":[[[from,to],…],…]}`, a row for each piece |
//!
//! `at` is in seconds, `kind` and `from` are whatever numbers the app gives them. `not` are left
//! out, except in the chats named in `direct`. `me` is who is asking: a chat they say more in counts
//! as newer, as on the server. Rows can be added in any order, and one given twice counts once. To
//! show what the server found among what is here, give both to one `mark`. A name with a slip in it
//! is given only when there is no other. `pieces` are what `text` is drawn in, such as a message's
//! paragraphs without their marks: no rows when it isn't found in `text`. Whatever goes wrong comes
//! back as `{"error":…}`.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use imbo_find::{Entry, Found, Parts, Query, Stream, Want, best};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Default)]
pub struct Finder(Mutex<Stream>);

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
enum Ask {
    Add {
        rows: Vec<(i64, u32, u32, u32, u32, String)>,
    },
    Find(Box<Find>),
    Mark {
        q: String,
        #[serde(default = "most")]
        most: usize,
        me: Option<u32>,
        rows: Vec<(i64, u32, u32, u32, String)>,
    },
    Names {
        q: String,
        names: Vec<String>,
    },
    Light {
        q: String,
        text: String,
        pieces: Vec<String>,
    },
}

#[derive(Deserialize)]
struct Find {
    q: String,
    #[serde(default = "most")]
    most: usize,
    me: Option<u32>,
    kinds: Option<HashSet<u32>>,
    chats: Option<HashSet<u32>>,
    from: Option<HashSet<u32>>,
    #[serde(default)]
    not: HashSet<u32>,
    #[serde(default)]
    direct: HashSet<u32>,
    #[serde(default)]
    since: u32,
    #[serde(default = "never")]
    until: u32,
}

fn most() -> usize {
    50
}

fn never() -> u32 {
    u32::MAX
}

fn wanted<'a>(
    most: usize,
    keep: &'a (dyn Fn(&Entry) -> bool + Sync),
    boost: &'a (dyn Fn(u32) -> u32 + Sync),
) -> Want<'a> {
    Want {
        most,
        keep,
        boost,
        threads: 2,
        stop: None,
    }
}

impl Finder {
    pub fn call(&self, asked: &str) -> Value {
        let ask = match serde_json::from_str(asked) {
            Ok(a) => a,
            Err(e) => return json!({ "error": e.to_string() }),
        };
        match catch_unwind(AssertUnwindSafe(|| self.answer(ask))) {
            Ok(v) => v,
            Err(_) => json!({ "error": "it broke" }),
        }
    }

    fn answer(&self, ask: Ask) -> Value {
        let nothing = || json!({ "rows": [] });
        match ask {
            Ask::Add { rows } => {
                let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
                for (id, chat, from, at, kind, text) in rows {
                    let e = Entry {
                        id,
                        chat,
                        from,
                        at,
                        kind,
                    };
                    s.push(e, &text);
                }
                json!({ "count": s.len(), "bytes": s.size() })
            }
            Ask::Find(f) => {
                let Some(q) = Query::new(&f.q) else {
                    return nothing();
                };
                let among = |set: &Option<HashSet<u32>>, n: u32| {
                    set.as_ref().is_none_or(|s| s.contains(&n))
                };
                let keep = |e: &Entry| {
                    among(&f.kinds, e.kind)
                        && among(&f.chats, e.chat)
                        && among(&f.from, e.from)
                        && (!f.not.contains(&e.from) || f.direct.contains(&e.chat))
                        && (f.since..=f.until).contains(&e.at)
                };
                let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
                let parts = Parts::new(vec![s.part()]);
                let newer = f.me.map(|me| parts.newer(me)).unwrap_or_default();
                let boost = |chat| newer.get(&chat).copied().unwrap_or(0);
                let hits = parts.hits(&q, &wanted(f.most, &keep, &boost));
                let rows: Vec<_> = hits.iter().map(|h| (h.entry.id, h.entry.kind)).collect();
                json!({ "rows": rows })
            }
            Ask::Mark { q, most, me, rows } => {
                let Some(q) = Query::new(&q) else {
                    return nothing();
                };
                let newer = me.map(|me| {
                    let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
                    Parts::new(vec![s.part()]).newer(me)
                });
                let newer = newer.unwrap_or_default();
                let boost = |chat| newer.get(&chat).copied().unwrap_or(0);
                let found = rows.iter().map(|(id, chat, at, kind, _)| Found {
                    entry: Entry {
                        id: *id,
                        chat: *chat,
                        at: *at,
                        kind: *kind,
                        ..Entry::default()
                    },
                    grade: 0,
                });
                let text = |e: &Entry| {
                    let row = rows.iter().find(|r| (r.0, r.3) == (e.id, e.kind))?;
                    Some(row.4.clone())
                };
                let want = Want {
                    threads: 1,
                    ..wanted(most, &|_| true, &boost)
                };
                let shown = best(&q, &want, found.collect(), text);
                let rows: Vec<_> = shown
                    .iter()
                    .map(|(e, m)| {
                        let at = m.utf16(&text(e).unwrap_or_default());
                        (e.id, e.kind, at, m.rank)
                    })
                    .collect();
                json!({ "rows": rows })
            }
            Ask::Names { q, names } => {
                let Some(q) = Query::new(&q) else {
                    return nothing();
                };
                let found = imbo_find::names(&q, names.iter().map(String::as_str));
                let rows: Vec<_> = found
                    .iter()
                    .map(|(i, m)| (i, m.utf16(&names[*i])))
                    .collect();
                json!({ "rows": rows })
            }
            Ask::Light { q, text, pieces } => {
                let found = Query::new(&q).and_then(|q| q.judge(&text).map(|m| (q, m)));
                let Some((q, mark)) = found else {
                    return nothing();
                };
                let rows: Vec<_> = pieces
                    .iter()
                    .map(|p| imbo_find::utf16(p, &q.light(&mark, p)))
                    .collect();
                json!({ "rows": rows })
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn imbo_find_open() -> *mut Finder {
    Box::into_raw(Box::new(Finder(Mutex::new(Stream::new()))))
}

/// # Safety
/// `finder` is from `imbo_find_open` and not closed; `json` ends in a zero byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn imbo_find_call(finder: *const Finder, json: *const c_char) -> *mut c_char {
    // SAFETY: as asked of the caller.
    let (finder, json) = unsafe { (&*finder, CStr::from_ptr(json)) };
    let answer = finder.call(&json.to_string_lossy()).to_string();
    // JSON has no zero bytes: they are written \u0000
    CString::new(answer).unwrap_or_default().into_raw()
}

/// # Safety
/// `json` is from `imbo_find_call` and freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn imbo_find_free(json: *mut c_char) {
    if !json.is_null() {
        // SAFETY: as asked of the caller.
        drop(unsafe { CString::from_raw(json) });
    }
}

/// # Safety
/// `finder` is from `imbo_find_open`, closed once, and no call on it is running.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn imbo_find_close(finder: *mut Finder) {
    if !finder.is_null() {
        // SAFETY: as asked of the caller.
        drop(unsafe { Box::from_raw(finder) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(finder: *mut Finder, ask: Value) -> Value {
        let ask = CString::new(ask.to_string()).unwrap();
        // SAFETY: open, zero-ended, and freed once.
        unsafe {
            let got = imbo_find_call(finder, ask.as_ptr());
            let answer = serde_json::from_str(&CStr::from_ptr(got).to_string_lossy()).unwrap();
            imbo_find_free(got);
            answer
        }
    }

    #[test]
    fn from_rows_to_what_to_light_up() {
        let f = imbo_find_open();
        let add = json!({ "do": "add", "rows": [
            [1, 7, 1, 100, 0, "👍 今天灰度发布"],
            [2, 7, 2, 200, 0, "huidu.dev 上线"],
            [2, 7, 2, 200, 2, "灰度.pdf"],
            [3, 8, 3, 300, 0, "灰度先不发"],
        ]});
        assert_eq!(call(f, add)["count"], 4);
        let found = call(f, json!({ "do": "find", "q": "灰度" }));
        assert_eq!(found, json!({ "rows": [[3, 0], [2, 2], [1, 0]] }));
        let some = json!({ "do": "find", "q": "灰度", "kinds": [0], "chats": [7, 8], "not": [3], "until": 150 });
        assert_eq!(call(f, some), json!({ "rows": [[1, 0]] }));
        let mark =
            json!({ "do": "mark", "q": "hdfb", "rows": [[1, 7, 100, 0, "👍 今天灰度发布"]] });
        assert_eq!(call(f, mark), json!({ "rows": [[1, 0, [[5, 9]], 6]] }));
        // 1 says everything here in 9, and nobody else is heard there but the one in person
        let add = json!({ "do": "add", "rows": [
            [4, 9, 1, 250, 0, "灰度先停"],
            [5, 10, 3, 240, 0, "灰度继续"],
        ]});
        assert_eq!(call(f, add)["count"], 6);
        let mine =
            json!({ "do": "find", "q": "灰度", "kinds": [0], "me": 1, "not": [3], "direct": [10] });
        assert_eq!(call(f, mine), json!({ "rows": [[4, 0], [1, 0], [5, 0]] }));
        let mark = json!({ "do": "mark", "q": "灰度", "me": 1, "rows": [
            [3, 8, 300, 0, "灰度先不发"],
            [4, 9, 250, 0, "灰度先停"],
            [4, 9, 250, 0, "灰度先停"],
        ]});
        assert_eq!(
            call(f, mark),
            json!({ "rows": [[4, 0, [[0, 2]], 0], [3, 0, [[0, 2]], 0]] })
        );
        let names = json!({ "do": "names", "q": "zs", "names": ["李四", "张三", "zs-bot"] });
        assert_eq!(
            call(f, names),
            json!({ "rows": [[2, [[0, 2]]], [1, [[0, 2]]]] })
        );
        let light = json!({ "do": "light", "q": "huidu", "text": "👍 **灰度**开到 30%\n\n先别动",
            "pieces": ["👍 灰度开到 30%", "先别动"] });
        assert_eq!(call(f, light), json!({ "rows": [[[3, 5]], []] }));
        let none = json!({ "do": "light", "q": "全量", "text": "灰度", "pieces": ["灰度"] });
        assert_eq!(call(f, none), json!({ "rows": [] }));
        assert!(call(f, json!({ "do": "sing" }))["error"].is_string());
        // SAFETY: closed once.
        unsafe { imbo_find_close(f) };
    }
}
