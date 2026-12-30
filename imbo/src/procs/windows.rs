//! The same on Windows. A process of another account, or one run as
//! administrator, says less about itself: what it doesn't say counts as not
//! known.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, FILETIME, HANDLE, LocalFree, UNICODE_STRING,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NAME_NORMALIZED, FILE_TYPE_DISK, GetFileType, GetFinalPathNameByHandleW,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_BASIC_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

fn open(pid: u32, rights: u32) -> std::io::Result<OwnedHandle> {
    // SAFETY: the handle, when there is one, is this process's to close.
    unsafe {
        let h = OpenProcess(rights, 0, pid);
        if h.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(h))
    }
}

fn look(pid: u32) -> Option<OwnedHandle> {
    open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()
}

pub fn alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    match open(pid, PROCESS_SYNCHRONIZE) {
        // One that ended is still there while anyone holds on to it.
        Ok(h) => unsafe { WaitForSingleObject(h.as_raw_handle(), 0) == WAIT_TIMEOUT },
        Err(e) => e.raw_os_error() == Some(ERROR_ACCESS_DENIED.cast_signed()),
    }
}

/// End `pid` at once.
pub fn kill(pid: u32) {
    if let Ok(h) = open(pid, PROCESS_TERMINATE) {
        unsafe { TerminateProcess(h.as_raw_handle(), 1) };
    }
}

/// No process here can be asked to close from outside.
pub fn ask_to_end(_pid: u32) -> bool {
    false
}

pub fn my_parent() -> u32 {
    parent(std::process::id()).unwrap_or(0)
}

/// 0 when the parent is gone. Windows keeps its number, and may have given it
/// to a later process since.
pub fn parent(pid: u32) -> Option<u32> {
    if !alive(pid) {
        return None;
    }
    let of = basic(&look(pid)?)?.InheritedFromUniqueProcessId as u32;
    let is_it = began(of).is_some_and(|b| began(pid).is_some_and(|me| b <= me));
    Some(if is_it { of } else { 0 })
}

/// In steps of 100 ns since 1601.
fn began(pid: u32) -> Option<u64> {
    let h = look(pid)?;
    let mut t = [FILETIME::default(); 4];
    let [start, end, kernel, user] = &mut t;
    // SAFETY: each is written once.
    let ok = unsafe { GetProcessTimes(h.as_raw_handle(), start, end, kernel, user) };
    let t = t[0];
    (ok != 0).then_some(u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime))
}

pub fn started(pid: u32) -> Option<u64> {
    (began(pid)? / 10_000_000).checked_sub(11_644_473_600)
}

fn basic(h: &OwnedHandle) -> Option<PROCESS_BASIC_INFORMATION> {
    // SAFETY: plain numbers and pointers; written up to its size.
    unsafe {
        let mut info: PROCESS_BASIC_INFORMATION = std::mem::zeroed();
        let r = NtQueryInformationProcess(
            h.as_raw_handle(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            null_mut(),
        );
        (r == 0).then_some(info)
    }
}

/// The start of what a process is given (`RTL_USER_PROCESS_PARAMETERS`), as
/// it is laid out in every 64-bit Windows.
#[repr(C)]
struct Given {
    sizes: [u32; 4],
    console: usize,
    console_flags: usize,
    stdio: [usize; 3],
    folder: UNICODE_STRING,
    folder_handle: usize,
    dll_path: UNICODE_STRING,
    image: UNICODE_STRING,
    command_line: UNICODE_STRING,
    environment: usize,
}

/// Where in it the size of the environment is, in bytes.
const ENVIRONMENT_SIZE: usize = 0x3f0;
/// Where a process keeps the address of its [`Given`].
const GIVEN: usize = 0x20;

/// `len` of the `T`s at `at` in the memory of `h`.
fn read<T: Copy>(h: &OwnedHandle, at: usize, len: usize) -> Option<Vec<T>> {
    let mut out = Vec::<T>::with_capacity(len);
    let size = len * size_of::<T>();
    let mut got = 0;
    // SAFETY: Windows writes at most `size` bytes and says how many; every
    // use of this reads types any bytes are fine for.
    unsafe {
        let ok = ReadProcessMemory(
            h.as_raw_handle(),
            at as *const c_void,
            out.as_mut_ptr().cast(),
            size,
            &mut got,
        );
        if ok == 0 || got != size {
            return None;
        }
        out.set_len(len);
    }
    Some(out)
}

fn given(pid: u32) -> Option<(OwnedHandle, usize, Given)> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ).ok()?;
    let peb = basic(&h)?.PebBaseAddress as usize;
    let at = read::<usize>(&h, peb + GIVEN, 1)?[0];
    let mut bytes = read::<[u8; size_of::<Given>()]>(&h, at, 1)?;
    // SAFETY: as many bytes as it has, and any are fine for it.
    let given = unsafe { bytes.as_mut_ptr().cast::<Given>().read_unaligned() };
    Some((h, at, given))
}

