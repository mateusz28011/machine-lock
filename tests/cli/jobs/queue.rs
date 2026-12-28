//! Waiting: for the turn, for an answer, and many at once.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use super::support::Watcher;
use crate::support::{Place, wait_until};

#[test]
fn a_waiting_job_says_so_then_that_it_runs_and_then_how_it_ended() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--exclusive"], "first");
    let mut second = place.queue_job(&[], "go", "second");
    let mut third = place.queue_job(&["--exclusive"], "go", "third");
    let why = "a command runs alone on the machine · in the way: 1";
    let first_line = |id, ahead| {
        let how = format!("if this call is cut off: machine-lock wait {id}");
        format!("job {id} waiting · {ahead} ahead · {why} · starts by itself · {how}\n")
    };
    assert_eq!(second.text, first_line(2, 0));
    assert_eq!(third.text, first_line(3, 1));
    let state = place.answer(&["wait", "3", "--answer-in", "0s"]);
    state.expect(75, &format!("job 3 waiting · 1 ahead · {why} · waiting "));
    assert_eq!(state.last_line(), "Continue: machine-lock wait 3");
    let fourth = Watcher::new(place.run(&["--answer-in", "0s"], "go", "fourth")).finish();
    let expected =
        format!("job 4 waiting · 2 ahead · {why} · waiting 0s\nContinue: machine-lock wait 4\n");
    assert_eq!((fourth.status, fourth.text), (Some(75), expected));
    assert!(!place.has("second", "started"));
    place.release("first");
    first.finish().expect(0, "passed");
    let second = second.finish();
    second.expect(0, "passed");
    // It says again that it runs, but not again what to do when it is cut off.
    assert_eq!(second.text.lines().nth(1), Some("job 2 running"));
    third.finish().expect(0, "passed");
    place.wait(4).expect(0, "passed");
}

#[test]
fn an_answer_after_a_while_leaves_the_job_alone_and_the_callers_pipe_closed() {
    let place = Place::for_jobs();
    // Reads until nobody has the pipe open any more, as the callers of tools do.
    let answer = Watcher::new(place.run(&["--answer-in", "0.3s"], "hold", "job")).finish();
    answer.expect(75, "job 1 running · 0s");
    assert_eq!(answer.last_line(), "Continue: machine-lock wait 1");
    let mut command = place.tool();
    command
        .args(["wait", "1"])
        .env("MACHINE_LOCK_ANSWER_IN", "0.01s");
    Watcher::new(command).finish().expect(75, "running");
    assert!(!place.has("job", "done"));
    place.release("job");
    place.wait(1).expect(0, "passed");
}

#[test]
fn a_job_can_be_submitted_without_waiting_for_anything() {
    let place = Place::for_jobs();
    let answer = Watcher::new(place.run(&["--answer-in", "0s"], "hold", "job")).finish();
    let expected = "job 1 running · 0s\nContinue: machine-lock wait 1\n";
    assert_eq!((answer.status, &*answer.text), (Some(75), expected));
    place.release("job");
    place.wait(1).expect(0, "passed");
}

#[test]
fn nothing_is_submitted_when_there_is_no_room_and_no_wish_to_wait() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--try", "--exclusive"], "first");
    let answer = Watcher::new(place.run(&["--try"], "go", "second")).finish();
    assert_eq!((answer.status, &*answer.text), (Some(4), ""));
    assert_eq!(place.jobs(), [1]);
    place.release("first");
    first.finish().expect(0, "passed");
    assert!(!place.has("second", "started"));
}

#[test]
fn a_job_gives_up_after_its_time_in_the_queue() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--exclusive"], "first");
    let mut second = place.queue_job(&["--timeout", "0.5s"], "go", "second");
    second.finish().expect(
        124,
        "job 2 gave up · waited 0s in the queue · 0 ahead · a command",
    );
    place.wait(2).expect(124, "gave up");
    place.release("first");
    first.finish().expect(0, "passed");
    assert!(!place.has("second", "started"));
}

#[test]
fn many_at_once_get_numbers_of_their_own() {
    let place = Place::for_jobs();
    let run = |number| Watcher::new(place.run(&[], "go", &format!("job{number}")));
    let mut runs: Vec<_> = (0..20).map(run).collect();
    let mut ids = BTreeSet::new();
    for run in &mut runs {
        run.finish().expect(0, "passed");
        ids.insert(run.id());
    }
    assert_eq!(ids, (1..=20).collect());
}

