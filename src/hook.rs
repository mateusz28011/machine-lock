//! `machine-lock hook`: refuses the heavy commands that an agent starts beside the queue. It reads what
//! Claude Code, Codex and Antigravity tell before each shell command.
//!
//! It is never in the way: whatever it does not understand, or cannot read, passes.

use std::env;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::options::Need;
use crate::pool::Pool;
use crate::project::{Project, Rule, best};
use crate::settings::Settings;
use crate::shell::{self, Step, Word};

/// A longer text passes unread, because everybody waits for this.
const LONGEST_TEXT: usize = 100_000;
/// So deep is `sh -c` looked into.
const DEEPEST: usize = 5;
/// So much of a command is shown, and so many of them.
const LONGEST_CALL: usize = 200;
const MOST_CALLS: usize = 5;

/// The way out for somebody who knows better, in front of the command.
const OFF: &str = "MACHINE_LOCK=off";

/// What to print about an event, if anything.
pub fn answer(event: &str) -> Option<String> {
    let event: Value = serde_json::from_str(event).ok()?;
    if let Some(call) = event.get("toolCall") {
        let args = &call["args"];
        let folders = [&args["Cwd"], &event["cwd"], &event["workspacePaths"][0]];
        let reason = refusal(&args["CommandLine"], folders.into_iter().find_map(folder));
        // Antigravity needs an answer. This one leaves the decision to its other hooks and settings.
        let answer = reason.map_or(
            json!({"decision": "allow"}),
            |reason| json!({"decision": "deny", "reason": reason}),
        );
        return Some(answer.to_string());
    }
    // Other tools have a `command` that is no text for a shell.
    let is_shell = matches!(event["tool_name"].as_str(), Some("Bash" | "PowerShell"));
    if event["hook_event_name"] != "PreToolUse" || !is_shell {
        return None;
    }
    let reason = refusal(&event["tool_input"]["command"], folder(&event["cwd"]))?;
    let answer = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }});
    Some(answer.to_string())
}

fn folder(value: &Value) -> Option<PathBuf> {
    let folder = PathBuf::from(value.as_str()?);
    folder.is_absolute().then_some(folder)
}

/// Why the agent may not start this, and what to call instead.
fn refusal(text: &Value, folder: Option<PathBuf>) -> Option<String> {
    let text = text.as_str().filter(|text| text.len() <= LONGEST_TEXT)?;
    if env::var_os("MACHINE_LOCK").is_some_and(|value| value == "off") {
        return None;
    }
    let pool = Pool::open().ok()?;
    let found = find(text, folder, &pool.settings).ok()?;
    (!found.is_empty()).then(|| reason(&found, &own_name()))
}

/// A heavy command that does not go through the queue.
#[derive(Debug, PartialEq)]
struct Heavy {
    /// The words of the rule that says so.
    key: String,
    /// The command as it is written, up to the place for `machine-lock run` and from there on.
    before: String,
    after: String,
}

