//! A job inside of other commands: until when it is waited for, and with which of them it ends.

#[cfg(unix)]
use serde_json::json;

use super::beside::{around, assert_ended_with_the_outer_one};
use super::support::Watcher;
use crate::crash::plant;
#[cfg(unix)]
use crate::crash::record;
use crate::support::{Place, now, wait_until};

/// What does not listen when it is asked to end. On Windows nobody is asked.
fn wait_for_the_stubborn(place: &Place, name: &str) {
    place.wait_for(name, if cfg!(unix) { "ready" } else { "started" });
}

/// Checks that nothing in the pool lives, and that this stubborn command adds no time to its file any
/// more. A dead process can still be found for a moment, so its number says nothing.
pub fn assert_nothing_goes_on(place: &Place, stubborn: &str) {
    let answered = now();
    assert!(place.live().is_empty(), "{:?}", place.live());
    let next = ["--exclusive", "--try"];
    place.start(&next, "go", "after-all").succeed();
    assert!(place.last_beat(stubborn) < answered, "{stubborn} goes on");
}

#[test]
fn cancel_answers_when_what_is_inside_has_ended_at_any_depth() {
    for outer in [&["--exclusive"][..], &["--use", "none"]] {
        let place = Place::with("slots 2\njobs.stop_after 0.5s");
        let inner = place.run(&["--outlive-session"], "stubborn", "inner");
        let middle = around(place.run(&[], "launch", "middle"), &inner);
        let mut outer = Watcher::new(around(place.run(outer, "launch", "outer"), &middle));
        wait_for_the_stubborn(&place, "inner");
        assert_eq!(place.live(), [1, 2, 3]);
        place.answer(&["cancel", "1"]).expect(0, "job 1 cancelled");
        assert_nothing_goes_on(&place, "inner");
        outer.finish().expect(130, "cancelled");
        assert_ended_with_the_outer_one(&place, 3);
    }
}

#[test]
fn cancel_of_a_job_in_the_middle_ends_what_is_inside_of_it() {
    let place = Place::with("slots 2\njobs.stop_after 0.5s");
    let inner = place.run(&["--outlive-session"], "stubborn", "inner");
    let middle = around(
        place.run(&["--outlive-session"], "launch", "middle"),
        &inner,
    );
    let mut outer = Watcher::new(around(place.run(&[], "launch", "outer"), &middle));
    wait_for_the_stubborn(&place, "inner");
    place.answer(&["cancel", "2"]).expect(0, "job 2 cancelled");
    assert!(!place.live().contains(&3));
    // The outer one hears that its command was cancelled, and that is its own affair.
    let answer = outer.finish();
    assert!(
        answer.text.contains("job 1 failed · exit 130"),
        "{answer:?}"
    );
    assert_nothing_goes_on(&place, "inner");
}

#[test]
fn a_job_without_a_place_ends_with_the_command_around_it_too() {
    let place = Place::for_jobs();
    let inner = place.run(&["--outlive-session"], "stubborn", "inner");
    let mut outer = around(place.run(&[], "launch", "outer"), &inner);
    outer.env("MACHINE_LOCK", "off");
    let mut outer = Watcher::new(outer);
    wait_for_the_stubborn(&place, "inner");
    let status = place.ask(&["status"]);
    assert!(status.contains("\n  2  MACHINE_LOCK=off  "), "{status}");
    place.answer(&["cancel", "1"]).expect(0, "job 1 cancelled");
    assert_nothing_goes_on(&place, "inner");
    outer.finish().expect(130, "cancelled");
}

/// The usual limit is that of whoever called the outer command.
#[test]
fn inside_of_any_command_run_answers_when_the_job_has_ended() {
    for need in ["slots=1", "none"] {
        let place = Place::with("slots 2\ndefaults.answer_in 0s");
        let inner = place.run(&[], "hold", "inner");
        let options = ["--answer-in", "none", "--use", need];
        let mut outer = around(place.run(&options, "launch", "outer"), &inner);
        outer.env("MACHINE_LOCK_ANSWER_IN", "0s");
        let mut outer = Watcher::new(outer);
        place.wait_for("inner", "started");
        wait_until("the first word of the inner call", || {
            let log = place.answer(&["log", "1"]).text;
            log.contains("job 2 running").then_some(())
        });
        place.release("inner");
        outer.finish().expect(0, "job 1 passed");
        assert!(place.has("inner", "done"));
    }
}

/// On Windows a command does not keep the place of a machine-lock that is gone.
#[cfg(unix)]
#[test]
fn cancel_names_what_it_cannot_end_inside_of_a_job() {
    let place = Place::for_jobs();
    let mut job = Watcher::new(place.run(&[], "go", "job"));
    job.finish().expect(0, "passed");
    // A command without `run` whose machine-lock is gone, and which is in no group of the job.
    let mut left = record(9, "running", json!("exclusive"));
    left["around"] = json!([1]);
    left["pid"] = json!(i32::MAX);
    let lease = plant(&place, 9, Some(&left.to_string()));
    let errors = place.refused(&["cancel", "1"], 2);
    let expected = format!(
        "machine-lock: what was started inside job 1 still runs: command 9 (process {})\n",
        i32::MAX
    );
    assert_eq!(errors, expected);
    drop(lease);
    place.answer(&["cancel", "1"]).expect(0, "job 1 passed");
}

#[test]
fn cancel_does_not_say_that_all_is_well_when_nobody_can_tell() {
    let place = Place::for_jobs();
    let mut job = Watcher::new(place.run(&[], "go", "job"));
    job.finish().expect(0, "passed");
    let lease = plant(&place, 9, Some("half a rec"));
    let errors = place.refused(&["cancel", "1"], 2);
    let expected = "machine-lock: nobody can tell what still runs inside job 1: ";
    assert!(errors.starts_with(expected), "{errors}");
    drop(lease);
    place.answer(&["cancel", "1"]).expect(0, "job 1 passed");
}

#[test]
fn a_job_says_how_long_its_parts_waited() {
    let place = Place::with("slots 1");
    let mut first = Watcher::new(place.run(&[], "hold", "first"));
    place.wait_for("first", "started");
    let part = place.run(&[], "go", "part");
    let mut script = Watcher::new(around(
        place.run(&["--use", "none"], "launch", "script"),
        &part,
    ));
    wait_until("the part waits", || {
        let status = place.ask(&["status"]);
        status.contains("\nwaiting, ").then_some(())
    });
    // Less than a second is no wait.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    place.release("first");
    first.finish().expect(0, "passed");
    let answer = script.finish();
    answer.expect(0, " of it in the queue)");
    let id = script.id();
    let json = place.ask(&["wait", &id.to_string(), "--json"]);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let waited = json["parts_waited_ms"].as_u64().unwrap();
    assert!(
        (1000..=json["ran_ms"].as_u64().unwrap()).contains(&waited),
        "{json}"
    );
    let recent = place.ask(&["status", "--recent"]);
    assert_eq!(
        recent.matches(" of it in the queue)").count(),
        1,
        "{recent}"
    );
}
