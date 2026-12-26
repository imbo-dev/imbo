//! Local side of attachments: checking files before upload, hashing, and
//! where received files go (`~/.imbo/files/<message_id>/`).

use std::io::Read;
use std::path::{Path, PathBuf};

use imbo_proto::api::{FileView, ForwardItem, MessageView};
use imbo_proto::text::clean_file_name;
use imbo_proto::{ErrorCode, MAX_FILES, MAX_MESSAGE_FILE_BYTES, Problem};
use sha2::{Digest, Sha256};

use crate::adapters::PastedImage;
use crate::paths::{Home, private_dir};

/// Size and SHA-256 (lowercase hex) of a file.
pub fn sha256_file(path: &Path) -> std::io::Result<(u64, String)> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((size, hex::encode(hasher.finalize())))
}

pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / KB / KB)
    } else {
        format!("{:.1} GB", b / KB / KB / KB)
    }
}

/// Free bytes on the disk holding `path`.
#[cfg(windows)]
pub fn disk_free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    let none = std::ptr::null_mut();
    // SAFETY: `path` ends in a zero; only `free` is written.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, none, none) };
    (ok != 0).then_some(free)
}

/// Free bytes on the disk holding `path`.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // field widths differ between macOS and Linux
pub fn disk_free_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

pub fn message_dir(home: &Home, message_id: i64) -> PathBuf {
    home.dir.join("files").join(message_id.to_string())
}

/// File names on disk for a message's attachments: cleaned again (the
/// sender's server may be older or hostile), and a repeated name gets
/// " (2)", " (3)" before its extension.
pub fn local_names(files: &[FileView]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for f in files {
        let name = on_this_system(clean_file_name(&f.name));
        let mut candidate = name.clone();
        let mut n = 2;
        while out.iter().any(|o| o.eq_ignore_ascii_case(&candidate)) {
            candidate = match name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
                Some((stem, ext)) => format!("{stem} ({n}).{ext}"),
                None => format!("{name} ({n})"),
            };
            n += 1;
        }
        out.push(candidate);
    }
    out
}

#[cfg(unix)]
fn on_this_system(name: String) -> String {
    name
}

/// Windows has no files by some names, keeps some for its devices, and drops
/// a dot or space at the end.
#[cfg(windows)]
fn on_this_system(name: String) -> String {
    let mut name = name.replace(['<', '>', ':', '"', '|', '?', '*'], "_");
    let kept = name.trim_end_matches(['.', ' ']).len();
    name.truncate(kept);
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    let numbered = |d: &str| {
        let n = upper.strip_prefix(d).map(|n| n.chars().collect::<Vec<_>>());
        matches!(n.as_deref(), Some(['1'..='9' | '¹' | '²' | '³']))
    };
    if name.is_empty()
        || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&&*upper)
        || numbered("COM")
        || numbered("LPT")
    {
        name.insert(0, '_');
    }
    name
}

/// Where each attachment of message `message_id` goes on this computer.
pub fn local_paths(home: &Home, message_id: i64, files: &[FileView]) -> Vec<PathBuf> {
    let dir = message_dir(home, message_id);
    local_names(files)
        .into_iter()
        .map(|n| dir.join(n))
        .collect()
}

/// Where the files of forwarded chat go: a folder for each item, named by
/// where the item is, so one never takes the place of another's.
pub fn item_paths(
    home: &Home,
    message_id: i64,
    within: &str,
    n: usize,
    files: &[FileView],
) -> Vec<PathBuf> {
    let dir = message_dir(home, message_id).join(inner(within, n));
    local_names(files)
        .into_iter()
        .map(|name| dir.join(name))
        .collect()
}

/// Item `n` of the forwarded chat at `within`, as `at` names it.
pub fn inner(within: &str, n: usize) -> String {
    match within {
        "" => n.to_string(),
        _ => format!("{within}.{n}"),
    }
}

/// API-100, for the forwarded chat at `within`.
pub fn forward_path(message_id: i64, within: &str) -> String {
    match within {
        "" => format!("/v1/messages/{message_id}/forward"),
        _ => format!("/v1/messages/{message_id}/forward?at={within}"),
    }
}

