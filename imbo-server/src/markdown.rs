//! Messages the 1.x web page and App can't read as Markdown.
//!
//! Both read a message with marked 18.3.0, which calls itself for each level
//! of quotes, lists and emphasis, fills in a table's missing cells, goes over
//! the text again for some marks, and fails on some short ones. Such a message
//! closes the App or leaves the page blank each time its conversation is
//! opened. Those clients can't be changed, so such a message goes to them as
//! one block of code: every character of it is shown, and none is read as a
//! mark. Any other message goes as it is.
//!
//! The limits are far above what real messages have: the most in 11,309 long
//! replies of real sessions is given after each.

use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

/// Quotes and lists inside one another: 3.
const MAX_LEVELS: usize = 10;
/// Emphasis inside emphasis, counted as every way to pair its marks: 18.
const MAX_EMPHASIS: usize = 40;
/// Characters between each mark that starts emphasis and the one that ends it,
/// or the end of its paragraph, added up: 170,810. The parser reads them all.
const MAX_AHEAD: usize = 1_000_000;
/// Marks and lines of each paragraph by its characters, added up: 8,259,339.
/// The parser goes over the rest of the paragraph after each.
const MAX_AGAIN: usize = 10_000_000;
/// Columns by rows of all tables, whether a row writes its cells or not: 2,160.
const MAX_CELLS: usize = 2_500;
/// Marks of any kind: 969. Android takes seconds to draw a thousand.
const MAX_MARKS: usize = 1_200;
/// Those of one paragraph: 311. The more there are, the longer it takes over each.
const MAX_TOGETHER: usize = 600;
/// Lines that start an item, a quote, a heading, a rule or a code block: 157.
const MAX_BLOCKS: usize = 500;
/// Spaces in a row: 62.
const MAX_SPACES: usize = 500;
/// Closing brackets and stops in a row: 7. After an address, each is taken
/// off it with the whole address counted again.
const MAX_STOPS: usize = 100;
/// The characters of an email address in a row: 402.
const MAX_WORD: usize = 4_000;

/// A message's text as the 1.x web page and App get it.
pub fn for_old_apps(body: String) -> String {
    if !too_much(&body) {
        return body;
    }
    let fence = "`".repeat(longest(&body, |c| c == '`').max(2) + 1);
    format!("{fence}\n{body}\n{fence}")
}

fn too_much(body: &str) -> bool {
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    if longest(&body, |c| c == ' ' || c == '\t') > MAX_SPACES
        || longest(&body, |c| ")]}.,;:!?'".contains(c)) > MAX_STOPS
        || longest(&body, |c| {
            c.is_ascii_alphanumeric() || ".!#$%&'*+/=?_`{|}~-".contains(c)
        }) > MAX_WORD
    {
        return true;
    }
    let lines: Vec<(&str, Opening)> = body.split('\n').map(|l| (l, opening(l))).collect();
    if levels(&lines) > MAX_LEVELS || fails(&lines) {
        return true;
    }
    let (mut ahead, mut again, mut cells, mut marks, mut blocks) = (0, 0, 0, 0, 0);
    for paragraph in lines.split(|(l, _)| is_blank(l)) {
        for (i, (_, o)) in paragraph.iter().enumerate() {
            blocks += usize::from(o.marks > 0 || starts_block(o.rest));
            if is_table_rule(o.rest) {
                let columns = o.rest.trim().trim_matches('|').matches('|').count() + 1;
                cells += columns * (paragraph.len() - i);
            }
        }
        let text: Vec<&str> = paragraph.iter().map(|(l, _)| *l).collect();
        let text: Vec<char> = text.join("\n").chars().collect();
        let runs = runs(&text);
        let (read, levels) = emphasis(&runs, text.len());
        ahead += read;
        if ahead > MAX_AHEAD || levels > MAX_EMPHASIS {
            return true;
        }
        let here = runs.len() + other_marks(&text);
        if here > MAX_TOGETHER {
            return true;
        }
        again += (here + paragraph.len()) * text.len();
        marks += here;
    }
    again > MAX_AGAIN || cells > MAX_CELLS || blocks > MAX_BLOCKS || marks + blocks > MAX_MARKS
}

/// Other kinds of space don't make a line blank to the parser.
fn is_blank(line: &str) -> bool {
    line.trim_matches([' ', '\t']).is_empty()
}