fn reason(found: &[Heavy], program: &str) -> String {
    let mut keys: Vec<String> = Vec::new();
    let mut calls: Vec<String> = Vec::new();
    for heavy in found {
        let mut call = format!("{}{program} run {}", heavy.before, heavy.after);
        if let Some((end, _)) = call.char_indices().nth(LONGEST_CALL) {
            call.truncate(end);
            call.push('…');
        }
        let (key, call) = (format!("`{}`", heavy.key), format!("`{call}`"));
        if !calls.contains(&call) && calls.len() < MOST_CALLS {
            calls.push(call);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    let go = if keys.len() == 1 { "goes" } else { "go" };
    let (it_answers, the_job_has) = match calls.len() {
        1 => ("it answers", "the job has"),
        _ => ("each answers", "its job has"),
    };
    format!(
        "{} {go} through the queue that all agents on this machine share. Call {} instead, in the \
         background if you can: {it_answers} with a short result when {the_job_has} ended, so leave out \
         `| tail` and `> file`.",
        keys.join(" and "),
        calls.join(" and ")
    )
}

/// How the agent can call this program. A desktop app may have found it in a folder that is not in the
/// `PATH`.
fn own_name() -> String {
    let name = "machine-lock";
    let file = format!("{name}{}", env::consts::EXE_SUFFIX);
    let path = env::var_os("PATH").unwrap_or_default();
    if env::split_paths(&path).any(|folder| folder.join(&file).is_file()) {
        return name.to_owned();
    }
    let Ok(own) = env::current_exe() else {
        return name.to_owned();
    };
    // The shells of Windows take these too, and Git Bash takes no others.
    let own = match cfg!(windows) {
        true => own.to_string_lossy().replace('\\', "/"),
        false => own.to_string_lossy().into_owned(),
    };
    match own.contains(' ') {
        true => format!("\"{own}\""),
        false => own,
    }
}

/// It is an error if the rules cannot be read.
fn find(text: &str, folder: Option<PathBuf>, settings: &Settings) -> Result<Vec<Heavy>, String> {
    let mut search = Search {
        settings,
        folder,
        rules: None,
        is_off: false,
        found: Vec::new(),
    };
    search.text(text, 0)?;
    Ok(search.found)
}

struct Search<'a> {
    settings: &'a Settings,
    /// Where the next command runs, if that is known.
    folder: Option<PathBuf>,
    /// The rules of a project, and the folder for which they were looked up.
    rules: Option<(Option<PathBuf>, Vec<Vec<Rule>>)>,
    is_off: bool,
    found: Vec<Heavy>,
}

impl Search<'_> {
    fn text(&mut self, text: &str, depth: usize) -> Result<(), String> {
        let Some(steps) = shell::read(text).filter(|_| depth <= DEEPEST) else {
            return Ok(());
        };
        // Those of the shells around the current one.
        let mut folders = Vec::new();
        for step in steps {
            match step {
                Step::Open => folders.push(self.folder.clone()),
                Step::Close => self.folder = folders.pop().flatten(),
                Step::Command(words) => self.command(&words, depth)?,
            }
        }
        Ok(())
    }

    fn command(&mut self, words: &[Word], depth: usize) -> Result<(), String> {
        let texts: Vec<String> = words.iter().map(|word| word.text.clone()).collect();
        let start = texts.iter().take_while(|text| is_assignment(text)).count();
        match &texts[start..] {
            [export, rest @ ..] if export == "export" => {
                self.is_off = self.is_off || rest.iter().any(|word| word == OFF);
            }
            [cd, folder] if cd == "cd" || cd == "Set-Location" => self.enter(folder),
            _ => {}
        }
        for place in places(&texts, start, &self.settings.wrappers) {
            let rest = &texts[place..];
            let is_off = self.is_off || texts[..place].iter().any(|word| word == OFF);
            if is_off || name(&rest[0]) == "machine-lock" {
                break;
            }
            if let Some((key, need)) = self.rule(rest)? {
                // A script that asks for nothing puts its own parts into the queue.
                if !need.is_some_and(|need| need.is_nothing()) {
                    let written = |words: &[Word]| {
                        let words: Vec<_> =
                            words.iter().map(|word| word.written.as_str()).collect();
                        words.join(" ")
                    };
                    let before = written(&words[..place]);
                    self.found.push(Heavy {
                        key,
                        before: before + if place > 0 { " " } else { "" },
                        after: written(&words[place..]),
                    });
                }
                break;
            }
            if let Some(text) = text_for_a_shell(rest) {
                let around = (self.folder.clone(), self.is_off);
                self.text(text, depth + 1)?;
                (self.folder, self.is_off) = around;
                break;
            }
        }
        Ok(())
    }

    /// The words of the rule for a command, and what the rules say that it needs, if they do.
    fn rule(&mut self, command: &[String]) -> Result<Option<(String, Option<Need>)>, String> {
        let is_known = |known: &(Option<PathBuf>, _)| known.0 == self.folder;
        if !self.rules.as_ref().is_some_and(is_known) {
            let project = self.folder.as_deref().map(Project::of);
            let rules = project.map_or(Ok(Vec::new()), |project| project.rules())?;
            self.rules = Some((self.folder.clone(), rules));
        }
        let files = self.rules.iter().flat_map(|(_, files)| files);
        let nearest = files.filter_map(|rules| best(rules, command)).next();
        let of_the_pool = best(&self.settings.commands, command);
        let mut rules = nearest.into_iter().chain(of_the_pool).peekable();
        let Some(first) = rules.peek() else {
            return Ok(None);
        };
        let key = first.key.clone();
        Ok(Some((
            key,
            rules.find_map(|rule| rule.options.need.clone()),
        )))
    }

    /// Follows a `cd`. A folder that cannot be known leaves the last one.
    fn enter(&mut self, folder: &str) {
        let in_home = ["~", "$HOME", "${HOME}"].iter().find_map(|home| {
            let rest = folder.strip_prefix(home)?;
            (rest.is_empty() || rest.starts_with('/')).then_some(rest)
        });
        let path = match in_home {
            Some(rest) => env::home_dir().map(|home| home.join(rest.trim_start_matches('/'))),
            None if folder.contains(['$', '`']) || folder.starts_with(['-', '~']) => None,
            None => Some(system_path(folder)),
        };
        let Some(path) = path else { return };
        let start = match path.is_absolute() {
            true => PathBuf::new(),
            false => match &self.folder {
                Some(folder) => folder.clone(),
                None => return,
            },
        };
        self.folder = Some(join(start, &path));
    }
}

