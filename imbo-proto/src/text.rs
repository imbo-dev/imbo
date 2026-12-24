//! Validators and small text helpers used on both sides.

use crate::{MAX_GROUP_NAME_CHARS, MAX_NAME_CHARS, MAX_NOTE_CHARS, MAX_TITLE_CHARS};

/// Last 6 characters of the session ID with dashes removed, lowercase.
/// The end, not the start: Codex thread IDs are UUIDv7, whose leading
/// characters are a timestamp shared by every thread made the same day.
pub fn short_id(session_id: &str) -> String {
    let chars: Vec<char> = session_id.chars().filter(|c| *c != '-').collect();
    chars[chars.len().saturating_sub(6)..]
        .iter()
        .collect::<String>()
        .to_lowercase()
}

/// Characters that turn the text after them around, so what is drawn is
/// not the order it is written in.
pub fn turns_text(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Drop control characters (keeps newlines and tabs when `keep_lines`).
pub fn strip_control(s: &str, keep_lines: bool) -> String {
    s.chars()
        .filter(|c| !c.is_control() || (keep_lines && (*c == '\n' || *c == '\t')))
        .collect()
}

/// A name a program reports, on one line: control characters and the ones
/// that turn the text around are dropped, since nobody typed them and no
/// one would see them go.
pub fn strip_unseen(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !turns_text(*c))
        .collect()
}

/// `text` with every character that can't be seen, or that turns the rest
/// around, written as `⟨U+202E⟩`: the person allows what they read, and the
/// tool does what is there.
pub fn visible(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // England, Scotland and Wales are a black flag and a run of tag
        // characters; people have them in their names, so the run is kept
        // whole. A tag character on its own is there to hide text.
        if c == '\u{1F3F4}'
            && let Some(run) = flag_run(&chars[i + 1..])
        {
            out.extend(chars[i..i + 1 + run].iter());
            i += 1 + run;
            continue;
        }
        // Emoji and several scripts are written with the joiners; next to an
        // ASCII character they join nothing.
        let ascii = |c: Option<&char>| c.is_none_or(|c| c.is_ascii());
        let joins_nothing = matches!(c, '\u{200C}' | '\u{200D}')
            && (ascii(i.checked_sub(1).and_then(|j| chars.get(j))) || ascii(chars.get(i + 1)));
        if unseen(c) || joins_nothing {
            out.push_str(&format!("⟨U+{:04X}⟩", u32::from(c)));
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// How many characters after a black flag spell out one region's flag: the
/// tag letters of its code and the one that ends them (England is U+1F3F4
/// U+E0067 U+E0062 U+E0065 U+E006E U+E0067 U+E007F).
fn flag_run(after: &[char]) -> Option<usize> {
    let end = after.iter().position(|c| *c == '\u{E007F}')?;
    let letters = after[..end]
        .iter()
        .all(|c| ('\u{E0020}'..='\u{E007E}').contains(c));
    (end > 0 && letters).then_some(end + 1)
}

fn unseen(c: char) -> bool {
    match c {
        '\n' | '\t' => false,
        '\u{AD}'
        | '\u{61C}'
        | '\u{115F}'
        | '\u{1160}'
        | '\u{180E}'
        | '\u{200B}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{3164}'
        | '\u{FEFF}'
        | '\u{FFA0}'
        | '\u{E0000}'..='\u{E007F}' => true,
        _ => c.is_control(),
    }
}

/// A message's own text as a terminal shows it: what no font draws, and what
/// turns the rest around, written out; the characters people's own text
/// carries (zero width, soft hyphen, the marks that only lean a line) stay,
/// so an ordinary message reads the way it was written. Newlines and tabs
/// stay; a lone carriage return would take the cursor back over the line
/// above, so it is written out.
pub fn readable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\n' | '\t' => out.push(c),
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {
                out.push_str(&format!("⟨U+{:04X}⟩", u32::from(c)));
            }
            _ if c.is_control() => out.push_str(&format!("⟨U+{:04X}⟩", u32::from(c))),
            _ => out.push(c),
        }
    }
    out
}