/// The files of items `from` on of the forwarded chat at `within`, and
/// where each goes on this computer.
pub fn of_items(
    home: &Home,
    message_id: i64,
    within: &str,
    from: usize,
    items: &[ForwardItem],
) -> Vec<(FileView, PathBuf)> {
    items
        .iter()
        .enumerate()
        .flat_map(|(i, item)| {
            let paths = item_paths(home, message_id, within, from + i, &item.files);
            item.files.iter().cloned().zip(paths)
        })
        .collect()
}

/// What comes to this computer with a message: its attachments, or of the
/// chat it forwards the first files, as much as one message can bring. The
/// others wait until they are asked for.
pub fn with_message(home: &Home, m: &MessageView) -> Vec<(FileView, PathBuf)> {
    let paths = local_paths(home, m.id, &m.files);
    let mut out: Vec<_> = m.files.iter().cloned().zip(paths).collect();
    if let Some(f) = &m.forward {
        let mut left = MAX_MESSAGE_FILE_BYTES;
        out.extend(
            of_items(home, m.id, "", 1, &f.items)
                .into_iter()
                .map_while(|(file, path)| {
                    left = left.checked_sub(file.size)?;
                    Some((file, path))
                }),
        );
    }
    out
}

pub fn has_files(m: &MessageView) -> bool {
    let forwarded = m.forward.iter().flat_map(|f| &f.items);
    !m.files.is_empty() || forwarded.flat_map(|i| &i.files).next().is_some()
}

fn unreadable(path: &str, why: &str) -> Problem {
    Problem::new(ErrorCode::FileUnreadable, format!("{path}: {why}"))
}

/// One file to upload: an absolute path to a readable regular file of at
/// most 100 MB. Returns its size.
pub fn check_file(path: &str) -> Result<u64, Problem> {
    if !Path::new(path).is_absolute() {
        return Err(Problem::new(
            ErrorCode::InvalidRequest,
            format!("{path}: write the file's absolute path."),
        ));
    }
    let meta = std::fs::metadata(path).map_err(|e| unreadable(path, &e.to_string()))?;
    if !meta.is_file() {
        return Err(unreadable(path, "not a regular file"));
    }
    std::fs::File::open(path).map_err(|e| unreadable(path, &e.to_string()))?;
    if meta.len() > MAX_MESSAGE_FILE_BYTES {
        return Err(Problem::new(
            ErrorCode::FileTooLarge,
            format!(
                "{path} is {}; a file can be at most 100 MB.",
                human_size(meta.len())
            ),
        ));
    }
    Ok(meta.len())
}

fn outbox(home: &Home) -> PathBuf {
    home.dir.join("outbox")
}

/// A copy of `path` under `~/.imbo/outbox/` for the daemon to read, which
/// removes it after the upload. On macOS the daemon may read Documents,
/// Desktop, Downloads and other volumes only once someone at the screen
/// allows it, and the system asks again after every update; the process
/// that sends reads them under what its terminal is already allowed. Other
/// systems have no such question, and the daemon reads `path` itself.
pub fn staged(home: &Home, path: &str) -> Result<String, Problem> {
    if !cfg!(target_os = "macos") {
        return Ok(path.to_string());
    }
    let dir = outbox(home).join(uuid::Uuid::now_v7().to_string());
    let copy = dir.join(Path::new(path).file_name().unwrap_or_default());
    private_dir()
        .recursive(true)
        .create(&dir)
        .and_then(|_| std::fs::copy(path, &copy))
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&dir);
            unreadable(path, &format!("copying it for the upload failed ({e})"))
        })?;
    Ok(copy.to_string_lossy().into_owned())
}

/// Remove a copy made by [`staged`]; any other path is left alone.
pub fn unstage(home: &Home, path: &str) {
    if let Some(dir) = Path::new(path).parent()
        && dir.parent() == Some(outbox(home).as_path())
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Remove copies whose upload never ended, such as when the daemon was
/// stopped halfway. An hour leaves alone a copy made a moment ago by a
/// process that is about to ask this daemon for its upload.
pub fn sweep_outbox(home: &Home) {
    let Ok(dir) = std::fs::read_dir(outbox(home)) else {
        return;
    };
    for e in dir.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|d| d.as_secs() > 3600));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Saves a pasted image under the temp folder, keyed by its hash so sending
