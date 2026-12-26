//! The few lines of a log that are worth an agent's context.
//!
//! Logs can have any size and any bytes. They are read in pieces, and a line is kept only as far as
//! it can be shown.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

/// How much is read at once.
const PIECE: u64 = 64 * 1024;
/// A longer line is cut here before anybody looks at it.
const LONGEST_LINE: usize = 8 * 1024;
/// And here when somebody asked for the last lines as they are.
const LONGEST_WHOLE_LINE: usize = 1024 * 1024;
const CUT: &str = " … (cut here, after 1 MB; the whole log has the rest)";
/// And here when it is shown in an answer.
const SHOWN_OF_A_LINE: usize = 400;
/// The last lines are looked for in this much of the log's end.
const END: u64 = 256 * 1024;
/// And the lines with errors in this much of it, which takes a third of a second.
const SEARCHED: u64 = 32 * 1024 * 1024;
/// And in this much of its beginning: what follows the first error can be very long.
const BEGINNING: u64 = 8 * 1024 * 1024;
/// So many lines may continue a line that names an error.
const CONTINUED: usize = 3;
/// Stands in an excerpt for the lines that are not in it.
const LEFT_OUT: &str = "...";

struct Line {
    /// Where it begins in the log.
    at: u64,
    /// Where the next one begins.
    end: u64,
    text: String,
    is_cut: bool,
    /// Whether an excerpt leaves something out in front of it.
    is_after_a_gap: bool,
}

impl Line {
    /// Not empty, and more than marks such as the bar in front of a quoted line, or that a test passed.
    fn says_something(&self) -> bool {
        self.text.contains(char::is_alphanumeric) && !says_it_passed(&self.text)
    }
}

/// The lines from a place in the log on, as a terminal would show them.
struct Lines<R> {
    log: BufReader<R>,
    at: u64,
    longest: usize,
    /// A part of the log to leave out, from the first line that begins in it.
    without: Option<(u64, u64)>,
}

impl<R: Read + Seek> Lines<R> {
    fn from(mut log: R, at: u64) -> io::Result<Self> {
        log.seek(SeekFrom::Start(at))?;
        let log = BufReader::with_capacity(PIECE as usize, log);
        Ok(Lines {
            log,
            at,
            longest: LONGEST_LINE,
            without: None,
        })
    }

    /// The same, from the first line that begins behind `at`, unless that is the start.
    fn from_whole_line(log: R, at: u64) -> io::Result<Self> {
        let mut lines = Self::from(log, 0)?;
        lines.go_to_whole_line(at)?;
        Ok(lines)
    }

    fn go_to_whole_line(&mut self, at: u64) -> io::Result<()> {
        self.at = self.log.seek(SeekFrom::Start(at.saturating_sub(1)))?;
        if at > 0 {
            self.at += self.log.skip_until(b'\n')? as u64;
        }
        Ok(())
    }
}

impl<R: Read + Seek> Iterator for Lines<R> {
    type Item = Line;

    fn next(&mut self) -> Option<Line> {
        if let Some((from, to)) = self.without
            && self.at >= from
        {
            self.without = None;
            if self.at < to {
                self.go_to_whole_line(to).ok()?;
            }
        }
        let at = self.at;
        let mut line = Vec::new();
        let mut is_cut = false;
        loop {
            // A log that cannot be read further ends here.
            let read = self.log.by_ref().take(PIECE).read_until(b'\n', &mut line);
            let read = read.unwrap_or(0);
            self.at += read as u64;
            if read == 0 && self.at == at {
                return None;
            }
            let is_whole = read == 0 || line.last() == Some(&b'\n');
            if is_whole || line.len() > self.longest {
                let start = start_of_what_is_seen(&line);
                line.drain(..start);
                // What was cut before is written over.
                is_cut &= start == 0;
                if line.trim_ascii_end().len() > self.longest {
                    is_cut = true;
                }
                line.truncate(self.longest);
            }
            if is_whole {
                return Some(Line {
                    at,
                    end: self.at,
                    text: clean(&line),
                    is_cut,
                    is_after_a_gap: false,
                });
            }
        }
    }
}

