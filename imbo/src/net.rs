//! Talking to `imbo-server`: REST with the problem envelope, and the device
//! WebSocket.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use imbo_proto::{
    API_ASSISTANTS, ErrorCode, HEADER_ACTOR, HEADER_API, HEADER_FILE_NAME, HEADER_FILE_SHA256,
    HEADER_REQUEST_ID, HEADER_UNREAD, Problem,
};
use serde_json::Value;
use sha2::Digest as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};

pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// From China to the Hong Kong server the TLS handshake often takes 1–3 s,
/// and has taken over 6 s at night.
pub const TLS_TIMEOUT: Duration = Duration::from_secs(6);
/// A server request with its second try. Through a proxy, or late in the
/// evening, an answer can take 25 s; the App, the web and the desktop App wait
/// as long.
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Before the second try.
const GAP: Duration = Duration::from_secs(1);
/// A call to a tool's service on this computer (DESIGN §17).
const LOCAL_TIMEOUT: Duration = Duration::from_secs(5);

pub struct ApiResponse {
    pub status: u16,
    pub body: Value,
    pub unread: Option<u32>,
}

pub fn unreachable(server: &str, why: &str) -> Problem {
    Problem::new(
        ErrorCode::ServerUnreachable,
        format!(
            "Cannot reach the Imbo server at {server} ({why}). Check the network, or run `imbo status`."
        ),
    )
}

/// The server is there, and took too long.
pub fn slow(server: &str, waited: Duration) -> Problem {
    let secs = waited.as_secs();
    let mut p = Problem::new(
        ErrorCode::ServerUnreachable,
        format!("The Imbo server at {server} didn't answer within {secs} seconds."),
    );
    p.title = "The Imbo server is slow to answer".into();
    p.status = 504;
    p
}

/// On a problem where nothing got as far as the server.
const OFFLINE: &str = "offline";

pub fn offline(server: &str, why: &str) -> Problem {
    let mut p = unreachable(server, why);
    p.extra.insert(OFFLINE.into(), true.into());
    p
}

pub fn is_offline(p: &Problem) -> bool {
    p.extra.contains_key(OFFLINE)
}

/// The line broke, or was never there: worth another try in a while. A server
/// that is too slow isn't.
pub fn broke(p: &Problem) -> bool {
    p.status != 504 && (p.is(ErrorCode::ServerUnreachable) || p.is(ErrorCode::Unavailable))
}

/// On a problem with a request the server may have done all the same.
const MAYBE: &str = "maybe_done";

pub fn maybe_done(p: &Problem) -> bool {
    p.extra.contains_key(MAYBE)
}

/// What a request does when the server gets it a second time.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Twice {
    /// Nothing: it asks something, or says what is so already.
    Nothing,
    /// The server knows it by its `client_msg_id` and answers as it did the
    /// first time.
    Known,
    /// The same once more.
    Again,
}

pub fn twice(method: &str, path: &str, body: Option<&Value>) -> Twice {
    if method == "GET" || path.starts_with("/v1/inbox/") {
        Twice::Nothing
    } else if body.is_some_and(|b| b.get("client_msg_id").is_some()) {
        Twice::Known
    } else {
        Twice::Again
    }
}

/// `p`, about a request the server may have done, with what to do now.
pub fn unsure(mut p: Problem, twice: Twice) -> Problem {
    p.detail.push_str(match twice {
        Twice::Nothing => return p,
        // The daemon sends it as the same one (daemon/sends.rs).
        Twice::Known => " It may have arrived all the same. Send exactly the same again within 10 minutes to find out: it won't arrive twice.",
        Twice::Again => " It may have gone through all the same: look before you do it again.",
    });
    p.extra.insert(MAYBE.into(), true.into());
    p
}

