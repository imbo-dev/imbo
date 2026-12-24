//! What a search goes through (API-086, API-SEARCH-001). `imbo_find` lays the
//! messages of a conversation out the first time someone looks there and
//! reads every one of them on each search; this keeps them laid out, mostly
//! on disk, and up to date.
//!
//! None of it is worth keeping: it is made again from the database when the
//! server comes back. So a file is taken out of its folder as soon as it is
//! open, and the system gives the space back when nothing holds it any more,
//! whatever this process ends of. What a search shows is read from the
//! database once more, with who may see it.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use imbo_find::{Entry, Found, Part, Parts, Query, Stream, Want};
use sqlx::PgPool;
use tokio::sync::{OwnedMutexGuard, Semaphore};
use uuid::Uuid;

/// Letters a conversation keeps in memory, 3 bytes each; more go to disk.
const LOOSE: usize = 8 << 10;
/// Letters one file holds.
const FULL: usize = 1 << 20;
/// A number given out earlier shows up later when its transaction took
/// longer, so what is newer than this is read again each time.
const SETTLED: Duration = Duration::from_secs(60);
/// What nobody searched for this long is let go.
const IDLE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Searches going through messages at once.
const AT_ONCE: usize = 2;

/// `kind` of what somebody said, and of what happened.
pub const SAID: u32 = 0;
pub const EVENT: u32 = u32::MAX;

/// What a file is, going by its name, in the last two bits of its `kind`;
/// the others say which of its message's files it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    Other,
    Image,
    Video,
}

impl Sort {
    pub fn of(name: &str) -> Self {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        match ext.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "heic" | "heif" | "svg" | "bmp"
            | "tif" | "tiff" => Self::Image,
            "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => Self::Video,
            _ => Self::Other,
        }
    }

    pub fn kind(self, n: usize) -> u32 {
        (n as u32) << 2 | self as u32
    }
}

/// The file `kind` is of, and what it is.
pub fn file(kind: u32) -> (usize, Sort) {
    let sort = match kind & 3 {
        1 => Sort::Image,
        2 => Sort::Video,
        _ => Sort::Other,
    };
    ((kind >> 2) as usize, sort)
}

/// A file nobody else sees, read like memory.
struct Sheet {
    at: *mut libc::c_void,
    len: usize,
}

// SAFETY: the bytes never change once they are mapped.
unsafe impl Send for Sheet {}
unsafe impl Sync for Sheet {}

impl Sheet {
    fn write(dir: &Path, s: &Stream) -> std::io::Result<Self> {
        let path = dir.join(Uuid::new_v4().to_string());
        let mut open = std::fs::OpenOptions::new();
        let open = open.read(true).write(true).create_new(true).mode(0o600);
        let file = open.open(&path)?;
        std::fs::remove_file(&path)?;
        let mut out = std::io::BufWriter::with_capacity(1 << 16, &file);
        s.part().write(&mut out)?;
        out.flush()?;
        drop(out);
        let len = s.part().size();
        // SAFETY: a new mapping of a file that is this long and that nothing writes to again.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { at, len })
    }

    fn part(&self) -> Part<'_> {
        // SAFETY: mapped until this is dropped.
        let bytes = unsafe { std::slice::from_raw_parts(self.at.cast::<u8>(), self.len) };
        Part::read(bytes).expect("written by this process")
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        // SAFETY: mapped by `write`, and no part outlives this.
        unsafe { libc::munmap(self.at, self.len) };
    }
}

/// One conversation, laid out as far as it goes.
struct Laid {
    sheets: Vec<Arc<Sheet>>,
    /// After those
    loose: Arc<Stream>,
    files: Arc<Stream>,
    /// Everything up to this message is in `sheets` and `loose`, and what it
    /// carried up to the other in `files`
    said: i64,
    carried: i64,
    used: Instant,
}

impl Default for Laid {
    fn default() -> Self {
        Self {
            sheets: vec![],
            loose: Arc::new(Stream::new()),
            files: Arc::new(Stream::new()),
            said: 0,
            carried: 0,
            used: Instant::now(),
        }
    }
}

/// One conversation as a search sees it.
#[derive(Clone)]
pub struct Snapshot {
    sheets: Vec<Arc<Sheet>>,
    /// The last of each came in within `SETTLED`
    said: [Arc<Stream>; 2],
    files: [Arc<Stream>; 2],
}

type Chat = Arc<tokio::sync::Mutex<Laid>>;

