//! `machine-lock hook`: points subagents to the queue and refuses heavy commands started beside it.
//! It reads events from Claude Code, Codex and Antigravity.
//!
//! It is never in the way: whatever it does not understand, or cannot read, passes.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::pool::Pool;
use crate::rules::{Commands, Found, Search};
use crate::shell::{Call, Language};

/// A longer text passes unread, because everybody waits for this.
const LONGEST_TEXT: usize = 100_000;
/// So many characters are shown of what the agent has written, and so many things are listed.
const LONGEST_CALL: usize = 200;
const LONGEST_LIST: usize = 5;

const SUBAGENT_GUIDANCE: &str = concat!(
    "Use `machine-lock run` for builds, test suites and benchmarks. ",
    "Use a shared `--use` budget for ordinary builds and tests. Use `MACHINE_LOCK_JOBS` for worker counts. ",
    "Reserve `--exclusive` for work that needs isolation and explain it with `--reason`. ",
    "Keep repeated measurements in short batches so other jobs can run between them. ",
    "Stay within your assigned scope and leave other agents' jobs alone."
);

/// What to print about an event, if anything.
pub fn answer(event: &str) -> Option<String> {
    let event: Value = serde_json::from_str(event).ok()?;
    if let Some(call) = event.get("toolCall") {
        let args = &call["args"];
        let folders = [&args["Cwd"], &event["cwd"], &event["workspacePaths"][0]];
        let folder = folders.into_iter().find_map(folder);
        let reason = refusal(&args["CommandLine"], Language::Sh, folder);
        // Antigravity needs an answer. An empty one leaves the decision to its own rules.
        let answer = reason.map_or(
            json!({}),
            |reason| json!({"decision": "deny", "reason": reason}),
        );
        return Some(answer.to_string());
    }
    if event["hook_event_name"] == "SubagentStart" && event["agent_type"].is_string() {
        return (!is_off()).then(|| {
            json!({"hookSpecificOutput": {
                "hookEventName": "SubagentStart",
                "additionalContext": SUBAGENT_GUIDANCE,
            }})
            .to_string()
        });
    }
    // Codex, which numbers its turns, says Bash on Windows too, but starts PowerShell there.
    let is_codex_on_windows = cfg!(windows) && event.get("turn_id").is_some();
    let language = match event["tool_name"].as_str() {
        Some("Bash") if !is_codex_on_windows => Language::Sh,
        Some("Bash") => Language::PowerShell,
        Some("PowerShell") => Language::PowerShell,
        // Other tools have a `command` that is no text for a shell.
        _ => return None,
    };
    if event["hook_event_name"] != "PreToolUse" {
        return None;
    }
    let command = &event["tool_input"]["command"];
    let reason = refusal(command, language, folder(&event["cwd"]))?;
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

fn is_off() -> bool {
    env::var_os("MACHINE_LOCK").is_some_and(|value| value == "off")
}

/// Why the agent may not start this, and what to call instead.
fn refusal(text: &Value, language: Language, folder: Option<PathBuf>) -> Option<String> {
    let text = text.as_str().filter(|text| text.len() <= LONGEST_TEXT)?;
    if is_off() {
        return None;
    }
    let pool = Pool::open().ok()?;
    let search = Search::new(&pool.settings, pool.settings_file(), folder);
    let found = find(text, language, search).ok()?;
    (!found.is_empty()).then(|| reason(text, &found, &own_name(language)))
}

/// It is an error if the rules cannot be read.
fn find(text: &str, language: Language, mut search: Search) -> Result<Vec<Heavy>, String> {
    let mut all: Vec<Heavy> = Vec::new();
    let commands = search.text(text, language)?;
    let last = commands.last().map(|(_, call)| call);
    let end = last.and_then(|last| only_the_end(text, last));
    let count = commands.len();
    let queued = one_of_each_pipeline(&commands);
    // A script with --use none may start a queued child while a reader holds the only slot.
    let shared: BTreeSet<_> = commands
        .iter()
        .filter(|(resolved, _)| {
            resolved
                .rule
                .as_ref()
                .is_some_and(|rule| !needs_place(rule))
        })
        .flat_map(|(_, call)| call.pipelines.iter().map(|(id, _)| *id))
        .collect();
    for (index, (resolved, call)) in commands.into_iter().enumerate() {
        let is_heavy = |found: &Found| {
            needs_place(found) && call.pipelines.iter().all(|(id, part)| queued[id] == *part)
        };
        if let Some(found) = resolved.rule.filter(is_heavy) {
            let words = &call.words[found.place..];
            let written: Vec<_> = words.iter().map(|word| word.written.as_str()).collect();
            let is_before_the_end = index + 2 == count;
            all.push(Heavy {
                share_pipeline: call.pipelines.iter().any(|(id, _)| shared.contains(id)),
                keys: found.keys,
                words: written.join(" "),
                at: words[0].at,
                is_searched: call.is_searched,
                end: end.filter(|end| is_before_the_end && leads_to(text, &call, *end)),
                // A job of `run` gets nothing to read, and who needs the output would get the short
                // result.
                is_job: !call.is_captured
                    && call.is_data != Some(true)
                    && (call.has_input != Some(true) || found.is_behind_xargs),
            });
        }
    }
    Ok(all)
}

/// A script that asks for nothing puts its own parts into the queue.
fn needs_place(found: &Found) -> bool {
    found.need().is_none_or(|(_, need)| !need.is_nothing())
}

/// The part of each pipeline that goes through the queue: one that is there already, or else the first that
/// has a rule and needs a place. The others pass, because one that has its place and one that waits for
/// its own could wait for each other forever.
fn one_of_each_pipeline(commands: &Commands) -> BTreeMap<usize, usize> {
    let mut parts = BTreeMap::new();
    let first = commands.iter().filter(|(resolved, _)| resolved.may_queue);
    let other = commands
        .iter()
        .filter(|(resolved, _)| resolved.rule.as_ref().is_some_and(needs_place));
    for (_, call) in first.chain(other) {
        for (id, part) in &call.pipelines {
            parts.entry(*id).or_insert(*part);
        }
    }
    parts
}

/// Where ` | tail -20` begins, if the text ends with that and `last` is it. It is of no use behind `run`, and
/// hides the exit status.
fn only_the_end(text: &str, last: &Call) -> Option<usize> {
    let [program, options @ ..] = &*last.words else {
        return None;
    };
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit());
    // `-n 20`, `-c 100`, `-n20` and `-20`. Anything else can be a file, or do more.
    let is_plain = match options {
        [] => true,
        [option] => {
            let number = option.text.strip_prefix('-');
            number.is_some_and(|number| is_number(number.strip_prefix('n').unwrap_or(number)))
        }
        [option, number] => ["-n", "-c"].contains(&&*option.text) && is_number(&number.text),
        _ => false,
    };
    if !is_plain || !["tail", "head"].contains(&&*program.written) {
        return None;
    }
    let at = program.at?;
    let words: Vec<_> = last
        .words
        .iter()
        .map(|word| word.written.as_str())
        .collect();
    let rest: String = text.chars().skip(at).collect();
    let is_last = rest.split_whitespace().eq(words);
    let before: Vec<char> = text.chars().take(at).collect();
    let pipe = before.iter().rposition(|c| !c.is_whitespace())?;
    (is_last && before[pipe] == '|').then_some(pipe)
}

