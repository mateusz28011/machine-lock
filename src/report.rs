//! What `status`, `settings` and `explain` print.

use std::time::Duration;

use serde_json::{Value, json};

use crate::duration::{show, show_limit};
use crate::ledger::now;
use crate::pool::{Pool, Snapshot};
use crate::record::Record;
use crate::request::Request;
use crate::schedule::{self, Waiting};
use crate::system;

/// How much of a command line, and of a folder, is worth a place on the screen.
const LONGEST_COMMAND: usize = 120;
const LONGEST_PATH: usize = 400;

/// Records are printed on one line, and other users may have written them.
fn one_line(text: &str, longest: usize) -> String {
    let printable = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut line: String = printable.take(longest + 1).collect();
    if line.chars().count() > longest {
        line = line.chars().take(longest - 3).collect::<String>() + "...";
    }
    line
}

/// `1 ahead · needs slots=1, 0 of 2 free · in the way: 11, 12`
pub fn why(waiting: &Waiting) -> String {
    let mut text = format!("{} ahead · {}", waiting.ahead, waiting.blocked_on);
    let ids = &waiting.blocked_by;
    if !ids.is_empty() {
        let shown: Vec<_> = ids.iter().take(5).map(u64::to_string).collect();
        text += &format!(" · in the way: {}", shown.join(", "));
        if ids.len() > shown.len() {
            text += &format!(" and {} more", ids.len() - shown.len());
        }
    }
    text
}

fn since(time: u64) -> String {
    show(Duration::from_millis(now().saturating_sub(time)))
}

/// The number, the need, the time and the rest of a command's line. The first three are aligned.
type Line = [String; 4];

fn line(record: &Record, since_when: u64) -> Line {
    let command = one_line(&record.words.join(" "), LONGEST_COMMAND);
    let folder = one_line(&record.folder, LONGEST_PATH);
    let mut rest = format!("{command}  ({folder}, pid {}", record.pid);
    if record.priority != 0 {
        rest += &format!(", priority {}", record.priority);
    }
    if let Some(label) = &record.label {
        rest += &format!(", {}", one_line(label, LONGEST_COMMAND));
    }
    let need = one_line(&record.need.to_string(), LONGEST_COMMAND);
    [record.id.to_string(), need, since(since_when), rest + ")"]
}

pub fn status(pool: &Pool, snapshot: &Snapshot) -> String {
    let in_use = schedule::in_use(&snapshot.running, &pool.settings.policy);
    let in_use: Vec<_> = in_use
        .iter()
        .map(|(name, (used, capacity))| format!("{name} {used} of {capacity}"))
        .collect();
    let mut text = format!(
        "pool: {}\nin use: {}\n",
        pool.directory().display(),
        in_use.join(" · ")
    );
    if let Some(problem) = &snapshot.problem {
        text += &format!("problem: {problem}\n");
    }

    let running = snapshot.running.iter().map(|record| {
        let since = record.granted_at.unwrap_or(record.queued_at);
        let is_orphan = !system::is_alive(record.pid as i32);
        let note = is_orphan.then(|| {
            "its machine-lock is gone, and what it started still runs and keeps the place"
                .to_owned()
        });
        (line(record, since), note)
    });
    let waiting = snapshot.waiting.iter().map(|(record, waiting)| {
        let line = line(record, record.queued_at);
        (line, Some(why(waiting)))
    });
    let (running, waiting): (Vec<_>, Vec<_>) = (running.collect(), waiting.collect());
    let width = |column: usize| {
        let lines = running.iter().chain(&waiting);
        let widths = lines.map(|(line, _)| line[column].chars().count());
        widths.max().unwrap_or(0)
    };
    let widths = [width(0), width(1), width(2)];
    for (lines, some, none) in [
        (&running, "running:", "nothing runs"),
        (&waiting, "waiting, first to last:", "nothing waits"),
    ] {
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

pub fn status_json(pool: &Pool, snapshot: &Snapshot) -> Value {
    let in_use = schedule::in_use(&snapshot.running, &pool.settings.policy);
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
            value["blocked_by"] = json!(waiting.blocked_by);
            value
        })
        .collect();
    json!({
        "pool": pool.directory().to_string_lossy(),
        "resources": resources,
        "running": snapshot.running,
        "waiting": waiting,
        "problem": snapshot.problem,
    })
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
pub fn explain(pool: &Pool, request: &Request, now: &str) -> String {
    let [need, priority, timeout] = &request.sources;
    format!(
        "asks for    {}  ({need})\n\
         priority    {}  ({priority})\n\
         timeout     {}  ({timeout})\n\
         build jobs  {}\n\
         now         {now}",
        request.need,
        request.priority,
        show_limit(request.timeout),
        pool.settings.jobs(&request.need),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_in_the_way_stays_short() {
        let waiting = Waiting {
            ahead: 1,
            blocked_on: "needs the machine alone".to_owned(),
            blocked_by: (1..=7).collect(),
        };
        let expected = "1 ahead · needs the machine alone · in the way: 1, 2, 3, 4, 5 and 2 more";
        assert_eq!(why(&waiting), expected);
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
}
