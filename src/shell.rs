//! Reads a text that somebody gives to a shell, as far as it takes to know which commands it starts.

use std::env;
use std::path::{Component, Path, PathBuf};

/// So deep may one command be inside another. Nobody writes more, and each level takes some stack.
const DEEPEST: usize = 40;

/// The words of the grammar that a command can follow.
const GRAMMAR: [&str; 10] = [
    "if", "then", "elif", "else", "while", "until", "do", "!", "{", "}",
];

#[derive(Debug, PartialEq)]
pub struct Word {
    /// As the command gets it. What only the shell knows, such as `$X`, is left as it is.
    pub text: String,
    /// As it stands in the text.
    pub written: String,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    /// The words of one command, without redirections and the grammar around it.
    Command(Vec<Word>),
    /// What follows runs in a shell of its own, up to `Close`: its `cd` counts only in there.
    Open,
    Close,
}

/// The commands in the order in which they start. None if the text is not understood.
pub fn read(text: &str) -> Option<Vec<Step>> {
    let mut reader = Reader {
        text: text.chars().collect(),
        at: 0,
        steps: Vec::new(),
        depth: 0,
    };
    reader.list(false)?;
    Some(reader.steps)
}

/// The name and the value in `NAME=value`, which in front of a command sets a variable for it.
pub fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let is_name = name.chars().all(allowed) && !name.starts_with(|c: char| c.is_ascii_digit());
    (is_name && !name.is_empty()).then_some((name, value))
}

/// The path that a word means in this folder. None if only the shell can know it.
pub fn path(folder: &Path, word: &str) -> Option<PathBuf> {
    let in_home = ["~", "$HOME", "${HOME}"].iter().find_map(|home| {
        let rest = word.strip_prefix(home)?;
        (rest.is_empty() || rest.starts_with('/')).then_some(rest)
    });
    let path = match in_home {
        Some(rest) => env::home_dir()?.join(rest.trim_start_matches('/')),
        None if word.contains(['$', '`']) || word.starts_with(['-', '~']) => return None,
        None => system_path(word),
    };
    // Goes up at `..` as `cd` does, whatever links there are.
    let mut whole = PathBuf::new();
    for part in folder.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                whole.pop();
            }
            part => whole.push(part),
        }
    }
    Some(whole)
}

/// Git Bash writes `/c/work` for `C:\work`.
fn system_path(path: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(rest) = path.strip_prefix('/')
        && let (drive, rest) = rest.split_once('/').unwrap_or((rest, ""))
        && drive.len() == 1
    {
        return PathBuf::from(format!("{}:\\{rest}", drive.to_ascii_uppercase()));
    }
    PathBuf::from(path)
}

struct Reader {
    text: Vec<char>,
    at: usize,
    steps: Vec<Step>,
    depth: usize,
}

/// The command that is being read.
#[derive(Default)]
struct Draft {
    words: Vec<Word>,
    /// Where the current word began, and its text.
    word: Option<(usize, String)>,
    /// Whether the next word is the file of a redirection.
    is_target: bool,
    is_test: bool,
    /// The last lines of heredocs whose text follows this line, and whether tabs may be before them.
    heredocs: Vec<(String, bool)>,
}

impl Draft {
    /// In `[[ a && b ]]` the signs do not end a command.
    fn is_in_test(&self) -> bool {
        self.is_test && self.word.as_ref().is_none_or(|word| word.1 != "]]")
    }
}

impl Reader {
    fn peek(&self, distance: usize) -> Option<char> {
        self.text.get(self.at + distance).copied()
    }

    fn follows(&self, text: &str) -> bool {
        let mut characters = text.chars().enumerate();
        characters.all(|(distance, c)| self.peek(distance) == Some(c))
    }

    fn end_word(&self, draft: &mut Draft) {
        let Some((start, text)) = draft.word.take() else {
            return;
        };
        let written: String = self.text[start..self.at].iter().collect();
        let is_grammar = draft.words.is_empty() && GRAMMAR.contains(&written.as_str());
        if !std::mem::take(&mut draft.is_target) && !is_grammar {
            draft.is_test |= draft.words.is_empty() && text == "[[";
            draft.is_test &= text != "]]";
            draft.words.push(Word { text, written });
        }
    }

