//! FLOW-ACTIVITY: the step a session is at, in the words its owner reads
//! elsewhere. A command's options, a path and an address stay on this
//! computer.

use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};
use imbo_proto::api::{MAX_STEP_CHARS, Step};
use imbo_proto::text::{strip_control, truncate_chars};

/// Most steps end at once and the model thinks about the next: one that is
/// over still counts for this long.
const LASTS: TimeDelta = TimeDelta::seconds(30);
/// Words of a command: the program and what it is told to do.
const WORDS: usize = 3;
/// A longer word is likelier a key than something to read.
const WORD: usize = 32;
/// Next to one of these, whatever the case and as an option too, even a
/// short word may be a secret.
const SECRET: [&str; 6] = ["auth", "login", "passwd", "password", "secret", "token"];

/// A session's newest step, and when it was over.
#[derive(Clone, Debug, PartialEq)]
pub struct Last {
    pub step: Step,
    pub ended: Option<DateTime<Utc>>,
}

impl Last {
    pub fn now(&self) -> Option<Step> {
        let over = self.ended.is_some_and(|at| Utc::now() - at > LASTS);
        (!over).then(|| self.step.clone())
    }
}

pub fn step(about: &str, text: Option<&str>) -> Step {
    let line = text.map(|t| {
        let words = strip_control(t, true);
        let line = words.split_whitespace().collect::<Vec<_>>().join(" ");
        match truncate_chars(&line, MAX_STEP_CHARS - 1) {
            (cut, true) => cut + "…",
            (whole, false) => whole,
        }
    });
    Step {
        about: about.into(),
        text: line.filter(|t| !t.is_empty()),
    }
}

/// Looking for `text`, up to what may be a key.
pub fn search(text: Option<&str>) -> Step {
    let key = |c: char| c.is_ascii_alphanumeric() || "_-+/=.~".contains(c);
    let text = text.map(|t| {
        let mut run = 0;
        for (at, c) in t.char_indices() {
            run = if key(c) { run + 1 } else { 0 };
            if run > WORD {
                // All of them take one byte.
                return &t[..at + 1 - run];
            }
        }
        t
    });
    step("search", text)
}

/// A step on the file at `path`.
pub fn file(about: &str, path: Option<&str>) -> Step {
    let name = path.and_then(|p| Path::new(p).file_name()?.to_str());
    step(about, name)
}

/// Reading the page at `url`: its site.
pub fn page(url: Option<&str>) -> Step {
    let site = url.and_then(|u| {
        let (_, rest) = u.split_once("://")?;
        let host = rest.split(['/', '?', '#']).next()?;
        host.rsplit('@').next()
    });
    step("read", site)
}

pub fn command(line: &str) -> Step {
    step("command", brief(line).as_deref())
}

/// The program a shell command runs and the plain words after it, `None`
/// when that isn't plain to see.
fn brief(line: &str) -> Option<String> {
    let line = line.replace('\n', " ; ");
    let mut words: Vec<&str> = vec![];
    // Inside a part that only sets things up for the command.
    let mut before = false;
    for word in line.split_whitespace() {
        let (word, ends) = match word.strip_suffix(';') {
            Some(w) => (w, true),
            None => (word, false),
        };
        if ["", "&&", "||", "|", "&"].contains(&word) {
            if !words.is_empty() {
                break;
            }
            before = false;
            continue;
        }
        if before {
            before = !ends;
            continue;
        }
        if words.is_empty() {
            let set = word.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
            if set && word.contains(['"', '\'', '$', '`']) {
                return None;
            }
            if set || ["sudo", "env", "time", "exec", "nohup"].contains(&word) {
                continue;
            }
            let shell = ["cd", "export", "source", ".", "set", "unset"];
            if shell.contains(&word) || word.starts_with('#') {
                before = !ends;
                continue;
            }
            let block = ["for", "while", "until", "if", "case", "function"];
            if block.contains(&word) || !plain(word) {
                return None;
            }
        } else if !plain(word) || word.chars().count() > WORD {
            break;
        }
        words.push(word.trim_end_matches('/').rsplit('/').next()?);
        if ends || words.len() == WORDS {
            break;
        }
    }
    if line.split_whitespace().any(by_secret) {
        words.truncate(1);
    }
    (!words.is_empty()).then(|| words.join(" "))
}