pub struct Finder {
    dir: PathBuf,
    db: PgPool,
    chats: Mutex<HashMap<i64, Chat>>,
    searches: Arc<Semaphore>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    from_account: i32,
    created_at: DateTime<Utc>,
    text: String,
    event: bool,
}

impl Row {
    fn entry(&self, chat: i64, kind: u32) -> Entry {
        Entry {
            id: self.id,
            chat: chat as u32,
            from: self.from_account as u32,
            at: self.created_at.timestamp() as u32,
            kind,
        }
    }
}

const TEXTS: &str = "SELECT id, from_account, created_at, body AS text, event IS NOT NULL AS event
     FROM messages WHERE conversation_id = $1 AND id > $2 ORDER BY id";
const NAMES: &str = "SELECT m.id, m.from_account, m.created_at, f.name AS text, false AS event
     FROM messages m JOIN files f ON f.message_id = m.id
     WHERE m.conversation_id = $1 AND m.id > $2 ORDER BY m.id, f.created_at, f.id";

impl Laid {
    /// Reads what came since.
    async fn catch_up(&mut self, dir: &Path, db: &PgPool, chat: i64) -> anyhow::Result<Snapshot> {
        self.used = Instant::now();
        let settled = Utc::now() - SETTLED;
        // Whoever asked may go away while the next row is awaited; what was
        // read by then stays and the rest is read next time.
        let mut new = Stream::new();
        let mut rows = sqlx::query_as::<_, Row>(TEXTS)
            .bind(chat)
            .bind(self.said)
            .fetch(db);
        while let Some(r) = rows.try_next().await? {
            let e = r.entry(chat, if r.event { EVENT } else { SAID });
            if !new.is_empty() || r.created_at > settled {
                new.push(e, &r.text);
                continue;
            }
            Arc::make_mut(&mut self.loose).push(e, &r.text);
            self.said = r.id;
            if self.loose.units() >= FULL {
                self.put_away(dir)?;
            }
        }
        drop(rows);
        if self.loose.units() >= LOOSE {
            self.put_away(dir)?;
        }

        let mut named = Stream::new();
        let mut rows = sqlx::query_as::<_, Row>(NAMES)
            .bind(chat)
            .bind(self.carried)
            .fetch(db);
        // Those of one message together: which one it is counts from its first
        let mut one: Vec<Row> = Vec::new();
        loop {
            let r = rows.try_next().await?;
            if one
                .first()
                .is_some_and(|f| r.as_ref().is_none_or(|r| r.id != f.id))
            {
                let late = !named.is_empty() || one[0].created_at > settled;
                let to = if late {
                    &mut named
                } else {
                    self.carried = one[0].id;
                    Arc::make_mut(&mut self.files)
                };
                for (n, r) in one.drain(..).enumerate() {
                    to.push(r.entry(chat, Sort::of(&r.text).kind(n)), &r.text);
                }
            }
            let Some(r) = r else { break };
            one.push(r);
        }
        self.carried = self.carried.max(self.said);
        Ok(Snapshot {
            sheets: self.sheets.clone(),
            said: [self.loose.clone(), Arc::new(new)],
            files: [self.files.clone(), Arc::new(named)],
        })
    }

    /// Writes `loose` out, together with the files before it that are not
    /// much larger, so that a conversation is never in many small ones.
    fn put_away(&mut self, dir: &Path) -> std::io::Result<()> {
        let mut units = self.loose.units();
        let mut from = self.sheets.len();
        while let Some(n) = from.checked_sub(1).map(|i| self.sheets[i].part().units())
            && n < units * 2
            && n + units <= FULL
        {
            units += n;
            from -= 1;
        }
        let sheet = if from == self.sheets.len() {
            Sheet::write(dir, &self.loose)?
        } else {
            let mut all = Stream::new();
            for s in &self.sheets[from..] {
                all.append(&s.part());
            }
            all.append(&self.loose.part());
            Sheet::write(dir, &all)?
        };
        self.sheets.truncate(from);
        self.sheets.push(Arc::new(sheet));
        self.loose = Arc::new(Stream::new());
        Ok(())
    }
}

impl Snapshot {
    fn said(&self) -> impl Iterator<Item = Part<'_>> {
        let loose = self.said.iter().map(|s| s.part());
        self.sheets.iter().map(|s| s.part()).chain(loose)
    }

    fn files(&self) -> impl Iterator<Item = Part<'_>> {
        self.files.iter().map(|s| s.part())
    }
}

/// Stops a search nobody waits for any more.
struct Halt(Arc<AtomicBool>);

