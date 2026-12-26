//! What an agent reads: one short answer about a job, always in the same form. `now` is the present
//! time, in milliseconds since 1970 like the times of a record.

use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use serde::Serialize;

use super::excerpt;
use super::record::{Record, State};
use super::supervisor::SESSION_ENDED;
use super::system;
use super::usage::Usage;
use crate::conditions::Conditions;
use crate::duration::show;

/// An answer is never longer than this.
const LONGEST: usize = 4096;
/// A log with more bytes is better looked at from its end.
const LARGE_LOG: u64 = 100_000;
/// Fewer earlier runs say nothing about the next one.
const ENOUGH_RUNS: usize = 3;

/// The exit status of `run` and `wait`.
pub fn status(record: &Record) -> i32 {
    match record.state() {
        State::Passed => 0,
        // Then it was not the command that failed.
        State::Failed if record.ran_ms.is_none() => 2,
        State::Failed => 1,
        State::Waiting | State::Running => 75,
        State::GaveUp => 124,
        State::Interrupted => 125,
        State::Cancelled => 130,
    }
}

fn precisely(milliseconds: u64) -> String {
    show(Duration::from_millis(milliseconds))
}

/// `46s`, `3m`, `1h 5m`
pub fn roughly(milliseconds: u64) -> String {
    let minutes = (milliseconds + 30_000) / 60_000;
    match milliseconds {
        0..60_000 => precisely(milliseconds),
        _ if minutes < 60 => format!("{minutes}m"),
        _ => format!("{}h {}m", minutes / 60, minutes % 60),
    }
}

/// How long the middle half of the earlier runs took.
pub fn earlier_runs(mut took: Vec<u64>) -> Option<String> {
    if took.len() < ENOUGH_RUNS {
        return None;
    }
    took.sort_unstable();
    let quarter = took.len() / 4;
    let [least, most] = [took[quarter], took[took.len() - 1 - quarter]].map(roughly);
    Some(if least == most {
        format!("earlier runs took {least}")
    } else {
        format!("earlier runs took {least}-{most}")
    })
}

/// How long it has waited, or did.
pub fn waited(record: &Record, now: u64) -> u64 {
    let until = record.request.granted_at.or(record.ended_at).unwrap_or(now);
    let waited = until.saturating_sub(record.request.queued_at);
    record.waited_ms.unwrap_or(waited)
}

/// How long it has run, or did. Nothing before it runs, and nothing when nobody saw its end.
pub fn ran(record: &Record, now: u64) -> Option<u64> {
    let so_far = |started| (record.state() == State::Running).then(|| now.saturating_sub(started));
    record.ran_ms.or(record.request.granted_at.and_then(so_far))
}

/// `3m 18s (2m 5s of it in the queue)`, for a job with parts that waited.
pub fn ran_text(record: &Record, now: u64, show: impl Fn(u64) -> String) -> Option<String> {
    let ran = show(ran(record, now)?);
    Some(match record.parts_waited_ms {
        Some(waited) => format!("{ran} ({} of it in the queue)", show(waited)),
        None => ran,
    })
}

/// `job 12 waiting`, for a job that is not over, and why it waits.
pub fn begins(id: u64, why: Option<&str>) -> String {
    match why {
        Some("") => format!("job {id} waiting"),
        Some(why) => format!("job {id} waiting · {why}"),
        None => format!("job {id} running"),
    }
}

fn failure(record: &Record) -> String {
    match (record.exit_code, record.signal, &record.request.reason) {
        (Some(code), _, _) => format!("exit {code}"),
        (None, Some(signal), _) => match system::signal_name(signal) {
            Some(name) => format!("killed by {name}"),
            None => format!("killed by signal {signal}"),
        },
        (None, None, reason) => reason.clone().unwrap_or_default(),
    }
}

/// How it ended, in a few words.
pub fn result(record: &Record) -> String {
    match record.state() {
        State::Waiting => "waiting".to_owned(),
        State::Running => "running".to_owned(),
        State::Passed => "passed".to_owned(),
        // The reason is longer, and the answer has it.
        State::Failed if status(record) == 2 => "failed".to_owned(),
        State::Failed => format!("failed · {}", failure(record)),
        State::Cancelled => "cancelled".to_owned(),
        State::Interrupted => "interrupted".to_owned(),
        State::GaveUp => "gave up".to_owned(),
    }
}

