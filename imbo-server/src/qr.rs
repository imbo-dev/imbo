//! FLOW-QR: a computer shows a code, a phone scans it, and whichever of the
//! two is signed in agrees to sign the other in. A computer that is signed
//! in shows one too, for the phone to say that its owner is there. Codes and
//! the two addresses they are compared by are kept in memory only.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use base64::Engine;
use imbo_proto::ErrorCode;
use imbo_proto::api::{
    Account, AppLoginResponse, DeviceInfo, QrAnswerRequest, QrDevice, QrFor, QrRequest, QrResponse,
    QrScanRequest, QrScanResponse, QrState, QrWaitRequest, QrWaitResponse,
};
use imbo_proto::text::strip_control;
use tokio::sync::Notify;
use tracing::info;
use uuid::Uuid;

use crate::auth::{Caller, token_hash};
use crate::error::{ApiError, ApiResult, err, rate_limited};
use crate::routes::Body;
use crate::routes::auth::{client_ip, sign_in_by_code};
use crate::state::St;

/// A code is good for this long, and once scanned the answer has as long again.
const LIVE: Duration = Duration::from_secs(120);
/// Kept past its end, to tell a used code from an expired one.
const KEEP: Duration = Duration::from_secs(600);
const WAIT: Duration = Duration::from_secs(25);
const MAX_CODES: usize = 20_000;

type Hash = Vec<u8>;

struct Code {
    code: Hash,
    purpose: QrFor,
    computer: DeviceInfo,
    /// The account and device of a computer that only wants to know that it
    /// is the person.
    confirm: Option<(i32, Uuid)>,
    /// Halves of the two sides; the phone's from the scan on.
    computer_secret: Hash,
    phone_secret: Option<Hash>,
    computer_ip: String,
    /// Who agrees: the account and App sign-in of the scanning phone, or of
    /// the desktop App showing the code.
    owner: Option<(Account, Uuid)>,
    phone: Option<DeviceInfo>,
    same_network: Option<bool>,
    state: QrState,
    until: Instant,
    /// The sign-in is being written.
    signing: bool,
    /// Kept for a side that lost the reply and asks again.
    sign_in: Option<AppLoginResponse>,
}

#[derive(Default)]
pub struct Codes {
    map: Mutex<HashMap<Uuid, Code>>,
    changed: Notify,
}

impl Code {
    fn settle(&mut self) {
        let open = match self.state {
            QrState::Shown | QrState::Scanned => true,
            QrState::Allowed => !self.signing,
            _ => false,
        };
        if open && Instant::now() >= self.until {
            self.state = QrState::Expired;
        }
    }

    fn left(&self) -> u64 {
        self.until
            .saturating_duration_since(Instant::now())
            .as_secs()
    }

    /// The side being signed in: it may ask for the sign-in.
    fn guest(&self) -> Option<&DeviceInfo> {
        match self.purpose {
            QrFor::Computer => Some(&self.computer),
            QrFor::Phone => self.phone.as_ref(),
        }
    }

    fn is_guest(&self, secret: &Hash) -> bool {
        match self.purpose {
            QrFor::Computer => self.computer_secret == *secret,
            QrFor::Phone => self.phone_secret.as_ref() == Some(secret),
        }
    }

    fn view(&self, secret: &Hash) -> QrWaitResponse {
        let computer = self.computer_secret == *secret;
        let guest = self.is_guest(secret);
        QrWaitResponse {
            state: self.state,
            expires_in_s: self.left(),
            account: (computer && self.purpose == QrFor::Computer)
                .then(|| self.owner.as_ref().map(|o| o.0.clone()))
                .flatten(),
            phone: (computer && self.purpose == QrFor::Phone)
                .then(|| self.phone.as_ref().map(shown))
                .flatten(),
            same_network: self.same_network,
            sign_in: self.sign_in.clone().filter(|_| guest),
        }
    }
}

impl Codes {
    /// Run `f` on the code one of whose halves is `secret`.
    fn with<T>(&self, secret: &Hash, f: impl FnOnce(&mut Code) -> T) -> Option<T> {
        let mut map = self.map.lock().unwrap();
        let c = map
            .values_mut()
            .find(|c| c.computer_secret == *secret || c.phone_secret.as_ref() == Some(secret))?;
        c.settle();
        Some(f(c))
    }
}

fn random(bytes: usize) -> String {
    let raw: [u8; 32] = rand::random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&raw[..bytes])
}

fn shown(d: &DeviceInfo) -> QrDevice {
    QrDevice {
        name: d.name.clone(),
        os: d.os.clone(),
    }
}

