//! The connection to Codex's app-server on Windows: a Unix socket there too,
//! which tokio doesn't have for Windows. Everything but opening it goes as on
//! any other socket.

use std::io;
use std::os::windows::io::{FromRawSocket, RawSocket};
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use windows_sys::Win32::Networking::WinSock::{
    AF_UNIX, INVALID_SOCKET, SOCK_STREAM, SOCKADDR_UN, SOCKET_ERROR, WSA_FLAG_NO_HANDLE_INHERIT,
    WSA_FLAG_OVERLAPPED, WSAGetLastError, WSASocketW, connect,
};

pub struct Control(TcpStream);

impl Control {
    pub async fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_string_lossy().into_owned();
        let std = tokio::task::spawn_blocking(move || open(&path));
        let std = std.await.map_err(io::Error::other)??;
        std.set_nonblocking(true)?;
        TcpStream::from_std(std).map(Self)
    }
}

fn open(path: &str) -> io::Result<std::net::TcpStream> {
    // The library's own sockets make it start what they all need.
    drop(std::net::UdpSocket::bind(("127.0.0.1", 0)));
    let mut to = SOCKADDR_UN {
        sun_family: AF_UNIX,
        sun_path: [0; 108],
    };
    // It ends in a zero.
    if path.len() >= to.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path of the socket is too long",
        ));
    }
    for (to, from) in to.sun_path.iter_mut().zip(path.bytes()) {
        *to = from.cast_signed();
    }
    // SAFETY: a socket that opened belongs to what is returned; `to` outlives
    // the call.
    unsafe {
        let s = WSASocketW(
            AF_UNIX.into(),
            SOCK_STREAM,
            0,
            std::ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        );
        if s == INVALID_SOCKET {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        let socket = std::net::TcpStream::from_raw_socket(s as RawSocket);
        let size = size_of_val(&to) as i32;
        if connect(s, (&raw const to).cast(), size) == SOCKET_ERROR {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        Ok(socket)
    }
}

impl AsyncRead for Control {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Control {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