/// A line of someone else's writing, such as a note, on one line: newlines
/// and tabs become spaces, the rest as [`visible`].
pub fn one_line(text: &str) -> String {
    visible(&text.replace(['\n', '\t'], " "))
}

/// Account name rule: 1–32 chars, no slash or control chars, not all digits.
pub fn validate_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    let n = name.chars().count();
    if n == 0 {
        return Err("Name cannot be empty.");
    }
    if n > MAX_NAME_CHARS {
        return Err("Name can be at most 32 characters.");
    }
    if name.contains('/') {
        return Err("Name cannot contain a slash.");
    }
    if name.starts_with('#') {
        return Err("Name cannot start with #.");
    }
    if name.chars().any(|c| c.is_control() || turns_text(c)) {
        return Err(
            "Name cannot contain control characters or ones that change the direction of text.",
        );
    }
    if name.chars().all(|c| c.is_ascii_digit()) {
        return Err("Name cannot be all digits.");
    }
    Ok(name.to_string())
}

pub fn validate_group_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    let n = name.chars().count();
    if n == 0 || n > MAX_GROUP_NAME_CHARS {
        return Err("Group name must be 1 to 64 characters.");
    }
    let bad = |c: char| c.is_control() || turns_text(c);
    if name.contains('/') || name.starts_with('#') || name.chars().any(bad) {
        return Err(
            "Group name cannot contain a slash, start with #, or contain control characters or ones that change the direction of text.",
        );
    }
    Ok(name.to_string())
}

/// A note someone sends with a request, as it is kept (DESIGN §9
/// `requests.note`): newlines become spaces, and characters no font draws
/// or that turn the rest around are dropped, so it reads on one line the
/// way it is written. Too long is still refused, so nobody loses the end of
/// what they wrote without being told.
pub fn clean_note(raw: &str, max: usize) -> Result<Option<String>, usize> {
    let turns = |c: char| {
        matches!(
            c,
            '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
        )
    };
    let note: String = raw
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control() && !turns(*c) && !turns_text(*c))
        .collect();
    let note = note.trim();
    if note.chars().count() > max {
        return Err(max);
    }
    Ok((!note.is_empty()).then(|| note.to_string()))
}

/// The note on a group link, which anyone who has the link reads without
/// signing in: one line of text that reads the way it is written, `None`
/// when empty.
pub fn validate_link_note(raw: &str) -> Result<Option<String>, &'static str> {
    let note = raw.trim();
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err("The note can be at most 200 characters.");
    }
    let turns = |c| {
        matches!(
            c,
            '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
        )
    };
    if note
        .chars()
        .any(|c| c.is_control() || turns(c) || turns_text(c))
    {
        return Err(
            "The note must be one line, without control characters or ones that change the direction of text.",
        );
    }
    Ok((!note.is_empty()).then(|| note.to_string()))
}

/// Session title as stored: control chars removed, at most 200 chars, short ID when empty.
pub fn clean_title(raw: &str, session_id: &str) -> String {
    let t: String = strip_unseen(raw)
        .trim()
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    if t.is_empty() {
        short_id(session_id)
    } else {
        t
    }
}

pub fn valid_email(s: &str) -> bool {
    let s = s.trim();
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && s.len() <= 254
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        && !domain.contains('@')
}

/// Parsed `to` field (DESIGN §9 收件人写法).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// `#1234567`
    Group(i32),
    /// `c912`: a channel, a topic or a huddle, by its number.
    Conversation(i64),
    /// `who/session` — contact name or account ID, then title or short ID.
    Direct { who: String, session: String },
    /// No slash: a group name, or a contact without a session.
    Bare(String),
}