/// A program that shows its progress returns to the start of the line and writes over it. What
/// follows the last return is seen, or what stood before when nothing follows.
fn start_of_what_is_seen(line: &[u8]) -> usize {
    let is_return = |byte: &u8| *byte == b'\r';
    let end = line.iter().rposition(|byte| !matches!(byte, b'\r' | b'\n'));
    let start = end.and_then(|end| line[..end].iter().rposition(is_return));
    start.map_or(0, |at| at + 1)
}

/// Text without colours, other terminal commands and control characters.
fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut clean = String::with_capacity(text.len());
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        match c {
            '\u{1b}' => skip_command(&mut rest),
            '\u{8}' => {
                clean.pop();
            }
            '\t' => clean.push(c),
            c if c.is_control() => {}
            c => clean.push(c),
        }
    }
    clean.truncate(clean.trim_end().len());
    clean
}

/// Skips a terminal command, of which the escape character was read.
fn skip_command(rest: &mut std::str::Chars) {
    match rest.next() {
        // Parameters, then one final character: colours, movements, erasing.
        Some('[') => {
            rest.find(|c| ('@'..='~').contains(c));
        }
        // Text for the terminal, such as a title or a link, up to a bell or `ESC \`.
        Some(']' | 'P' | 'X' | '^' | '_') => {
            while let Some(c) = rest.next() {
                if c == '\u{1b}' {
                    rest.next();
                    return;
                }
                if c == '\u{7}' {
                    return;
                }
            }
        }
        // Intermediate characters, then a final one.
        Some(' '..='/') => {
            rest.find(|c| ('0'..='~').contains(c));
        }
        _ => {}
    }
}

/// `text` in at most `bytes` bytes, which never end inside a character.
pub fn cut(text: &str, bytes: usize) -> String {
    const MARK: &str = "…";
    if text.len() <= bytes {
        return text.to_owned();
    }
    let mut end = bytes.saturating_sub(MARK.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MARK}", &text[..end])
}

/// Whether the text around `at..end` leaves it a word of its own. `-Werror`, `error.rs` and
/// `error_test` are names, not errors.
fn is_a_word(line: &str, at: usize, end: usize) -> bool {
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '/');
    let mut after = line[end..].chars();
    let next = after.next();
    let is_name = next == Some('.') && after.next().is_some_and(char::is_alphanumeric);
    !line[..at].chars().next_back().is_some_and(joins) && !next.is_some_and(joins) && !is_name
}

/// Whether `word` stands in the line as a word and `follows` likes what comes after it.
fn has_word(line: &str, word: &str, follows: impl Fn(&str) -> bool) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let end = at + word.len();
        is_a_word(line, at, end) && follows(&line[end..])
    })
}

/// `TS2322`, `C2065`, `MSB3073`: capitals, then digits.
fn is_a_code(text: &str) -> bool {
    let code = text.strip_prefix(' ').unwrap_or_default();
    let digits = code.trim_start_matches(|c: char| c.is_ascii_uppercase());
    digits.len() < code.len() && digits.starts_with(|c: char| c.is_ascii_digit())
}