fn text(h: &OwnedHandle, s: &UNICODE_STRING) -> Option<OsString> {
    let units = read::<u16>(h, s.Buffer as usize, usize::from(s.Length) / 2)?;
    Some(OsString::from_wide(&units))
}

pub fn in_a_terminal(pid: u32) -> bool {
    // Without a console it is none, or one of a few small negative numbers
    // that say so.
    given(pid).is_some_and(|(_, _, g)| g.console.cast_signed() > 0)
}

pub fn name(pid: u32) -> Option<String> {
    let name = exe(pid)?.file_name()?.to_string_lossy().to_lowercase();
    Some(name.strip_suffix(".exe").unwrap_or(&name).to_string())
}

pub fn memory(pid: u32) -> Option<u64> {
    let h = look(pid)?;
    let mut info = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of_val(&info) as u32;
    // SAFETY: written up to its size.
    let ok = unsafe { K32GetProcessMemoryInfo(h.as_raw_handle(), &mut info, size) };
    (ok != 0).then_some(info.WorkingSetSize as u64)
}

pub(super) fn started_with(pid: u32) -> (Vec<String>, Vec<String>) {
    let args = look(pid).and_then(|h| command_line(&h)).unwrap_or_default();
    (args, environment(pid).unwrap_or_default())
}

fn command_line(h: &OwnedHandle) -> Option<Vec<String>> {
    // A `UNICODE_STRING` and the text it points to, 32 767 units at most.
    let mut buf = vec![0u64; (size_of::<UNICODE_STRING>() + (1 << 16)) / 8];
    // SAFETY: Windows writes at most the size of `buf`, which is aligned for
    // what it holds; the text gets the zero it may lack.
    unsafe {
        let r = NtQueryInformationProcess(
            h.as_raw_handle(),
            ProcessCommandLineInformation,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf[..]) as u32,
            null_mut(),
        );
        if r != 0 {
            return None;
        }
        let s = buf.as_ptr().cast::<UNICODE_STRING>().read();
        if s.Length == 0 {
            return None;
        }
        let line = std::slice::from_raw_parts(s.Buffer, usize::from(s.Length) / 2);
        let line: Vec<u16> = line.iter().copied().chain([0]).collect();
        let mut n = 0;
        let all = CommandLineToArgvW(line.as_ptr(), &mut n);
        if all.is_null() {
            return None;
        }
        let args = (0..n as usize).map(|i| {
            let arg = *all.add(i);
            let len = (0..).take_while(|n| *arg.add(*n) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(arg, len))
        });
        let args = args.collect();
        LocalFree(all.cast());
        Some(args)
    }
}

fn environment(pid: u32) -> Option<Vec<String>> {
    let (h, at, given) = given(pid)?;
    let size = read::<usize>(&h, at + ENVIRONMENT_SIZE, 1)?[0].min(1 << 21);
    let all = read::<u16>(&h, given.environment, size / 2)?;
    let vars = all.split(|u| *u == 0).take_while(|v| !v.is_empty());
    Some(vars.map(String::from_utf16_lossy).collect())
}

pub fn pids() -> Vec<u32> {
    let mut all = vec![0u32; 1024];
    loop {
        let size = size_of_val(&all[..]) as u32;
        let mut got = 0;
        // SAFETY: Windows writes at most `size` bytes.
        if unsafe { K32EnumProcesses(all.as_mut_ptr(), size, &mut got) } == 0 {
            return vec![];
        }
        if got < size {
            all.truncate(got as usize / size_of::<u32>());
            all.retain(|p| *p != 0);
            return all;
        }
        all.resize(all.len() * 2, 0);
    }
}

pub fn cwd(pid: u32) -> Option<PathBuf> {
    let (h, _, given) = given(pid)?;
    let path = PathBuf::from(text(&h, &given.folder)?);
    // It ends in a separator, which only a drive's own folder needs.
    let path: PathBuf = path.components().collect();
    (!path.as_os_str().is_empty()).then_some(path)
}