/// Whether the output of the command, with its errors or without, is all that goes into the `|` at `end`.
fn leads_to(text: &str, call: &Call, end: usize) -> bool {
    let Some((last, at)) = call.words.last().and_then(|word| Some((word, word.at?))) else {
        return false;
    };
    let from = at + last.written.chars().count();
    let between: String = text.chars().take(end).skip(from).collect();
    from <= end && ["", "2>&1"].contains(&between.trim())
}

/// A heavy command that does not go through the queue.
#[derive(Debug)]
struct Heavy {
    /// A sibling may queue its own work, so the shell needs to hold a place for both.
    share_pipeline: bool,
    /// The words of the rules that say so.
    keys: Vec<String>,
    /// The command as it is written, from the place for `machine-lock` on.
    words: String,
    /// That place in the text, in characters. None if it cannot be told.
    at: Option<usize>,
    /// Whether `run` can start it.
    is_job: bool,
    /// Whether its output goes to a program that searches it.
    is_searched: bool,
    /// Where the text can end, because the rest only shortens what the command prints.
    end: Option<usize>,
}

impl Heavy {
    /// What to put in front of it.
    fn start(&self, program: &str) -> String {
        format!("{program}{}", if self.is_job { " run" } else { "" })
    }
}

fn reason(text: &str, found: &[Heavy], program: &str) -> String {
    if found.iter().any(|heavy| heavy.share_pipeline) {
        return format!(
            "A pipeline stage with --use none may queue its own work. Queuing another stage alone \
             can deadlock. Run the whole pipeline in one foreground shell under `{program}`, \
             with enough resources for its parts."
        );
    }
    let keys = each_once(found.iter().flat_map(|heavy| &heavy.keys).map(quoted));
    let go = if keys.len() == 1 { "goes" } else { "go" };
    let call = match with_starts(text, found, program) {
        Some(call) => format!("Call {} instead,", quoted(&call)),
        None => {
            let place = |heavy: &Heavy| {
                let (start, words) = (heavy.start(program), shortened(&heavy.words));
                format!("{} in front of {}", quoted(&start), quoted(&words))
            };
            let places = each_once(found.iter().map(place));
            format!("Put {} and call it again,", places.join(" and "))
        }
    };
    let has_job = found.iter().any(|heavy| heavy.is_job);
    let what_comes = match has_job {
        true => "`run` prints a short result when its job has ended, so `| tail` is not needed.",
        false => "It waits for its turn and then prints the whole output.",
    };
    let shown = with_starts(text, found, program);
    let shown = shown.as_deref().unwrap_or(text);
    let leads_on = shown
        .replace("||", "")
        .replace("2>&1", "")
        .contains(['|', '<', '>']);
    let other_way = match has_job && leads_on {
        true => " If a file or another program needs the whole output, leave out `run`.",
        false => "",
    };
    let to_search = match found.iter().any(|heavy| heavy.is_searched && !heavy.is_job) {
        true => format!(
            " To search it as often as you like, call `{program} run …` and then `{program} log ID`."
        ),
        false => String::new(),
    };
    format!(
        "{} {go} through the queue that all agents on this machine share. {call} in the background if you \
         can. {what_comes}{other_way}{to_search}",
        keys.join(" and ")
    )
}