/// `src/main.go:12:5: …`, the way many compilers and checkers begin, unless it is only a remark.
fn is_a_place_with_a_message(line: &str) -> bool {
    let Some((place, message)) = line.split_once(": ") else {
        return false;
    };
    let is_number = |text: Option<&str>| {
        text.is_some_and(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
    };
    let mut parts = place.rsplit(':');
    let is_a_place = is_number(parts.next())
        && is_number(parts.next())
        && parts.next().is_some_and(|path| path.contains('.'));
    let harmless = ["warning", "note", "remark", "info"];
    is_a_place && !harmless.iter().any(|word| message.starts_with(word))
}

/// Whether the line only says that a test passed or was left out. The name of a test can have any words.
fn says_it_passed(line: &str) -> bool {
    const ENDS: [&str; 2] = [" ... ok", " ... ignored"];
    const STARTS: [&str; 7] = [
        "✓",
        "✔",
        "√",
        "PASS ",
        "PASS: ",
        "--- PASS: ",
        "[       OK ]",
    ];
    let line = line.trim();
    // `ok 12 - …` of TAP, and `ok  	example.com/app	0.2s` of Go.
    let is_counted = |rest: &str| {
        rest.starts_with([' ', '\t']) || rest.starts_with(|c: char| c.is_ascii_digit())
    };
    // pytest puts its progress behind the result: `PASSED   [ 50%]`.
    let without_progress = line
        .rsplit_once(" [")
        .map_or(line, |(front, _)| front.trim_end());
    let first = line.split_whitespace().next();
    let names_a_test_of_python = first.is_some_and(|first| first.contains("::"));
    ENDS.iter().any(|end| line.ends_with(end))
        || STARTS.iter().any(|start| line.starts_with(start))
        || line.strip_prefix("ok ").is_some_and(is_counted)
        || (without_progress.ends_with(" PASSED") && names_a_test_of_python)
        // CTest.
        || (line.contains(" Test ") && line.contains(" Passed ") && line.ends_with(" sec"))
}

/// Whether the line says that something went wrong, in the words of the usual tools.
fn names_an_error(line: &str) -> bool {
    if says_it_passed(line) {
        return false;
    }
    const PHRASES: [&str; 14] = [
        "panicked at",
        "Traceback (most recent call last)",
        "CMake Error",
        "What went wrong",
        "undefined reference to",
        "undefined symbol:",
        "Undefined symbols for",
        "egmentation fault",
        "ssertion failed",
        "command not found",
        "No such file or directory",
        "ermission denied",
        "not ok ",
        "machine-lock: cannot run",
    ];
    // Of a test, of Kotlin's compiler and of pytest.
    const STARTS: [&str; 6] = ["✗", "✕", "✖", "✘", "e: ", "E   "];
    const CAPITALS: [&str; 5] = ["ERROR", "FAILED", "FAIL", "FAILURE", "FATAL"];
    // `error: …`, `error[E0308]`, `error(…)`, `error TS2322`
    let names_it = |rest: &str| rest.starts_with([':', '[', '(']) || is_a_code(rest);
    // `TypeError: …`, `java.lang.IllegalStateException: …`, `AssertionError [ERR_ASSERTION]: …`
    let ends_a_type = |word: &str| {
        line.match_indices(word).any(|(at, _)| {
            let rest = &line[at + word.len()..];
            line[..at].ends_with(char::is_alphanumeric)
                && (rest.starts_with(':') || rest.starts_with(" ["))
        })
    };
    let is_zero = |word: &str| {
        let before = line.split(word).next().unwrap_or_default().trim_end();
        before == "0" || before.ends_with(" 0") || line.ends_with(&format!("{word}: 0"))
    };
    ["error", "Error", "fatal", "Exception"]
        .iter()
        .any(|word| has_word(line, word, names_it))
        || ["Error", "Exception"].iter().any(|word| ends_a_type(word))
        || CAPITALS
            .iter()
            .any(|word| has_word(line, word, |_| true) && !is_zero(word))
        || PHRASES.iter().any(|phrase| line.contains(phrase))
        || STARTS
            .iter()
            .any(|start| line.trim_start().starts_with(start))
        || is_a_place_with_a_message(line)
}

/// Whether `next` belongs to the line before it, as a place or the two sides of a comparison do.
fn continues(line: &str, next: &str) -> bool {
    line.ends_with(':') || next.starts_with([' ', '\t'])
}

/// Whether the reason of a failure follows, in lines of any kind.
fn begins_a_reason(line: &str) -> bool {
    line.contains("panicked at") && line.ends_with(':')
}

/// The first lines that name an error, each with what continues it, up to `lines` and `bytes`. The
/// marks for what is left out between them count too.
fn errors(log: Lines<impl Read + Seek>, lines: usize, bytes: usize) -> Vec<Line> {
    let mut found: Vec<Line> = Vec::new();
    let (mut count, mut size) = (0, 0);
    let mut continued = CONTINUED;
    let mut is_reason = false;
    // Rust says what it compared behind the text of the failure, however long that is.
    let mut has_sides = false;
    let mut is_after_a_gap = false;
    let mut end = 0;
    for mut line in log {
        if line.at > end {
            continued = CONTINUED;
            is_after_a_gap = true;
        }
        end = line.end;
        is_reason &= !line.text.is_empty() && !line.text.starts_with("note: ");
        has_sides |= line.text.starts_with("assertion `left ");
        let is_side = has_sides
            && ["  left: ", " right: "]
                .iter()
                .any(|side| line.text.starts_with(side));
        has_sides &= !line.text.starts_with(" right: ");
        if is_side || names_an_error(&line.text) {
            // What is in the reason may look like an error too, and does not make it longer.
            continued = if is_reason { continued + 1 } else { 0 };
            is_reason |= begins_a_reason(&line.text);
        } else if continued < CONTINUED
            && !line.text.is_empty()
            && (is_reason
                || found
                    .last()
                    .is_some_and(|last| continues(&last.text, &line.text)))
        {
            continued += 1;
            if !line.says_something() {
                continue;
            }
        } else {
            continued = CONTINUED;
            is_after_a_gap |= line.says_something();
            continue;
        }
        line.text = cut(&line.text, SHOWN_OF_A_LINE);
        if found.iter().any(|known| known.text == line.text) {
            is_after_a_gap = true;
            continue;
        }
        line.is_after_a_gap = std::mem::take(&mut is_after_a_gap);
        let shown = as_shown([&line]);
        count += shown.len();
        size += size_of(&shown);
        if count > lines || size > bytes {
            break;
        }
        found.push(line);
    }
    found
}

/// The lines of the log, without those in its middle if it is longer than these two parts.
fn both_ends<R: Read + Seek>(mut log: R, beginning: u64, end: u64) -> io::Result<Lines<R>> {
    let size = log.seek(SeekFrom::End(0))?;
    let mut lines = Lines::from(log, 0)?;
    if size > beginning + end {
        lines.without = Some((beginning, size - end));
    }
    Ok(lines)
}

/// The last lines that are not empty, up to `lines`.
fn last(log: impl Iterator<Item = Line>, lines: usize) -> VecDeque<Line> {
    let mut last = VecDeque::new();
    for mut line in log.filter(|line| !line.text.is_empty()) {
        if last.len() == lines {
            last.pop_front();
        }
        line.text = cut(&line.text, SHOWN_OF_A_LINE);
        last.push_back(line);
    }
    last
}

fn end_of(log: &mut (impl Read + Seek), size: u64, lines: usize) -> io::Result<VecDeque<Line>> {
    let start = size.saturating_sub(END);
    let whole = last(Lines::from_whole_line(&mut *log, start)?, lines);
    if whole.is_empty() {
        // One line fills the end.
        return Ok(last(Lines::from(log, start)?, lines));
    }
    Ok(whole)
}

/// Whether the log says something between two places.
fn says_something(log: &mut (impl Read + Seek), from: u64, to: u64) -> io::Result<bool> {
    // Hardly nothing, and too much to look at.
    if to.saturating_sub(from) > END {
        return Ok(true);
    }
    let mut between = Lines::from(log, from)?.take_while(|line| line.at < to);
    Ok(between.any(|line| line.says_something()))
}

fn as_shown<'a>(lines: impl IntoIterator<Item = &'a Line>) -> Vec<&'a str> {
    let line = |line: &'a Line| {
        let mark = line.is_after_a_gap.then_some(LEFT_OUT);
        mark.into_iter().chain([&*line.text])
    };
    lines.into_iter().flat_map(line).collect()
}

