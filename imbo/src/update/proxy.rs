//! The proxy set in Windows itself. curl goes by variables alone, which few
//! people there set: they turn on the system proxy.

use std::ptr::null;

use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A,
    WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS,
    WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO, WinHttpCloseHandle,
    WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl, WinHttpOpen,
};
use windows_sys::core::PWSTR;

/// The proxy to `url`, as curl takes it; `None` when there is none, or a
/// variable names one, which curl finds itself.
pub fn to(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = host_of(rest);
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if set("all_proxy") || set(&format!("{scheme}_proxy")) {
        return None;
    }
    // Windows never takes a proxy to the computer itself.
    if ["localhost", "127.*", "::1"]
        .iter()
        .any(|r| covers(r, &host))
    {
        return None;
    }
    let mut own = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // SAFETY: it fills in `own`, whose texts are ours to free.
    let (script, proxies, direct) = unsafe {
        if WinHttpGetIEProxyConfigForCurrentUser(&mut own) == 0 {
            return None;
        }
        let script = taken(own.lpszAutoConfigUrl);
        (script, taken(own.lpszProxy), taken(own.lpszProxyBypass))
    };
    if let Some(proxies) = by_script(url, own.fAutoDetect != 0, script.as_deref()) {
        return named(scheme, &proxies);
    }
    let direct = direct.unwrap_or_default();
    if direct.split([';', ' ']).any(|rule| covers(rule, &host)) {
        return None;
    }
    named(scheme, &proxies?)
}

/// What the network's script or the one at `script` says for `url`, empty for
/// no proxy; `None` when there is no script, or it can't be had.
fn by_script(url: &str, detect: bool, script: Option<&str>) -> Option<String> {
    let script = script.map(wide);
    let mut ask = WINHTTP_AUTOPROXY_OPTIONS::default();
    if detect {
        ask.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
        ask.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
    }
    if let Some(script) = &script {
        ask.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
        ask.lpszAutoConfigUrl = script.as_ptr();
    }
    if ask.dwFlags == 0 {
        return None;
    }
    let mut answer = WINHTTP_PROXY_INFO::default();
    // SAFETY: every text outlives the calls; those in `answer` are ours to
    // free.
    unsafe {
        let session = WinHttpOpen(null(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), 0);
        if session.is_null() {
            return None;
        }
        let ok = WinHttpGetProxyForUrl(session, wide(url).as_ptr(), &mut ask, &mut answer);
        WinHttpCloseHandle(session);
        let proxies = taken(answer.lpszProxy);
        taken(answer.lpszProxyBypass);
        (ok != 0).then(|| proxies.unwrap_or_default())
    }
}

/// `host` in `host:port/path`, in lower case.
fn host_of(rest: &str) -> String {
    let at = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let at = at.rsplit('@').next().unwrap_or_default();
    let host = match at.strip_prefix('[') {
        Some(six) => six.split(']').next(),
        None => at.split(':').next(),
    };
    host.unwrap_or_default().to_lowercase()
}

/// The first for `scheme` in what Windows keeps: `host:port` for all of them,
/// or `http=host:port;https=host:port`.
fn named(scheme: &str, proxies: &str) -> Option<String> {
    let mut all = proxies.split([';', ' ']).filter(|p| !p.is_empty());
    all.find_map(|p| match p.split_once('=') {
        Some((of, p)) => of.eq_ignore_ascii_case(scheme).then(|| p.into()),
        None => Some(p.into()),
    })
}

/// Whether `host` is one a rule such as `*.corp.example`, `10.*` or `<local>`
/// takes no proxy to.
fn covers(rule: &str, host: &str) -> bool {
    if rule == "<local>" {
        return !host.contains('.');
    }
    let rule = rule.to_lowercase();
    let mut parts = rule.split('*');
    let Some(mut left) = host.strip_prefix(parts.next().unwrap_or_default()) else {
        return false;
    };
    let Some(end) = parts.next_back() else {
        return left.is_empty();
    };
    for part in parts {
        let Some((_, after)) = left.split_once(part) else {
            return false;
        };
        left = after;
    }
    left.ends_with(end)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The text at `text`, freed; `None` when there is none.
///
/// # Safety
/// `text` is null, or a text that ends in a zero and is ours to free.
unsafe fn taken(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the caller's.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let said = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        GlobalFree(text.cast());
        (!said.is_empty()).then_some(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proxy_for_the_scheme_is_found() {
        let of = |scheme, all| named(scheme, all);
        assert_eq!(of("https", "127.0.0.1:7897").unwrap(), "127.0.0.1:7897");
        let each = "http=a:1;https=b:2;socks=c:3";
        assert_eq!(of("https", each).unwrap(), "b:2");
        assert_eq!(of("http", each).unwrap(), "a:1");
        // What a script says when there are several to try.
        assert_eq!(of("https", "a:1;b:2").unwrap(), "a:1");
        assert_eq!(of("https", "socks=c:3"), None);
        assert_eq!(of("https", ""), None);
    }

    #[test]
    fn a_rule_covers_its_hosts() {
        for (rule, host) in [
            ("github.com", "github.com"),
            ("GitHub.com", "github.com"),
            ("*.github.com", "api.github.com"),
            ("10.*", "10.0.2.2"),
            ("192.168.*.1", "192.168.3.1"),
            ("*", "github.com"),
            ("<local>", "server"),
        ] {
            assert!(covers(rule, host), "{rule} {host}");
        }
        for (rule, host) in [
            ("", "github.com"),
            ("github.com", "api.github.com"),
            ("*.github.com", "github.com"),
            ("10.*", "github.com"),
            ("<local>", "github.com"),
        ] {
            assert!(!covers(rule, host), "{rule} {host}");
        }
    }

    #[test]
    fn the_host_is_told_from_the_rest() {
        assert_eq!(host_of("GitHub.com/imbo-dev"), "github.com");
        assert_eq!(host_of("me:pass@10.0.2.2:18461"), "10.0.2.2");
        assert_eq!(host_of("[::1]:80/a"), "::1");
    }
}