/// The whole text of the agent, with the queue in front of each heavy command. None if it is too long to
/// be shown or if a place is not known.
fn with_starts(text: &str, found: &[Heavy], program: &str) -> Option<String> {
    let text = text.trim_end();
    if text.chars().nth(LONGEST_CALL).is_some() {
        return None;
    }
    let mut characters: Vec<_> = text.chars().map(String::from).collect();
    if let Some(end) = found
        .iter()
        .find_map(|heavy| heavy.end.filter(|_| heavy.is_job))
    {
        characters.truncate(end);
    }
    for heavy in found {
        characters
            .get_mut(heavy.at?)?
            .insert_str(0, &format!("{} ", heavy.start(program)));
    }
    Some(characters.concat().trim_end().to_owned())
}

fn shortened(text: &str) -> String {
    match text.char_indices().nth(LONGEST_CALL) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// As code in a sentence, whatever is in it.
fn quoted(code: impl AsRef<str>) -> String {
    let code = code.as_ref();
    match code.contains('`') {
        true => format!("`` {code} ``"),
        false => format!("`{code}`"),
    }
}

/// The first few of these texts.
fn each_once(texts: impl Iterator<Item = String>) -> Vec<String> {
    let mut all = Vec::new();
    for text in texts {
        if all.len() == LONGEST_LIST {
            break;
        }
        if !all.contains(&text) {
            all.push(text);
        }
    }
    all
}

/// How the agent can call this program. A desktop app may have found it in a folder that is not in the
/// `PATH`.
fn own_name(language: Language) -> String {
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
    match (own.contains(' '), language) {
        (false, _) => own,
        (true, Language::Sh) => format!("\"{own}\""),
        // Without the `&` it would print the name.
        (true, Language::PowerShell) => format!("& \"{own}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::built_in_settings;
    use crate::project::Rule;

    /// The commands that these rules refuse in a text.
    fn found_in(text: &str, folder: Option<PathBuf>) -> Vec<Heavy> {
        found_by(Language::Sh, text, folder)
    }

    fn found_by(language: Language, text: &str, folder: Option<PathBuf>) -> Vec<Heavy> {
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
            ("pg_dump", "--use slots=1"),
            ("psql", "--use slots=1"),
        ] {
            settings.commands.push(Rule::parse(key, options).unwrap());
        }
        let search = Search::new(&settings, PathBuf::new(), folder);
        find(text, language, search).unwrap()
    }

    /// Each case is the text of an agent with `RUN` or `ML` where `machine-lock run` or `machine-lock`
    /// has to go.
    #[test]
    fn a_heavy_command_is_found_wherever_a_shell_starts_it() {
        #[rustfmt::skip]
        let cases = [
            "RUN cargo test",
            "RUN cargo test --all -- 'my test' > out.log 2>&1",
            "RUN cargo test 2>&1 | less",
                        "cd api && RUN cargo test; echo \"exit $?\"",
            "cargo fmt && RUN cargo test \\\n  --all \\\n  --locked",
            "# the tests\nRUN cargo test &\nwait",
            "RUN cargo test && RUN cargo bench --all",
            "RUST_LOG=debug RUN cargo test",
            "echo zażółć; RUN cargo test 'ä'",
            "if ! RUN cargo test; then echo failed; fi",
            "for p in a b; do RUN cargo test -p $p; done",
            "while true; do RUN make && break; done",
            "(cd web && RUN npm run build)",
            "{ RUN make; } 2>&1",
            "cat > a.txt <<'EOF'\ncargo bench\nEOF\nRUN cargo test",
            "RUN make; RUN make; RUN make; RUN make; RUN make; RUN make; RUN make",
            // The switch of a subshell ends with it.
            "(export MACHINE_LOCK=off; echo a); RUN cargo test",
            "x=$(export MACHINE_LOCK=off); RUN cargo test",
            // What only starts another program is part of the job, whatever its options are.
            "RUN timeout 600 cargo test",
            "RUN timeout -k 5s 10m make -j8",
            "A=1 RUN timeout 600 env -u CI B=1 cargo test",
            "RUN /usr/bin/time -l cargo test",
            "RUN nohup nice -n 10 cargo test > log 2>&1 &",
            "RUN env -- make",
            "RUN rtk cargo test",
            "RUN rtk proxy cargo test | cat",
            "RUN rtk proxy sh -c 'make'",
            "RUN sudo -u builder -E ./gradlew test",
            "RUN caffeinate -is cargo test",
            // These stay in front: the shell itself knows them, and `xargs` makes the words.
            "time RUN cargo test",
            "time -p RUN nice cargo test",
            "exec RUN timeout 5 make",
            "command RUN make",
            "ls | xargs -n 1 -P 4 RUN cargo test -p",
            "ls | xargs -I {} RUN cargo test {}",
            "ls | xargs -I {} RUN timeout 60 cargo test {}",
            "ls | time xargs RUN cargo test",
            // In the text for another shell, which can need all of it.
            "RUN sh -c 'cargo test > log'",
            "RUN bash -lc \"cd api && make\" | cat",
            "RUN bash -euo pipefail -c 'make | tail'",
            "time RUN zsh -o errexit -c 'sh -c \"make\"'",
            "RUN timeout 60 sh -c 'cat dump.sql | psql'",
            "ls | xargs -I {} RUN sh -c 'cargo test {}'",
            // A script, however it is written.
            "RUN ./scripts/test.sh --all",
            "RUN bash scripts/test.sh",
            "CI=1 RUN bash -ex -o pipefail ./scripts/test.sh",
            "RUN timeout 900 python3 -u -W error tools/bench.py 5",
            // The shell takes the output, so that it has to be the whole one.
            "OUT=$(ML cargo test 2>&1); echo \"$OUT\" | tail",
            "echo \"result: $(ML cargo test | tail -1)\"",
            "echo \"result: `ML timeout 5 make`\"",
            "diff <(ML make -n) <(cd old && ML make -n)",
            "RUN cargo test --features \"$(ML make features)\"",
            "x=$( (ML make); y )",
            // A job gets nothing to read.
            "cat dump.sql | ML psql app",
            "cat dump.sql |\n  ML timeout 60 psql app",
            "ML psql app < dump.sql",
            "ML psql app <<'EOF'\nselect 1;\nEOF",
            "RUN psql app -c 'select 1' < /dev/null",
            "cat a | (b; ML make)\nRUN make",
            "cat dump.sql | (cd api && ML psql app)",
            "while read p; do ML cargo test -p $p; done < packages",
            // A file or another program needs all of it.
            "ML pg_dump app > backup.sql",
            "ML pg_dump app 2> errors >> backup.sql",
            // One of a pipeline: two that wait for each other's place would wait forever.
            "ML pg_dump app | psql other",
            "sh -c 'echo machine-lock' | ML psql other",
            "sh -c 'echo work # machine-lock' | ML psql other",
            "sh -c 'env MACHINE_LOCK=off machine-lock pg_dump app' | ML psql other",
            "ML pg_dump app |& (cd api; make | psql other)",
            "{ ML make && ML cargo test; } | psql app",
            "cat a | ML psql app | make; RUN make",
            // Only the errors go on.
            "ML make 2>&1 >/dev/null | grep error",
            "RUN make > /dev/null 2>&1 | less",
            "ML pg_dump app | grep -v '^--' | gzip > a.gz",
            "ML pg_dump app | grep -v '^--' > backup.sql",
            "(cd db && ML pg_dump app) | gzip",
            "for d in a b; do ML pg_dump $d; done > all.sql",
            // Somebody reads these.
            "RUN make &> log",
            "RUN make > /dev/null",
            "{ RUN make && RUN cargo test; } 2>&1 | less",
            // Who searches the output, or saves it, misses what is not in the short one.
            "ML make | grep -c error | tail -1",
            "ML cargo test 2>&1 | tee /tmp/out | grep -E '^error' | head",
            "{ ML make && ML cargo test; } 2>&1 | tee log",
            "ML cargo test | tail -50 | rg error",
            "results=($(ML cargo test -- --list) make)",
            // The last assignment counts.
            "export MACHINE_LOCK=off; export MACHINE_LOCK=on; RUN make",
            "export MACHINE_LOCK=off A=1 MACHINE_LOCK=; RUN make",
            "MACHINE_LOCK=off MACHINE_LOCK=on RUN make",
        ];
        for case in cases {
            let text = case.replace("RUN ", "").replace("ML ", "");
            let call = with_starts(&text, &found_in(&text, None), "machine-lock").unwrap();
            let expected = case.replace("RUN", "machine-lock run");
            assert_eq!(call, expected.replace("ML", "machine-lock"));
            // The agent can do as it is told.
            assert_eq!(found_in(&call, None).len(), 0, "{call}");
        }
    }

    #[test]
    fn what_only_shortens_the_output_is_left_out_at_the_end() {
        for (text, expected) in [
            ("make | tail", "ML make"),
            ("cd a && make 2>&1 | tail -20\n", "cd a && ML make 2>&1"),
            ("make |& head -n 20", ""),
            ("make | tail -n20", "ML make"),
            ("make 'a | b' | tail -c 100", "ML make 'a | b'"),
            (
                "make a && timeout 5 make b |\n  tail -5",
                "ML make a && ML timeout 5 make b",
            ),
            // Here it does something else too, or it is not sure what it does.
            ("make | tail -5; echo $?", ""),
            ("make | tail -5 > /dev/null", ""),
            ("make | tail -5 log", ""),
            ("make | tail log", ""),
            ("make | tail -f", ""),
            ("make | tail -f 123", ""),
            ("make | tail -c5", ""),
            ("make | tail -n +5", ""),
            ("make | head -n", ""),
            ("make | head -5", "ML make"),
            ("make | tail -5 | cat", ""),
            ("make | cat | tail -5", ""),
            ("make; echo a | tail", ""),
            ("(make) | tail", ""),
            ("(make | tail)", ""),
            ("{ make; cat log; } | tail", ""),
            ("for a in b; do make; done | tail", ""),
            ("make || tail -5", ""),
            ("make > /dev/null | tail", ""),
            ("make # a | tail", ""),
        ] {
            let call = with_starts(text, &found_in(text, None), "ML").unwrap();
            let expected = match expected {
                "" => text.replace("timeout", "").replace("make", "ML run make"),
                _ => expected.replace("ML", "ML run"),
            };
            assert_eq!(call, expected, "{text}");
        }
        // Not a job, so all of its output would come.
        let text = "cat a | psql b | tail";
        let call = with_starts(text, &found_in(text, None), "ML").unwrap();
        assert_eq!(call, "cat a | ML psql b | tail");
    }

    #[test]
    fn a_shell_too_deep_to_read_may_already_be_queued() {
        let mut command = "machine-lock pg_dump app".to_owned();
        for _ in 0..6 {
            command = format!("sh -c '{}'", command.replace('\'', "'\\''"));
        }
        let pipeline = format!("{command} | psql other");
        assert!(found_in(&pipeline, None).is_empty());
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
            // Another one of the pipeline is in the queue.
            "make | machine-lock psql app",
            "sh -c 'machine-lock pg_dump a' | timeout 60 psql app",
            "sh -c \"sh -c 'env CI=1 machine-lock pg_dump a'\" | timeout 60 psql app",
            "machine-lock explain cargo test",
            // The way out.
            "MACHINE_LOCK=off cargo test",
            "A=1 MACHINE_LOCK=off cargo test --all",
            "env MACHINE_LOCK=off cargo test",
            "export MACHINE_LOCK=off; make && cargo test",
            "export MACHINE_LOCK=off; (make); cargo test",
            "export MACHINE_LOCK=on; export A=1 MACHINE_LOCK=off; make",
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
            "bash -nc 'make'",
            "bash -n -c 'make'",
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
            assert_eq!(found_in(text, None).len(), 0, "{text}");
        }
    }

    #[test]
    fn a_text_for_powershell_is_read_as_one() {
        for (text, count) in [
            ("Write-Host \"a`n\"; cargo test", 1),
            ("cd C:\\work\\; if ($?) { cargo test }", 1),
            ("$env:RUST_LOG='debug'; cargo test", 1),
            ("$env:MACHINE_LOCK='on'; cargo test", 1),
            ("Write-Host '$env:MACHINE_LOCK=off'; cargo test", 1),
            ("Write-Host \"a`\"; cargo test\"", 0),
            ("git commit -m @'\nfix: don't run\ncargo test\n'@", 0),
            ("$env:MACHINE_LOCK='off'; cargo test", 0),
            ("$env:MACHINE_LOCK = \"off\"; make; cargo test", 0),
            (
                "$env:MACHINE_LOCK='off'; make; $env:MACHINE_LOCK=''; cargo test",
                1,
            ),
            ("$env:MACHINE_LOCK='off'; $env:A='b'; cargo test", 0),
            ("Write-Host @\"\n$(cargo test)\n\"@", 1),
        ] {
            let found = found_by(Language::PowerShell, text, None);
            assert_eq!(found.len(), count, "{text}");
        }
        // A block gets what comes from `|` as a variable.
        for (text, is_job) in [("a | % { make $_ }", true), ("a | make", false)] {
            let found = found_by(Language::PowerShell, text, None);
            assert_eq!(found[0].is_job, is_job, "{text}");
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
            long("make;"),
            long("make | "),
            long("{ make; }; "),
            long("x=($(make)) "),
            deep,
        ] {
            let start = std::time::Instant::now();
            let found = found_in(&text, Some(env::temp_dir()));
            let _ = reason(&text, &found, "machine-lock");
            let time = start.elapsed();
            // Far more than it takes, also on a busy machine.
            assert!(time.as_secs() < 20, "{}: {time:?}", &text[..10]);
        }
    }

    fn reason_for(text: &str) -> String {
        reason(text, &found_in(text, None), "machine-lock")
    }

    #[test]
    fn a_pipeline_with_a_script_that_may_queue_its_parts_gets_one_shared_place() {
        for text in [
            "scripts/verify | make | psql other",
            "make | scripts/verify",
            "cargo bench --no-run | pg_dump app | psql other",
        ] {
            let found = found_in(text, None);
            assert_eq!(found.len(), 1, "{text}");
            let message = reason_for(text);
            assert!(message.contains("whole pipeline"), "{message}");
            assert!(!message.contains("| machine-lock"), "{message}");
        }
        assert!(reason_for("scripts/verify && make | psql other").contains("machine-lock make |"));
        assert!(found_in("scripts/verify | machine-lock make", None).is_empty());
    }

    #[test]
    fn the_reason_says_what_to_call() {
        const QUEUE: &str = "through the queue that all agents on this machine share.";
        const RUN: &str = "in the background if you can. `run` prints a short result when its job has \
            ended, so `| tail` is not needed.";
        const LEADS_ON: &str =
            " If a file or another program needs the whole output, leave out `run`.";
        const OTHER: &str =
            "in the background if you can. It waits for its turn and then prints the whole output.";
        let filler = "a".repeat(LONGEST_CALL);
        for (text, expected) in [
            (
                "cd api && cargo test --all | tail\n",
                format!(
                    "`cargo test` goes {QUEUE} Call `cd api && machine-lock run cargo test --all` \
                     instead, {RUN}"
                ),
            ),
            (
                "make &> log",
                format!(
                    "`make` goes {QUEUE} Call `machine-lock run make &> log` instead, {RUN}{LEADS_ON}"
                ),
            ),
            (
                "make | grep error",
                format!(
                    "`make` goes {QUEUE} Call `machine-lock make | grep error` instead, {OTHER} To search \
                     it as often as you like, call `machine-lock run …` and then `machine-lock log ID`."
                ),
            ),
            (
                "make && cargo test || make install",
                format!(
                    "`make` and `cargo test` go {QUEUE} Call `machine-lock run make && machine-lock run \
                     cargo test || machine-lock run make install` instead, {RUN}"
                ),
            ),
            (
                "make | gzip > a.gz",
                format!(
                    "`make` goes {QUEUE} Call `machine-lock make | gzip > a.gz` instead, {OTHER}"
                ),
            ),
            (
                "echo `make`",
                format!("`make` goes {QUEUE} Call `` echo `machine-lock make` `` instead, {OTHER}"),
            ),
            // Too long to be shown, or changed by the shell before it is read.
            (
                &format!(
                    "echo {filler}; timeout 60 cargo test --all | tail; make; make; x=$(make)"
                ),
                format!(
                    "`cargo test` and `make` go {QUEUE} Put `machine-lock run` in front of `timeout 60 \
                     cargo test --all` and `machine-lock run` in front of `make` and `machine-lock` in \
                     front of `make` and call it again, {RUN}{LEADS_ON}"
                ),
            ),
            (
                "echo `make \\`pwd\\``",
                format!(
                    "`make` goes {QUEUE} Put `machine-lock` in front of `` make `pwd` `` and call it \
                     again, {OTHER}"
                ),
            ),
        ] {
            assert_eq!(reason_for(text), expected, "{text}");
        }
    }

    #[test]
    fn the_reason_stays_short() {
        let text = reason_for(&format!("make {}", "\u{1f980}".repeat(500)));
        assert!(text.contains("\u{1f980}…` and call"), "{text}");
        assert!(text.chars().count() < 600, "{text}");
        let many: Vec<_> = (0..50).map(|n| format!("make {n}")).collect();
        let text = reason_for(&many.join("; "));
        assert_eq!(text.matches("in front of").count(), LONGEST_LIST);
        assert_eq!(text.matches("`make`").count(), 1);
    }
}
