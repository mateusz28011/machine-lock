//! Giving up after a while.

use crate::support::{Job, Place};

/// Starts a command that is told by `variables` how long to wait.
fn start(place: &Place, options: &[&str], variables: &[(&str, &str)], name: &str) -> Job {
    let mut command = place.tool();
    command.envs(variables.iter().copied());
    command.args(options).args(place.helper("go", name));
    Job::new(command)
}

const LIMIT: &str = "MACHINE_LOCK_TIMEOUT_MINUTES";

#[test]
fn a_waiter_gives_up_and_names_the_holder_and_the_queue() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let mut late = start(&place, &["--timeout", "0.005"], &[], "late");
    late.exit_with(124);
    let expected = format!("(exclusive: pid {} in ", first.child.id());
    let last = late.messages.lines().last().unwrap();
    assert!(last.contains(&expected), "{last}");
    assert!(last.contains("gave up after 300ms: "), "{last}");
    assert!(place.tickets().is_empty(), "the waiter left its ticket");

    let (mut ahead, _) = place.queue_up(&["--shared"], "go", "ahead");
    let mut later = start(&place, &[], &[(LIMIT, "0.005")], "later");
    later.exit_with(124);
    let expected = "; 1 waiting ahead of you (0 exclusive, 1 shared)";
    let last = later.messages.lines().last().unwrap();
    assert!(last.contains(expected), "{last}");
    place.let_go("first", first);
    ahead.succeed();
    assert!(!place.has("late", "started") && !place.has("later", "started"));
}

#[test]
fn the_option_wins_over_the_variable_and_the_variable_over_ci() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let ci = ("CI", "true");
    start(&place, &[], &[ci, (LIMIT, "0.005")], "a").exit_with(124);
    let options = ["--timeout", "0.005"];
    start(&place, &options, &[ci, (LIMIT, "none")], "b").exit_with(124);
    place.let_go("first", first);
}

#[test]
fn without_a_short_limit_a_waiter_keeps_waiting() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let cases: [&[(&str, &str)]; 4] = [
        &[],
        &[("CI", "true")], // 45 minutes
        &[("CI", "true"), (LIMIT, "0")],
        &[("CI", "true"), (LIMIT, "none")],
    ];
    let mut waiters = Vec::new();
    for (number, variables) in cases.into_iter().enumerate() {
        let mut job = start(&place, &[], variables, &format!("waiter{number}"));
        job.busy();
        waiters.push(job);
    }
    for ticket in place.tickets() {
        place.wait_for_an_attempt(&ticket);
    }
    place.let_go("first", first);
    waiters.iter_mut().for_each(Job::succeed);
}

#[test]
fn a_limit_that_is_no_number_is_refused() {
    let place = Place::new();
    for value in ["soon", "-1", "1e3", "inf", ".", "99999999999999999999999"] {
        let mut by_variable = start(&place, &[], &[(LIMIT, value)], "never");
        by_variable.exit_with(2);
        assert!(by_variable.messages.contains(LIMIT));
        let mut by_option = start(&place, &["--timeout", value], &[], "never");
        by_option.exit_with(2);
        assert!(by_option.messages.contains("--timeout must be"));
    }
    assert!(!place.has("never", "started"));
}