/// REST call: one HTTP/1.1 connection per request, over the same TCP/TLS
/// setup as the WebSocket. Don't switch to reqwest: its rustls path links the
/// macOS Security framework, and with it CoreFoundation, which adds about 4 MB
/// of resident memory to every `imbo mcp` process (DESIGN §15 memory budget).
pub async fn request(
    server: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    actor: Option<&str>,
    body: Option<&Value>,
) -> Result<ApiResponse, Problem> {
    let twice = twice(method, path, body);
    let body = body.map(|b| (Bytes::from(b.to_string()), "application/json"));
    let r = request_with(
        server,
        method,
        path,
        token,
        actor,
        body,
        TOTAL_TIMEOUT,
        twice,
    );
    r.await
}

/// A program's own call with its key: the server holds one with `?wait=` for
/// up to a minute. A job has a key of its own, so starting it twice is safe.
pub async fn request_job(
    server: &str,
    method: &str,
    path: &str,
    key: &str,
    body: Option<&Value>,
) -> Result<ApiResponse, Problem> {
    let body = body.map(|b| (Bytes::from(b.to_string()), "application/json"));
    let total = TOTAL_TIMEOUT + Duration::from_secs(60);
    request_with(
        server,
        method,
        path,
        Some(key),
        None,
        body,
        total,
        Twice::Nothing,
    )
    .await
}

/// Time for a picture of up to 5 MB to go up and be converted (API-056).
pub const PICTURE_TIMEOUT: Duration = Duration::from_secs(60);

/// A REST call whose body is a picture, as `content_type`.
pub async fn request_picture(
    server: &str,
    method: &str,
    path: &str,
    token: &str,
    actor: Option<&str>,
    picture: Vec<u8>,
    content_type: &str,
) -> Result<ApiResponse, Problem> {
    let body = Some((Bytes::from(picture), content_type));
    request_with(
        server,
        method,
        path,
        Some(token),
        actor,
        body,
        PICTURE_TIMEOUT,
        Twice::Again,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn request_with(
    server: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    actor: Option<&str>,
    body: Option<(Bytes, &str)>,
    total: Duration,
    twice: Twice,
) -> Result<ApiResponse, Problem> {
    let method = hyper::Method::from_bytes(method.as_bytes())
        .map_err(|_| Problem::new(ErrorCode::InvalidRequest, "bad method"))?;
    let request_id = uuid::Uuid::now_v7().to_string();
    let until = tokio::time::Instant::now() + total;
    let mut problem = slow(server, total);
    // Whether the server may have got it.
    let mut out = false;
    for attempt in 1..=2 {
        if attempt == 2 {
            tokio::time::sleep(GAP).await;
        }
        let call = async {
            let (stream, hostport) = open(server, CONNECT_TIMEOUT)
                .await
                .map_err(|e| (false, e))?;
            send_once(
                stream,
                hostport,
                &method,
                path,
                &request_id,
                token,
                actor,
                body.clone(),
            )
            .await
            .map_err(|e| (true, e))
        };
        let (status, unread, bytes) = match tokio::time::timeout_at(until, call).await {
            Ok(Ok(r)) => r,
            Ok(Err((sent, e))) => {
                tracing::warn!(%method, path, attempt, why = %e, "server request failed");
                out |= sent;
                problem = if out {
                    unreachable(server, &e)
                } else {
                    offline(server, &e)
                };
                if sent && twice == Twice::Again {
                    break;
                }
                continue;
            }
            Err(_) => {
                tracing::warn!(%method, path, attempt, "server request timed out");
                problem = slow(server, total);
                out = true;
                break;
            }
        };
        if (200..300).contains(&status) {
            return Ok(ApiResponse {
                status,
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                unread,
            });
        }
        problem = problem_from(status, &bytes);
        // The server says what is wrong; something in between only that it
        // didn't get an answer.
        if !matches!(status, 502..=504) || serde_json::from_slice::<Problem>(&bytes).is_ok() {
            return Err(problem);
        }
        tracing::warn!(%method, path, attempt, status, "server request failed on the way");
        out = true;
        if twice == Twice::Again {
            break;
        }
    }
    Err(if out { unsure(problem, twice) } else { problem })
}

#[allow(clippy::too_many_arguments)]
async fn send_once(
    stream: Box<dyn Io>,
    hostport: String,
    method: &hyper::Method,
    path: &str,
    request_id: &str,
    token: Option<&str>,
    actor: Option<&str>,
    body: Option<(Bytes, &str)>,
) -> Result<(u16, Option<u32>, Bytes), String> {
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(conn);
    let mut rb = hyper::Request::builder()
        .method(method.clone())
        .uri(path)
        .header("host", hostport)
        .header("user-agent", format!("imbo/{}", crate::VERSION))
        .header(HEADER_API, API_ASSISTANTS)
        .header(HEADER_REQUEST_ID, request_id);
    if let Some(t) = token {
        rb = rb.header("authorization", format!("Bearer {t}"));
    }
    if let Some(a) = actor {
        rb = rb.header(HEADER_ACTOR, a);
    }
    let body = match body {
        Some((bytes, kind)) => {
            rb = rb.header("content-type", kind);
            bytes
        }
        None => Bytes::new(),
    };
    let req = rb.body(Full::new(body)).map_err(|e| e.to_string())?;
    let res = tx.send_request(req).await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let unread = res
        .headers()
        .get(HEADER_UNREAD)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let bytes = res
        .into_body()
        .collect()
        .await
        .map_err(|e| e.to_string())?
        .to_bytes();
    Ok((status, unread, bytes))
}

/// A plain-HTTP call to a tool's service on this computer, such as
/// opencode's. Returns the status and the JSON body (`Null` when there is
/// none).
pub async fn local_http(
    url: &str,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let call = async {
        let (stream, hostport) = open(url, CONNECT_TIMEOUT).await?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(conn);
        let mut rb = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", hostport);
        if let Some(a) = auth {
            rb = rb.header("authorization", a);
        }
        let body = body.map(Value::to_string).unwrap_or_default();
        if !body.is_empty() {
            rb = rb.header("content-type", "application/json");
        }
        let req = rb
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| e.to_string())?;
        let res = tx.send_request(req).await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let bytes = res
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    };
    tokio::time::timeout(LOCAL_TIMEOUT, call)
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "no answer within {} seconds",
                LOCAL_TIMEOUT.as_secs()
            ))
        })
}

