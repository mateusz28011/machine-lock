//! Jobs and wrapped commands in one pool: beside each other, and one inside the other.

use std::fs;
use std::process::Command;

use serde_json::Value;

use super::support::Watcher;
use crate::support::{Job, Place, wait_until};

/// Has `outer` run these words, which are a call of the tool.
pub fn around(mut outer: Command, inner: &Command) -> Command {
    outer.arg(inner.get_program()).args(inner.get_args());
    outer
}

fn live(place: &Place) -> (usize, usize) {
    let json = place.ask(&["status", "--json"]);
    let json: Value = serde_json::from_str(&json).unwrap();
    let count = |list: &str| json[list].as_array().unwrap().len();
    (count("running"), count("waiting"))
}

#[test]
fn jobs_and_wrapped_commands_wait_for_each_other_in_one_queue() {
    let place = Place::with("resources.cores 8\nslots 9\nbackfill false");
    let first = place.hold(&["--use", "cores=5"], "first");
    let mut job = place.queue_job(&["--use", "cores=4"], "hold", "job");
    let why = "0 ahead · needs cores=4, 3 of 8 free · in the way: 1";
    assert!(job.text.contains(why), "{}", job.text);
    // It would fit, and has to wait behind the job.
    let (mut third, report) = place.queue_up(&["--use", "cores=3"], "go", "third");
    assert!(report.contains("1 ahead"), "{report}");
    let mut beside = place.start(&["--use", "gpu"], "go", "beside");
    beside.succeed();
    place.let_go("first", first);
    place.wait_for("job", "started");
    place.assert_order("first", "job");
    third.succeed();
    place.release("job");
    job.finish().expect(0, "passed");
    let told = place.told("job", "MACHINE_LOCK_JOBS");
    assert_eq!(told, "4", "the cores that it asked for");
}

#[test]
fn a_rule_of_the_project_holds_for_a_job() {
    let place = Place::for_jobs();
    let program = place.helper("go", "ruled").remove(0);
    let rule = format!(
        "[commands]\n'{}' = '--exclusive --label ruled'\n",
        program.display()
    );
    fs::write(place.root.join(".machine-lock.toml"), rule).unwrap();
    let mut first = place.hold_job(&["--use", "slots=1"], "first");
    let mut ruled = place.queue_job(&[], "go", "ruled");
    let why = "needs the machine alone · in the way: 1";
    assert!(ruled.text.contains(why), "{}", ruled.text);
    assert_eq!(place.job_record(2)["request"]["label"], "ruled");
    place.release("first");
    first.finish().expect(0, "passed");
    ruled.finish().expect(0, "passed");
}

#[test]
fn a_job_that_comes_too_late_for_its_caller_passes_nobody() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--use", "slots=1"], "first");
    let mut big = place.queue_job(&["--use", "slots=2"], "go", "big");
    let mut late = place.tool();
    late.args(["__supervise", "0", "null", "--use", "slots=1"]);
    late.args(place.helper("go", "late"));
    let output = late.output().unwrap();
    let word = String::from_utf8(output.stdout).unwrap();
    assert!(word.starts_with("refused the job could not"), "{word}");
    assert_eq!(place.record("big").unwrap()["passed"], 0);
    place.release("first");
    for job in [&mut first, &mut big] {
        job.finish().expect(0, "passed");
    }
    assert!(!place.has("late", "started"));
}

#[test]
fn a_waiting_job_goes_first_with_a_higher_priority() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let mut second = place.queue_job(&[], "hold", "second");
    let mut third = place.queue_job(&["--priority", "3"], "hold", "third");
    let mut fourth = place.queue_job(&[], "hold", "fourth");
    assert_eq!(place.ask(&["priority", "4", "5"]), "4 has priority 5\n");
    for name in ["second", "third", "fourth"] {
        place.release(name);
    }
    place.let_go("first", first);
    for job in [&mut second, &mut third, &mut fourth] {
        job.finish().expect(0, "passed");
    }
    place.assert_order("fourth", "third");
    place.assert_order("third", "second");
}