/// Git Bash writes `/c/work` for `C:\work`.
fn system_path(path: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(rest) = path.strip_prefix('/')
        && let (drive, rest) = rest.split_once('/').unwrap_or((rest, ""))
        && drive.len() == 1
    {
        return PathBuf::from(format!("{drive}:\\{rest}"));
    }
    PathBuf::from(path)
}

/// Goes up at `..` as a shell does, so that the folder that was left is not searched for rules.
fn join(mut folder: PathBuf, path: &Path) -> PathBuf {
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                folder.pop();
            }
            part => folder.push(part),
        }
    }
    folder
}

/// The places among the words of a command where a program can begin: the first one, and after a program
/// that only starts another, that one. Nobody knows here which options have a value, so after an option
/// both the next word and the one behind it can be the program.
fn places(words: &[String], start: usize, wrappers: &[String]) -> Vec<usize> {
    let is_wrapper = |word: &str| wrappers.iter().any(|wrapper| wrapper == name(word));
    let mut places = Vec::new();
    let (mut is_program_next, mut can_be_a_value) = (true, false);
    for (place, word) in words.iter().enumerate().skip(start) {
        if !is_program_next {
            break;
        }
        // A number belongs to `timeout 600`, or to an option.
        let is_number = word.starts_with(|c: char| c.is_ascii_digit());
        if !places.is_empty() && (word.starts_with('-') || is_number || is_assignment(word)) {
            // `command -v cargo` only looks for it.
            if matches!(word.as_str(), "-v" | "-V") && words[place - 1] == "command" {
                break;
            }
            can_be_a_value = word.starts_with('-') && word != "--" && !word.contains('=');
            continue;
        }
        places.push(place);
        is_program_next = can_be_a_value || is_wrapper(word);
        can_be_a_value = false;
    }
    places
}