/// A file transfer with no bytes moving for this long is dropped
/// (DESIGN §8 传文件); there is no overall time limit.
pub const STALL: Duration = Duration::from_secs(30);

fn problem_from(status: u16, bytes: &[u8]) -> Problem {
    serde_json::from_slice::<Problem>(bytes).unwrap_or_else(|_| {
        let mut p = Problem::new(
            ErrorCode::Unavailable,
            format!("The server answered HTTP {status}."),
        );
        p.status = status;
        p
    })
}

/// Last time bytes moved, for the stall watchdog.
#[derive(Clone)]
struct Progress(Arc<std::sync::Mutex<tokio::time::Instant>>);

impl Progress {
    fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(tokio::time::Instant::now())))
    }
    fn touch(&self) {
        *self.0.lock().unwrap() = tokio::time::Instant::now();
    }
    /// Resolves once nothing has moved for `STALL`.
    async fn stalled(&self) {
        loop {
            let last = *self.0.lock().unwrap();
            if last.elapsed() >= STALL {
                return;
            }
            tokio::time::sleep_until(last + STALL).await;
        }
    }
}

/// API-026: stream `path` (`size` bytes, hash `sha256`) to the server.
pub async fn upload_file(
    server: &str,
    token: &str,
    path: &std::path::Path,
    name: &str,
    size: u64,
    sha256: &str,
) -> Result<ApiResponse, Problem> {
    let file = tokio::fs::File::open(path).await.map_err(|e| {
        Problem::new(
            ErrorCode::FileUnreadable,
            format!("{}: {e}", path.display()),
        )
    })?;
    let progress = Progress::new();
    let p = progress.clone();
    // Sends exactly `size` bytes; a file that shrank meanwhile ends the body
    // early and the server rejects it.
    let chunks = futures::stream::unfold((file, size), move |(mut f, left)| {
        let p = p.clone();
        async move {
            if left == 0 {
                return None;
            }
            let mut buf = vec![0u8; (64 * 1024).min(left as usize)];
            match tokio::io::AsyncReadExt::read(&mut f, &mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    p.touch();
                    Some((
                        Ok::<_, std::io::Error>(hyper::body::Frame::data(Bytes::from(buf))),
                        (f, left - n as u64),
                    ))
                }
                Err(e) => Some((Err(e), (f, 0))),
            }
        }
    });
    let body = http_body_util::StreamBody::new(Box::pin(chunks));
    let (stream, hostport) = open(server, CONNECT_TIMEOUT)
        .await
        .map_err(|e| offline(server, &e))?;
    let call = async {
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| e.to_string())?;
        tokio::spawn(conn);
        let req = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri("/v1/files")
            .header("host", hostport)
            .header("user-agent", format!("imbo/{}", crate::VERSION))
            .header(HEADER_REQUEST_ID, uuid::Uuid::now_v7().to_string())
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/octet-stream")
            .header("content-length", size)
            .header(HEADER_FILE_NAME, imbo_proto::text::percent_encode(name))
            .header(HEADER_FILE_SHA256, sha256)
            .body(body)
            .map_err(|e| e.to_string())?;
        let res = tx.send_request(req).await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let bytes = res
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes();
        Ok::<_, String>((status, bytes))
    };
    let (status, bytes) = tokio::select! {
        r = call => r.map_err(|e| unreachable(server, &e))?,
        _ = progress.stalled() => {
            return Err(unreachable(server, &format!("no data for {} seconds", STALL.as_secs())));
        }
    };
    if (200..300).contains(&status) {
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        return Ok(ApiResponse {
            status,
            body,
            unread: None,
        });
    }
    Err(problem_from(status, &bytes))
}