fn size_of(shown: &[&str]) -> usize {
    shown.iter().map(|line| line.len() + 1).sum()
}

/// The last line that is not empty.
pub fn last_line(mut log: impl Read + Seek) -> Option<String> {
    let size = log.seek(SeekFrom::End(0)).ok()?;
    end_of(&mut log, size, 1).ok()?.pop_back().map(|l| l.text)
}

/// What a failed command said about it: the first lines that name an error, then the last ones, in at
/// most `lines` lines and `bytes` bytes. A line that belongs to both is there once, and a line of its
/// own says where something is left out.
pub fn of_failure(
    mut log: impl Read + Seek,
    lines: usize,
    bytes: usize,
) -> io::Result<Vec<String>> {
    // Even the shortest line needs two bytes.
    let lines = lines.min(bytes / 2);
    if lines == 0 {
        return Ok(Vec::new());
    }
    let size = log.seek(SeekFrom::End(0))?;
    let searched = both_ends(&mut log, BEGINNING, SEARCHED)?;
    let first = errors(searched, lines / 2, bytes / 2);
    // What passed is not shown, unless there is nothing else.
    let end = Lines::from_whole_line(&mut log, size.saturating_sub(END))?;
    let mut last = last(end.filter(|line| !says_it_passed(&line.text)), lines);
    if last.is_empty() {
        last = end_of(&mut log, size, lines)?;
    }
    // The end gives way to the errors in front of it.
    loop {
        let begin = last.front().map_or(size, |line| line.at);
        let in_front = first.iter().take_while(|line| line.at < begin);
        let behind = in_front.clone().last().map_or(0, |line| line.end);
        let mut shown = as_shown(in_front);
        // The very last line is worth more than the mark in front of it.
        let has_room = last.len() > 1 || shown.len() + 2 <= lines;
        if let Some(line) = last.front_mut() {
            line.is_after_a_gap = has_room && says_something(&mut log, behind, begin)?;
        }
        shown.extend(as_shown(&last));
        if last.is_empty() || (shown.len() <= lines && size_of(&shown) <= bytes) {
            return Ok(shown.into_iter().map(str::to_owned).collect());
        }
        last.pop_front();
    }
}