pub fn exe(pid: u32) -> Option<PathBuf> {
    let h = look(pid)?;
    let mut buf = vec![0u16; 1 << 15];
    let mut len = buf.len() as u32;
    // SAFETY: Windows writes at most `len` units and sets it to how many.
    let ok =
        unsafe { QueryFullProcessImageNameW(h.as_raw_handle(), 0, buf.as_mut_ptr(), &mut len) };
    (ok != 0).then(|| PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}

pub fn is_shell(pid: u32) -> bool {
    name(pid).is_some_and(|n| {
        matches!(
            &*n,
            "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "zsh" | "dash" | "fish" | "nu"
        )
    })
}

/// Windows says this to administrators only.
pub fn open_files(_pid: u32) -> Vec<PathBuf> {
    vec![]
}

/// Asked the other way round, as an installer does that wants to replace the
/// file.
pub fn has_open(pid: u32, file: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    };
    let file: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let (mut session, mut needed, mut reasons) = (0, 0, 0);
    // SAFETY: plain numbers and arrays of them.
    let mut users: [RM_PROCESS_INFO; 16] = unsafe { std::mem::zeroed() };
    let mut n = users.len() as u32;
    // SAFETY: `file` ends in a zero; Windows writes at most `n` users.
    unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
            return false;
        }
        let ok = RmRegisterResources(session, 1, &file.as_ptr(), 0, null(), 0, null()) == 0
            && RmGetList(
                session,
                &mut needed,
                &mut n,
                users.as_mut_ptr(),
                &mut reasons,
            ) == 0;
        RmEndSession(session);
        ok && users[..n as usize]
            .iter()
            .any(|u| u.Process.dwProcessId == pid)
    }
}

/// Reading a byte that someone else has locked fails.
pub fn locked(mut files: Vec<PathBuf>) -> Vec<PathBuf> {
    use std::io::Read;
    files.retain(|path| {
        let first = std::fs::File::open(path).and_then(|mut f| f.read(&mut [0]));
        first.is_err_and(|e| e.raw_os_error() == Some(ERROR_LOCK_VIOLATION.cast_signed()))
    });
    files
}

pub fn stdout_path() -> Option<PathBuf> {
    let out: HANDLE = std::io::stdout().as_raw_handle();
    let mut buf = vec![0u16; 1 << 15];
    // SAFETY: Windows writes at most as many units as `buf` has.
    let len = unsafe {
        if GetFileType(out) != FILE_TYPE_DISK {
            return None;
        }
        GetFinalPathNameByHandleW(
            out,
            buf.as_mut_ptr(),
            buf.len() as u32,
            FILE_NAME_NORMALIZED,
        )
    } as usize;
    let path = buf.get(..len).filter(|p| !p.is_empty())?;
    Some(crate::paths::plain(PathBuf::from(OsString::from_wide(
        path,
    ))))
}

/// Ends the processes in it, and those they started, once it is dropped.
pub struct Group(#[expect(dead_code)] OwnedHandle);

impl Group {
    /// With `child` in it.
    pub fn of(child: HANDLE) -> std::io::Result<Self> {
        job(child, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE).map(Self)
    }
}

/// From now on, what this process starts may leave its job. A task of Windows'
/// puts the daemon in one that nothing may leave, and Codex doesn't start its
/// server there. Windows asks the innermost job only: what leaves this one is
/// still in the task's, which ends nothing when the daemon does.
pub fn let_leave() -> std::io::Result<()> {
    // SAFETY: it stands for this process and isn't closed.
    let me = unsafe { GetCurrentProcess() };
    // The job lasts as long as a process is in it.
    job(me, JOB_OBJECT_LIMIT_BREAKAWAY_OK).map(drop)
}

/// A job for `process`, within the one it may be in.
fn job(process: HANDLE, limit: JOB_OBJECT_LIMIT) -> std::io::Result<OwnedHandle> {
    // SAFETY: the job is this process's to close; `limits` outlives the call
    // that reads it.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let owned = OwnedHandle::from_raw_handle(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = limit;
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(job, process) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(owned)
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

    use super::*;

    #[test]
    fn what_a_task_started_lets_its_own_leave() {
        let leaves = || {
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/c", "exit"]);
            cmd.creation_flags(CREATE_BREAKAWAY_FROM_JOB).status()
        };
        // Where a task puts it.
        job(unsafe { GetCurrentProcess() }, 0).unwrap();
        let no = leaves().unwrap_err().raw_os_error();
        assert_eq!(no, Some(ERROR_ACCESS_DENIED.cast_signed()));
        let_leave().unwrap();
        assert!(leaves().unwrap().success());
    }
}