/// API-027: download `/v1/files/{id}` into `dest`. Returns the size and
/// SHA-256 of what was written.
pub async fn download_file(
    server: &str,
    token: &str,
    id: uuid::Uuid,
    dest: &std::path::Path,
) -> Result<(u64, String), Problem> {
    let failed = |e: String| Problem::new(ErrorCode::ServerUnreachable, e);
    let no_answer = || {
        unreachable(
            server,
            &format!("no answer within {} seconds", STALL.as_secs()),
        )
    };
    let (stream, hostport) = open(server, CONNECT_TIMEOUT)
        .await
        .map_err(|e| unreachable(server, &e))?;
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| failed(e.to_string()))?;
    tokio::spawn(conn);
    let req = hyper::Request::builder()
        .method(hyper::Method::GET)
        .uri(format!("/v1/files/{id}"))
        .header("host", hostport)
        .header("user-agent", format!("imbo/{}", crate::VERSION))
        .header(HEADER_REQUEST_ID, uuid::Uuid::now_v7().to_string())
        .header("authorization", format!("Bearer {token}"))
        .body(Full::new(Bytes::new()))
        .map_err(|e| failed(e.to_string()))?;
    let res = tokio::time::timeout(STALL, tx.send_request(req))
        .await
        .map_err(|_| no_answer())?
        .map_err(|e| failed(e.to_string()))?;
    let status = res.status().as_u16();
    let mut body = res.into_body();
    if status != 200 {
        let bytes = tokio::time::timeout(STALL, body.collect())
            .await
            .map_err(|_| no_answer())?
            .map_err(|e| failed(e.to_string()))?
            .to_bytes();
        return Err(problem_from(status, &bytes));
    }
    let mut out = tokio::fs::File::create(dest)
        .await
        .map_err(|e| failed(format!("{}: {e}", dest.display())))?;
    let mut hasher = sha2::Sha256::new();
    let mut size = 0u64;
    loop {
        let frame = tokio::time::timeout(STALL, body.frame())
            .await
            .map_err(|_| failed("no data for 30 seconds".into()))?;
        let Some(frame) = frame else { break };
        let frame = frame.map_err(|e| failed(e.to_string()))?;
        if let Ok(data) = frame.into_data() {
            size += data.len() as u64;
            sha2::Digest::update(&mut hasher, &data);
            tokio::io::AsyncWriteExt::write_all(&mut out, &data)
                .await
                .map_err(|e| failed(format!("{}: {e}", dest.display())))?;
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut out)
        .await
        .map_err(|e| failed(e.to_string()))?;
    Ok((size, hex::encode(sha2::Digest::finalize(hasher))))
}

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub type Ws = WebSocketStream<Box<dyn Io>>;