#[test]
fn a_job_that_does_the_same_is_named_and_not_joined() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&[], "same");
    let mut second = Watcher::new(place.run(&["--label", "again"], "hold", "same"));
    second.expect_line("job 2 running");
    second.expect_line(
        "job 1 runs the same command here · this is a separate run; to stop it: machine-lock \
         cancel 2",
    );
    let third = place.run(&["--answer-in", "0s"], "hold", "same");
    let third = Watcher::new(third).finish();
    let expected = "jobs 2, 1 run the same command here · this is a separate run; to stop it: \
                    machine-lock cancel 3\n\
                    job 3 waiting · 0 ahead · needs slots=1, 0 of 2 free · in the way: 1, 2 · \
                    waiting 0s\n\
                    Continue: machine-lock wait 3\n";
    assert_eq!((third.status, &*third.text), (Some(75), expected));
    let mut other = Watcher::new(place.run(&["--timeout", "0.1s"], "go", "other"));
    other.expect_line("job 4 waiting");
    assert!(!other.finish().text.contains("same command"));
    place.release("same");
    first.finish().expect(0, "passed");
    second.finish().expect(0, "passed");
    place.wait(3).expect(0, "passed");
}

#[test]
fn a_job_that_waits_to_do_the_same_is_named_too() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--exclusive"], "first");
    let mut second = place.queue_job(&[], "go", "same");
    let mut third = place.queue_job(&[], "go", "same");
    third.expect_line("job 2 waits to run the same command here");
    place.release("first");
    for job in [&mut first, &mut second, &mut third] {
        job.finish().expect(0, "passed");
    }
}

#[test]
fn a_command_that_has_ended_does_not_keep_the_usual_limit_away() {
    let place = Place::for_jobs();
    place.start(&[], "go", "ended").succeed();
    let mut command = place.run(&[], "hold", "job");
    command
        .env("MACHINE_LOCK_INSIDE", format!("1:{}", place.pool.display()))
        .env("MACHINE_LOCK_ANSWER_IN", "0s");
    Watcher::new(command).finish().expect(75, "job 2 running");
    place.release("job");
    place.wait(2).expect(0, "passed");
}

#[test]
fn a_run_limit_ends_a_job_and_does_not_count_the_time_in_the_queue() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--exclusive"], "first");
    let mut second = place.queue_job(&["--run-limit", "0.3s"], "tree", "second");
    let queued_at = place.job_record(2)["request"]["queued_at"].as_u64();
    let limit_ago = || crate::support::now() / 1_000_000 - 300;
    wait_until("more than its limit", || {
        (limit_ago() > queued_at.unwrap().into()).then_some(())
    });
    place.release("first");
    first.finish().expect(0, "passed");
    let answer = second.finish();
    let reason = "stopped after 0.3s (--run-limit)";
    answer.expect(1, &format!("job 2 failed · {reason} · waited "));
    assert!(
        answer.text.contains(&format!("\nmachine-lock: {reason}\n")),
        "{answer:?}"
    );
    assert!(place.job_record(2)["ran_ms"].as_u64() >= Some(300));
    assert!(!place.has("second", "done"));
    let json = place.answer(&["wait", "2", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&json.text).unwrap();
    assert_eq!(
        (&json["state"], &json["reason"], &json["exit_code"]),
        (&"failed".into(), &reason.into(), &serde_json::Value::Null)
    );
    // Its place is free, and nothing of it runs.
    let options = ["--try", "--exclusive", "--run-limit", "1h"];
    let next = Watcher::new(place.run(&options, "go", "next")).finish();
    next.expect(0, "passed");
}

#[test]
fn a_run_limit_can_be_a_setting_or_a_rule_and_means_nothing_without_run() {
    let place = Place::with("defaults.run_limit 0.1s\njobs.stop_after 0.3s");
    let answer = Watcher::new(place.run(&[], "hold", "usual")).finish();
    answer.expect(1, "failed · stopped after 0.1s (defaults.run_limit)");
    let program = place.helper("hold", "ruled").remove(0);
    let rule = format!("commands.{}", program.display());
    place.set(&rule, "--run-limit 0.2s");
    let answer = Watcher::new(place.run(&[], "hold", "ruled")).finish();
    answer.expect(1, "failed · stopped after 0.2s (--run-limit)");
    let mut unlimited = Watcher::new(place.run(&["--run-limit", "none"], "hold", "unlimited"));
    let wrapped = place.hold(&[], "wrapped");
    let begun = place.record("wrapped").unwrap()["granted_at"].as_u64();
    wait_until("more than its limit", || {
        (crate::support::now() / 1_000_000 - 300 > begun.unwrap().into()).then_some(())
    });
    place.let_go("wrapped", wrapped);
    place.release("unlimited");
    unlimited.finish().expect(0, "passed");
    let errors = place.refused(&["--run-limit", "1h", "program"], 2);
    let expected = "machine-lock: --run-limit is only for `machine-lock run`\nusage: ";
    assert!(errors.starts_with(expected), "{errors}");
}

