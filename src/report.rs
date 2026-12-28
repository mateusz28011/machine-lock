//! What `status`, `settings` and `explain` print.

mod warnings;

pub(crate) use warnings::blocked_waiter_warning;

use std::time::Duration;

use serde_json::{Value, json};

use crate::conditions::Conditions;
use crate::duration::{show, show_limit};
use crate::job::answer;
use crate::job::record::{self as job, Jobs};
use crate::ledger::now;
use crate::pool::{Pool, Snapshot};
use crate::record::Record;
use crate::request::Request;
use crate::schedule::{self, Waiting};
use crate::system;

/// How much of a command line, of one of its words, and of a folder is worth a place on the screen.
const LONGEST_COMMAND: usize = 200;
const LONGEST_WORD: usize = 100;
const LONGEST_PATH: usize = 400;
/// What has run or been silent for less than this, in milliseconds, is nothing to speak of.
const LONG: u64 = 60_000;

/// Records are printed on one line, and other users may have written them.
pub fn one_line(text: &str, longest: usize) -> String {
    let printable = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut line: String = printable.take(longest + 1).collect();
    if line.chars().count() > longest {
        line = line.chars().take(longest - 3).collect::<String>() + "...";
    }
    line
}

/// `silent for 25m`, for a job of this user that prints nothing. It may hang.
fn silence(jobs: &Jobs, id: u64, since: u64) -> Option<String> {
    let silent = jobs.silent_for(id, since).filter(|time| *time >= LONG)?;
    Some(format!("silent for {}", answer::roughly(silent)))
}

/// `1 ahead · needs slots=1, 0 of 2 free · in the way: 11 (40m, silent for 25m), 12`
pub fn why(waiting: &Waiting, jobs: &Jobs) -> String {
    let mut text = format!("{} ahead · {}", waiting.ahead, waiting.blocked_on);
    let blockers = &waiting.blocked_by;
    let shown = blockers.iter().take(5).map(|blocker| {
        let id = blocker.id;
        let has_run = |since: &u64| now().saturating_sub(*since);
        let Some(since) = blocker.since.filter(|since| has_run(since) >= LONG) else {
            return id.to_string();
        };
        let ran = answer::roughly(has_run(&since));
        match silence(jobs, id, since) {
            Some(silent) => format!("{id} ({ran}, {silent})"),
            None => format!("{id} ({ran})"),
        }
    });
    let shown: Vec<_> = shown.collect();
    if !shown.is_empty() {
        text += &format!(" · in the way: {}", shown.join(", "));
    }
    if blockers.len() > shown.len() {
        text += &format!(" and {} more", blockers.len() - shown.len());
    }
    text
}

fn since(time: u64) -> String {
    show(Duration::from_millis(now().saturating_sub(time)))
}

/// The first line that says something of a word that may be a whole script.
fn shortened(word: &str) -> String {
    let mut lines = word.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let mark = lines.next().map_or("", |_| "...");
    one_line(&format!("{first}{mark}"), LONGEST_WORD)
}

/// Whose command it is.
fn who(record: &Record) -> String {
    let owner = record
        .owner
        .as_ref()
        .map(|owner| shortened(&owner.describe()));
    match (record.job, owner) {
        (true, Some(owner)) => format!("job of {owner}"),
        (true, None) => "job".to_owned(),
        (false, Some(owner)) => owner,
        (false, None) => format!("pid {}", record.pid),
    }
}

/// The number, what it has or how it ended, the time and the rest of a command's line. The first
/// three are aligned.
type Line = [String; 4];

/// `review: codex exec "Read the diff..."`, for a command with the label `review`.
pub fn command_line(label: Option<&str>, words: &[String]) -> String {
    let label = label.map(|label| shortened(label) + ": ");
    let words: Vec<_> = words.iter().map(|word| shortened(word)).collect();
    label.unwrap_or_default() + &one_line(&words.join(" "), LONGEST_COMMAND)
}

pub fn folder(path: &str) -> String {
    one_line(path, LONGEST_PATH)
}

/// `more` is what else there is to say about it.
fn line(record: &Record, what: &str, time: String, more: Option<String>) -> Line {
    let (command, folder) = (
        command_line(record.label.as_deref(), &record.words),
        folder(&record.folder),
    );
    let mut rest = format!("{command}  ({folder}, {}", who(record));
    if !record.lock_paths.is_empty() {
        rest += &format!(
            ", lock paths {}",
            one_line(&record.lock_paths.join(", "), LONGEST_COMMAND)
        );
    }
    if record.priority != 0 {
        rest += &format!(", priority {}", record.priority);
    }
    if let Some(more) = more {
        rest += &format!(", {more}");
    }
    let what = one_line(what, LONGEST_COMMAND);
    [record.id.to_string(), what, time, rest + ")"]
}

/// A command that waits or runs, and the time since it does.
fn live_line(record: &Record, since_when: u64, more: Option<String>) -> Line {
    let need = record.need.to_string();
    let what = record.without_place.as_deref().unwrap_or(&need);
    line(record, what, since(since_when), more)
}