pub enum WsError {
    /// Token rejected: stop reconnecting until the user logs in again.
    Unauthorized,
    Other(String),
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// TCP to the server within `connect_timeout`, then TLS for https within
/// `TLS_TIMEOUT`.
/// Returns the stream and the `host:port` part of the URL.
async fn open(server: &str, connect_timeout: Duration) -> Result<(Box<dyn Io>, String), String> {
    let (tls, rest) = if let Some(r) = server.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = server.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("bad server URL {server}"));
    };
    let hostport = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => {
            (h.to_string(), p.parse().unwrap_or(443))
        }
        _ => (hostport.to_string(), if tls { 443 } else { 80 }),
    };
    let tcp = tokio::time::timeout(connect_timeout, TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| "connect timed out".to_string())?
        .map_err(|e| e.to_string())?;
    tcp.set_nodelay(true).ok();
    let stream: Box<dyn Io> = if tls {
        let name =
            rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
        let handshake = tokio_rustls::TlsConnector::from(tls_config()).connect(name, tcp);
        let conn = tokio::time::timeout(TLS_TIMEOUT, handshake)
            .await
            .map_err(|_| "TLS handshake timed out".to_string())?
            .map_err(|e| format!("TLS: {e}"))?;
        Box::new(conn)
    } else {
        Box::new(tcp)
    };
    Ok((stream, hostport.to_string()))
}

pub async fn ws_connect(server: &str, token: &str) -> Result<Ws, WsError> {
    let (stream, hostport) = open(server, CONNECT_TIMEOUT * 4)
        .await
        .map_err(WsError::Other)?;
    let scheme = if server.starts_with("https://") {
        "wss"
    } else {
        "ws"
    };
    let mut req = format!("{scheme}://{hostport}/v1/ws")
        .into_client_request()
        .map_err(|e| WsError::Other(e.to_string()))?;
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|e| WsError::Other(e.to_string()))?,
    );
    match tokio::time::timeout(TOTAL_TIMEOUT, tokio_tungstenite::client_async(req, stream)).await {
        Err(_) => Err(WsError::Other("handshake timed out".into())),
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(res)))
            if res.status() == StatusCode::UNAUTHORIZED =>
        {
            Err(WsError::Unauthorized)
        }
        Ok(Err(e)) => Err(WsError::Other(e.to_string())),
    }
}

/// Servers for tests, on this computer.
#[cfg(test)]
pub mod fake {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;

    /// A server's status and what it says: a server in between says nothing
    /// that is JSON. No status: the connection ends.
    pub type Answer = (u16, Value);