pub fn parse_address(to: &str) -> Option<Address> {
    let to = to.trim();
    if to.is_empty() {
        return None;
    }
    if let Some(rest) = to.strip_prefix('#')
        && rest.len() == 7
        && rest.chars().all(|c| c.is_ascii_digit())
    {
        return rest.parse().ok().map(Address::Group);
    }
    if let Some(rest) = to.strip_prefix('c')
        && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_digit())
        && let Ok(id) = rest.parse()
    {
        return Some(Address::Conversation(id));
    }
    if let Some((who, session)) = to.split_once('/') {
        let (who, session) = (who.trim(), session.trim());
        if who.is_empty() || session.is_empty() {
            return None;
        }
        return Some(Address::Direct {
            who: who.to_string(),
            session: session.to_string(),
        });
    }
    Some(Address::Bare(to.to_string()))
}

/// Truncate to `max` characters; returns the text and whether it was cut.
pub fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        (s.to_string(), false)
    } else {
        (s.chars().take(max).collect(), true)
    }
}

/// RULE-015: which of `names` (who, one of their names) the body names
/// with `@`. Case doesn't matter, the longest name wins and names as long
/// all count; a name ending in an ASCII letter or digit must not run on
/// into another one, `-` or `_`.
pub fn mentioned<T: Copy + Ord>(body: &str, names: &[(T, String)]) -> Vec<T> {
    let mut hit = vec![];
    for (i, _) in body.match_indices('@') {
        let rest = &body[i + 1..];
        let mut best = 0;
        let mut who = vec![];
        for (named, name) in names {
            let Some(len) = names_at(rest, name) else {
                continue;
            };
            if len > best {
                best = len;
                who.clear();
            }
            if len == best && !who.contains(named) {
                who.push(*named);
            }
        }
        hit.extend(who);
    }
    hit.sort_unstable();
    hit.dedup();
    hit
}

/// How many bytes of `rest` the name takes, if `rest` starts with it.
fn names_at(rest: &str, name: &str) -> Option<usize> {
    let last = name.chars().last()?;
    let mut chars = rest.char_indices();
    for n in name.chars() {
        let (_, c) = chars.next()?;
        if !c.to_lowercase().eq(n.to_lowercase()) {
            return None;
        }
    }
    let len = chars.next().map_or(rest.len(), |(i, _)| i);
    let next = rest[len..].chars().next();
    let runs_on = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if last.is_ascii_alphanumeric() && next.is_some_and(runs_on) {
        return None;
    }
    Some(len)
}