fn ended_line(record: &job::Record) -> Line {
    let mut times = format!("waited {}", answer::roughly(answer::waited(record, now())));
    if let Some(ran) = answer::ran_text(record, now(), answer::roughly) {
        times += &format!(" · ran {ran}");
    }
    let ended_at = record.ended_at;
    let ago = ended_at.map(|time| answer::roughly(now().saturating_sub(time)) + " ago");
    line(&record.request, &answer::result(record), times, ago)
}

/// `recent` are the jobs that ended last, if somebody wants to see them.
pub fn status(
    pool: &Pool,
    snapshot: &Snapshot,
    recent: Option<&[job::Record]>,
    jobs: &Jobs,
    machine: &Conditions,
) -> String {
    let in_use = schedule::in_use(&snapshot.running, &pool.settings.policy);
    let warnings = warnings::for_snapshot(snapshot, &pool.settings, &in_use, jobs);
    let in_use: Vec<_> = in_use
        .iter()
        .map(|(name, (used, capacity))| format!("{name} {used} of {capacity}"))
        .collect();
    let mut text = format!(
        "pool: {}\nin use: {}\nmachine: {machine}\n",
        pool.directory().display(),
        in_use.join(" · ")
    );
    if let Some(problem) = &snapshot.problem {
        text += &format!("problem: {problem}\n");
    }

    for warning in warnings {
        text += &format!("warning: {}\n", warning.message());
    }

    let running = snapshot.running.iter().map(|record| {
        let since = record.granted_at.unwrap_or(record.queued_at);
        let is_orphan = !system::is_alive(record.pid as i32);
        let outer = record.inside.as_ref().map(|outer| outer.id);
        let left = outer.filter(|outer| snapshot.running.iter().all(|other| other.id != *outer));
        let what_it_keeps = match (left, &record.without_place) {
            (Some(outer), _) => format!(" and keeps the place of {outer}, which has ended"),
            (None, Some(_)) => String::new(),
            (None, None) => " and keeps the place".to_owned(),
        };
        let note = is_orphan.then(|| {
            let how_to_stop = match record.job {
                true => format!("; to stop it: machine-lock cancel {}", record.id),
                false => String::new(),
            };
            format!(
                "its machine-lock is gone, and what it started still runs{what_it_keeps}{how_to_stop}"
            )
        });
        let note = note.or(left.map(|_| format!("it still runs{what_it_keeps}")));
        let silent = silence(jobs, record.id, since).filter(|_| record.job);
        (live_line(record, since, silent), note)
    });
    let waiting = snapshot.waiting.iter().map(|(record, waiting)| {
        let line = live_line(record, record.queued_at, None);
        (line, Some(why(waiting, jobs)))
    });
    let (running, waiting): (Vec<_>, Vec<_>) = (running.collect(), waiting.collect());
    let ended = recent.unwrap_or_default().iter();
    let ended: Vec<_> = ended.map(|record| (ended_line(record), None)).collect();
    let width = |column: usize| {
        let lines = running.iter().chain(&waiting).chain(&ended);
        let widths = lines.map(|(line, _)| line[column].chars().count());
        widths.max().unwrap_or(0)
    };
    let widths = [width(0), width(1), width(2)];
    let mut lists = vec![
        (&running, "running:", "nothing runs"),
        (&waiting, "waiting, first to last:", "nothing waits"),
    ];
    if recent.is_some() {
        lists.push((&ended, "ended, last first:", "no job has ended"));
    }
    for (lines, some, none) in lists {
        text += if lines.is_empty() { none } else { some };
        text += "\n";
        for ([id, need, time, rest], note) in lines {
            let [a, b, c] = widths;
            text += &format!("  {id:>a$}  {need:<b$}  {time:>c$}  {rest}\n");
            if let Some(note) = note {
                text += &format!("  {:a$}  {note}\n", "");
            }
        }
    }
    text.trim_end().to_owned()
}

/// A job that ended, with the fields that it had while it was live and those of its answer.
fn ended_json(record: &job::Record, jobs: &Jobs) -> Value {
    let mut value = json!(record.request);
    let answer = json!(answer::fields(record, jobs.kept_log(record.id()), now()));
    for (name, field) in answer.as_object().into_iter().flatten() {
        value[name] = field.clone();
    }
    value["ended_at"] = json!(record.ended_at);
    value
}

