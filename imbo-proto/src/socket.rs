//! How programs on this computer reach the daemon: a socket file on macOS
//! and Linux. On Windows that file holds the name of a named pipe, a new one
//! each time the daemon starts. Only the person the daemon runs for can
//! connect, and a caller says nothing to a pipe someone else made.

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use tokio::net::UnixListener;
    pub use tokio::net::UnixStream as Stream;
    pub use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

    pub struct Listener(UnixListener);

    impl Listener {
        pub async fn accept(&mut self) -> io::Result<Stream> {
            self.0.accept().await.map(|(stream, _)| stream)
        }
    }

    pub fn bind(path: &Path) -> io::Result<Listener> {
        let _ = std::fs::remove_file(path);
        let l = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Listener(l))
    }

    pub async fn connect(path: impl AsRef<Path>) -> io::Result<Stream> {
        Stream::connect(path).await
    }

    /// The process at the other end.
    pub fn peer(stream: &Stream) -> Option<u32> {
        let pid = stream.peer_cred().ok()?.pid()?;
        u32::try_from(pid).ok()
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::pin::Pin;
    use std::ptr::{null, null_mut};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, ReadHalf, WriteHalf};
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        SECURITY_ATTRIBUTES, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenOwner, TokenUser,
    };
    use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// One end of the pipe.
    pub enum Stream {
        Caller(NamedPipeClient),
        Daemon(NamedPipeServer),
    }

    pub type OwnedReadHalf = ReadHalf<Stream>;
    pub type OwnedWriteHalf = WriteHalf<Stream>;

    impl Stream {
        pub fn into_split(self) -> (OwnedReadHalf, OwnedWriteHalf) {
            tokio::io::split(self)
        }
    }

    macro_rules! either {
        ($s:expr, $p:ident => $e:expr) => {
            match $s.get_mut() {
                Stream::Caller(p) => {
                    let $p = Pin::new(p);
                    $e
                }
                Stream::Daemon(p) => {
                    let $p = Pin::new(p);
                    $e
                }
            }
        };
    }

    impl AsyncRead for Stream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match either!(self, p => p.poll_read(cx, buf)) {
                // The other end closed: the end, as on a socket.
                Poll::Ready(Err(e)) if is(&e, &[ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED]) => {
                    Poll::Ready(Ok(()))
                }
                r => r,
            }
        }
    }

    impl AsyncWrite for Stream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            either!(self, p => p.poll_write(cx, buf))
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            either!(self, p => p.poll_flush(cx))
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            either!(self, p => p.poll_shutdown(cx))
        }
    }

    fn is(e: &io::Error, codes: &[u32]) -> bool {
        e.raw_os_error()
            .is_some_and(|c| codes.contains(&c.cast_unsigned()))
    }

    pub struct Listener {
        name: String,
        /// Open for the next caller.
        next: NamedPipeServer,
    }

    impl Listener {
        pub async fn accept(&mut self) -> io::Result<Stream> {
            let came = self.next.connect().await;
            // Whether or not that one stayed, the next needs an end of its own.
            let next = open(&self.name, false)?;
            let this = std::mem::replace(&mut self.next, next);
            came.map(|()| Stream::Daemon(this))
        }
    }

    pub fn bind(path: &Path) -> io::Result<Listener> {
        let name = format!(r"\\.\pipe\imbo-{}", uuid::Uuid::new_v4().simple());
        let next = open(&name, true)?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &name)?;
        std::fs::rename(&tmp, path)?;
        Ok(Listener { name, next })
    }

    /// `first`: nobody else may have a pipe of that name.
    fn open(name: &str, first: bool) -> io::Result<NamedPipeServer> {
        let me = own_sid()?;
        let allowed = Descriptor::new(&format!("O:{me}D:P(A;;GA;;;{me})"))?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: allowed.0,
            bInheritHandle: 0,
        };
        // SAFETY: `attributes` and what it points to outlive the call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
        }
    }

    /// `path` is the file `bind` wrote, or the name of a pipe a tool made.
    pub async fn connect(path: impl AsRef<Path>) -> io::Result<Stream> {
        let path = path.as_ref();
        let name = match path.to_str().filter(|p| is_pipe(p)) {
            Some(name) => name.to_string(),
            None => std::fs::read_to_string(path)?.trim().to_string(),
        };
        if !is_pipe(&name) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        loop {
            match ClientOptions::new().open(&name) {
                Ok(pipe) if is_mine(&pipe)? => return Ok(Stream::Caller(pipe)),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "someone else made this pipe",
                    ));
                }
                // Between two callers.
                Err(e) if is(&e, &[ERROR_PIPE_BUSY]) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// On this computer: a name can also lead to another one.
    fn is_pipe(name: &str) -> bool {
        [r"\\.\pipe\", r"\\?\pipe\"].iter().any(|p| {
            name.len() > p.len()
                && name.is_char_boundary(p.len())
                && name[..p.len()].eq_ignore_ascii_case(p)
        })
    }

    /// The process at the other end.
    pub fn peer(stream: &Stream) -> Option<u32> {
        let Stream::Daemon(pipe) = stream else {
            return None;
        };
        let mut pid = 0;
        // SAFETY: the handle is open as long as `pipe`.
        let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) };
        (ok != 0).then_some(pid)
    }

    /// Whether a process of this person made the pipe: nobody can make one in
    /// another's name.
    fn is_mine(pipe: &NamedPipeClient) -> io::Result<bool> {
        let (mut owner, mut all): (PSID, PSECURITY_DESCRIPTOR) = (null_mut(), null_mut());
        // SAFETY: `owner` points into `all`, which `Descriptor` frees.
        let (code, owner, _all) = unsafe {
            let code = GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut all,
            );
            (code, owner, Descriptor(all))
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code.cast_signed()));
        }
        let owner = written(owner)?;
        // What an administrator's processes make can belong to their group.
        Ok(owner == own_sid()? || owner == token(TokenOwner)?)
    }

    /// The person this process runs for, as Windows writes accounts:
    /// `S-1-5-21-…`.
    pub fn own_sid() -> io::Result<String> {
        token(TokenUser)
    }

    /// The account that `what`, `TokenUser` or `TokenOwner`, says of this
    /// process. Both start with the pointer to it.
    fn token(what: TOKEN_INFORMATION_CLASS) -> io::Result<String> {
        let mut token = null_mut();
        // SAFETY: the handle is closed by `OwnedHandle`; the second call
        // writes at most `size` bytes into `buf`, which is aligned for it.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _close = OwnedHandle::from_raw_handle(token);
            let mut size = 0;
            GetTokenInformation(token, what, null_mut(), 0, &mut size);
            let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
            if GetTokenInformation(token, what, buf.as_mut_ptr().cast(), size, &mut size) == 0 {
                return Err(io::Error::last_os_error());
            }
            written(buf.as_ptr().cast::<PSID>().read())
        }
    }

    fn written(sid: PSID) -> io::Result<String> {
        let mut text = null_mut();
        // SAFETY: Windows checks `sid` and gives a text that ends in a zero.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let len = (0..).take_while(|n| *text.add(*n) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Ok(s)
        }
    }

    /// Who may do what with an object, freed with this.
    pub struct Descriptor(pub *mut c_void);

    impl Descriptor {
        /// From Windows' own notation for it.
        pub fn new(text: &str) -> io::Result<Self> {
            let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let mut d = null_mut();
            // SAFETY: `text` ends in a zero.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    SDDL_REVISION_1,
                    &mut d,
                    null::<u32>().cast_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(d))
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: Windows allocated it with LocalAlloc; null is fine.
            unsafe { LocalFree(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    use super::*;

    #[tokio::test]
    async fn callers_one_after_another_are_answered() {
        let dir = std::env::temp_dir().join(format!("imbo-socket-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daemon.sock");
        assert!(connect(&path).await.is_err());
        let mut listener = bind(&path).unwrap();
        let daemon = tokio::spawn(async move {
            for _ in 0..20 {
                let stream = listener.accept().await.unwrap();
                assert_eq!(peer(&stream), Some(std::process::id()));
                let (r, mut w) = stream.into_split();
                let mut lines = BufReader::new(r).lines();
                let line = lines.next_line().await.unwrap().unwrap();
                w.write_all(format!("{line}!\n").as_bytes()).await.unwrap();
                // It closed its end.
                assert_eq!(lines.next_line().await.unwrap(), None);
            }
        });
        for n in 0..20 {
            let mut s = connect(&path).await.unwrap();
            s.write_all(format!("你好 {n}\n").as_bytes()).await.unwrap();
            let mut answer = String::new();
            BufReader::new(&mut s).read_line(&mut answer).await.unwrap();
            assert_eq!(answer, format!("你好 {n}!\n"));
        }
        daemon.await.unwrap();
        assert!(connect(&path).await.is_err(), "nobody listens any more");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_answer_is_there_after_the_daemon_closed() {
        let dir = std::env::temp_dir().join(format!("imbo-socket-end-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daemon.sock");
        let mut listener = bind(&path).unwrap();
        let caller = tokio::spawn(async move {
            let mut s = connect(&path).await.unwrap();
            // Long gone when this one gets to reading.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let mut all = vec![];
            s.read_to_end(&mut all).await.unwrap();
            all.len()
        });
        let mut stream = listener.accept().await.unwrap();
        stream.write_all(&[7; 100_000]).await.unwrap();
        drop(stream);
        assert_eq!(caller.await.unwrap(), 100_000);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
