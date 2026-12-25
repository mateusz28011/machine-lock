//! `machine-lock hook`: refuses the heavy commands that an agent starts beside the queue. It reads what
//! Claude Code, Codex and Antigravity tell before each shell command.
//!
//! It is never in the way: whatever it does not understand, or cannot read, passes.

use std::env;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::pool::Pool;
use crate::rules::{Found, Search};
use crate::shell::Word;

/// A longer text passes unread, because everybody waits for this.
const LONGEST_TEXT: usize = 100_000;
/// So much of a command is shown, and so many of them.
const LONGEST_CALL: usize = 200;
const MOST_CALLS: usize = 5;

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
    let found = find(
        text,
        Search::new(&pool.settings, pool.settings_file(), folder),
    )
    .ok()?;
    (!found.is_empty()).then(|| reason(&found, &own_name()))
}

/// It is an error if the rules cannot be read.
fn find(text: &str, mut search: Search) -> Result<Vec<Heavy>, String> {
    let written = |words: &[Word]| {
        let words: Vec<_> = words.iter().map(|word| word.written.as_str()).collect();
        words.join(" ")
    };
    let mut all = Vec::new();
    for (found, words) in search.text(text)? {
        // A script that asks for nothing puts its own parts into the queue.
        let is_heavy = |found: &Found| found.need().is_none_or(|(_, need)| !need.is_nothing());
        if let Some(found) = found.filter(is_heavy) {
            let (before, after) = words.split_at(found.place);
            all.push(Heavy {
                keys: found.keys,
                before: written(before) + if before.is_empty() { "" } else { " " },
                after: written(after),
            });
        }
    }
    Ok(all)
}

/// A heavy command that does not go through the queue.
#[derive(Debug, PartialEq)]
struct Heavy {
    /// The words of the rules that say so.
    keys: Vec<String>,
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
        let call = format!("`{call}`");
        if !calls.contains(&call) && calls.len() < MOST_CALLS {
            calls.push(call);
            for key in heavy.keys.iter().map(|key| format!("`{key}`")) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::built_in_settings;
    use crate::project::Rule;

    /// The calls that take the place of what these rules refuse in a text.
    fn calls(text: &str) -> Vec<String> {
        calls_in(text, None)
    }

    fn calls_in(text: &str, folder: Option<PathBuf>) -> Vec<String> {
        let mut settings = built_in_settings();
        for (key, options) in [
            ("cargo test", "--use cores=4"),
            ("cargo bench", "--exclusive"),
            ("cargo bench --no-run", "--use none"),
            ("make", "--label build"),
            ("npm run build", "--use slots=1"),
            ("./gradlew", "--use cores=6,memory=8"),
            ("scripts/verify", "--use none"),
            ("scripts/test.sh", "--use slots=1"),
            ("tools/bench.py", "--exclusive"),
        ] {
            settings.commands.push(Rule::parse(key, options).unwrap());
        }
        let search = Search::new(&settings, PathBuf::new(), folder);
        let found = find(text, search).unwrap();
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
            // The switch of a subshell ends with it.
            ("(export MACHINE_LOCK=off; echo a); cargo test", &["ML cargo test"]),
            ("x=$(export MACHINE_LOCK=off); cargo test", &["ML cargo test"]),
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
            ("rtk cargo test", &["rtk ML cargo test"]),
            ("rtk proxy cargo test | tail", &["rtk proxy ML cargo test"]),
            ("rtk proxy sh -c 'make'", &["rtk proxy ML sh -c 'make'"]),
            ("sudo -u builder -E ./gradlew test", &["sudo -u builder -E ML ./gradlew test"]),
            ("caffeinate -is cargo test", &["caffeinate -is ML cargo test"]),
            ("ls | xargs -n 1 -P 4 cargo test -p", &["xargs -n 1 -P 4 ML cargo test -p"]),
            ("ls | xargs -I {} cargo test {}", &["xargs -I {} ML cargo test {}"]),
            // In the text for another shell, which can need all of it.
            ("sh -c 'cargo test'", &["ML sh -c 'cargo test'"]),
            ("bash -lc \"cd api && make\" | tail", &["ML bash -lc \"cd api && make\""]),
            ("bash -euo pipefail -c 'make | tail'", &["ML bash -euo pipefail -c 'make | tail'"]),
            ("time zsh -o errexit -c 'sh -c \"make\"'", &["time ML zsh -o errexit -c 'sh -c \"make\"'"]),
            ("ls | xargs -I {} sh -c 'cargo test {}'", &["xargs -I {} ML sh -c 'cargo test {}'"]),
            // A script, however it is written.
            ("./scripts/test.sh --all", &["ML ./scripts/test.sh --all"]),
            ("bash scripts/test.sh", &["ML bash scripts/test.sh"]),
            ("CI=1 bash -ex -o pipefail ./scripts/test.sh", &["CI=1 ML bash -ex -o pipefail ./scripts/test.sh"]),
            ("timeout 900 python3 -u -W error tools/bench.py 5", &["timeout 900 ML python3 -u -W error tools/bench.py 5"]),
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
            "caffeinate -i machine-lock make",
            "machine-lock run sh -c 'make && cargo test'",
            "sh -c 'machine-lock run make'",
            "machine-lock explain cargo test",
            // The way out.
            "MACHINE_LOCK=off cargo test",
            "A=1 MACHINE_LOCK=off cargo test --all",
            "env MACHINE_LOCK=off cargo test",
            "export MACHINE_LOCK=off; make && cargo test",
            "export MACHINE_LOCK=off; (make); cargo test",
            "(export MACHINE_LOCK=off; make)",
            "MACHINE_LOCK=off sh -c 'cargo test'",
            // They ask for nothing.
            "scripts/verify --all",
            "bash ./scripts/verify",
            "sh -c 'cd app && scripts/verify'",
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
            "rtk grep make",
            "rtk proxy",
            "ls | xargs grep -l make",
            "args=(cargo test --all)",
            "case $tool in make|cmake) echo native;; esac",
            "[[ $tool == make || $tool =~ ^(make|ninja)$ ]] && echo native",
            "for tool in make cargo; do echo $tool; done",
            "ls # then: ; make",
            "bash scripts/ci.sh make",
            "bash -n scripts/test.sh",
            "cat scripts/test.sh",
            "chmod +x scripts/test.sh && git add scripts/test.sh",
            "python3 -m py_compile tools/bench.py",
            "python3 -c 'import os; make' tools/bench.py",
            "bash other/scripts/test.sh",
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
            let _ = calls_in(&text, Some(env::temp_dir()));
            let time = start.elapsed();
            // Far more than it takes, also on a busy machine.
            assert!(time.as_secs() < 20, "{}: {time:?}", &text[..10]);
        }
    }

    #[test]
    fn the_reason_names_each_command_once_and_says_what_to_call() {
        let heavy = |key: &str, before: &str, after: &str| Heavy {
            keys: vec![key.to_owned()],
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
}