/// Writes the last `count` lines, cleaned like the others but as long as they are.
pub fn write_last(
    mut log: impl Read + Seek,
    count: usize,
    out: &mut impl io::Write,
) -> io::Result<()> {
    let start = start_of_last(&mut log, count)?;
    let mut lines = Lines::from(log, start)?;
    lines.longest = LONGEST_WHOLE_LINE;
    for line in lines {
        let mark = if line.is_cut { CUT } else { "" };
        writeln!(out, "{}{mark}", line.text)?;
    }
    Ok(())
}

/// Where the last `count` lines begin.
fn start_of_last(log: &mut (impl Read + Seek), count: usize) -> io::Result<u64> {
    let size = log.seek(SeekFrom::End(0))?;
    let mut at = if count == 0 { 0 } else { size };
    let mut left = count;
    while at > 0 {
        let length = at.min(PIECE);
        at -= length;
        let mut piece = vec![0; length as usize];
        log.seek(SeekFrom::Start(at))?;
        log.read_exact(&mut piece)?;
        for index in (0..piece.len())
            .rev()
            .filter(|index| piece[*index] == b'\n')
        {
            let start = at + index as u64 + 1;
            // Nothing begins behind the end of the last line.
            if start < size {
                left -= 1;
            }
            if left == 0 {
                return Ok(start);
            }
        }
    }
    Ok(if count == 0 { size } else { 0 })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn a_line_is_what_a_terminal_would_show() {
        let cases: [(&[u8], &str); 14] = [
            (b"plain  text\t.", "plain  text\t."),
            (b"  indented  \n", "  indented"),
            (b"\x1b[1m\x1b[38;5;9merror\x1b[0m: x", "error: x"),
            (b"\x1b]0;a title\x07text", "text"),
            (b"\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\", "link"),
            (b"\x1b(Btext\x1b=\x1b[?25l", "text"),
            // Broken off in the middle of a command.
            (b"text\x1b[38;5", "text"),
            (b"10%\r55%\r100%\r\n", "100%"),
            (b"10%\r\x1b[2Kdone", "done"),
            (b"dos\r\n", "dos"),
            (b"spin |\x08/\x08-", "spin -"),
            (b"a\x00b\x07c", "abc"),
            (b"caf\xe9 \xff", "caf\u{fffd} \u{fffd}"),
            ("zażółć\u{9b}".as_bytes(), "zażółć"),
        ];
        for (bytes, expected) in cases {
            let mut lines = Lines::from(Cursor::new(bytes), 0).unwrap();
            assert_eq!(lines.next().unwrap().text, expected);
            assert!(lines.next().is_none(), "{expected}");
        }
    }

    #[test]
    fn a_line_is_cut_between_characters() {
        assert_eq!(cut("żółw", 7), "żółw");
        assert_eq!(cut("żółwie", 8), "żó…");
        for bytes in 3..20 {
            let short = cut("żółć gęślą jaźń", bytes);
            assert!(short.len() <= bytes && short.ends_with('…'), "{short}");
        }
    }

    #[test]
    fn lines_that_name_an_error() {
        let errors = [
            "error: could not compile `app`",
            "error[E0308]: mismatched types",
            "src/a.c:3:5: error: use of undeclared identifier 'x'",
            "a.c:1:10: fatal error: x.h: No such file",
            "src/a.ts(3,5): error TS2322: Type 'x' is not assignable",
            "main.cpp(12): error C2065: 'x': undeclared identifier",
            "LINK : fatal error LNK1120: 1 unresolved externals",
            "fatal: not a git repository",
            "TypeError: x is not a function",
            "java.lang.IllegalStateException: closed",
            "AssertionError [ERR_ASSERTION]: 1 == 2",
            "Traceback (most recent call last):",
            "E   assert 1 == 2",
            "thread 'a' panicked at src/lib.rs:3:5:",
            "test queue::order ... FAILED",
            "test result: FAILED. 1 passed; 1 failed",
            "--- FAIL: TestOrder (0.00s)",
            " FAIL  src/a.test.ts > adds",
            "FAILED: build/a.o",
            "> Task :compileJava FAILED",
            "[ERROR] COMPILATION ERROR :",
            "** BUILD FAILED **",
            "  ✕ adds 1 + 2 (3 ms)",
            "not ok 3 - adds",
            "e: file:///a.kt:3:5 Unresolved reference: x",
            "./main.go:12:5: undefined: x",
            "a.py:3:5: E501 line too long",
            "CMake Error at CMakeLists.txt:3 (message):",
            "ld: undefined symbol: main",
            "sh: line 1: nope: command not found",
            "Segmentation fault (core dumped)",
        ];
        let harmless = [
            "",
            "test result: ok. 218 passed; 0 failed; 0 ignored",
            "   Compiling thiserror v1.0.69",
            "test error_is_reported ... ok",
            "test errors::error ... ok",
            "[12/80] Building CXX object src/error.cc.o",
            "cc -Wall -Werror -c a.c",
            "0 errors, 3 warnings",
            "Tests: 0 FAILED, 12 passed",
            "FAILED: 0",
            "a.c:3:5: warning: unused variable",
            "a.c:3:5: note: declared here",
            "12:30:05: started",
            "http://localhost:3000: ready",
        ];
        for line in errors {
            assert!(names_an_error(line), "{line}");
        }
        for line in harmless {
            assert!(!names_an_error(line), "{line}");
        }
    }

    fn excerpt(log: &str, lines: usize, bytes: usize) -> Vec<String> {
        of_failure(Cursor::new(log.as_bytes()), lines, bytes).unwrap()
    }

    #[test]
    fn the_first_errors_come_with_what_continues_them_and_then_the_end() {
        let filler = |text: &str| format!("{text} ok\n").repeat(30);
        let log = format!(
            "{}error[E0308]: mismatched types\n  --> src/queue.rs:83:17\n   |\n83 |     x\n\n{}\
             thread 'a' panicked at src/lib.rs:3:5:\nassertion failed: x\n  left: 1\n right: 2\n\
             more\n{}the end\n\n",
            filler("a"),
            filler("b"),
            filler("c")
        );
        let expected = [
            "...",
            "error[E0308]: mismatched types",
            "  --> src/queue.rs:83:17",
            "...",
            "thread 'a' panicked at src/lib.rs:3:5:",
            "assertion failed: x",
            "  left: 1",
            " right: 2",
            "...",
        ];
        let text = excerpt(&log, 20, 4000);
        assert_eq!(text.len(), 20);
        assert_eq!(text[..9], expected);
        assert_eq!(text[9..19], ["c ok"; 10]);
        assert_eq!(text[19], "the end");
        // As many as there is room for, and not as many as there are.
        assert_eq!(excerpt(&log, usize::MAX, 400).len(), 58);
        // Half of the lines at most are for the errors.
        let text = excerpt(&log, 5, 4000);
        assert_eq!(text, ["...", expected[1], "...", "c ok", "the end"]);
        assert_eq!(excerpt(&log, 2, 4000), ["...", "the end"]);
        assert_eq!(excerpt(&log, 1, 4000), ["the end"]);
        assert!(excerpt(&log, 0, 4000).is_empty());
    }

    #[test]
    fn what_passed_is_no_failure_and_takes_no_room() {
        for passed in [
            "test a_job_that_was_killed ... FAILED: is said ... ok",
            "test ERROR ... ignored",
            "test_FAILED (tests.A.test_FAILED) ... ok",
            "  ✓ TypeError: is caught (3 ms)",
            "  ✔ ERROR is shown",
            "PASS src/ERROR.test.ts",
            "ok 12 - says FAILED: when it stops",
            "ok  \texample.com/app\t0.2s",
            "    --- PASS: TestError: (0.00s)",
            "tests/a.py::test[ERROR] PASSED      [ 50%]",
            "[       OK ] Error.FATAL (0 ms)",
            "12/80 Test #12: ERROR .......   Passed    0.01 sec",
        ] {
            assert!(!names_an_error(passed), "{passed}");
            let log = format!("a.c:3:5: error: x\n{passed}\nit failed\n{passed}\n");
            assert_eq!(excerpt(&log, 20, 4000), ["a.c:3:5: error: x", "it failed"]);
            // Nothing else is there to be shown.
            assert_eq!(excerpt(passed, 20, 4000), [passed]);
        }
        for other in [
            "not ok 3 - a",
            "okay",
            "PASSWORD: x",
            "test result: ok. 1 passed",
            "ok then",
            "ERROR: expected status PASSED",
            "ERROR: a::b is not PASSED",
        ] {
            assert_eq!(
                excerpt(&format!("a\n{other}\nb\n"), 20, 4000),
                ["a", other, "b"]
            );
        }
    }

    #[test]
    fn a_failure_with_a_long_text_shows_where_it_is_and_how_the_text_begins() {
        let long = "a line of the text\n  left: 10px\n".repeat(50);
        let log = format!(
            "---- a stdout ----\n\nthread 'a' panicked at src/lib.rs:3:5:\nassertion `left == right` failed: \
             the first line\nthe second\nthe third\n{long}\nmore\n  left: 1\n right: 2\nnote: run with \
             `RUST_BACKTRACE=1`\n\n{long}"
        );
        let expected = [
            "...",
            "thread 'a' panicked at src/lib.rs:3:5:",
            "assertion `left == right` failed: the first line",
            "the second",
            "the third",
            "...",
        ];
        assert_eq!(excerpt(&log, 20, 4000)[..6], expected);
        // The two sides are behind the text.
        let short = log.replacen(&long, "a line of the text\n", 1);
        let sides = ["...", "  left: 1", " right: 2", "..."];
        assert_eq!(excerpt(&short, 20, 4000)[5..9], sides);
        // Only the reason is taken as it is, and an error behind it has what continues it.
        let log = format!("thread 'a' panicked at a.rs:3:5:\nshort\nnote: run with x\nb\n{long}");
        assert_eq!(
            excerpt(&log, 20, 4000)[..3],
            ["thread 'a' panicked at a.rs:3:5:", "short", "..."]
        );
    }

    #[test]
    fn an_error_near_the_end_is_not_said_twice() {
        let log = "one\ntwo\nerror: a\nerror: b\nlast\n";
        assert_eq!(
            excerpt(log, 20, 4000),
            ["one", "two", "error: a", "error: b", "last"]
        );
        let all_but_the_front = ["...", "error: a", "error: b", "last"];
        assert_eq!(excerpt(log, 4, 4000), all_but_the_front);
        let repeated = "error: a\n".repeat(50) + "error: b\n" + &"fine\n".repeat(50);
        let text = excerpt(&repeated, 7, 4000);
        let expected = ["error: a", "...", "error: b", "...", "fine", "fine", "fine"];
        assert_eq!(text, expected);
    }

    #[test]
    fn only_lines_that_say_something_are_left_out() {
        let log = "\nerror: a\n   |\n   = help: b\n\n----\nerror: a\n\n}\nlast\n";
        let expected = ["error: a", "   = help: b", "...", "last"];
        assert_eq!(excerpt(log, 4, 4000), expected);
        let log = "error: a\n\n----\n   |\n1 | x\n";
        assert_eq!(excerpt(log, 2, 4000), ["error: a", "1 | x"]);
    }

    #[test]
    fn an_excerpt_keeps_its_size_in_bytes() {
        let line = "error: ż ".repeat(1000);
        let log = format!("{line}\n").repeat(3) + &format!("{}\n", "ó".repeat(9000)).repeat(40);
        for bytes in [0, 100, 1000, 4000] {
            let text = excerpt(&log, 20, bytes);
            let size: usize = text.iter().map(|line| line.len() + 1).sum();
            assert!(size <= bytes, "{size} of {bytes}");
        }
        assert!(excerpt(&log, 20, 4000)[0].starts_with("error: ż"));
    }

    #[test]
    fn a_line_without_an_end_is_read_in_pieces() {
        let progress: String = (0..100_000).map(|n| format!("step {n}\r")).collect();
        assert_eq!(excerpt(&progress, 5, 4000), ["...", "step 99999"]);
        let endless = "x".repeat(1_000_000);
        let text = excerpt(&endless, 5, 4000);
        assert_eq!((&*text[0], text[1].len()), ("...", SHOWN_OF_A_LINE));
        assert_eq!(last_line(Cursor::new(&endless)).unwrap(), text[1]);
        // It names an error where it begins, and it is also the end.
        let text = excerpt(&format!("error: {endless}"), 5, 4000);
        assert!(
            text.len() == 2 && text[0].starts_with("error: x"),
            "{text:?}"
        );
        assert_eq!(last_line(Cursor::new("a\nb\n \n\n")).unwrap(), "b");
        assert_eq!(last_line(Cursor::new("\n")), None);
        assert_eq!(last_line(Cursor::new("")), None);
    }

    #[test]
    fn an_error_at_the_beginning_of_a_huge_log_is_found() {
        let search = |log: &str| {
            let lines = both_ends(Cursor::new(log.as_bytes()), 20, 30).unwrap();
            let found = errors(lines, 10, 4000);
            as_shown(&found)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let fine = "fine\n".repeat(20);
        let log = format!("start\nerror: a\n{fine}error: b\n  help: c\nend\n");
        let expected = ["...", "error: a", "...", "error: b", "  help: c"];
        assert_eq!(search(&log), expected);
        // Between the two parts nobody looks, and what comes behind continues nothing.
        let log = format!("{fine}error: a\n{fine}end\n");
        assert_eq!(search(&log), [""; 0]);
        let log = format!("start\n12345678\nerror:\n{fine}  no help\n");
        assert_eq!(search(&log), ["...", "error:"]);
        // Nor is anything read twice if one line reaches from the one into the other.
        let log = format!("start\nerror: {}\nerror: b\n", "x".repeat(60));
        assert_eq!(search(&log).len(), 3);
    }

    #[test]
    fn a_long_line_is_whole_in_the_last_lines_or_says_that_it_is_cut() {
        let last = |log: &str| {
            let mut out = Vec::new();
            write_last(Cursor::new(log.as_bytes()), 1, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        let whole = "x".repeat(LONGEST_WHOLE_LINE) + "\n";
        assert!(last(&format!("a\n{whole}")) == whole);
        let cut = last(&format!("a\n{}{whole}", "x".repeat(200_000)));
        assert!(cut == whole.trim_end().to_owned() + CUT + "\n");
        // What was cut is written over.
        assert_eq!(last(&format!("xx{}\rdone\n", whole.trim_end())), "done\n");
    }

    #[test]
    fn the_last_lines_are_counted_from_the_end() {
        let last = |log: &str, count| {
            let mut out = Vec::new();
            write_last(Cursor::new(log.as_bytes()), count, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(last("a\nb\n\nc\n", 2), "\nc\n");
        assert_eq!(last("a\nb\nc", 2), "b\nc\n");
        assert_eq!(last("a\nb\n", 9), "a\nb\n");
        assert_eq!(last("a\nb\n", 0), "");
        assert_eq!(last("", 3), "");
        // Over the edges of the pieces that are read.
        let long: String = (0..50_000).map(|n| format!("line {n}\n")).collect();
        let expected: String = (20_000..50_000).map(|n| format!("line {n}\n")).collect();
        assert_eq!(last(&long, 30_000), expected);
    }
}