/// Attachment name as stored (DESIGN §9 files.name): slashes, backslashes and
/// control characters become `_`, at most 255 bytes, never `.` or `..`.
pub fn clean_file_name(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() || turns_text(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if s.len() > 255 {
        let mut end = 255;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    match s.as_str() {
        "" => "file".into(),
        "." | ".." => "_".repeat(s.len()),
        _ => s,
    }
}

/// Percent-encode everything but unreserved characters (RFC 3986).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids() {
        assert_eq!(short_id("01a16f07-8c94-7c73-9b90-9F0D506D945D"), "6d945d");
        assert_eq!(short_id("ab-c"), "abc");
    }

    #[test]
    fn what_cannot_be_seen_is_written_out() {
        for (text, seen) in [
            ("rm -rf build\n\tmake", "rm -rf build\n\tmake"),
            ("echo \u{202E}cod.sh", "echo ⟨U+202E⟩cod.sh"),
            (
                "a\u{200B}b\u{FEFF}\u{2066}c\u{E0041}",
                "a⟨U+200B⟩b⟨U+FEFF⟩⟨U+2066⟩c⟨U+E0041⟩",
            ),
            ("ls\r\u{1b}[2K\u{9b}", "ls⟨U+000D⟩⟨U+001B⟩[2K⟨U+009B⟩"),
            ("全角，é 👨‍👩‍👧", "全角，é 👨‍👩‍👧"),
            ("npm i lod\u{200D}ash", "npm i lod⟨U+200D⟩ash"),
            ("می\u{200C}خواهم", "می\u{200C}خواهم"),
            // England's flag, then the same tag letters without a flag in
            // front and without the one that ends them.
            (
                "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F} Ben",
                "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F} Ben",
            ),
            ("Ben\u{E0067}\u{E007F}", "Ben⟨U+E0067⟩⟨U+E007F⟩"),
            ("🏴\u{E0067}\u{E0062}", "🏴⟨U+E0067⟩⟨U+E0062⟩"),
        ] {
            assert_eq!(visible(text), seen);
        }
    }

    /// A message keeps what people's own writing carries, and loses only
    /// what would move the cursor or turn the line around.
    #[test]
    fn a_message_reads_the_way_it_was_written() {
        for (text, seen) in [
            ("两行\n第二行\tx", "两行\n第二行\tx"),
            ("windows\r\nline", "windows\nline"),
            (
                "ok\r\u{1b}[1A\u{1b}[2K#7 alice",
                "ok⟨U+000D⟩⟨U+001B⟩[1A⟨U+001B⟩[2K#7 alice",
            ),
            ("exe\u{202E}gpj.", "exe⟨U+202E⟩gpj."),
            ("a\u{2066}b\u{2069}", "a⟨U+2066⟩b⟨U+2069⟩"),
            // Pasted from a web page: these stay.
            (
                "a\u{200B}b\u{FEFF}c\u{AD}d\u{200F}e",
                "a\u{200B}b\u{FEFF}c\u{AD}d\u{200F}e",
            ),
            ("👨‍👩‍👧 شلوم", "👨‍👩‍👧 شلوم"),
        ] {
            assert_eq!(readable(text), seen);
        }
    }

    #[test]
    fn a_note_stays_on_one_line() {
        assert_eq!(one_line("a\nb\tc"), "a b c");
        assert_eq!(one_line("a\r\nb"), "a⟨U+000D⟩ b");
        assert_eq!(one_line("x\u{202E}y"), "x⟨U+202E⟩y");
    }

    #[test]
    fn names() {
        assert!(validate_name("12345678").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name(&"x".repeat(33)).is_err());
        assert!(validate_name("").is_err());
        assert_eq!(validate_name("  bob ").unwrap(), "bob");
        assert!(validate_name("张三").is_ok());
    }

    /// A name is read, not run: one that turns itself around (U+202E writes
    /// "exe.gpj" as "jpg.exe") is refused, so nobody has to read a mark where
    /// a name belongs. A name a program reports is not refused, only cleaned.
    #[test]
    fn a_name_that_turns_itself_around_is_refused() {
        assert!(validate_name("ali\u{202E}ce").is_err());
        assert!(validate_name("ali\u{2067}ce").is_err());
        assert!(validate_group_name("API \u{202E}联调").is_err());
        assert!(validate_group_name("API 联调").is_ok());
        assert_eq!(clean_title("API \u{202E}联调", "s1"), "API 联调");
        assert_eq!(clean_file_name("src/\u{202E}gpj.exe"), "src__gpj.exe");
    }

    #[test]
    fn addresses() {
        assert_eq!(parse_address("#5520183"), Some(Address::Group(5520183)));
        assert_eq!(
            parse_address("bob/API 联调"),
            Some(Address::Direct {
                who: "bob".into(),
                session: "API 联调".into()
            })
        );
        assert_eq!(
            parse_address("kando-dev"),
            Some(Address::Bare("kando-dev".into()))
        );
        assert_eq!(parse_address("#12"), Some(Address::Bare("#12".into())));
        assert_eq!(parse_address("bob/"), None);
        assert_eq!(parse_address("  "), None);
    }

    #[test]
    fn file_names() {
        assert_eq!(clean_file_name("a/b\\c\u{7}.txt"), "a_b_c_.txt");
        assert_eq!(clean_file_name(".."), "__");
        assert_eq!(clean_file_name(""), "file");
        assert_eq!(clean_file_name(&"字".repeat(100)).len(), 255);
        let name = "报告 v2 (final).pdf";
        assert_eq!(percent_decode(&percent_encode(name)).as_deref(), Some(name));
        assert_eq!(percent_decode("%zz"), None);
    }

    #[test]
    fn emails() {
        assert!(valid_email("a@b.co"));
        assert!(!valid_email("not-an-email"));
        assert!(!valid_email("a@b"));
        assert!(!valid_email("a b@c.com"));
    }

    #[test]
    fn a_request_note_is_kept_on_one_line() {
        let ok = |s: &str| clean_note(s, 200).unwrap();
        assert_eq!(
            ok("  来看看我们的 API 😀  "),
            Some("来看看我们的 API 😀".into())
        );
        assert_eq!(ok("两行\n第二行"), Some("两行 第二行".into()));
        assert_eq!(ok("hi\u{202E}dlrow"), Some("hidlrow".into()));
        assert_eq!(ok("a\u{1b}[2Kb\u{7}"), Some("a[2Kb".into()));
        assert_eq!(ok(" \n\t "), None);
        assert_eq!(ok(&"字".repeat(200)), Some("字".repeat(200)));
        assert_eq!(clean_note(&"字".repeat(201), 200), Err(200));
        // What a note says, on the far side of the limit, is still counted
        // after the newlines are gone.
        assert_eq!(
            ok(&format!("{}\n", "字".repeat(200))),
            Some("字".repeat(200))
        );
    }

    #[test]
    fn link_notes() {
        let ok = |s: &str| validate_link_note(s).unwrap();
        assert_eq!(
            ok("  来看看我们的 API 😀 👩‍💻 "),
            Some("来看看我们的 API 😀 👩‍💻".into())
        );
        assert_eq!(ok("<b>hi</b> שלום"), Some("<b>hi</b> שלום".into()));
        assert_eq!(ok(" \n\t "), None);
        assert_eq!(
            ok(&format!(" {} ", "字".repeat(200))),
            Some("字".repeat(200))
        );
        assert!(validate_link_note(&"字".repeat(201)).is_err());
        for c in [
            '\0', '\n', '\r', '\t', '\u{1B}', '\u{7F}', '\u{85}', '\u{61C}', '\u{200E}',
            '\u{200F}', '\u{2028}', '\u{2029}', '\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}',
        ] {
            assert!(validate_link_note(&format!("a{c}b")).is_err(), "{c:?}");
        }
        assert!(validate_link_note("abc\u{202E}").is_err());
    }

    /// Sessions as small numbers, members as their account ID.
    fn here() -> Vec<(u32, String)> {
        let mut names = vec![];
        for (i, t) in ["前端", "api", "api-v2", "Docs"].iter().enumerate() {
            let id = i as u32 + 1;
            names.push((id, format!("37100{id}")));
            names.push((id, t.to_string()));
        }
        names.push((12345678, "bob".into()));
        names.push((12345678, "12345678".into()));
        names
    }

    #[test]
    fn mentions() {
        let (ids, none) = (|body| mentioned(body, &here()), Vec::<u32>::new());
        assert_eq!(ids("@前端 看一下"), [1]);
        assert_eq!(ids("@API 看一下"), [2]);
        assert_eq!(ids("@api-v2: 看一下"), [3]);
        assert_eq!(ids("@api帮看下"), [2]);
        assert_eq!(ids("找 @371004"), [4]);
        assert_eq!(ids("@apix 看一下"), none);
        assert_eq!(ids("@api_x 和 @3710011"), none);
        assert_eq!(ids("@前端 @docs"), [1, 4]);
        assert_eq!(ids("没有点名 a@b.c"), none);
    }

    #[test]
    fn mentions_people() {
        let (ids, none) = (|body| mentioned(body, &here()), Vec::<u32>::new());
        assert_eq!(ids("@Bob 看一下"), [12345678]);
        assert_eq!(ids("@12345678 看一下"), [12345678]);
        assert_eq!(ids("@bob @api"), [2, 12345678]);
        assert_eq!(ids("@bobby"), none);
        // A session and a member named alike both count.
        let mut alike = here();
        alike.push((23456789, "Docs".into()));
        assert_eq!(mentioned("@docs 看一下", &alike), [4, 23456789]);
    }
}
