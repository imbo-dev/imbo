//! A task sheet: a file `imbo/<name>.md` in a project that says who does a
//! job, what comes back and, in plain words, how it is done. The server, the
//! daemon and the command line all read it with this and nothing else, so
//! they never disagree about one.

use std::fmt;

use serde_json::{Map, Value, json};

use crate::{TOOL_CLAUDE, TOOL_CODEX};

/// The folder in a project its sheets are in.
pub const FOLDER: &str = "imbo";
pub const MAX_BYTES: usize = 100_000;
const MAX_NAME_CHARS: usize = 60;
const MAX_TASK_CHARS: usize = 8000;
const MAX_FIELDS: usize = 50;
/// How long a job may take, from the moment it is sent.
const WITHIN: std::ops::RangeInclusive<f64> = 10.0..=86_400.0;
const WITHIN_S: i32 = 3600;

#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub by: By,
    pub within_s: i32,
    /// What comes back; nothing is expected when there is none.
    pub returns: Vec<Field>,
    /// How it is done.
    pub task: String,
    /// Its settings are written in Chinese, and so is what Imbo adds.
    pub zh: bool,
}

/// Who does it.
#[derive(Debug, Clone, PartialEq)]
pub enum By {
    /// A new session, for this job alone.
    Session(Uses),
    /// The sessions that listen in a channel, among themselves.
    Channel(Channel),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Uses {
    pub tool: &'static str,
    pub model: String,
    /// `None` leaves it to the tool.
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Channel {
    Id(i64),
    Name(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub kind: Kind,
    pub list: bool,
    /// May come back as null, when it can't be found out.
    pub maybe: bool,
    pub about: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text,
    Number,
    Integer,
    Bool,
    OneOf(Vec<String>),
}

/// What is wrong with a sheet, and on which line.
#[derive(Debug, Clone, PartialEq)]
pub struct Wrong {
    pub line: usize,
    pub what: String,
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

fn wrong<T>(line: usize, what: impl Into<String>) -> Result<T, Wrong> {
    Err(Wrong {
        line,
        what: what.into(),
    })
}

/// Whether a sheet can be called this: it is a file's name and what code
/// asks for it by.
pub fn is_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

const SETTINGS: &str = "The settings are 用 (use), 发到 (to), 最晚 (within) and 交回 (returns)";

impl Sheet {
    /// `text` is the whole file `imbo/<name>.md`.
    pub fn parse(name: &str, text: &str) -> Result<Self, Wrong> {
        if !is_name(name) {
            return wrong(
                1,
                format!(
                    "a sheet's name is 1 to {MAX_NAME_CHARS} letters, digits, - and _, not {name:?}"
                ),
            );
        }
        if text.len() > MAX_BYTES {
            return wrong(1, "the sheet is over 100 KB");
        }
        let text = text.trim_start_matches('\u{feff}');
        let lines: Vec<&str> = text.lines().collect();
        if lines.first().is_none_or(|l| l.trim_end() != "---") {
            return wrong(
                1,
                "a sheet starts with a line ---, its settings, and another line ---",
            );
        }
        let Some(end) = lines.iter().skip(1).position(|l| l.trim_end() == "---") else {
            return wrong(1, "the line --- that ends the settings is missing");
        };
        let end = end + 1;

        let mut read = Settings::default();
        let mut at = 1;
        while at < end {
            let (line, n) = (lines[at], at + 1);
            at += 1;
            if blank(line) {
                continue;
            }
            if line.starts_with([' ', '\t', '\u{3000}']) {
                return wrong(
                    n,
                    "only the lines under 交回 (returns) are indented, each like 名字: string",
                );
            }
            let Some((key, value)) = split(line) else {
                return wrong(
                    n,
                    format!("this isn't a setting. {SETTINGS}, each with a colon"),
                );
            };
            let mut below = vec![];
            while at < end && (blank(lines[at]) || lines[at].starts_with([' ', '\t', '\u{3000}'])) {
                if !blank(lines[at]) {
                    below.push((at + 1, lines[at].trim()));
                }
                at += 1;
            }
            read.setting(n, key, value, &below)?;
        }
        let by = match (read.uses, read.to) {
            (Some(u), None) => By::Session(u),
            (None, Some(c)) => By::Channel(c),
            (Some(_), Some(_)) => {
                return wrong(
                    1,
                    "用 (use) opens a new session and 发到 (to) goes to a channel: keep one of them",
                );
            }
            (None, None) => {
                return wrong(
                    1,
                    "say who does it: 用: claude-code, opus (use) for a new session, or 发到: \"#频道\" (to) for a channel",
                );
            }
        };
        let task = lines[end + 1..].join("\n").trim().to_string();
        if !(1..=MAX_TASK_CHARS).contains(&task.chars().count()) {
            return wrong(
                end + 2,
                "below the settings, say how it is done, in 1 to 8000 characters",
            );
        }
        Ok(Self {
            name: name.into(),
            by,
            within_s: read.within_s.unwrap_or(WITHIN_S),
            returns: read.returns.unwrap_or_default(),
            task,
            zh: read.zh.unwrap_or_default(),
        })
    }

    /// The JSON Schema of what comes back.
    pub fn schema(&self) -> Option<Value> {
        if self.returns.is_empty() {
            return None;
        }
        let names: Vec<&str> = self.returns.iter().map(|f| f.name.as_str()).collect();
        let each: Map<String, Value> = self
            .returns
            .iter()
            .map(|f| (f.name.clone(), f.schema()))
            .collect();
        Some(json!({
            "type": "object",
            "properties": each,
            "required": names,
            "additionalProperties": false,
        }))
    }
}

impl Field {
    fn schema(&self) -> Value {
        let one = |kind: &str, maybe: bool| match maybe {
            true => json!({ "type": [kind, "null"] }),
            false => json!({ "type": kind }),
        };
        let maybe = self.maybe && !self.list;
        let mut s = match &self.kind {
            Kind::Text => one("string", maybe),
            Kind::Number => one("number", maybe),
            Kind::Integer => one("integer", maybe),
            Kind::Bool => one("boolean", maybe),
            Kind::OneOf(of) => {
                let mut of: Vec<Value> = of.iter().map(|o| json!(o)).collect();
                of.extend(maybe.then_some(Value::Null));
                json!({ "enum": of })
            }
        };
        if self.list {
            let items = s;
            s = one("array", self.maybe);
            s["items"] = items;
        }
        if let Some(about) = &self.about {
            s["description"] = json!(about);
        }
        s
    }
}

#[derive(Default)]
struct Settings {
    uses: Option<Uses>,
    to: Option<Channel>,
    within_s: Option<i32>,
    returns: Option<Vec<Field>>,
    zh: Option<bool>,
}

impl Settings {
    fn setting(
        &mut self,
        n: usize,
        key: &str,
        value: &str,
        below: &[(usize, &str)],
    ) -> Result<(), Wrong> {
        let zh = !key.is_ascii();
        self.zh.get_or_insert(zh);
        let twice = || wrong(n, format!("{key} is there twice"));
        let key = key.to_lowercase();
        if matches!(key.as_str(), "交回" | "returns") {
            if !value.is_empty() {
                return wrong(
                    n,
                    "what comes back goes on the lines below, indented, one on each: 名字: string",
                );
            }
            if self.returns.is_some() {
                return twice();
            }
            self.returns = Some(fields(n, below)?);
            return Ok(());
        }
        if let Some((n, _)) = below.first() {
            return wrong(*n, "only the lines under 交回 (returns) are indented");
        }
        let empty = value.is_empty();
        match key.as_str() {
            "用" | "use" if self.uses.is_some() => return twice(),
            "用" | "use" => self.uses = Some(uses(n, value)?),
            "发到" | "to" if self.to.is_some() => return twice(),
            "发到" | "to" if empty => return wrong(n, "name a channel, like \"#运维\" or c912"),
            "发到" | "to" => self.to = Some(channel(n, value)?),
            "最晚" | "within" if self.within_s.is_some() => return twice(),
            "最晚" | "within" => self.within_s = Some(within(n, value)?),
            _ => return wrong(n, format!("there is no setting {key}. {SETTINGS}")),
        }
        Ok(())
    }
}

/// Nothing on it, or a note.
fn blank(line: &str) -> bool {
    let line = line.trim();
    line.is_empty() || line.starts_with('#')
}

/// `key: value`, without the note after it.
fn split(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once([':', '：'])?;
    let value = value.trim();
    let value = if value.starts_with("# ") {
        ""
    } else {
        value.split_once(" # ").map_or(value, |(v, _)| v.trim_end())
    };
    Some((unquoted(key.trim()), value))
}

fn unquoted(s: &str) -> &str {
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('「', '」')] {
        let inside = s.strip_prefix(open).and_then(|s| s.strip_suffix(close));
        if let Some(inside) = inside {
            return inside.trim();
        }
    }
    s
}

fn uses(n: usize, value: &str) -> Result<Uses, Wrong> {
    let words: Vec<&str> = unquoted(value)
        .split([',', '，', '、'])
        .map(|w| unquoted(w.trim()))
        .collect();
    let how =
        "write the tool, the model and, if you like, how hard it thinks: claude-code, opus, high";
    let (tool, model, effort) = match words[..] {
        [tool, model] => (tool, model, None),
        [tool, model, effort] => (tool, model, Some(effort)),
        _ => return wrong(n, how),
    };
    if model.is_empty() || effort == Some("") {
        return wrong(n, how);
    }
    let tool = match tool.to_lowercase().replace(' ', "-").as_str() {
        TOOL_CLAUDE => TOOL_CLAUDE,
        TOOL_CODEX => TOOL_CODEX,
        _ => return wrong(n, "the tool is claude-code or codex"),
    };
    let long = |w: &str| w.chars().count() > 100 || w.chars().any(char::is_control);
    if long(model) || effort.is_some_and(long) {
        return wrong(n, how);
    }
    Ok(Uses {
        tool,
        model: model.into(),
        effort: effort.map(level),
    })
}

/// How hard it thinks, as the tools have it. In Chinese it goes by what the
/// apps call it.
fn level(word: &str) -> String {
    match word {
        "最低" => "minimal".into(),
        "低" => "low".into(),
        "中" => "medium".into(),
        "高" => "high".into(),
        "很高" => "xhigh".into(),
        "最高" => "max".into(),
        "极限" => "ultra".into(),
        "持续" => "persistent".into(),
        own => own.to_lowercase(),
    }
}

fn channel(n: usize, value: &str) -> Result<Channel, Wrong> {
    let name = unquoted(value);
    let id = name.strip_prefix(['c', 'C']).and_then(|d| {
        let digits = !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| d.parse().ok()).flatten()
    });
    if let Some(id) = id {
        return Ok(Channel::Id(id));
    }
    let name = name.trim_start_matches(['#', '＃']).trim();
    if !(1..=crate::MAX_CHANNEL_NAME_CHARS).contains(&name.chars().count()) {
        return wrong(n, "name one channel, like \"#运维\" or c912");
    }
    Ok(Channel::Name(name.into()))
}

fn within(n: usize, value: &str) -> Result<i32, Wrong> {
    let value = unquoted(value);
    let digits = value
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(value.len());
    let (much, unit) = value.split_at(digits);
    let unit = match unit.trim().to_lowercase().as_str() {
        "秒" | "秒钟" | "s" | "sec" | "second" | "seconds" => 1.0,
        "分" | "分钟" | "m" | "min" | "minute" | "minutes" => 60.0,
        "小时" | "个小时" | "时" | "h" | "hour" | "hours" => 3600.0,
        _ => {
            return wrong(
                n,
                "write how long it may take, like 30 分钟, 2 小时, 90s or 2h",
            );
        }
    };
    let seconds = much.parse::<f64>().unwrap_or_default() * unit;
    if !WITHIN.contains(&seconds) {
        return wrong(n, "it can take 10 seconds to 24 hours");
    }
    Ok(seconds as i32)
}

fn fields(n: usize, below: &[(usize, &str)]) -> Result<Vec<Field>, Wrong> {
    let mut out: Vec<Field> = vec![];
    if below.is_empty() {
        return wrong(
            n,
            "nothing is written under it. Indent one line for each thing that comes back, like 原因: string, or leave it out",
        );
    }
    for (n, line) in below {
        let (line, about) = match line.split_once(['#', '＃']) {
            Some((l, about)) => (l, about.trim()),
            None => (*line, ""),
        };
        let Some((name, kind)) = line.split_once([':', '：']) else {
            return wrong(*n, "write a name, a colon and what it is: 原因: string");
        };
        let name = unquoted(name.trim());
        if name.is_empty() || name.chars().count() > 60 || name.contains(['"', '\\']) {
            return wrong(
                *n,
                "the name before the colon is 1 to 60 characters, without quotes",
            );
        }
        if out.iter().any(|f| f.name == name) {
            return wrong(*n, format!("{name} is there twice"));
        }
        let (kind, list, maybe) = kind_of(*n, kind.trim())?;
        out.push(Field {
            name: name.into(),
            kind,
            list,
            maybe,
            about: (!about.is_empty()).then(|| about.into()),
        });
    }
    if out.len() > MAX_FIELDS {
        return wrong(n, format!("at most {MAX_FIELDS} things can come back"));
    }
    Ok(out)
}

fn kind_of(n: usize, written: &str) -> Result<(Kind, bool, bool), Wrong> {
    let (rest, maybe) = match written.strip_suffix(['?', '？']) {
        Some(rest) => (rest.trim_end(), true),
        None => (written, false),
    };
    let (rest, list) = match rest.strip_suffix("[]") {
        Some(rest) => (rest.trim_end(), true),
        None => (rest, false),
    };
    let kinds = "string, number, integer, boolean, or a choice like 高 | 中 | 低; [] after it makes a list, ? last lets it be empty";
    if rest.contains(['|', '｜']) {
        let rest = rest
            .strip_prefix('(')
            .and_then(|r| r.strip_suffix(')'))
            .unwrap_or(rest);
        let of: Vec<String> = rest
            .split(['|', '｜'])
            .map(|o| unquoted(o.trim()).to_string())
            .collect();
        let twice = of.iter().enumerate().any(|(i, o)| of[..i].contains(o));
        if twice || of.iter().any(|o| o.is_empty() || o.chars().count() > 100) {
            return wrong(
                n,
                "a choice has different words between the bars: 高 | 中 | 低",
            );
        }
        return Ok((Kind::OneOf(of), list, maybe));
    }
    let kind = match rest.to_lowercase().as_str() {
        "string" | "text" | "文字" | "文本" => Kind::Text,
        "number" | "数" | "数字" => Kind::Number,
        "integer" | "int" | "整数" => Kind::Integer,
        "boolean" | "bool" | "是否" => Kind::Bool,
        "" => return wrong(n, format!("say what it is: {kinds}")),
        _ => return wrong(n, format!("{rest} isn't one of the kinds: {kinds}")),
    };
    Ok((kind, list, maybe))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ERRORS: &str = "---
用: claude-code, opus, high
最晚: 30 分钟
交回:
  原因: string        # 一句话
  文件: string[]
  级别: 高 | 中 | 低
  提交: string?       # 查不到就空着
  次数: integer
  要不要回滚: 是否
---

看 `src/` 里最近的改动，找出报错是哪一行引起的。
";

    fn settings(head: &str) -> Result<Sheet, Wrong> {
        Sheet::parse("x", &format!("---\n{head}\n---\n做一件事。"))
    }

    fn on(head: &str) -> (usize, String) {
        let w = settings(head).unwrap_err();
        (w.line, w.what)
    }

    #[test]
    fn a_sheet_for_a_new_session() {
        let s = Sheet::parse("查报错", ERRORS).unwrap();
        assert_eq!(
            s.by,
            By::Session(Uses {
                tool: TOOL_CLAUDE,
                model: "opus".into(),
                effort: Some("high".into()),
            })
        );
        assert_eq!((s.within_s, s.zh), (1800, true));
        let effort = |word: &str| {
            let text = ERRORS.replace("opus, high", &format!("opus，{word}"));
            match Sheet::parse("查报错", &text).unwrap().by {
                By::Session(u) => u.effort.unwrap(),
                By::Channel(_) => unreachable!(),
            }
        };
        let words = ["低", "中", "高", "很高", "最高", "Max"].map(effort);
        assert_eq!(words, ["low", "medium", "high", "xhigh", "max", "max"]);
        assert!(s.task.starts_with("看 `src/`") && s.task.ends_with("引起的。"));
        let schema = s.schema().unwrap();
        let props = &schema["properties"];
        assert_eq!(
            props["原因"],
            json!({ "type": "string", "description": "一句话" })
        );
        assert_eq!(
            props["文件"],
            json!({ "type": "array", "items": { "type": "string" } })
        );
        assert_eq!(props["级别"], json!({ "enum": ["高", "中", "低"] }));
        assert_eq!(props["提交"]["type"], json!(["string", "null"]));
        assert_eq!(props["要不要回滚"], json!({ "type": "boolean" }));
        assert_eq!(schema["required"].as_array().unwrap().len(), 6);
        assert_eq!(schema["additionalProperties"], json!(false));
    }

    #[test]
    fn a_sheet_for_a_channel() {
        for (to, want) in [
            ("发到: \"#运维\"", Channel::Name("运维".into())),
            ("发到: #运维 # 值班的人都在", Channel::Name("运维".into())),
            ("发到：＃运维", Channel::Name("运维".into())),
            ("to: ops", Channel::Name("ops".into())),
            ("to: c912", Channel::Id(912)),
            ("to: cd12", Channel::Name("cd12".into())),
        ] {
            assert_eq!(settings(to).unwrap().by, By::Channel(want), "{to}");
        }
        let s = settings("to: ops").unwrap();
        // Nothing comes back: it only tells the channel.
        assert_eq!((s.schema(), s.within_s, s.zh), (None, 3600, false));
    }

    #[test]
    fn the_same_sheet_on_windows() {
        let crlf = format!("\u{feff}{}", ERRORS.replace('\n', "\r\n"));
        assert_eq!(
            Sheet::parse("查报错", &crlf).unwrap(),
            Sheet::parse("查报错", ERRORS).unwrap()
        );
    }

    #[test]
    fn how_long() {
        for (written, s) in [
            ("1 小时", 3600),
            ("30分钟", 1800),
            ("90 秒", 90),
            ("1.5h", 5400),
            ("2 hours", 7200),
            ("24h", 86_400),
        ] {
            let head = format!("to: ops\nwithin: {written}");
            assert_eq!(settings(&head).unwrap().within_s, s, "{written}");
        }
        for written in ["", "1", "小时", "5 秒", "25h", "一会儿", "1.2.3h", "-1h"] {
            let head = format!("to: ops\nwithin: {written}");
            assert_eq!(settings(&head).unwrap_err().line, 3, "{written}");
        }
    }

    #[test]
    fn what_is_wrong_is_said_with_its_line() {
        for (head, line, about) in [
            ("最晚: 1h", 1, "who does it"),
            ("用: codex, gpt-6\n发到: 运维", 1, "keep one"),
            ("用: cursor, x", 2, "claude-code or codex"),
            ("用: codex", 2, "the tool, the model"),
            ("用: codex, gpt-6, high, x", 2, "the tool, the model"),
            ("发到: 运维\n发到: 前端", 3, "twice"),
            ("发到:", 2, "name a channel"),
            ("发到: 运维\n截止: 1h", 3, "no setting 截止"),
            ("发到: 运维\n随便写的", 3, "isn't a setting"),
            ("发到: 运维\n  原因: string", 3, "under 交回"),
            ("发到: 运维\n交回:", 3, "nothing is written"),
            ("发到: 运维\n交回: string", 3, "lines below"),
            ("发到: 运维\n交回:\n  原因", 4, "a colon"),
            ("发到: 运维\n交回:\n  原因: strng", 4, "strng"),
            ("发到: 运维\n交回:\n  原因:", 4, "say what it is"),
            ("发到: 运维\n交回:\n  a: string\n\n  a: number", 6, "twice"),
            ("发到: 运维\n交回:\n  级别: 高 | 高", 4, "different words"),
            ("发到: 运维\n交回:\n  a: string?[]", 4, "kinds"),
        ] {
            let (at, what) = on(head);
            assert_eq!(at, line, "{head}: {what}");
            assert!(what.contains(about), "{head}: {what}");
        }
        let whole = |t: &str| Sheet::parse("x", t).unwrap_err();
        assert_eq!(whole("做一件事。").line, 1);
        assert!(
            whole("---\n发到: 运维\n")
                .what
                .contains("ends the settings")
        );
        assert_eq!(whole("---\n发到: 运维\n---\n \n").line, 4);
        let long = format!("---\n发到: 运维\n---\n{}", "字".repeat(8001));
        assert!(whole(&long).what.contains("8000"));
    }

    #[test]
    fn a_name_is_a_file_and_nothing_else() {
        for name in ["查报错", "nightly-check", "a_1", "é"] {
            assert!(is_name(name), "{name}");
        }
        for name in ["", "a b", "../x", "a.b", "a/b", "-\n", &"x".repeat(61)] {
            assert!(!is_name(name), "{name}");
        }
    }
}