#[test]
fn a_change_of_the_slots_counts_for_jobs_that_wait_already() {
    let place = Place::with("slots 0\nresources.cores 8");
    let mut jobs: Vec<_> = (1..=3)
        .map(|number| place.queue_job(&["--use", "slots=1"], "hold", &format!("job{number}")))
        .collect();
    let mut greedy = place.queue_job(&["--use", "cores=8"], "go", "greedy");
    let mut late = place.queue_job(&["--use", "slots=1"], "go", "late");
    place.set("resources.cores", "4");
    let reason = "it can never start any more: it asks for cores=8, and there are only 4";
    greedy.finish().expect(2, reason);
    place.wait(4).expect(2, reason);
    place.set("slots", "3");
    for number in 1..=3 {
        place.wait_for(&format!("job{number}"), "started");
    }
    assert_eq!(live(&place), (3, 1));
    // Nobody is thrown out, and nobody new starts before there is room again.
    place.set("slots", "1");
    for number in 1..=3 {
        place.release(&format!("job{number}"));
    }
    for job in &mut jobs {
        job.finish().expect(0, "passed");
    }
    late.finish().expect(0, "passed");
    for number in 1..=3 {
        place.assert_order(&format!("job{number}"), "late");
    }
    assert!(!place.has("greedy", "started"));
}

#[test]
fn a_job_that_asks_for_more_than_there_is_is_refused_at_once() {
    let place = Place::with("resources.cores 8");
    let errors = place.refused(&["run", "--use", "cores=9", "program"], 2);
    let reason = "machine-lock: it asks for cores=9, and there are only 8\n";
    assert_eq!(errors, reason);
    assert!(place.jobs().is_empty() && place.records().is_empty());
}

#[test]
fn without_a_wish_to_wait_the_answer_says_what_is_in_the_way() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let errors = place.refused(&["run", "--try", "program"], 4);
    let why = "0 ahead · needs slots=1, 0 of 1 free · in the way: 1";
    assert_eq!(errors, format!("machine-lock: no room now · {why}\n"));
    assert!(place.jobs().is_empty());
    place.let_go("first", first);
}

#[test]
fn a_job_inside_a_wrapped_command_runs_in_its_place() {
    let place = Place::with("slots 1\nresources.cores 8");
    let mut outer = place.tool();
    outer
        .args(["--use", "slots=1,cores=4"])
        .args(place.helper("launch", "outer"));
    let inner = place.run(&["--use", "cores=4"], "hold", "inner");
    let mut outer = Job::new(around(outer, &inner));
    place.wait_for("inner", "started");
    let status = place.ask(&["status"]);
    let is_shown = |line: &str| line.starts_with("  2  inside 1 ") && line.contains(", job of ");
    assert!(status.lines().any(is_shown), "{status}");
    // It takes nothing from anybody.
    assert!(status.contains("cores 4 of 8"), "{status}");
    assert!(status.contains("slots 1 of 1"), "{status}");
    let inside = format!("1,2:{}", place.pool.display());
    assert_eq!(place.told("inner", "MACHINE_LOCK_INSIDE"), inside);
    assert_eq!(place.told("inner", "MACHINE_LOCK_JOBS"), "4");
    place.release("inner");
    outer.succeed();
    place.wait(2).expect(0, "passed");

    let mut outer = place.tool();
    outer.args(place.helper("launch", "outer"));
    let inner = place.run(&["--use", "gpu"], "go", "refused");
    let mut outer = Job::new(around(outer, &inner));
    outer.exit_with(2);
    let reason = "it runs inside command 3, which has only slots=1";
    assert!(outer.messages.contains(reason), "{}", outer.messages);
    assert!(!place.has("refused", "started"));
}

#[test]
fn a_job_does_not_outlive_the_command_around_it() {
    for need in ["slots=1", "none"] {
        let place = Place::for_jobs();
        let mut outer = place.tool();
        outer.args(["--use", need]);
        outer.args(place.helper("launch", "outer"));
        let options = ["--outlive-session", "--answer-in", "0s"];
        let inner = place.run(&options, "hold", "inner");
        // The inner call answers at once, and its job goes on.
        Job::new(around(outer, &inner)).exit_with(75);
        let reason = "cancelled · because command 1, around it, ended · after ";
        place.wait(2).expect(130, reason);
        assert!(!place.has("inner", "done"));
        place
            .start(&["--exclusive", "--try"], "go", "next")
            .succeed();
    }
}

/// On Windows an inner job is in the job object of the outer one, together with its supervisor. So it
/// can be killed before that has cancelled it.
pub fn assert_ended_with_the_outer_one(place: &Place, id: u64) {
    let status = place.wait(id).status;
    let is_killed = cfg!(windows) && status == Some(125);
    assert!(status == Some(130) || is_killed, "{status:?}");
}