fn by_secret(word: &str) -> bool {
    let option = word.trim_start_matches('-');
    let name = match option.split_once('=') {
        Some((name, _)) if option != word => name,
        _ => option,
    };
    SECRET.iter().any(|s| name.eq_ignore_ascii_case(s))
}

fn plain(word: &str) -> bool {
    !word.starts_with('-')
        && !word.contains("://")
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || "._:/@+~-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_its_program_and_first_words() {
        for (line, short) in [
            ("pnpm test", Some("pnpm test")),
            (
                "cargo clippy --workspace -- -D warnings",
                Some("cargo clippy"),
            ),
            (
                "cd /w/pay && RUST_LOG=debug cargo test -p imbo",
                Some("cargo test"),
            ),
            ("cd /w/pay; ls", Some("ls")),
            (
                "source env.sh\npython3 scripts/ask-tests.py RUN-1",
                Some("python3 ask-tests.py RUN-1"),
            ),
            ("# build it\nmake all", Some("make all")),
            ("git push origin feature/x", Some("git push origin")),
            ("git status | head -3", Some("git status")),
            ("/opt/homebrew/bin/gh pr list", Some("gh pr list")),
            ("sudo -u x ls", None),
            ("for f in *; do rm $f; done", None),
            ("(cd x && make)", None),
            ("\"$BIN\" run", None),
            ("", None),
            ("cd /w", None),
        ] {
            assert_eq!(brief(line).as_deref(), short, "{line}");
        }
    }

    #[test]
    fn a_command_leaves_out_what_may_be_secret() {
        for (line, short) in [
            ("API_KEY=abc123 node run.js", Some("node run.js")),
            ("API_KEY='abc 123' node run.js", None),
            ("export TOKEN=abc && deploy now", Some("deploy now")),
            ("mysql -phunter2 shop", Some("mysql")),
            (
                "curl -H 'Authorization: Bearer x' https://a.dev",
                Some("curl"),
            ),
            ("curl https://a.dev/hook/T0/B0/xyz", Some("curl")),
            ("login 0123456789abcdef0123456789abcdef0", Some("login")),
            ("psql postgres://u:p@h/db", Some("psql")),
            ("redis-cli AUTH hunter2", Some("redis-cli")),
            ("docker login bob hunter2", Some("docker")),
            ("openssl passwd hunter2", Some("openssl")),
            ("tool bob hunter2 --password", Some("tool")),
            ("tool hunter2 --Password=x", Some("tool")),
            ("cargo test tokens", Some("cargo test tokens")),
        ] {
            assert_eq!(brief(line).as_deref(), short, "{line}");
        }
        let key = "sk-0123456789abcdef0123456789abcdef";
        let long = format!("谁还在用 {key} 这把钥匙");
        for (text, short) in [
            ("AddressForm", Some("AddressForm")),
            ("**/checkout/*.tsx", Some("**/checkout/*.tsx")),
            (key, None),
            (long.as_str(), Some("谁还在用")),
        ] {
            assert_eq!(search(Some(text)).text.as_deref(), short, "{text}");
        }
        let words = "很长的一句话中间没有空格也不是钥匙所以整句都留着给人看清楚它到底在找什么东西";
        assert_eq!(search(Some(words)).text.as_deref(), Some(words));
    }

    #[test]
    fn a_step_is_one_line_without_a_path() {
        let text = |s: Step| s.text;
        assert_eq!(text(file("edit", Some("/w/pay/a b.rs"))).unwrap(), "a b.rs");
        assert_eq!(text(file("edit", None)), None);
        assert_eq!(
            text(page(Some("https://u:p@docs.rs:443/x?k=1"))).unwrap(),
            "docs.rs:443"
        );
        assert_eq!(text(page(Some("docs.rs"))), None);
        assert_eq!(text(search(Some("a\n  b\u{7}"))).unwrap(), "a b");
        let long = text(search(Some(&"字".repeat(200)))).unwrap();
        assert_eq!(long.chars().count(), MAX_STEP_CHARS);
        assert_eq!(text(search(Some(" \n"))), None);
    }

    #[test]
    fn a_step_that_is_over_counts_a_little_longer() {
        let over = |secs| Last {
            step: step("edit", Some("a.rs")),
            ended: Some(Utc::now() - TimeDelta::seconds(secs)),
        };
        assert!(over(5).now().is_some());
        assert!(over(40).now().is_none());
        let going = Last {
            ended: None,
            ..over(0)
        };
        assert!(going.now().is_some());
    }
}