/// Printable and short, as they go on the other side's screen.
fn clean(d: DeviceInfo) -> DeviceInfo {
    let short = |s: &str| -> String { strip_control(s.trim(), false).chars().take(64).collect() };
    let name = short(&d.name);
    DeviceInfo {
        name: if name.is_empty() {
            "Unknown".into()
        } else {
            name
        },
        platform: short(&d.platform),
        os: d.os.as_deref().map(short).filter(|s| !s.is_empty()),
        client_version: short(&d.client_version),
    }
}

/// The same public address, or for IPv6 the same /64: a home or office
/// gives each device its own address there.
fn same_network(a: &str, b: &str) -> bool {
    let parse = |s: &str| s.parse::<IpAddr>().ok().map(|ip| ip.to_canonical());
    match (parse(a), parse(b)) {
        (Some(IpAddr::V6(a)), Some(IpAddr::V6(b))) => a.segments()[..4] == b.segments()[..4],
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The caller when the request carries a sign-in at all.
async fn caller(st: &St, headers: &HeaderMap) -> ApiResult<Option<Caller>> {
    if !headers.contains_key(header::AUTHORIZATION) {
        return Ok(None);
    }
    crate::auth::resolve(st, headers).await.map(Some)
}

async fn account(st: &St, id: i32) -> ApiResult<Account> {
    let (name, avatar): (String, Option<Uuid>) =
        sqlx::query_as("SELECT name, avatar_id FROM accounts WHERE id = $1")
            .bind(id)
            .fetch_one(&st.db)
            .await?;
    Ok(Account {
        id,
        name,
        email: None,
        avatar_url: crate::avatar::url_of(&st.cfg, avatar),
        admin: false,
    })
}

fn limit(st: &St, what: &str, ip: &str, max: usize, window: u64) -> ApiResult<()> {
    st.limiter
        .hit(&format!("qr-{what}:{ip}"), max, Duration::from_secs(window))
        .map_err(|wait| {
            rate_limited(
                "qr",
                None,
                "Too many codes from this network. Try again later.",
                wait,
            )
        })
}

fn wrong_side(detail: &str) -> ApiError {
    err(ErrorCode::QrWrongSide, detail)
}

fn expired() -> ApiError {
    err(
        ErrorCode::QrExpired,
        "This code has expired. Show a new one.",
    )
}

/// `POST /v1/qr`: a computer asks for a code to show.
pub async fn show(
    State(st): State<St>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Body(req): Body<QrRequest>,
) -> ApiResult<(StatusCode, Json<QrResponse>)> {
    let ip = client_ip(&headers, peer);
    limit(&st, "show", &ip, 300, 3600)?;
    let mut confirm = None;
    let owner = match (req.purpose, caller(&st, &headers).await?) {
        (QrFor::Computer, None) => None,
        (QrFor::Computer, Some(c)) if c.desktop() && !c.confirmed => {
            confirm = Some((c.account_id, c.device_id));
            None
        }
        (QrFor::Computer, Some(_)) => {
            return Err(wrong_side("This computer is already signed in."));
        }
        (QrFor::Phone, Some(c)) if c.desktop() => {
            c.require_owner()?;
            let app = c.app.unwrap_or_default();
            Some((account(&st, c.account_id).await?, app))
        }
        (QrFor::Phone, _) => {
            return Err(err(
                ErrorCode::Unauthorized,
                "Sign in to the desktop app first.",
            ));
        }
    };
    let (code, secret) = (random(16), random(32));
    let ticket = Code {
        code: token_hash(&code),
        purpose: req.purpose,
        computer: clean(req.device),
        confirm,
        computer_secret: token_hash(&secret),
        phone_secret: None,
        computer_ip: ip,
        owner,
        phone: None,
        same_network: None,
        state: QrState::Shown,
        until: Instant::now() + LIVE,
        signing: false,
        sign_in: None,
    };
    {
        let mut map = st.codes.map.lock().unwrap();
        map.retain(|_, c| c.until + KEEP > Instant::now());
        if map.len() >= MAX_CODES {
            return Err(err(
                ErrorCode::Unavailable,
                "Too many codes are out. Try again in a minute.",
            ));
        }
        map.insert(Uuid::now_v7(), ticket);
    }
    Ok((
        StatusCode::CREATED,
        Json(QrResponse {
            url: format!("https://imbo.dev/q/{code}"),
            secret,
            expires_in_s: LIVE.as_secs(),
        }),
    ))
}

/// `POST /v1/qr/scan`: a phone read the code. It belongs to that phone from
/// here on; the same phone may scan it again.
pub async fn scan(
    State(st): State<St>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Body(req): Body<QrScanRequest>,
) -> ApiResult<Json<QrScanResponse>> {
    let ip = client_ip(&headers, peer);
    limit(&st, "scan", &ip, 60, 60)?;
    let who = match caller(&st, &headers).await? {
        Some(c) if c.phone() => {
            let app = c.app.unwrap_or_default();
            Some((account(&st, c.account_id).await?, app))
        }
        Some(_) => return Err(wrong_side("Scan it with a phone.")),
        None => None,
    };
    let code = token_hash(req.code.trim());
    let secret = random(32);
    let answer = {
        let mut map = st.codes.map.lock().unwrap();
        let c = map
            .values_mut()
            .find(|c| c.code == code)
            .ok_or_else(expired)?;
        c.settle();
        match (c.purpose, &who, &req.device) {
            (QrFor::Computer, None, _) => {
                return Err(wrong_side("Sign in on this phone first."));
            }
            (QrFor::Phone, Some(_), _) => {
                return Err(wrong_side("This phone is already signed in."));
            }
            (QrFor::Phone, None, None) => {
                return Err(err(ErrorCode::InvalidRequest, "device is missing."));
            }
            _ => {}
        }
        if let (Some((theirs, _)), Some((mine, _))) = (c.confirm, &who)
            && theirs != mine.id
        {
            return Err(err(
                ErrorCode::OtherAccount,
                "This computer is signed in to another Imbo account.",
            ));
        }
        let again = c.state == QrState::Scanned
            && c.purpose == QrFor::Computer
            && c.owner.as_ref().map(|o| o.1) == who.as_ref().map(|w| w.1);
        match c.state {
            QrState::Shown => {}
            _ if again => {}
            QrState::Expired => return Err(expired()),
            _ => {
                return Err(err(
                    ErrorCode::QrUsed,
                    "This code was already used. Show a new one.",
                ));
            }
        }
        if c.purpose == QrFor::Computer {
            c.owner = who;
        } else {
            c.phone = req.device.map(clean);
        }
        let same = same_network(&c.computer_ip, &ip);
        (c.state, c.until) = (QrState::Scanned, Instant::now() + LIVE);
        c.phone_secret = Some(token_hash(&secret));
        c.same_network = Some(same);
        QrScanResponse {
            purpose: c.purpose,
            computer: shown(&c.computer),
            confirm: c.confirm.is_some(),
            same_network: same,
            secret,
            expires_in_s: LIVE.as_secs(),
        }
    };
    st.codes.changed.notify_waiters();
    Ok(Json(answer))
}

/// `POST /v1/qr/answer`: the signed-in side agrees or not.
pub async fn answer(
    State(st): State<St>,
    headers: HeaderMap,
    Body(req): Body<QrAnswerRequest>,
) -> ApiResult<StatusCode> {
    let c = caller(&st, &headers).await?.ok_or_else(|| {
        err(
            ErrorCode::Unauthorized,
            "Only the side that is signed in can answer.",
        )
    })?;
    let secret = token_hash(req.secret.trim());
    let to = if req.allow {
        QrState::Allowed
    } else {
        QrState::Refused
    };
    st.codes
        .with(&secret, |t| {
            if t.is_guest(&secret) || t.owner.as_ref().map(|o| o.1) != c.app {
                return Err(wrong_side("Only the side that is signed in can answer."));
            }
            match t.state {
                QrState::Scanned => {
                    t.state = to;
                    // The other side has as long again to pick it up.
                    t.until = Instant::now() + LIVE;
                    Ok(())
                }
                // The reply was lost and it asks again.
                s if s == to || (s == QrState::Done && req.allow) => Ok(()),
                QrState::Shown | QrState::Expired => Err(expired()),
                _ => Err(err(ErrorCode::QrUsed, "This was already answered.")),
            }
        })
        .unwrap_or_else(|| Err(expired()))?;
    info!(
        event = "qr_answer",
        account_id = c.account_id,
        allow = req.allow,
        "code answered"
    );
    st.codes.changed.notify_waiters();
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/qr/wait`: either side asks how it is going. The sign-in is
/// written when the side it is for picks it up, so none is left over when
/// that side is gone.
pub async fn wait(
    State(st): State<St>,
    Body(req): Body<QrWaitRequest>,
) -> ApiResult<Json<QrWaitResponse>> {
    let secret = token_hash(req.secret.trim());
    let end = tokio::time::Instant::now() + WAIT;
    loop {
        let changed = st.codes.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let (view, job, until) = st
            .codes
            .with(&secret, |c| {
                let take = c.state == QrState::Allowed && c.is_guest(&secret) && !c.signing;
                let job = take
                    .then(|| {
                        let device = c.confirm.map(|(_, device)| device);
                        Some((c.owner.as_ref()?.0.id, c.guest()?.clone(), device))
                    })
                    .flatten();
                c.signing |= job.is_some();
                (c.view(&secret), job, c.until)
            })
            .ok_or_else(|| err(ErrorCode::NotFound, "No such code."))?;
        if let Some((account_id, info, confirm)) = job {
            // On its own task: a caller that hangs up must not leave it half done.
            let (st, secret) = (st.clone(), secret.clone());
            let done = tokio::spawn(async move {
                let r = sign_in_by_code(&st, account_id, &info, confirm).await;
                st.codes.with(&secret, |c| {
                    c.signing = false;
                    if let Ok(r) = &r {
                        c.state = QrState::Done;
                        c.sign_in = Some(r.clone());
                    }
                });
                st.codes.changed.notify_waiters();
                r.map(|_| ())
            });
            done.await
                .map_err(|_| err(ErrorCode::Unavailable, "Signing in failed. Try again."))??;
            continue;
        }
        // The guest skips `allowed`: its sign-in follows at once.
        let pending = req.seen == Some(view.state)
            || (view.state == QrState::Allowed
                && st.codes.with(&secret, |c| c.is_guest(&secret)) == Some(true));
        if !pending || tokio::time::Instant::now() >= end {
            return Ok(Json(view));
        }
        let expiry = tokio::time::Instant::from_std(until);
        let next = if expiry > tokio::time::Instant::now() {
            expiry.min(end)
        } else {
            end
        };
        tokio::select! {
            _ = &mut changed => {}
            _ = tokio::time::sleep_until(next) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks() {
        assert!(same_network("203.0.113.9", "203.0.113.9"));
        assert!(!same_network("203.0.113.9", "203.0.113.10"));
        assert!(same_network("::ffff:203.0.113.9", "203.0.113.9"));
        assert!(same_network("2001:db8:1:2::1", "2001:db8:1:2:abcd::9"));
        assert!(!same_network("2001:db8:1:2::1", "2001:db8:1:3::1"));
        assert!(!same_network("2001:db8::1", "203.0.113.9"));
        assert!(!same_network("", ""));
    }

    fn ticket(state: QrState, until: Instant) -> (Codes, Hash) {
        let secret = token_hash("s");
        let codes = Codes::default();
        codes.map.lock().unwrap().insert(
            Uuid::nil(),
            Code {
                code: token_hash("c"),
                purpose: QrFor::Computer,
                computer: DeviceInfo {
                    name: "Studio".into(),
                    platform: "macos-aarch64".into(),
                    os: None,
                    client_version: "2.0.0".into(),
                },
                confirm: None,
                computer_secret: secret.clone(),
                phone_secret: None,
                computer_ip: String::new(),
                owner: None,
                phone: None,
                same_network: None,
                state,
                until,
                signing: false,
                sign_in: None,
            },
        );
        (codes, secret)
    }

    #[test]
    fn codes_run_out_until_the_sign_in_is_taken() {
        let past = Instant::now() - Duration::from_secs(1);
        for (was, then) in [
            (QrState::Shown, QrState::Expired),
            (QrState::Scanned, QrState::Expired),
            (QrState::Allowed, QrState::Expired),
            (QrState::Refused, QrState::Refused),
            (QrState::Done, QrState::Done),
        ] {
            let (codes, secret) = ticket(was, past);
            assert_eq!(codes.with(&secret, |c| c.state), Some(then));
        }
        // Taken in time, however long writing it takes.
        let (codes, secret) = ticket(QrState::Allowed, past);
        for c in codes.map.lock().unwrap().values_mut() {
            c.signing = true;
        }
        assert_eq!(codes.with(&secret, |c| c.state), Some(QrState::Allowed));
        let (codes, secret) = ticket(QrState::Shown, Instant::now() + LIVE);
        assert_eq!(codes.with(&secret, |c| c.state), Some(QrState::Shown));
        assert!(codes.with(&token_hash("other"), |_| ()).is_none());
    }

    #[test]
    fn names_are_cut_and_never_empty() {
        let d = |name: &str| DeviceInfo {
            name: name.into(),
            platform: "macos-aarch64".into(),
            os: Some(" ".into()),
            client_version: "2.0.0".into(),
        };
        assert_eq!(clean(d(&"长".repeat(100))).name.chars().count(), 64);
        assert_eq!(clean(d(" \n ")).name, "Unknown");
        assert_eq!(clean(d("a")).os, None);
    }
}
