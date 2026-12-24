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
//! | `{"do":"find","q":…,"most":50,"kinds":[…],"chats":[…],"from":[…],"not":[…],"since":…,"until":…}` | `{"rows":[[id,kind],…]}`, more than `most` |
//! | `{"do":"mark","q":…,"most":50,"rows":[[id,at,kind,text],…]}` | `{"rows":[[id,kind,[[from,to],…]],…]}`, best first |
//! | `{"do":"names","q":…,"names":[…]}` | `{"rows":[[place,[[from,to],…]],…]}`, best first |
//!
//! `at` is in seconds, `kind` and `from` are whatever numbers the app gives them, and `not` are
//! those left out. A row given twice counts once. Whatever goes wrong comes back as `{"error":…}`.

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
        rows: Vec<(i64, u32, u32, String)>,
    },
    Names {
        q: String,
        names: Vec<String>,
    },
}

#[derive(Deserialize)]
struct Find {
    q: String,
    #[serde(default = "most")]
    most: usize,
    kinds: Option<HashSet<u32>>,
    chats: Option<HashSet<u32>>,
    from: Option<HashSet<u32>>,
    #[serde(default)]
    not: HashSet<u32>,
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

fn wanted<'a>(most: usize, keep: &'a (dyn Fn(&Entry) -> bool + Sync)) -> Want<'a> {
    Want {
        most,
        keep,
        boost: &|_| 0,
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
                        && !f.not.contains(&e.from)
                        && (f.since..=f.until).contains(&e.at)
                };
                let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
                let hits = Parts::new(vec![s.part()]).hits(&q, &wanted(f.most, &keep));
                let rows: Vec<_> = hits.iter().map(|h| (h.entry.id, h.entry.kind)).collect();
                json!({ "rows": rows })
            }
            Ask::Mark { q, most, rows } => {
                let Some(q) = Query::new(&q) else {
                    return nothing();
                };
                let found = rows.iter().map(|(id, at, kind, _)| Found {
                    entry: Entry {
                        id: *id,
                        at: *at,
                        kind: *kind,
                        ..Entry::default()
                    },
                    grade: 0,
                });
                let text = |e: &Entry| {
                    let row = rows.iter().find(|r| (r.0, r.2) == (e.id, e.kind))?;
                    Some(row.3.clone())
                };
                let shown = best(&q, &wanted(most, &|_| true), found.collect(), text);
                let rows: Vec<_> = shown
                    .iter()
                    .map(|(e, m)| (e.id, e.kind, m.utf16(&text(e).unwrap_or_default())))
                    .collect();
                json!({ "rows": rows })
            }
            Ask::Names { q, names } => {
                let Some(q) = Query::new(&q) else {
                    return nothing();
                };
                let mut found: Vec<_> = names
                    .iter()
                    .enumerate()
                    .filter_map(|(i, n)| Some((q.judge(n)?, i, n)))
                    .collect();
                found.sort_by_key(|(m, i, _)| (m.rank, *i));
                let rows: Vec<_> = found.iter().map(|(m, i, n)| (i, m.utf16(n))).collect();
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
        let mark = json!({ "do": "mark", "q": "hdfb", "rows": [[1, 100, 0, "👍 今天灰度发布"]] });
        assert_eq!(call(f, mark), json!({ "rows": [[1, 0, [[5, 9]]]] }));
        let names = json!({ "do": "names", "q": "zs", "names": ["李四", "张三", "zs-bot"] });
        assert_eq!(
            call(f, names),
            json!({ "rows": [[2, [[0, 2]]], [1, [[0, 2]]]] })
        );
        assert!(call(f, json!({ "do": "sing" }))["error"].is_string());
        // SAFETY: closed once.
        unsafe { imbo_find_close(f) };
    }
}
