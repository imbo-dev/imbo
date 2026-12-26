//! Whether someone is at this computer: when a key or the mouse was last
//! used, and when something was last typed into one of their terminals,
//! which is all there is over SSH. Neither needs a permission.

use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;

/// Used this recently, someone is there.
const RECENT: Duration = Duration::from_secs(120);

pub fn is_here() -> bool {
    if crate::adapters::fault("nobody-here") {
        return false;
    }
    if crate::adapters::fault("someone-here") {
        return true;
    }
    [hands_off(), typed()].iter().flatten().min() < Some(&RECENT)
}

/// Since a key, the mouse or the trackpad was used.
#[cfg(target_os = "macos")]
fn hands_off() -> Option<Duration> {
    use std::sync::OnceLock;
    type Since = unsafe extern "C" fn(i32, u32) -> f64;
    /// What the hardware sent, not what programs made up.
    const HID: i32 = 1;
    const ANY: u32 = !0;
    // Loaded when first asked: linked, it would add memory to the process
    // every session runs.
    static SINCE: OnceLock<Option<Since>> = OnceLock::new();
    let since = SINCE.get_or_init(|| {
        let lib = c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics";
        // SAFETY: a system library, kept open; the symbol has this signature.
        unsafe {
            let lib = libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY);
            if lib.is_null() {
                return None;
            }
            let f = libc::dlsym(lib, c"CGEventSourceSecondsSinceLastEventType".as_ptr());
            (!f.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, Since>(f))
        }
    });
    // SAFETY: as above.
    let s = unsafe { (*since)?(HID, ANY) };
    Duration::try_from_secs_f64(s).ok()
}

/// Since the last key or mouse in this person's session.
#[cfg(windows)]
fn hands_off() -> Option<Duration> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: written up to the size it says. Both count milliseconds since
    // the computer started, and begin again after 49 days.
    unsafe {
        let ok = GetLastInputInfo(&mut last);
        let since = GetTickCount().wrapping_sub(last.dwTime);
        (ok != 0).then(|| Duration::from_millis(since.into()))
    }
}

#[cfg(target_os = "linux")]
fn hands_off() -> Option<Duration> {
    // No telling: as if someone were there.
    Some(Duration::ZERO)
}

#[cfg(windows)]
fn typed() -> Option<Duration> {
    None
}

/// Since one of this user's terminals last got input.
#[cfg(unix)]
fn typed() -> Option<Duration> {
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::getuid() };
    std::fs::read_dir("/dev")
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("ttys"))
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.uid() == me)
        .filter_map(|m| SystemTime::now().duration_since(m.accessed().ok()?).ok())
        .min()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn the_system_says_how_long_nothing_was_touched() {
        assert!(super::hands_off().is_some());
    }
}