/// The most characters in a row that `is` takes.
fn longest(text: &str, is: impl Fn(char) -> bool) -> usize {
    text.split(|c| !is(c)).map(str::len).max().unwrap_or(0)
}

/// The quote and list marks that open a line.
#[derive(Default)]
struct Opening<'a> {
    /// Where the first is.
    column: usize,
    marks: usize,
    quotes: usize,
    /// The line up to a quote whose text starts with a list that couldn't
    /// follow a line of text: numbered from anything but 1, or an empty item.
    odd: Option<&'a str>,
    /// The text after them.
    rest: &'a str,
}

fn opening(line: &str) -> Opening<'_> {
    let mut all = Opening::default();
    let (mut rest, mut column, mut quoted) = (line, 0, false);
    loop {
        let text = rest.trim_start_matches([' ', '\t']);
        for c in rest[..rest.len() - text.len()].chars() {
            column += if c == '\t' { 4 } else { 1 };
        }
        let len = if text.starts_with('>') {
            1
        } else if is_rule(text) {
            // Written with the marks of a list.
            0
        } else {
            list_mark(text)
        };
        if len == 0 {
            all.rest = text;
            return all;
        }
        if all.marks == 0 {
            all.column = column;
        }
        all.marks += 1;
        let (mark, after) = text.split_at(len);
        let quote = mark == ">";
        all.quotes += usize::from(quote);
        let numbered = mark.len() > 1 && !matches!(mark, "1." | "1)");
        if quoted && !quote && (numbered || is_blank(after)) {
            let to = line.len() - rest.len();
            all.odd = Some(&line[..to]);
        }
        quoted = quote;
        column += len;
        rest = after;
    }
}

/// How long the list mark is that `text` starts with, 0 when with none.
fn list_mark(text: &str) -> usize {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let len = match text.as_bytes().get(digits) {
        Some(b'-' | b'*' | b'+') if digits == 0 => 1,
        Some(b'.' | b')') if (1..=9).contains(&digits) => digits + 1,
        _ => return 0,
    };
    match text.as_bytes().get(len) {
        None | Some(b' ' | b'\t') => len,
        _ => 0,
    }
}

/// `---`, `* * *`: three or more of one mark and nothing else.
fn is_rule(text: &str) -> bool {
    let mut marks = text.chars().filter(|c| !matches!(c, ' ' | '\t'));
    let Some(mark @ ('-' | '*' | '_')) = marks.next() else {
        return false;
    };
    let mut more = 0;
    marks.all(|c| {
        more += 1;
        c == mark
    }) && more >= 2
}

fn starts_block(text: &str) -> bool {
    text.starts_with(['#', '<'])
        || text.starts_with("```")
        || text.starts_with("~~~")
        || is_rule(text)
}

/// The line under a table's head: `|---|:-:|`.
fn is_table_rule(text: &str) -> bool {
    text.contains('-')
        && text.contains(['|', ':'])
        && text
            .chars()
            .all(|c| matches!(c, '|' | ':' | '-' | ' ' | '\t'))
}

/// The most quotes and lists inside one another, or more: a line that is
/// further in than one before it may be inside everything that one opened.
fn levels(lines: &[(&str, Opening)]) -> usize {
    let mut most = 0;
    // The columns lines start at, each further in, with the levels there.
    let mut open: Vec<(usize, usize)> = vec![];
    for (_, Opening { column, marks, .. }) in lines {
        if *marks == 0 {
            continue;
        }
        while open.last().is_some_and(|(at, _)| at > column) {
            open.pop();
        }
        let beside = open.pop_if(|(at, _)| at == column).map_or(0, |(_, n)| n);
        let outside = open.last().map_or(0, |(_, n)| *n);
        let here = beside.max(outside + marks);
        open.push((*column, here));
        most = most.max(here);
    }
    most
}

/// Whether the parser may fail: on a quote in an item, when it ends in a list
/// that couldn't follow a line of text and the line after it is outside it, as
/// in `- a`, `  > 2. b`, `  c`.
fn fails(lines: &[(&str, Opening)]) -> bool {
    let mut listed = false;
    lines.iter().enumerate().any(|(i, (_, o))| {
        let mut next = lines[i + 1..].iter().take_while(|(l, _)| !l.is_empty());
        let fails = listed
            && o.odd
                .is_some_and(|quote| next.any(|(l, _)| !l.starts_with(quote)));
        listed |= o.marks > o.quotes;
        fails
    })
}