/// The first line of the answer. `note` is what else is known of a job that is not over: why it waits,
/// or how long it may take.
pub fn headline(record: &Record, note: Option<&str>, now: u64) -> String {
    let id = record.id();
    let waited = precisely(waited(record, now));
    let ran = ran(record, now);
    let ran_text = ran_text(record, now, precisely).unwrap_or_else(|| precisely(0));
    let reason = record.request.reason.as_deref();
    let left = match record.is_left {
        true => " · some of its processes did not end",
        false => "",
    };
    match record.state() {
        State::Waiting => {
            let begins = begins(id, note.or(Some("")));
            format!("{begins} · waiting {waited}")
        }
        State::Running => match note {
            Some(note) => format!("job {id} running · {ran_text} · {note}"),
            None => format!("job {id} running · {ran_text}"),
        },
        State::Passed => format!("job {id} passed · waited {waited} · ran {ran_text}"),
        State::Failed => {
            let failure = failure(record);
            format!("job {id} failed · {failure} · waited {waited} · ran {ran_text}{left}")
        }
        State::Cancelled => {
            let reason = reason.unwrap_or("by somebody");
            let after = record.waited_ms.unwrap_or_default() + ran.unwrap_or_default();
            let after = precisely(after);
            format!("job {id} cancelled · {reason} · after {after}{left}")
        }
        State::Interrupted => {
            let reason = reason.unwrap_or("nobody knows its result");
            format!(
                "job {id} interrupted · {reason}{left} · look at machine-lock status before you start \
                 it again"
            )
        }
        State::GaveUp => {
            let why = reason.map(|why| format!(" · {why}")).unwrap_or_default();
            format!("job {id} gave up · waited {waited} in the queue{why}")
        }
    }
}

/// `120 KB`, `38 MB`
fn size(bytes: u64) -> String {
    match (bytes + 500) / 1000 {
        kilobytes @ 0..1000 => format!("{kilobytes} KB"),
        kilobytes => format!("{} MB", (kilobytes + 500) / 1000),
    }
}

/// How to see the log.
fn source(id: u64, bytes: u64) -> String {
    let whole = format!("Log: machine-lock log {id}");
    match bytes {
        0..=LARGE_LOG => whole,
        _ => format!("{whole} --tail 200 (whole: {})", size(bytes)),
    }
}

/// The whole answer. `log` is there unless it was removed. For `note` see `headline`, and `advice` is
/// about a job that passed.
pub fn answer(
    record: &Record,
    mut log: Option<impl Read + Seek>,
    lines: usize,
    note: Option<&str>,
    advice: Option<String>,
    now: u64,
) -> String {
    let id = record.id();
    let headline = excerpt::cut(&headline(record, note, now), LONGEST / 2);
    let mut answer = vec![headline];
    match record.state() {
        State::Waiting | State::Running => {
            answer.push(format!("Continue: machine-lock wait {id}"));
        }
        State::Passed | State::Failed => {
            let source = match &mut log {
                Some(log) => source(id, log.seek(SeekFrom::End(0)).unwrap_or(0)),
                None => "Log: removed to make room (answer.keep_mb)".to_owned(),
            };
            let failed = record.state() == State::Failed;
            let conditions = record.conditions.filter(|_| failed);
            let conditions = conditions.map(|worst| worst.to_string());
            let conditions = conditions.filter(|text| !text.is_empty());
            let conditions = conditions.map(|text| format!("While it ran: {text}"));
            let taken = source.len() + conditions.as_ref().map_or(0, |text| text.len() + 1);
            let left = LONGEST - answer[0].len() - taken - 3;
            if let Some(log) = log {
                if failed {
                    answer.extend(excerpt::of_failure(log, lines, left).unwrap_or_default());
                } else {
                    answer.extend(excerpt::last_line(log));
                }
            }
            answer.extend(conditions);
            answer.extend(advice);
            answer.push(source);
        }
        State::Cancelled if record.request.reason.as_deref() == Some(SESSION_ENDED) => {
            let how =
                "To let a job go on without its session: machine-lock run --outlive-session …";
            answer.push(how.to_owned());
        }
        _ => {}
    }
    answer.join("\n")
}