#[test]
fn earlier_runs_say_how_long_it_may_take() {
    let place = Place::for_jobs();
    place.release("job");
    for id in 1..=3 {
        place.hold_job(&[], "job").finish().expect(0, "passed");
        let mut record = place.job_record(id);
        record["ran_ms"] = (id * 60_000).into();
        let path = place.pool.join(format!("jobs/{id}/record.json"));
        std::fs::write(path, record.to_string()).unwrap();
    }
    std::fs::remove_file(place.marker("job", "release")).unwrap();
    let mut fourth = place.hold_job(&[], "job");
    let answer = place.answer(&["wait", "4", "--answer-in", "0s"]);
    answer.expect(75, " · earlier runs took 1m-3m");
    place.release("job");
    fourth.finish().expect(0, "passed");
}

#[test]
fn a_job_inside_a_job_does_not_wait_for_it() {
    let place = Place::for_jobs();
    let mut command = place.run(&["--exclusive"], "launch", "outer");
    let inner = place.run(&[], "go", "inner");
    command.arg(inner.get_program()).args(inner.get_args());
    // This limit is for the outer one, which it does not reach here.
    command.env("MACHINE_LOCK_ANSWER_IN", "20s");
    Watcher::new(command).finish().expect(0, "job 1 passed");
    place.wait(2).expect(0, "job 2 passed");

    let mut command = place.run(&[], "launch", "outer");
    let inner = place.run(&["--exclusive"], "go", "refused");
    command.arg(inner.get_program()).args(inner.get_args());
    Watcher::new(command)
        .finish()
        .expect(1, "job 3 failed · exit 2 · ");
    assert!(!place.has("refused", "started"));
}

#[test]
fn the_usual_limit_for_an_answer_does_not_hold_inside_a_job() {
    let place = Place::for_jobs();
    let mut command = place.run(&["--answer-in", "none"], "launch", "outer");
    let inner = place.run(&[], "hold", "inner");
    command.arg(inner.get_program()).args(inner.get_args());
    command.env("MACHINE_LOCK_ANSWER_IN", "0.001s");
    let mut watcher = Watcher::new(command);
    place.wait_for("inner", "started");
    place.release("inner");
    // An early answer of the inner one would have been 75.
    watcher.finish().expect(0, "job 1 passed");
}

#[test]
fn old_jobs_go_when_another_one_ends() {
    let place = Place::for_jobs();
    Watcher::new(place.run(&[], "go", "old"))
        .finish()
        .expect(0, "passed");
    let record = std::fs::File::options()
        .write(true)
        .open(place.pool.join("jobs/1/record.json"))
        .unwrap();
    let days = Duration::from_secs(8 * 24 * 60 * 60);
    record.set_modified(SystemTime::now() - days).unwrap();
    Watcher::new(place.run(&[], "go", "new"))
        .finish()
        .expect(0, "passed");
    wait_until("the old job to go", || (place.jobs() == [2]).then_some(()));
}

#[test]
fn long_exclusive_reservations_need_a_reason_before_admission() {
    let place = Place::with("queue.reason_after 5m");
    for limit in ["5m", "1h", "none"] {
        let output = place
            .run(
                &["--json", "--exclusive", "--run-limit", limit],
                "go",
                "forbidden",
            )
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(answer["id"].is_null());
        assert!(answer["reason"].as_str().unwrap().contains("--reason"));
    }
    assert!(
        place
            .refused(&["--exclusive", "echo"], 2)
            .contains("--reason")
    );
    assert!(
        place
            .refused(&["run", "--exclusive", "--reason", "  ", "echo"], 2)
            .contains("--reason")
    );
    assert!(
        place
            .ask(&["explain", "run", "--exclusive", "echo"])
            .contains("--reason")
    );
    assert!(!place.has("forbidden", "started"));
    let mut job = place.hold_job(
        &[
            "--exclusive",
            "--reason",
            "  compare latency  ",
            "--label",
            "benchmark",
        ],
        "first",
    );
    assert_eq!(
        place.job_record(1)["request"]["exclusive_reason"],
        "compare latency"
    );
    assert!(place.ask(&["status", "--json"]).contains("compare latency"));
    place.release("first");
    job.finish().expect(0, "passed");
    Watcher::new(place.run(&["--exclusive", "--run-limit", "4m"], "go", "short"))
        .finish()
        .expect(0, "passed");
    place.set("queue.reason_after", "none");
    Watcher::new(place.run(&["--exclusive"], "go", "legacy"))
        .finish()
        .expect(0, "passed");
}