/// A run of `*`, `_` or `~`.
struct Run {
    mark: char,
    at: usize,
    len: usize,
    before: Beside,
    after: Beside,
}

/// What a character beside a run is to the parser.
#[derive(Clone, Copy, PartialEq)]
enum Beside {
    Space,
    Punctuation,
    Letter,
    /// None of these, such as a joiner. It counts as part of a word.
    Other,
}

impl Beside {
    fn of(c: Option<&char>, mark: char) -> Self {
        match c {
            None => Self::Space,
            Some('\u{feff}') => Self::Space,
            Some('\u{85}') => Self::Other,
            Some(c) if c.is_whitespace() => Self::Space,
            // Next to the other marks, `~` is as good as a letter to it.
            Some('~') if mark != '~' => Self::Other,
            Some(c) => match c.general_category_group() {
                GeneralCategoryGroup::Punctuation | GeneralCategoryGroup::Symbol => {
                    Self::Punctuation
                }
                GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number => Self::Letter,
                _ => Self::Other,
            },
        }
    }

    fn in_word(self) -> bool {
        matches!(self, Self::Letter | Self::Other)
    }
}

impl Run {
    /// How many of its marks may start emphasis: all of them, or one fewer
    /// each time the parser finds no end.
    fn starts(&self) -> usize {
        match (self.mark, self.before, self.after) {
            (_, _, Beside::Space) => 0,
            ('_', Beside::Letter, _) => self.len - 1,
            _ => self.len,
        }
    }

    /// Whether the parser takes it as the end of what started before it. When
    /// it may be either, it is the end.
    fn ends(&self) -> bool {
        match self.before {
            Beside::Space => false,
            Beside::Punctuation => !self.after.in_word(),
            Beside::Letter | Beside::Other => true,
        }
    }

    /// Whether it may be either.
    fn both(&self) -> bool {
        self.ends() && self.after != Beside::Space && self.before.in_word() == self.after.in_word()
    }
}

fn runs(text: &[char]) -> Vec<Run> {
    let mut at = 0;
    let mut runs = vec![];
    for run in text.chunk_by(|a, b| a == b) {
        let mark = run[0];
        if matches!(mark, '*' | '_' | '~') {
            runs.push(Run {
                mark,
                at,
                len: run.len(),
                before: Beside::of(at.checked_sub(1).and_then(|i| text.get(i)), mark),
                after: Beside::of(text.get(at + run.len()), mark),
            });
        }
        at += run.len();
    }
    runs
}

/// The run that ends what `marks` of the first of `runs` start.
fn end(runs: &[Run], marks: usize) -> Option<usize> {
    let mut open = marks;
    (1..runs.len()).find(|&i| {
        let r = &runs[i];
        // Inside a word, `_` neither starts nor ends anything.
        let inside = r.mark == '_' && r.before.in_word() && r.after.in_word();
        if r.mark != runs[0].mark || inside {
            return false;
        }
        if !r.ends() {
            open += r.starts();
            return false;
        }
        if r.both() && !marks.is_multiple_of(3) && (marks + r.len).is_multiple_of(3) {
            return false;
        }
        open = open.saturating_sub(r.len);
        open == 0
    })
}

/// What the parser may do with a paragraph's emphasis: how far it reads for
/// it (`MAX_AHEAD`), and the most levels it finds. Stops once that is too far.
fn emphasis(runs: &[Run], len: usize) -> (usize, usize) {
    let mut ahead = 0;
    // Where what each run starts ends, and the levels in it with its own.
    let mut found: Vec<Option<(usize, usize)>> = vec![None; runs.len()];
    for (i, start) in runs.iter().enumerate().rev() {
        for marks in (1..=start.starts()).rev() {
            let end = end(&runs[i..], marks).map(|n| i + n);
            ahead += end.map_or(len, |end| runs[end].at) - start.at;
            if ahead > MAX_AHEAD {
                return (ahead, 0);
            }
            let Some(end) = end else { continue };
            let inside = found[i + 1..end].iter().flatten();
            let inside = inside.filter(|(at, _)| *at <= end).map(|(_, n)| *n).max();
            // Two marks from either side make a level. Those that several
            // runs end may make one each.
            let own = if end == i + 1 {
                marks.div_ceil(2)
            } else {
                marks
            };
            found[i] = Some((end, own + inside.unwrap_or(0)));
            break;
        }
    }
    let levels = found.iter().flatten().map(|(_, n)| *n).max().unwrap_or(0);
    (ahead, levels)
}