pub fn status_json(
    pool: &Pool,
    snapshot: &Snapshot,
    recent: Option<&[job::Record]>,
    jobs: &Jobs,
    machine: &Conditions,
) -> Value {
    let in_use = schedule::in_use(&snapshot.running, &pool.settings.policy);
    let warnings = warnings::for_snapshot(snapshot, &pool.settings, &in_use, jobs);
    let resources: serde_json::Map<_, _> = in_use
        .into_iter()
        .map(|(name, (used, capacity))| {
            let value = json!({ "in_use": used, "capacity": capacity });
            (name.to_owned(), value)
        })
        .collect();
    let waiting: Vec<_> = snapshot
        .waiting
        .iter()
        .map(|(record, waiting)| {
            let mut value = json!(record);
            value["ahead"] = json!(waiting.ahead);
            value["blocked_on"] = json!(waiting.blocked_on);
            let ids = waiting.blocked_by.iter().map(|blocker| json!(blocker.id));
            value["blocked_by"] = ids.collect();
            value
        })
        .collect();
    let running = snapshot.running.iter().map(|record| {
        let mut value = json!(record);
        let since = record.granted_at.unwrap_or(record.queued_at);
        let silent = jobs.silent_for(record.id, since);
        value["silent_ms"] = json!(silent.filter(|_| record.job));
        value
    });
    let mut status = json!({
        "pool": pool.directory().to_string_lossy(),
        "resources": resources,
        "machine": machine,
        "running": running.collect::<Vec<_>>(),
        "waiting": waiting,
        "problem": snapshot.problem,
        "warnings": warnings,
    });
    if let Some(recent) = recent {
        let ended = recent.iter().map(|record| ended_json(record, jobs));
        status["ended"] = ended.collect();
    }
    status
}

pub fn settings(pool: &Pool) -> String {
    let mut text = format!("{}\n", pool.settings_file().display());
    let rows = pool.settings.rows();
    let bare = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let items = items.iter().filter_map(Value::as_str);
            items.collect::<Vec<_>>().join(",")
        }
        _ => value.to_string(),
    };
    let width = rows.iter().map(|row| row.name.len()).max().unwrap_or(0);
    for row in rows {
        let (name, value) = (row.name, bare(&row.value));
        text += &format!("{name:<width$}  {value}  ({})\n", row.source);
    }
    for name in &pool.settings.unknown {
        text += &format!("{name:<width$}  is ignored: this version does not know it\n");
    }
    text.trim_end().to_owned()
}

pub fn settings_json(pool: &Pool) -> Value {
    let rows: Vec<_> = pool
        .settings
        .rows()
        .into_iter()
        .map(|row| json!({ "name": row.name, "value": row.value, "source": row.source }))
        .collect();
    json!({
        "file": pool.settings_file().to_string_lossy(),
        "settings": rows,
        "ignored": pool.settings.unknown,
    })
}

/// What a command would get, and why. `now` says what would happen to it.
/// `is_inside` if the command would run in the place of another one.
pub fn explain(pool: &Pool, request: &Request, is_inside: bool, now: &str) -> String {
    let need = request.need.source();
    let priority = request.priority.source();
    let timeout = request.timeout.source();
    let jobs = match request.need.value.is_nothing() && !is_inside {
        true => "not set, so that what it starts gets its own".to_owned(),
        false => pool.settings.jobs(&request.need.value).to_string(),
    };
    let paths = match request.lock_paths.is_empty() {
        true => String::new(),
        false => format!("\nlock paths  {}", request.lock_paths.join(", ")),
    };
    let estimate = request
        .estimated_run_ms
        .map(|ms| format!("\nestimate    {ms} ms maximum from matching runs"))
        .unwrap_or_default();
    let note = request.note.as_ref();
    let note = note.map(|note| format!("\nnote        {note}"));
    format!(
        "asks for    {}  ({need}){paths}\n\
         priority    {}  ({priority})\n\
         timeout     {}  ({timeout})\n\
         build jobs  {jobs}{estimate}\n\
         now         {now}{}",
        request.need.value,
        request.priority.value,
        show_limit(request.timeout.value),
        note.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::Blocker;

    #[test]
    fn what_is_in_the_way_stays_short() {
        let waiting = Waiting {
            ahead: 1,
            blocked_on: "needs the machine alone".to_owned(),
            blocked_by: (1..=7)
                .map(|id| Blocker {
                    id,
                    since: (id < 4).then(|| now() - id * 40_000),
                })
                .collect(),
        };
        let jobs = Jobs::of_directory(std::path::Path::new("nowhere"));
        let expected = "1 ahead · needs the machine alone · in the way: 1, 2 (1m), 3 (2m), 4, 5 and 2 \
                        more";
        assert_eq!(why(&waiting, &jobs), expected);
    }

    #[test]
    fn a_line_is_one_line_and_not_too_long() {
        assert_eq!(one_line("a\nb\u{1b}[31mc", 20), "a b [31mc");
        assert_eq!(
            one_line("\u{1f980}\u{1f980}\u{1f980}\u{1f980}\u{1f980}", 4),
            "\u{1f980}..."
        );
        assert_eq!(one_line("1234", 4), "1234");
    }

    #[test]
    fn a_script_is_shown_by_its_first_line() {
        assert_eq!(shortened("\n  set -e\n  make\n"), "set -e...");
        assert_eq!(shortened("cargo"), "cargo");
        let long = shortened(&"x".repeat(5000));
        assert_eq!(long, "x".repeat(97) + "...");
    }
}