#[test]
fn a_place_is_taken_until_also_the_last_job_inside_has_ended() {
    let place = Place::with("slots 2\njobs.stop_after 0.5s");
    let outer = place.run(&["--exclusive"], "launch", "outer");
    let inner = place.run(&["--outlive-session"], "stubborn", "inner");
    let mut outer = Watcher::new(around(outer, &inner));
    place.wait_for("inner", if cfg!(unix) { "ready" } else { "started" });
    let (mut next, _) = place.queue_up(&["--exclusive"], "go", "next");
    place.answer(&["cancel", "1"]).expect(0, "job 1 cancelled");
    outer.finish().expect(130, "cancelled");
    next.succeed();
    // The inner one was still there for a while and wrote down the time.
    let last_beat = place.last_beat("inner");
    assert!(last_beat < place.wait_for("next", "started").time);
    assert_ended_with_the_outer_one(&place, 2);
}

#[test]
fn a_wrapped_command_inside_a_job_runs_in_its_place() {
    let place = Place::with("slots 1");
    let mut inner = place.tool();
    inner.args(place.helper("go", "inner"));
    let outer = place.run(&[], "launch", "outer");
    let answer = Watcher::new(around(outer, &inner)).finish();
    answer.expect(0, "job 1 passed");
    let held = format!("1:{}", place.pool.display());
    assert_eq!(place.told("inner", "MACHINE_LOCK_INSIDE"), held);

    let mut inner = place.tool();
    inner.arg("--exclusive").args(place.helper("go", "refused"));
    let outer = place.run(&[], "launch", "outer");
    let answer = Watcher::new(around(outer, &inner)).finish();
    answer.expect(1, "job 2 failed · exit 2");
    let reason = "it runs inside command 2, which has only slots=1";
    assert!(answer.text.contains(reason), "{answer:?}");
    assert!(!place.has("refused", "started"));
}

#[test]
fn a_wrapped_command_is_no_job_and_is_left_alone() {
    let place = Place::for_jobs();
    let wrapped = place.hold(&[], "wrapped");
    let text = format!(
        "1 is no job: it was started without `run`, and process {} runs it",
        wrapped.child.id()
    );
    for words in [["cancel", "1"], ["wait", "1"]] {
        let answer = place.answer(&words);
        assert_eq!(answer.status, Some(3), "{answer:?}");
        assert!(answer.text.starts_with(&text), "{answer:?}");
    }
    let errors = place.refused(&["log", "1"], 3);
    assert!(errors.contains(&text), "{errors}");
    place.let_go("wrapped", wrapped);
}

#[test]
fn off_runs_a_job_without_a_place() {
    let place = Place::with("slots 1");
    let first = place.hold(&["--exclusive"], "first");
    let mut command = place.run(&[], "hold", "off");
    command.env("MACHINE_LOCK", "off");
    let mut off = Watcher::new(command);
    off.expect_line("job 2 running");
    place.wait_for("off", "started");
    let status = place.ask(&["status"]);
    assert!(status.contains("\n  2  MACHINE_LOCK=off  "), "{status}");
    let inside = format!("2:{}", place.pool.display());
    assert_eq!(place.told("off", "MACHINE_LOCK_INSIDE"), inside);
    assert_ne!(place.told("off", "MACHINE_LOCK_JOBS"), "");
    place.release("off");
    off.finish().expect(0, "passed");
    let mut command = place.tool();
    command.env("MACHINE_LOCK", "off");
    command.args(["explain", "run", "--exclusive", "program"]);
    let text = Watcher::new(command).finish().text;
    let now = "now         it would start at once, without a place (MACHINE_LOCK=off)";
    assert_eq!(text.lines().nth(4), Some(now));
    place.let_go("first", first);
}