/// Runs of backticks, and what an escape, a link, a tag or an address has.
fn other_marks(text: &[char]) -> usize {
    let ticks = text.chunk_by(|a, b| a == b).filter(|run| run[0] == '`');
    let marks = text.iter().filter(|c| matches!(c, '\\' | '[' | '<' | '@'));
    let addresses = text
        .windows(3)
        .filter(|w| *w == [':', '/', '/'] || *w == ['w', 'w', 'w']);
    ticks.count() + marks.count() + addresses.count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fenced(body: &str) -> bool {
        for_old_apps(body.into()) != body
    }

    #[test]
    fn real_messages_go_as_they_are() {
        let bold = "**结论：**改完了，`make` 过，见 [说明](https://imbo.dev/a_b)。\n".repeat(60);
        let list = "1. **第一步** 起服务\n   - `cargo run`\n     - 端口 8080\n".repeat(80);
        let table = format!("| 名字 | 值 |\n|---|---|\n{}", "| a | 1 |\n".repeat(300));
        for body in [
            "",
            "lunch?",
            "- - - - - - - - - - - - - - -\n\n* * * * * * * * * * * *",
            "> > > quoted\n> > again\n\n- a\n  - b\n    - c\n      1. d",
            "- a\n  > - b\n  > - c\n\n  d",
            "- a\n  > 2. b\n  > 3. c",
            "> 2. b\nc",
            "```c\nint *a, *b, **c; /* ... */\nif (a[0] >= 1) { *b = **c; }\n```",
            "snake_case_name and *.rs *.ts *.js, 2 * 3 * 4",
            &bold,
            &list,
            &table,
        ] {
            assert!(!fenced(body), "{body}");
        }
    }

    #[test]
    fn a_message_the_parser_cannot_read_goes_as_code() {
        for (part, times, last) in [
            // Closes the App: levels, and a table's cells.
            (">", 11, "x"),
            ("> ", 5_000, "x"),
            ("- ", 300, "x"),
            ("1. ", 200, "x"),
            ("> - ", 6, "x"),
            ("*", 5_000, "x*"),
            ("**a _b ", 40, &"_ c** ".repeat(40)),
            (
                "|a",
                1_000,
                &format!("\n{}{}", "|-".repeat(1_000), "\n|".repeat(1_000)),
            ),
            ("- a\n", 5_000, ""),
            // Stops it for seconds.
            ("**a *b ", 2_000, "x"),
            ("a*", 10_000, ""),
            ("~~a ", 3_000, ""),
            ("https://a", 1, &")".repeat(20_000)),
            ("a", 1, &format!("{}b", " ".repeat(20_000))),
            ("http", 8_000, ""),
            ("a_", 16_000, ""),
        ] {
            let body = part.repeat(times) + last;
            let body = if part == "*" {
                format!("{body}{}", "*".repeat(times))
            } else {
                body
            };
            assert!(fenced(&body), "{part:?} × {times}");
        }
    }

    #[test]
    fn a_quoted_list_the_parser_fails_on_goes_as_code() {
        for body in [
            "1. 步骤\n   > 2. 引用的第二条\n   接着说",
            "- a\n  > 2) b\nc",
            "- a\n  > -\n  b",
            "- a\n  > 3. b\n  > 4. c\n  d",
            "- a\n\n  b\n  > 2. c\n  d",
            "- a\n  > 2. b\n      > c",
            "> - a\n>   > 2. b\n>   c",
            "- a\r\n  > 2. b\r\n  c",
        ] {
            assert!(fenced(body), "{body}");
        }
    }

    #[test]
    fn code_keeps_every_character() {
        for ticks in ["", "`", "```", "``````"] {
            let body = format!("{}{ticks} x\n{ticks}\n  end ", ">".repeat(20));
            let sent = for_old_apps(body.clone());
            let (fence, rest) = sent.split_once('\n').unwrap();
            assert!(fence.len() >= 3 && fence.len() > ticks.len());
            assert_eq!(rest, format!("{body}\n{fence}"));
        }
    }

    #[test]
    fn levels_are_counted_across_lines() {
        let stairs = |n: usize| -> String { (0..n).map(|i| "  ".repeat(i) + "- a\n").collect() };
        assert!(!fenced(&stairs(MAX_LEVELS)));
        assert!(fenced(&stairs(MAX_LEVELS + 1)));
        assert!(!fenced(&"- a\n  - b\n".repeat(200)));
    }
}