/// The fields of `--json`, which do not change their names or meanings.
#[derive(Serialize)]
pub struct Fields<'a> {
    id: u64,
    state: State,
    exit_code: Option<i32>,
    signal: Option<i32>,
    waited_ms: u64,
    ran_ms: Option<u64>,
    /// How much of `ran_ms` its parts waited in the queue.
    parts_waited_ms: u64,
    /// Nothing once it was removed.
    log: Option<String>,
    reason: Option<&'a str>,
    /// The highest load and the least free disk while it ran.
    conditions: Option<Conditions>,
    usage: Option<Usage>,
}

/// The answer of `run` and `wait`.
#[derive(Serialize)]
pub struct WithAdvice<'a> {
    #[serde(flatten)]
    pub fields: Fields<'a>,
    pub advice: Option<String>,
}

pub fn fields(record: &Record, log: Option<String>, now: u64) -> Fields<'_> {
    Fields {
        id: record.id(),
        state: record.state(),
        exit_code: record.exit_code,
        signal: record.signal,
        waited_ms: waited(record, now),
        ran_ms: ran(record, now),
        parts_waited_ms: record.parts_waited_ms.unwrap_or(0),
        log,
        reason: record.request.reason.as_deref(),
        conditions: record.conditions,
        usage: record.usage,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::job::record::tests::record;

    /// 46 s after the job was submitted.
    const NOW: u64 = 1_046_000;

    fn over(state: State) -> Record {
        Record {
            waited_ms: Some(42_000),
            ran_ms: Some(198_000),
            ..record(12, state)
        }
    }

    fn because(reason: &str, mut record: Record) -> Record {
        record.request.reason = Some(reason.to_owned());
        record
    }

    fn text(record: &Record, log: &str) -> String {
        answer(
            record,
            Some(Cursor::new(log.as_bytes())),
            20,
            None,
            None,
            NOW,
        )
    }

    #[test]
    fn every_state_has_its_answer() {
        let mut running = record(12, State::Running);
        running.request.granted_at = Some(NOW - 98_000);
        let failed = |exit_code, signal| Record {
            exit_code,
            signal,
            ..over(State::Failed)
        };
        let never_ran = Record {
            ran_ms: None,
            ..over(State::Failed)
        };
        let is_left = |record: Record| Record {
            is_left: true,
            ..record
        };
        let cancelled = Record {
            waited_ms: Some(2_000),
            ran_ms: Some(70_000),
            ..over(State::Cancelled)
        };
        let gave_up = Record {
            waited_ms: Some(600_000),
            ..record(12, State::GaveUp)
        };
        let log = "error[E0308]: mismatched types\n\n218 passed\n\n";
        let cases = [
            (
                record(12, State::Waiting),
                75,
                "job 12 waiting · waiting 46s\nContinue: machine-lock wait 12",
            ),
            (
                running,
                75,
                "job 12 running · 1m 38s\nContinue: machine-lock wait 12",
            ),
            (
                over(State::Passed),
                0,
                "job 12 passed · waited 42s · ran 3m 18s\n218 passed\nLog: machine-lock log 12",
            ),
            (
                failed(Some(101), None),
                1,
                "job 12 failed · exit 101 · waited 42s · ran 3m 18s\n\
                 error[E0308]: mismatched types\n218 passed\nLog: machine-lock log 12",
            ),
            (
                because("the lock is gone", never_ran),
                2,
                "job 12 failed · the lock is gone · waited 42s · ran 0s\n\
                 error[E0308]: mismatched types\n218 passed\nLog: machine-lock log 12",
            ),
            (
                because("stopped after 3m (--run-limit)", failed(None, None)),
                1,
                "job 12 failed · stopped after 3m (--run-limit) · waited 42s · ran 3m 18s\n\
                 error[E0308]: mismatched types\n218 passed\nLog: machine-lock log 12",
            ),
            (
                because("by `machine-lock cancel`", cancelled.clone()),
                130,
                "job 12 cancelled · by `machine-lock cancel` · after 1m 12s",
            ),
            (
                because(SESSION_ENDED, cancelled.clone()),
                130,
                "job 12 cancelled · because its session ended · after 1m 12s\n\
                 To let a job go on without its session: machine-lock run --outlive-session …",
            ),
            (
                because("by Ctrl-C", is_left(cancelled)),
                130,
                "job 12 cancelled · by Ctrl-C · after 1m 12s · some of its processes did not end",
            ),
            (
                over(State::Interrupted),
                125,
                "job 12 interrupted · nobody knows its result · look at machine-lock status before \
                 you start it again",
            ),
            (
                because("a reason", is_left(over(State::Interrupted))),
                125,
                "job 12 interrupted · a reason · some of its processes did not end · look at \
                 machine-lock status before you start it again",
            ),
            (
                because("2 ahead", gave_up),
                124,
                "job 12 gave up · waited 10m 0s in the queue · 2 ahead",
            ),
        ];
        for (record, expected_status, expected) in cases {
            assert_eq!(text(&record, log), expected);
            assert_eq!(status(&record), expected_status, "{expected}");
        }
    }

    #[test]
    fn a_job_that_is_not_over_says_what_else_is_known() {
        for (state, expected) in [
            (State::Waiting, "job 12 waiting · a note · waiting 46s"),
            (State::Running, "job 12 running · 0s · a note"),
            (State::Passed, "job 12 passed · waited 46s · ran 0s"),
        ] {
            assert_eq!(headline(&record(12, state), Some("a note"), NOW), expected);
        }
    }

    #[test]
    fn a_job_without_output_or_without_its_log_still_has_an_answer() {
        let passed = over(State::Passed);
        let headline = "job 12 passed · waited 42s · ran 3m 18s";
        let expected = format!("{headline}\nLog: machine-lock log 12");
        assert_eq!(text(&passed, "\n"), expected);
        let expected = format!("{headline}\nLog: removed to make room (answer.keep_mb)");
        let none = None::<Cursor<&[u8]>>;
        assert_eq!(answer(&passed, none, 20, None, None, NOW), expected);
    }

    #[test]
    fn no_answer_is_longer_than_4_kb() {
        let mut failed = over(State::Failed);
        failed.request.reason = Some("ż".repeat(5000));
        let log = format!("error: {}\n", "ż".repeat(5000)).repeat(100);
        for lines in [1, 20, 10_000] {
            let log = Some(Cursor::new(&log));
            assert!(answer(&failed, log, lines, None, None, NOW).len() <= 4096);
            failed.exit_code = Some(1);
        }
        let end = "\nLog: machine-lock log 12 --tail 200 (whole: 1 MB)";
        assert!(text(&failed, &log).ends_with(end));
    }

    #[test]
    fn a_large_log_is_shown_with_its_size() {
        let cases = [
            (100_000, "12"),
            (100_001, "12 --tail 200 (whole: 100 KB)"),
            (999_499, "12 --tail 200 (whole: 999 KB)"),
            (999_500, "12 --tail 200 (whole: 1 MB)"),
            (38_200_000, "12 --tail 200 (whole: 38 MB)"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(
                source(12, bytes),
                format!("Log: machine-lock log {expected}")
            );
        }
    }

    #[test]
    fn times_are_short() {
        let cases = [
            (0, "0s", "0s"),
            (999, "0s", "0s"),
            (59_999, "59s", "59s"),
            (60_000, "1m 0s", "1m"),
            (198_000, "3m 18s", "3m"),
            (3_599_000, "59m 59s", "1h 0m"),
            (3_900_000, "1h 5m", "1h 5m"),
        ];
        for (time, precise, rough) in cases {
            assert_eq!(precisely(time), precise);
            assert_eq!(roughly(time), rough);
        }
    }

    #[test]
    fn earlier_runs_are_told_from_three_on_without_the_odd_ones() {
        let minutes = |list: &[u64]| earlier_runs(list.iter().map(|m| m * 60_000).collect());
        assert_eq!(minutes(&[3, 5]), None);
        assert_eq!(minutes(&[5, 3, 4]).unwrap(), "earlier runs took 3m-5m");
        assert_eq!(minutes(&[90, 3, 4, 1]).unwrap(), "earlier runs took 3m-4m");
        assert_eq!(minutes(&[3, 3, 3]).unwrap(), "earlier runs took 3m");
    }
}