#[test]
fn a_job_ends_with_the_process_that_the_caller_names() {
    let place = Place::for_jobs();
    let mut session = place.hold(&[], "session");
    let pid = session.child.id().to_string();
    let mut command = place.run(&[], "hold", "job");
    command.env("MACHINE_LOCK_REQUESTER", &pid);
    let mut job = Watcher::new(command);
    place.wait_for("job", "started");
    assert_eq!(place.told("job", "MACHINE_LOCK_REQUESTER"), "");
    session.child.kill().unwrap();
    session.child.wait().unwrap();
    job.finish().expect(130, "because its session ended");
    // Its number may not have been given to another process yet.
    let mut command = place.run(&[], "go", "never");
    command.env("MACHINE_LOCK_REQUESTER", &pid);
    let output = command.output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    let expected = format!("MACHINE_LOCK_REQUESTER names process {pid}, which is gone");
    assert!(errors.contains(&expected), "{errors}");
    assert_eq!(output.status.code(), Some(2));
    // On Unix the command of the session was not killed with its tool.
    place.release("session");
    if cfg!(unix) {
        place.wait_for("session", "done");
    }
}

#[test]
fn explain_says_when_run_answers_and_with_whom_the_job_ends() {
    let place = Place::with("defaults.answer_in 9m\nslots 1");
    let lines = |words: &[&str]| -> Vec<String> {
        let text = place.ask(words);
        text.lines().map(str::to_owned).collect()
    };
    let text = lines(&["explain", "run", "--label", "x", "program"]);
    assert_eq!(text[4], "now         it would start at once");
    assert_eq!(text[5], "run limit   none  (the default)");
    let answers = "answers     after 9m 0s at the latest  (defaults.answer_in)";
    assert_eq!(text[6], answers);
    assert!(text[7].starts_with("ends with   "), "{text:?}");
    assert!(text[7].ends_with(&format!(" {}", std::process::id())));
    let options = [
        "--outlive-session",
        "--answer-in",
        "none",
        "--run-limit",
        "30m",
        "program",
    ];
    let text = lines(&[&["explain", "run"][..], &options].concat());
    assert_eq!(
        text[5..],
        [
            "run limit   30m  (the command line)",
            "answers     when the job has ended  (the command line)",
            "ends with   nobody  (--outlive-session)"
        ]
    );
    assert_eq!(lines(&["explain", "program"]).len(), 5);
    assert_eq!(lines(&["explain", "--", "run"]).len(), 5);
    assert!(place.jobs().is_empty());

    // Inside another command the job ends with that, whatever its options say.
    let mut inner = place.tool();
    inner.args(["explain", "run", "--outlive-session", "program"]);
    let outer = place.run(&[], "launch", "outer");
    Watcher::new(around(outer, &inner))
        .finish()
        .expect(0, "passed");
    let log = place.answer(&["log", "1"]).text;
    assert!(log.contains("\nnow         it would run at once, inside command 1\n"));
    assert!(
        log.contains("\nends with   command 1, around it\n"),
        "{log}"
    );
}

/// Starts this many jobs at once in a pool with `slots`, and returns them when as many run as can.
fn crowd(place: &Place, count: usize, slots: usize) -> Vec<Watcher> {
    let run = |number| Watcher::new(place.run(&[], "hold", &format!("job{number}")));
    let jobs = (0..count).map(run).collect();
    let started = || (0..count).filter(|number| place.has(&format!("job{number}"), "started"));
    wait_until("all of them", || {
        (live(place) == (slots, count - slots) && started().count() == slots).then_some(())
    });
    jobs
}

fn end_all(place: &Place, mut jobs: Vec<Watcher>) {
    for number in 0..jobs.len() {
        place.release(&format!("job{number}"));
    }
    let mut ids: Vec<_> = jobs
        .iter_mut()
        .map(|job| {
            job.finish().expect(0, "passed");
            job.id()
        })
        .collect();
    ids.sort_unstable();
    assert!(ids.into_iter().eq(1..=jobs.len() as u64));
}

#[test]
fn a_hundred_jobs_at_once_run_together_if_there_is_room() {
    let place = Place::with("slots 100");
    let jobs = crowd(&place, 100, 100);
    end_all(&place, jobs);
}

#[test]
fn of_a_hundred_jobs_at_once_five_run_at_a_time() {
    let place = Place::with("slots 5");
    let jobs = crowd(&place, 100, 5);
    end_all(&place, jobs);
    // Every start and end in the order of its time. An end goes before a start of the same moment.
    let time = |number: usize, event: &str| place.wait_for(&format!("job{number}"), event).time;
    let mut events: Vec<(u128, i32)> = (0..100)
        .flat_map(|number| [(time(number, "started"), 1), (time(number, "done"), -1)])
        .collect();
    events.sort_unstable();
    let mut running = 0;
    for (_, change) in events {
        running += change;
        assert!(running <= 5, "{running} at a time");
    }
}
