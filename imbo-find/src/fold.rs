//! Text as the search sees it: one unit per letter, digit or character, the same for `Ａ`, `a` and
//! `A`, for 發 and 发. What stands between two units is dropped, so `user_id` and `userId` read alike.

use crate::table;

/// Signs are kept apart from letters, which end at 255.
const SIGN: u16 = 0x2100;
/// Between two messages.
pub const END: u16 = 0;
/// Between two sentences, or two words of a language that spaces its words: nothing matches across.
pub const BREAK: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    pub code: u16,
    /// Where it stands in the text, in bytes
    pub at: u32,
    pub len: u8,
    /// A word starts here: after a gap, or a capital after a small letter
    pub head: bool,
    /// A clause starts here: after a comma, a colon or a bracket
    pub clause: bool,
}

impl Unit {
    /// The code as a stream keeps it: a letter or digit that starts a word is 128 up.
    pub fn kept(&self) -> u16 {
        self.code
            + if self.head && self.code < 128 && self.code > BREAK {
                128
            } else {
                0
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    None,
    /// `_ - . / \ : @`: parts of one name
    Joint,
    Space,
    Stop,
}

fn gap(c: char) -> Gap {
    match c {
        '_' | '-' | '.' | '/' | '\\' | ':' | '@' | '\'' | '’' => Gap::Joint,
        '\n' | '\r' | '。' | '！' | '？' | '!' | '?' | '；' | ';' => Gap::Stop,
        _ => Gap::Space,
    }
}

/// Between two clauses. People remember what was said and not the commas in it, so only first
/// letters mind.
fn clause(c: char) -> bool {
    matches!(c, ',' | ':' | '、' | '(' | ')' | '…' | '—' | '|')
}

/// Signs that are part of what someone looks for: 100%, C++, C#.
fn sign(c: char, before: u16) -> bool {
    matches!(c, '%' | '+' | '&' | '$' | '¥' | '€' | '£' | '°')
        || c == '#' && matches!(before, 97..=122)
}

/// `é` is searched as `e`.
fn bare(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ǎ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ǐ' => 'i',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' => 'o',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

/// `Ａ` and `％` as `A` and `%`.
fn narrow(c: char) -> char {
    match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        '￥' => '¥',
        c => c,
    }
}

fn code(c: char) -> Option<u16> {
    let c = narrow(c);
    if c.is_ascii() {
        return c
            .is_ascii_alphanumeric()
            .then(|| c.to_ascii_lowercase() as u16);
    }
    if !c.is_alphanumeric() && (c as u32) < 0x1_f000 {
        return None;
    }
    let c = bare(c.to_lowercase().next().unwrap_or(c)) as u32;
    Some(match u16::try_from(c) {
        // 128 to 255 are letters that start a word
        Ok(c @ 128..256) => 0xf900 + c,
        Ok(c) => table::simple(c),
        // Emoji and rare characters share the private use area
        Err(_) => 0xe000 + (c % 0x1900) as u16,
    })
}

/// A character that stands by itself, as Chinese ones do.
pub fn alone(code: u16) -> bool {
    code >= 0x2e80
}

pub fn units(text: &str) -> Vec<Unit> {
    let mut out = Vec::with_capacity(text.len() / 2 + 1);
    each(text, |u| out.push(u));
    out
}

/// Only the codes, as a stream keeps them.
pub fn codes(text: &str, out: &mut Vec<u16>) {
    each(text, |u| out.push(u.kept()));
}

/// Case, width and variants evened out, everything else kept.
pub fn level(text: &str) -> Vec<char> {
    let even = |c: char| match code(c) {
        Some(u) if u < 0xe000 => char::from_u32(u32::from(u)).unwrap_or(c),
        _ if c.is_whitespace() => ' ',
        _ => c,
    };
    text.chars().map(even).collect()
}

fn each(text: &str, mut put: impl FnMut(Unit)) {
    let (mut before, mut between, mut small) = (END, Gap::None, false);
    let mut cut = false;
    for (at, c) in text.char_indices() {
        let c = narrow(c);
        let mark = between == Gap::None && sign(c, before) || sign(c, END);
        let Some(code) = code(c).or(mark.then_some(c as u16 | SIGN)) else {
            between = between.max(gap(c));
            cut |= clause(c);
            continue;
        };
        let apart = between == Gap::Stop || between == Gap::Space && !alone(before) && !alone(code);
        let unit = |code, len, head| Unit {
            code,
            at: at as u32,
            len,
            head,
            clause: cut,
        };
        if apart && before != END {
            put(unit(BREAK, 0, false));
        }
        let digit = |c: u16| (48..58).contains(&c);
        let head = before == END
            || between != Gap::None
            || alone(code)
            || alone(before)
            || small && c.is_uppercase()
            || digit(before) != digit(code);
        put(unit(code, c.len_utf8() as u8, head));
        (before, between, small) = (code, Gap::None, c.is_lowercase());
        cut = false;
    }
}