    fn end_command(&mut self, draft: &mut Draft) {
        self.end_word(draft);
        (draft.is_target, draft.is_test) = (false, false);
        if !draft.words.is_empty() {
            self.steps
                .push(Step::Command(std::mem::take(&mut draft.words)));
        }
    }

    /// Reads commands up to the end of the text, or up to the bracket that closes them.
    fn list(&mut self, is_inside: bool) -> Option<()> {
        self.depth += 1;
        if self.depth > DEEPEST {
            return None;
        }
        let mut draft = Draft::default();
        // Where the first command of the current pipeline is among the steps.
        let mut pipeline = self.steps.len();
        while let Some(character) = self.peek(0) {
            let start = self.at;
            let piece = match character {
                '\n' => {
                    self.end_command(&mut draft);
                    self.at += 1;
                    for (last, has_tabs) in std::mem::take(&mut draft.heredocs) {
                        self.skip_heredoc(&last, has_tabs)?;
                    }
                    pipeline = self.steps.len();
                    continue;
                }
                _ if character.is_whitespace() => {
                    self.end_word(&mut draft);
                    self.at += 1;
                    continue;
                }
                '#' if draft.word.is_none() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                    continue;
                }
                '&' if self.peek(1) == Some('>') => {
                    self.end_word(&mut draft);
                    self.at += 1;
                    continue;
                }
                ';' | '&' | '|' | '(' | ')' | '<' | '>' if draft.is_in_test() => {
                    self.at += 1;
                    character.to_string()
                }
                ';' | '&' | '|' => {
                    self.end_command(&mut draft);
                    let goes_on = character == '|' && self.peek(1) != Some('|');
                    self.at += if self.peek(1) == Some(character) || self.follows("|&") {
                        2
                    } else {
                        1
                    };
                    if !goes_on {
                        pipeline = self.steps.len();
                    }
                    continue;
                }
                '(' if self.follows("((") && draft.word.is_none() => self.arithmetic()?,
                // A list of words, as in `args=(cargo test)`, starts nothing.
                '(' if draft
                    .word
                    .as_ref()
                    .is_some_and(|word| word.1.ends_with('=')) =>
                {
                    let steps = self.steps.len();
                    self.inner()?;
                    self.steps.truncate(steps);
                    String::new()
                }
                '(' => {
                    self.end_command(&mut draft);
                    self.inner()?;
                    continue;
                }
                ')' if is_inside => {
                    self.end_command(&mut draft);
                    self.at += 1;
                    self.depth -= 1;
                    return Some(());
                }
                // The end of a pattern of `case`, such as `make|cmake)`.
                ')' => {
                    draft = Draft::default();
                    self.steps.truncate(pipeline);
                    self.at += 1;
                    continue;
                }
                '<' | '>' if self.peek(1) == Some('(') => {
                    self.at += 1;
                    self.inner()?
                }
                '<' | '>' => {
                    self.redirection(&mut draft)?;
                    continue;
                }
                '\\' => self.escaped()?,
                '\'' => self.single_quoted()?,
                '"' => self.double_quoted()?,
                '`' => self.backticks()?,
                '$' => self.dollar(false)?,
                _ => {
                    self.at += 1;
                    character.to_string()
                }
            };
            // A line that goes on in the next one adds nothing, also no word.
            if !piece.is_empty() || character != '\\' {
                let word = draft.word.get_or_insert_with(|| (start, String::new()));
                word.1.push_str(&piece);
            }
        }
        self.end_command(&mut draft);
        self.depth -= 1;
        (!is_inside && draft.heredocs.is_empty()).then_some(())
    }

    /// What is in brackets and runs in a shell of its own. Returns how it is written.
    fn inner(&mut self) -> Option<String> {
        let start = self.at;
        self.at += 1;
        self.steps.push(Step::Open);
        self.list(true)?;
        self.steps.push(Step::Close);
        Some(self.text[start..self.at].iter().collect())
    }

    fn arithmetic(&mut self) -> Option<String> {
        let start = self.at;
        self.up_to_the_closing('(', ')')?;
        Some(self.text[start..self.at].iter().collect())
    }

    fn up_to_the_closing(&mut self, open: char, close: char) -> Option<()> {
        let mut depth = 0;
        loop {
            let character = self.peek(0)?;
            self.at += 1;
            if character == open {
                depth += 1;
            } else if character == close {
                depth -= 1;
                if depth == 0 {
                    return Some(());
                }
            }
        }
    }

    fn escaped(&mut self) -> Option<String> {
        let next = self.peek(1);
        self.at += 2;
        Some(match next? {
            '\n' => String::new(),
            '\r' if self.peek(0) == Some('\n') => {
                self.at += 1;
                String::new()
            }
            // In a path, as PowerShell and cmd have them.
            next if cfg!(windows) && (next.is_alphanumeric() || next == '.') => {
                format!("\\{next}")
            }
            next => next.to_string(),
        })
    }

    fn single_quoted(&mut self) -> Option<String> {
        self.at += 1;
        let length = self.text[self.at..].iter().position(|c| *c == '\'')?;
        let text = self.text[self.at..self.at + length].iter().collect();
        self.at += length + 1;
        Some(text)
    }

    fn double_quoted(&mut self) -> Option<String> {
        self.at += 1;
        let mut text = String::new();
        loop {
            match self.peek(0)? {
                '"' => {
                    self.at += 1;
                    return Some(text);
                }
                '\\' if matches!(self.peek(1), Some('"' | '\\' | '$' | '`' | '\n')) => {
                    text.push_str(&self.escaped()?);
                }
                '`' => text.push_str(&self.backticks()?),
                '$' => text.push_str(&self.dollar(true)?),
                character => {
                    text.push(character);
                    self.at += 1;
                }
            }
        }
    }

    fn backticks(&mut self) -> Option<String> {
        let start = self.at;
        self.at += 1;
        let mut inside = String::new();
        loop {
            match self.peek(0)? {
                '`' => break,
                '\\' if matches!(self.peek(1), Some('`' | '\\' | '$')) => self.at += 1,
                _ => {}
            }
            inside.push(self.peek(0)?);
            self.at += 1;
        }
        self.at += 1;
        let mut reader = Reader {
            text: inside.chars().collect(),
            at: 0,
            steps: vec![Step::Open],
            depth: self.depth,
        };
        reader.list(false)?;
        self.steps.append(&mut reader.steps);
        self.steps.push(Step::Close);
        Some(self.text[start..self.at].iter().collect())
    }

    fn dollar(&mut self, is_quoted: bool) -> Option<String> {
        let start = self.at;
        self.at += 1;
        match self.peek(0) {
            Some('(') if self.follows("((") => self.up_to_the_closing('(', ')')?,
            Some('(') => {
                self.inner()?;
            }
            Some('{') => self.up_to_the_closing('{', '}')?,
            // `$'a\'b'` has escapes, unlike other single quotes.
            Some('\'') if !is_quoted => {
                self.at += 1;
                let mut text = String::new();
                loop {
                    let character = self.peek(0)?;
                    self.at += 1;
                    match character {
                        '\'' => return Some(text),
                        '\\' => {
                            text.push(self.peek(0)?);
                            self.at += 1;
                        }
                        _ => text.push(character),
                    }
                }
            }
            _ => {}
        }
        Some(self.text[start..self.at].iter().collect())
    }

    fn redirection(&mut self, draft: &mut Draft) -> Option<()> {
        // The number in `2>`.
        let is_number = |(_, text): &(usize, String)| text.chars().all(|c| c.is_ascii_digit());
        if draft.word.as_ref().is_some_and(is_number) {
            draft.word = None;
        }
        self.end_word(draft);
        if self.follows("<<<") {
            self.at += 3;
        } else if self.follows("<<") {
            self.at += 2;
            return self.heredoc(draft);
        } else {
            while matches!(self.peek(0), Some('<' | '>' | '&' | '|')) {
                self.at += 1;
            }
        }
        draft.is_target = true;
        Some(())
    }

    fn heredoc(&mut self, draft: &mut Draft) -> Option<()> {
        let has_tabs = self.peek(0) == Some('-');
        self.at += usize::from(has_tabs);
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.at += 1;
        }
        let mut last = String::new();
        while let Some(character) = self.peek(0) {
            if character.is_whitespace() || ";&|()<>".contains(character) {
                break;
            }
            if !"'\"\\".contains(character) {
                last.push(character);
            }
            self.at += 1;
        }
        draft.heredocs.push((last, has_tabs));
        Some(())
    }

    fn skip_heredoc(&mut self, last: &str, has_tabs: bool) -> Option<()> {
        while self.at < self.text.len() {
            let rest = &self.text[self.at..];
            let length = rest.iter().position(|c| *c == '\n');
            let length = length.unwrap_or(rest.len());
            let line: String = rest[..length].iter().collect();
            self.at += length + 1;
            let line = line.trim_end_matches('\r');
            let line = match has_tabs {
                true => line.trim_start_matches('\t'),
                false => line,
            };
            if line == last {
                // The end of the text can come without the end of the line.
                self.at = self.at.min(self.text.len());
                return Some(());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commands with `|` between their words, and brackets around what is in a shell of its own.
    fn show(text: &str) -> Option<Vec<String>> {
        let show_step = |step: &Step| match step {
            Step::Command(words) => {
                let words: Vec<_> = words.iter().map(|word| word.text.as_str()).collect();
                words.join("|")
            }
            Step::Open => "(".to_owned(),
            Step::Close => ")".to_owned(),
        };
        Some(read(text)?.iter().map(show_step).collect())
    }

    #[test]
    fn a_text_falls_into_the_commands_that_it_starts() {
        #[rustfmt::skip]
        let cases: &[(&str, &[&str])] = &[
            ("cargo test --all", &["cargo|test|--all"]),
            ("a; b & c && d || e | f |& g\nh", &["a", "b", "c", "d", "e", "f", "g", "h"]),
            ("a \\\n  b", &["a|b"]),
            ("a \\\r\n  b", &["a|b"]),
            ("a # b; c\nd", &["a", "d"]),
            ("a#b $# c", &["a#b|$#|c"]),
            ("", &[]),
            (" ;; \n", &[]),
            // Quotes.
            ("a 'b; c' \"d && \\\"e\\\"\" f\\;g", &["a|b; c|d && \"e\"|f;g"]),
            ("a '' \"\"", &["a||"]),
            ("a 'b'\"c\"d", &["a|bcd"]),
            ("a $'it\\'s; b' c", &["a|it's; b|c"]),
            ("a \"it's\" b", &["a|it's|b"]),
            // Redirections are no words of the command.
            ("a > b 2>&1 c", &["a|c"]),
            ("a >b 2>>c &>d <e >|f g", &["a|g"]),
            ("a 2> /dev/null; b", &["a", "b"]),
            ("a 2>&1 | b", &["a", "b"]),
            ("a >& b; c", &["a", "c"]),
            ("a <<< 'b; c' d", &["a|d"]),
            ("a3>b", &["a3"]),
            // Heredocs.
            ("a <<E\nb; c\nE\nd", &["a", "d"]),
            ("a <<'E' > f && b\n'\nE\nd", &["a", "b", "d"]),
            ("a <<-E\n\tb\n\tE\nd", &["a", "d"]),
            ("a <<A <<B\nb\nA\nc\nB\nd", &["a", "d"]),

            ("a <<E\r\nb\r\nE\r\nd", &["a", "d"]),
            ("a <<E\nb\nE", &["a"]),
            // One inside another.
            ("(a; b) && c", &["(", "a", "b", ")", "c"]),
            ("x=$(a b) c", &["(", "a|b", ")", "x=$(a b)|c"]),
            ("a \"$(b \"c d\")\"", &["(", "b|c d", ")", "a|$(b \"c d\")"]),
            ("a `b \\`c\\`` d", &["(", "(", "c", ")", "b|`c`", ")", "a|`b \\`c\\``|d"]),
            ("a <(b) >(c)", &["(", "b", ")", "(", "c", ")", "a|(b)|(c)"]),
            ("a \\$(b)", &["a|$", "(", "b", ")"]),
            ("a '$(b)'", &["a|$(b)"]),
            ("a ${b:-(} c", &["a|${b:-(}|c"]),
            // Neither lists nor numbers, tests and patterns start anything.
            ("x=(a b); c \"${x[@]}\"", &["x=", "c|${x[@]}"]),
            ("a $((1 << 2)) b", &["a|$((1 << 2))|b"]),
            ("((i++)); a", &["((i++))", "a"]),
            ("[[ $a =~ ^(b|c)$ && d < e ]] && f", &["[[|$a|=~|^(b|c)$|&&|d|<|e|]]", "f"]),
            ("case $a in b|c) d;; *) e;; esac", &["d", "e", "esac"]),
            ("f() { a; }; f", &["f", "(", ")", "a", "f"]),
            ("if ! a; then b; else c; fi", &["a", "b", "c", "fi"]),
            ("if [[ a && b ]]; then c if; fi", &["[[|a|&&|b|]]", "c|if", "fi"]),
            ("while a 'do'; do \"if\" b; done", &["a|do", "if|b", "done"]),
            ("echo '[[' | a", &["echo|[[", "a"]),
        ];
        for (text, commands) in cases {
            assert_eq!(
                show(text).as_deref(),
                Some(own(commands)).as_deref(),
                "{text}"
            );
        }
    }

    fn own(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    #[test]
    fn what_never_ends_is_not_understood() {
        let deep = "(".repeat(100_000);
        for text in [
            "a 'b",
            "a \"b",
            "a \"$(b\"",
            "a $(b",
            "(a",
            "a `b",
            "a ${b",
            "a <<E\nb",
            "a <<E",
            "a \\",
            "a $'b",
            "((a",
            deep.as_str(),
        ] {
            let start: String = text.chars().take(20).collect();
            assert_eq!(read(text), None, "{start}");
        }
    }

    #[test]
    fn a_word_is_also_there_as_it_is_written() {
        let steps = read("a 'b c' \"$D\"/e >f g\\ h").unwrap();
        let Step::Command(words) = &steps[0] else {
            panic!("{steps:?}");
        };
        let written: Vec<_> = words.iter().map(|word| word.written.as_str()).collect();
        assert_eq!(written, ["a", "'b c'", "\"$D\"/e", "g\\ h"]);
    }

    #[test]
    fn a_variable_is_told_from_other_words() {
        assert_eq!(assignment("CI=true"), Some(("CI", "true")));
        assert_eq!(assignment("_a1=b=c"), Some(("_a1", "b=c")));
        assert_eq!(assignment("A="), Some(("A", "")));
        for word in ["CI", "=x", "1A=x", "--use=x", "a-b=x", "a/b=x", ""] {
            assert_eq!(assignment(word), None, "{word}");
        }
    }

    #[test]
    fn a_path_is_known_unless_it_takes_the_shell() {
        let (root, home) = (env::temp_dir(), env::home_dir().unwrap());
        for (word, expected) in [
            ("api", Some(root.join("api"))),
            ("./api/../web/", Some(root.join("web"))),
            ("..", root.parent().map(Path::to_owned)),
            ("a b", Some(root.join("a b"))),
            ("~", Some(home.clone())),
            ("~/work", Some(home.join("work"))),
            ("$HOME/work", Some(home.join("work"))),
            ("${HOME}", Some(home.clone())),
            ("$HOMES", None),
            ("$DIR/work", None),
            ("`pwd`", None),
            ("~other", None),
            ("-", None),
        ] {
            assert_eq!(path(&root, word), expected, "{word}");
        }
        let absolute = home.join("x");
        assert_eq!(path(&root, absolute.to_str().unwrap()), Some(absolute));
    }

    #[cfg(windows)]
    #[test]
    fn paths_of_windows_are_understood() {
        let commands = show("cd C:\\a\\.b; & .\\gradlew test").unwrap();
        assert_eq!(commands, ["cd|C:\\a\\.b", ".\\gradlew|test"]);
        let folder = Path::new("D:\\x");
        for (word, expected) in [
            ("/c/work/api", "C:\\work\\api"),
            ("C:\\work", "C:\\work"),
            ("api/web", "D:\\x\\api\\web"),
            (".\\api", "D:\\x\\api"),
        ] {
            assert_eq!(path(folder, word), Some(expected.into()), "{word}");
        }
    }
}