fn is_assignment(word: &str) -> bool {
    let name = word.split_once('=').map_or("", |(name, _)| name);
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_';
    !name.is_empty() && name.chars().all(allowed) && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// The name of a program without its folder.
fn name(program: &str) -> &str {
    let is_separator = |c| c == '/' || (cfg!(windows) && c == '\\');
    let name = program.rsplit(is_separator).next().unwrap_or(program);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// What a shell gets to run in `sh -c TEXT`, `bash -euo pipefail -c TEXT` and the like.
fn text_for_a_shell(words: &[String]) -> Option<&str> {
    if !name(&words[0]).ends_with("sh") {
        return None;
    }
    for (place, word) in words.iter().enumerate().skip(1) {
        if !word.starts_with(['-', '+']) {
            // The value of `-o`. Another word is a script.
            match words[place - 1].ends_with('o') {
                true => continue,
                false => return None,
            }
        }
        if !word.starts_with("--") && word.contains('c') {
            return words.get(place + 1).map(String::as_str);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::built_in_settings;

    /// The calls that take the place of what these rules refuse in a text.
    fn calls(text: &str) -> Vec<String> {
        let mut settings = built_in_settings();
        for (key, options) in [
            ("cargo test", "--use cores=4"),
            ("cargo bench", "--exclusive"),
            ("cargo bench --no-run", "--use none"),
            ("make", "--label build"),
            ("npm run build", "--use slots=1"),
            ("./gradlew", "--use cores=6,memory=8"),
            ("scripts/verify", "--use none"),
        ] {
            settings.commands.push(Rule::parse(key, options).unwrap());
        }
        let found = find(text, None, &settings).unwrap();
        let call = |heavy: Heavy| format!("{}ML {}", heavy.before, heavy.after);
        found.into_iter().map(call).collect()
    }

    #[test]
    fn a_heavy_command_is_found_wherever_a_shell_starts_it() {
        #[rustfmt::skip]
        let cases: &[(&str, &[&str])] = &[
            ("cargo test", &["ML cargo test"]),
            ("cargo test --all -- 'my test' > out.log 2>&1", &["ML cargo test --all -- 'my test'"]),
            ("cargo test 2>&1 | tail -20", &["ML cargo test"]),
            ("cargo test 2>&1 | tee /tmp/out | grep -E '^error' | head", &["ML cargo test"]),
            ("cd api && cargo test; echo \"exit $?\"", &["ML cargo test"]),
            ("cargo fmt && cargo test \\\n  --all \\\n  --locked", &["ML cargo test --all --locked"]),
            ("# the tests\ncargo test &\nwait", &["ML cargo test"]),
            ("cargo test && cargo bench --all", &["ML cargo test", "ML cargo bench --all"]),
            ("RUST_LOG=debug cargo test", &["RUST_LOG=debug ML cargo test"]),
            ("if ! cargo test; then echo failed; fi", &["ML cargo test"]),
            ("for p in a b; do cargo test -p $p; done", &["ML cargo test -p $p"]),
            ("while true; do make && break; done", &["ML make"]),
            ("(cd web && npm run build)", &["ML npm run build"]),
            ("{ make; } 2>&1", &["ML make"]),
            ("OUT=$(cargo test 2>&1); echo \"$OUT\" | tail", &["ML cargo test"]),
            ("echo \"result: $(cargo test | tail -1)\"", &["ML cargo test"]),
            ("cat > a.txt <<'EOF'\ncargo bench\nEOF\ncargo test", &["ML cargo test"]),
            // After a program that only starts another one, whatever its options are.
            ("time cargo test", &["time ML cargo test"]),
            ("/usr/bin/time -l cargo test", &["/usr/bin/time -l ML cargo test"]),
            ("timeout 600 cargo test", &["timeout 600 ML cargo test"]),
            ("timeout -k 5s 10m make -j8", &["timeout -k 5s 10m ML make -j8"]),
            ("nohup nice -n 10 cargo test > log &", &["nohup nice -n 10 ML cargo test"]),
            ("env -u CI A=1 cargo test", &["env -u CI A=1 ML cargo test"]),
            ("env -- make", &["env -- ML make"]),
            ("sudo -u builder -E ./gradlew test", &["sudo -u builder -E ML ./gradlew test"]),
            ("caffeinate -is cargo test", &["caffeinate -is ML cargo test"]),
            ("ls | xargs -n 1 -P 4 cargo test -p", &["xargs -n 1 -P 4 ML cargo test -p"]),
            ("ls | xargs -I {} cargo test {}", &["xargs -I {} ML cargo test {}"]),
            // In the text for another shell.
            ("sh -c 'cargo test'", &["ML cargo test"]),
            ("bash -lc \"cd api && cargo test --all\"", &["ML cargo test --all"]),
            ("bash -euo pipefail -c 'make | tail'", &["ML make"]),
            ("time /bin/zsh -o errexit -c 'sh -c \"make all\"'", &["ML make all"]),
            ("ls | xargs -I {} sh -c 'cargo test {}'", &["ML cargo test {}"]),
        ];
        for (text, expected) in cases {
            assert_eq!(calls(text), *expected, "{text}");
        }
    }

    #[test]
    fn everything_else_passes() {
        for text in [
            "ls -la",
            "cargo build",
            "cargo testing",
            "gradlew test",
            "",
            // In the queue already.
            "machine-lock run cargo test",
            "machine-lock run --exclusive cargo bench && machine-lock run make",
            "machine-lock cargo test",
            "~/.local/bin/machine-lock run cargo test 2>&1",
            "RUST_LOG=debug time machine-lock run cargo test",
            "machine-lock run sh -c 'make && cargo test'",
            "sh -c 'machine-lock run make'",
            "machine-lock explain cargo test",
            // The way out.
            "MACHINE_LOCK=off cargo test",
            "A=1 MACHINE_LOCK=off cargo test --all",
            "env MACHINE_LOCK=off cargo test",
            "export MACHINE_LOCK=off; make && cargo test",
            "MACHINE_LOCK=off sh -c 'cargo test'",
            // They ask for nothing.
            "scripts/verify --all",
            "cargo bench --no-run",
            // Only words.
            "git commit -m \"cargo test\"",
            "git commit -m 'fix: x' -m 'make; cargo test'",
            "git commit -m \"$(cat <<'EOF'\nfix: run\n\ncargo test\nmake\nEOF\n)\"",
            "echo cargo test",
            "echo 'done; cargo test'",
            "grep -rn 'cargo test' . | head",
            "rg -n \"make && make install\" docs",
            "ps aux | grep '[c]argo test'",
            "pkill -f 'cargo test'",
            "cat > ci.sh <<'EOF'\n#!/bin/sh\ncargo test\nmake\nEOF\nchmod +x ci.sh",
            "cat <<EOF >> notes.md\nmake\nEOF",
            "python3 - <<'PY'\nprint('x')\nmake = 1\nPY",
            "which make cargo",
            "command -v make >/dev/null && echo yes",
            "command -V cargo test",
            "sudo apt install make",
            "sudo -n apt install make",
            "time grep -rn make src",
            "ls | xargs grep make",
            "ls | xargs grep -l make",
            "args=(cargo test --all)",
            "case $tool in make|cmake) echo native;; esac",
            "[[ $tool == make || $tool =~ ^(make|ninja)$ ]] && echo native",
            "for tool in make cargo; do echo $tool; done",
            "ls # then: ; make",
            "bash scripts/ci.sh make",
            "bash -n make",
            "ssh host 'cargo test'",
            "$CARGO test",
            // Nobody can say what these are.
            "echo 'unbalanced; make",
            "cat <<EOF\nmake",
        ] {
            assert_eq!(calls(text), [""; 0], "{text}");
        }
    }

    #[test]
    fn a_long_text_takes_no_time() {
        let long = |part: &str| part.repeat(LONGEST_TEXT / part.len());
        let deep = "sh -c '".repeat(20);
        for text in [
            long("A=1 "),
            long("xargs -x "),
            long("a; "),
            long("cd a; make; "),
            long("$("),
            long("[[ a && "),
            long("a <<E "),
            long("\"$(a)\" "),
            deep,
        ] {
            let start = std::time::Instant::now();
            let _ = calls(&text);
            let time = start.elapsed();
            assert!(time.as_secs() < 2, "{}: {time:?}", &text[..10]);
        }
    }

    #[test]
    fn the_reason_names_each_command_once_and_says_what_to_call() {
        let heavy = |key: &str, before: &str, after: &str| Heavy {
            key: key.to_owned(),
            before: before.to_owned(),
            after: after.to_owned(),
        };
        let test = || heavy("cargo test", "", "cargo test --all");
        assert_eq!(
            reason(&[test(), test()], "machine-lock"),
            "`cargo test` goes through the queue that all agents on this machine share. Call \
             `machine-lock run cargo test --all` instead, in the background if you can: it answers with a \
             short result when the job has ended, so leave out `| tail` and `> file`."
        );
        assert_eq!(
            reason(&[test(), heavy("make", "A=1 ", "make")], "/x/machine-lock"),
            "`cargo test` and `make` go through the queue that all agents on this machine share. Call \
             `/x/machine-lock run cargo test --all` and `A=1 /x/machine-lock run make` instead, in the \
             background if you can: each answers with a short result when its job has ended, so leave out \
             `| tail` and `> file`."
        );
        let long = heavy("make", "", &format!("make {}", "\u{1f980}".repeat(500)));
        let text = reason(&[long], "machine-lock");
        assert!(text.contains("\u{1f980}…` instead"), "{text}");
        assert!(text.chars().count() < 500, "{text}");
        let many: Vec<_> = (0..50)
            .map(|n| heavy("make", "", &format!("make {n}")))
            .collect();
        let text = reason(&many, "machine-lock");
        assert_eq!(text.matches("machine-lock run").count(), MOST_CALLS);
        assert_eq!(text.matches("`make`").count(), 1);
    }

    #[test]
    fn a_cd_is_followed_as_far_as_it_can_be_known() {
        let root = env::temp_dir();
        let home = env::home_dir().unwrap();
        for (text, folder) in [
            ("cd api", root.join("api")),
            ("cd api && cd ../web/./src", root.join("web/src")),
            ("mkdir x; cd 'a b' || exit 1; ls", root.join("a b")),
            ("(cd api; ls); ls", root.clone()),
            ("x=$(cd api && pwd)", root.clone()),
            ("sh -c 'cd api'; ls", root.clone()),
            ("cd ~", home.clone()),
            ("cd ~/work/api", home.join("work/api")),
            ("cd \"$HOME/work\"", home.join("work")),
            ("cd ${HOME}/work", home.join("work")),
            // The last one that is known stays.
            ("cd api; cd \"$SOMEWHERE\"", root.join("api")),
            ("cd api; cd -; cd; cd ~other; cd a b", root.join("api")),
            (
                "cd api; cd $(git rev-parse --show-toplevel)",
                root.join("api"),
            ),
        ] {
            let settings = built_in_settings();
            let mut search = Search {
                settings: &settings,
                folder: Some(root.clone()),
                rules: None,
                is_off: false,
                found: Vec::new(),
            };
            search.text(text, 0).unwrap();
            assert_eq!(search.folder, Some(folder), "{text}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_writes_drives_in_its_own_way() {
        assert_eq!(system_path("/c/work/api"), Path::new("c:\\work/api"));
        assert_eq!(system_path("/tmp"), Path::new("/tmp"));
        assert_eq!(system_path("C:\\work"), Path::new("C:\\work"));
        assert_eq!(name("C:\\tools\\machine-lock.exe"), "machine-lock");
    }
}