/// it again reuses the same file; the system clears the temp folder.
pub fn save_pasted(n: u32, img: &PastedImage) -> Result<String, Problem> {
    let hash = hex::encode(Sha256::digest(&img.bytes));
    let dir = std::env::temp_dir().join("imbo-pasted").join(&hash[..16]);
    let path = dir.join(format!("pasted-image-{n}.{}", img.ext()));
    let write = || -> std::io::Result<()> {
        private_dir().recursive(true).create(&dir)?;
        if !path.is_file() {
            std::fs::write(&path, &img.bytes)?;
        }
        Ok(())
    };
    let shown = path.to_string_lossy().into_owned();
    write().map_err(|e| unreadable(&shown, &e.to_string()))?;
    Ok(shown)
}

/// The files of one message, checked before anything is uploaded
/// (FLOW-FILE S2): at most 20, each readable, 100 MB together.
pub fn check_files(paths: &[String]) -> Result<(), Problem> {
    if paths.len() > MAX_FILES {
        return Err(Problem::new(
            ErrorCode::InvalidRequest,
            format!(
                "A message can carry at most {MAX_FILES} files (got {}).",
                paths.len()
            ),
        ));
    }
    let mut total = 0;
    for p in paths {
        total += check_file(p)?;
    }
    if total > MAX_MESSAGE_FILE_BYTES {
        return Err(Problem::new(
            ErrorCode::FileTooLarge,
            format!(
                "These files are {} together; one message can carry at most 100 MB.",
                human_size(total)
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fv(name: &str) -> FileView {
        FileView {
            id: uuid::Uuid::nil(),
            name: name.into(),
            size: 1,
            sha256: String::new(),
            expires_at: chrono::Utc::now(),
            width: None,
            height: None,
            cover: None,
        }
    }

    #[test]
    fn repeated_names_get_numbers() {
        let names = local_names(&[
            fv("a.txt"),
            fv("A.txt"),
            fv("a.txt"),
            fv("../x"),
            fv(".env"),
        ]);
        assert_eq!(names, ["a.txt", "A (2).txt", "a (3).txt", ".._x", ".env"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_daemon_reads_a_copy() {
        let tmp = std::env::temp_dir().join(format!("imbo-outbox-{}", uuid::Uuid::now_v7()));
        let home = Home {
            dir: tmp.join("home"),
        };
        let file = tmp.join("notes.txt");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(&file, "hello").unwrap();
        let path = file.to_string_lossy().into_owned();

        let copy = staged(&home, &path).unwrap();
        assert!(copy.starts_with(&*home.dir.join("outbox").to_string_lossy()));
        assert!(copy.ends_with("/notes.txt"));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "hello");

        // A path that is no copy stays.
        unstage(&home, &path);
        assert!(file.exists());
        unstage(&home, &copy);
        assert!(!Path::new(&copy).exists());
        assert_eq!(
            std::fs::read_dir(home.dir.join("outbox")).unwrap().count(),
            0
        );

        assert!(
            staged(&home, "/nonexistent/imbo-test")
                .unwrap_err()
                .is(ErrorCode::FileUnreadable)
        );
        assert_eq!(
            std::fs::read_dir(home.dir.join("outbox")).unwrap().count(),
            0
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(104_857_600), "100.0 MB");
    }

    #[test]
    fn relative_and_missing_paths() {
        let dir = std::env::temp_dir();
        let gone = dir.join("imbo-nonexistent");
        assert!(
            check_file("notes.txt")
                .unwrap_err()
                .is(ErrorCode::InvalidRequest)
        );
        assert!(
            check_file(&gone.to_string_lossy())
                .unwrap_err()
                .is(ErrorCode::FileUnreadable)
        );
        assert!(
            check_file(&dir.to_string_lossy())
                .unwrap_err()
                .is(ErrorCode::FileUnreadable)
        );
    }
}