impl Drop for Halt {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// What a search came up with.
pub struct Hits {
    pub found: Vec<Found>,
    /// Seconds by which a conversation's count as newer
    pub newer: HashMap<u32, u32>,
}

/// How to go through them.
pub struct Look {
    pub q: Arc<Query>,
    pub files: bool,
    pub most: usize,
    pub keep: Arc<dyn Fn(&Entry) -> bool + Send + Sync>,
    /// Whose searches they are: conversations they say more in count as newer.
    pub who: i32,
}

impl Finder {
    pub fn new(data: &Path, db: PgPool) -> std::io::Result<Self> {
        let dir = data.join("find");
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self {
            dir,
            db,
            chats: Default::default(),
            searches: Arc::new(Semaphore::new(AT_ONCE)),
        })
    }

    /// These conversations up to now. Two who look in the same one at once
    /// lay it out once.
    pub async fn open(&self, chats: &[i64]) -> anyhow::Result<Vec<Snapshot>> {
        let mut chats = chats.to_vec();
        chats.sort_unstable();
        chats.dedup();
        let kept: Vec<Chat> = {
            let mut all = self.chats.lock().unwrap();
            chats
                .iter()
                .map(|id| all.entry(*id).or_default().clone())
                .collect()
        };
        // Always in the order of their numbers, so that no two wait for each other
        let mut laid: Vec<OwnedMutexGuard<Laid>> = Vec::with_capacity(kept.len());
        for c in kept {
            laid.push(c.lock_owned().await);
        }
        let said: Vec<i64> = laid.iter().map(|l| l.said.min(l.carried)).collect();
        let more: Vec<i64> = sqlx::query_scalar(
            "SELECT t.id FROM unnest($1::bigint[], $2::bigint[]) AS t (id, said)
             WHERE EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = t.id AND m.id > t.said)",
        )
        .bind(&chats)
        .bind(&said)
        .fetch_all(&self.db)
        .await?;
        let mut out = Vec::with_capacity(laid.len());
        for (id, l) in chats.iter().zip(&mut laid) {
            if more.contains(id) {
                out.push(l.catch_up(&self.dir, &self.db, *id).await?);
                continue;
            }
            l.used = Instant::now();
            let none = || Arc::new(Stream::new());
            out.push(Snapshot {
                sheets: l.sheets.clone(),
                said: [l.loose.clone(), none()],
                files: [l.files.clone(), none()],
            });
        }
        Ok(out)
    }

    /// What `look` finds in them, best first, up to four times what it wants
    /// of them, for the caller to read and pick from. It stops when the
    /// caller goes away.
    pub async fn look(&self, chats: Arc<Vec<Snapshot>>, look: Look) -> anyhow::Result<Hits> {
        let turn = self.searches.clone().acquire_owned().await?;
        let stop = Arc::new(AtomicBool::new(false));
        let _halt = Halt(stop.clone());
        let found = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let parts: Vec<Part> = if look.files {
                chats.iter().flat_map(Snapshot::files).collect()
            } else {
                chats.iter().flat_map(Snapshot::said).collect()
            };
            // One where they say everything counts as two weeks newer.
            let mut of: HashMap<u32, (u32, u32)> = HashMap::new();
            for e in parts.iter().flat_map(Part::entries) {
                let (own, all) = of.entry(e.chat).or_default();
                *own += u32::from(e.from == look.who as u32);
                *all += 1;
            }
            let newer = |(own, all)| (14. * 86400. * f64::from(own) / f64::from(all)) as u32;
            let newer: HashMap<u32, u32> = of.into_iter().map(|(c, n)| (c, newer(n))).collect();
            let boost = |chat: u32| newer.get(&chat).copied().unwrap_or(0);
            let want = Want {
                most: look.most,
                keep: &*look.keep,
                boost: &boost,
                threads: 1,
                stop: Some(&stop),
            };
            let found = Parts::new(parts).hits(&look.q, &want);
            Hits { found, newer }
        });
        Ok(found.await?)
    }

    /// Lets go of conversations something was deleted from.
    pub fn forget(&self, chats: &[i64]) {
        let mut all = self.chats.lock().unwrap();
        for id in chats {
            all.remove(id);
        }
    }

    /// Lets go of what nobody looks in any more.
    pub fn sweep(&self) {
        let mut all = self.chats.lock().unwrap();
        all.retain(|_, c| c.try_lock().map_or(true, |l| l.used.elapsed() < IDLE));
    }
}