    /// One that takes `wait` for each answer to what a request says; its
    /// address.
    pub async fn server(
        wait: Duration,
        answer: impl Fn(Value) -> Answer + Send + Sync + 'static,
    ) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let answer = answer.clone();
                tokio::spawn(async move {
                    let mut s = BufReader::new(s);
                    let mut size = 0;
                    loop {
                        let mut line = String::new();
                        s.read_line(&mut line).await.unwrap();
                        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                            size = n.trim().parse().unwrap();
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                    }
                    let mut body = vec![0; size];
                    s.read_exact(&mut body).await.unwrap();
                    let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let (status, said) = answer(body);
                    tokio::time::sleep(wait).await;
                    if status == 0 {
                        return;
                    }
                    let said = match said {
                        Value::Null => "<html>".into(),
                        v => v.to_string(),
                    };
                    let n = said.len();
                    let text = format!("HTTP/1.1 {status} x\r\ncontent-length: {n}\r\n\r\n{said}");
                    let _ = s.write_all(text.as_bytes()).await;
                });
            }
        });
        at
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use serde_json::json;

    use super::fake::server;
    use super::*;

    #[tokio::test]
    async fn a_server_that_takes_too_long_is_said_to_be_slow_and_not_asked_again() {
        let n = Arc::new(AtomicU32::new(0));
        let asked = n.clone();
        let at = server(Duration::from_secs(20), move |_| {
            asked.fetch_add(1, Ordering::Relaxed);
            (200, json!(1))
        })
        .await;
        let total = Duration::from_millis(500);
        for twice in [Twice::Nothing, Twice::Known, Twice::Again] {
            let r = request_with(&at, "POST", "/", None, None, None, total, twice).await;
            let p = r.err().unwrap();
            assert!(p.title.contains("slow"), "{p:?}");
            assert_eq!(maybe_done(&p), twice != Twice::Nothing, "{p:?}");
        }
        assert_eq!(n.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn without_a_line_it_is_said_in_seconds() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        let since = std::time::Instant::now();
        let send = json!({ "client_msg_id": "a" });
        let p = request(&at, "POST", "/", None, None, Some(&send)).await;
        let p = p.err().unwrap();
        assert!(since.elapsed() < Duration::from_secs(5));
        assert!(is_offline(&p) && !maybe_done(&p), "{p:?}");
    }

    #[tokio::test]
    async fn after_a_502_only_what_can_go_out_twice_does() {
        let ids = Arc::new(Mutex::new(vec![]));
        let seen = ids.clone();
        // Each second one gets through.
        let at = server(Duration::ZERO, move |body| {
            let mut seen = seen.lock().unwrap();
            seen.push(body["client_msg_id"].clone());
            if seen.len() % 2 == 1 {
                (502, Value::Null)
            } else {
                (201, json!(1))
            }
        })
        .await;
        let ask = |method, body| {
            let at = at.clone();
            async move { request(&at, method, "/", None, None, body).await }
        };
        assert!(ask("GET", None).await.is_ok());
        let send = json!({ "client_msg_id": "a" });
        assert!(ask("POST", Some(&send)).await.is_ok());
        assert_eq!(ids.lock().unwrap()[2..], [json!("a"), json!("a")]);
        let group = json!({ "name": "g" });
        let p = ask("POST", Some(&group)).await.err().unwrap();
        assert_eq!(ids.lock().unwrap().len(), 5);
        assert!(
            maybe_done(&p) && p.detail.contains("may have gone through"),
            "{p:?}"
        );
    }

    #[tokio::test]
    async fn what_the_server_itself_refuses_is_not_asked_again() {
        let n = Arc::new(AtomicU32::new(0));
        let asked = n.clone();
        let at = server(Duration::ZERO, move |_| {
            asked.fetch_add(1, Ordering::Relaxed);
            (503, json!(Problem::new(ErrorCode::Unavailable, "Retry.")))
        })
        .await;
        let p = request(&at, "GET", "/", None, None, None)
            .await
            .err()
            .unwrap();
        assert_eq!(
            (p.detail.as_str(), n.load(Ordering::Relaxed)),
            ("Retry.", 1)
        );
    }
}
