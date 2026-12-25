//! Shared and exclusive holders, and a machine-lock inside another one.

use std::thread::available_parallelism;

use crate::support::{Job, Place};

#[test]
fn two_shared_holders_run_together_and_a_third_waits() {
    let place = Place::new();
    let a = place.hold(&["--shared"], "a");
    let b = place.hold(&["--shared"], "b"); // starts while a still holds
    let (c, busy) = place.queue_up(&["--shared"], "hold", "c");
    assert!(busy.contains("(shared, 2 of 2: pid "), "{busy}");
    place.let_go("a", a);
    place.wait_for("c", "started"); // takes a's place while b still holds
    assert!(!place.has("b", "done"));
    place.let_go("b", b);
    place.let_go("c", c);
    place.assert_order("a", "c");
}

#[test]
fn the_number_of_shared_holders_can_be_set() {
    let place = Place::new();
    let limited = |limit: &str, mode: &str, name: &str| {
        let mut command = place.tool();
        command.env("MACHINE_LOCK_SHARED_LIMIT", limit);
        command.arg("--shared").args(place.helper(mode, name));
        Job::new(command)
    };
    // All three run at the same time.
    let names = ["a", "b", "c"];
    let jobs = names.map(|name| {
        let job = limited("3", "hold", name);
        place.wait_for(name, "started");
        job
    });
    let mut fourth = limited("3", "go", "fourth");
    let busy = fourth.busy();
    assert!(busy.contains("(shared, 3 of 3: pid "), "{busy}");
    // An exclusive command waits for the third one too.
    let (mut alone, _) = place.queue_up(&[], "go", "alone");
    let [a, b, c] = jobs;
    place.let_go("a", a);
    fourth.succeed();
    place.assert_order("a", "fourth");
    place.let_go("b", b);
    // Only the third one is left, and it still keeps an exclusive command out.
    let mut command = place.tool();
    command
        .args(["--timeout", "0.01"])
        .args(place.helper("go", "never"));
    Job::new(command).exit_with(124);
    assert!(!place.has("alone", "started"));
    place.let_go("c", c);
    alone.succeed();
    place.assert_order("c", "alone");

    // With one place, shared commands run one after another.
    let only = limited("1", "hold", "only");
    place.wait_for("only", "started");
    let mut next = limited("1", "go", "next");
    let busy = next.busy();
    assert!(busy.contains("(shared, 1 of 1: pid "), "{busy}");
    place.let_go("only", only);
    next.succeed();
    place.assert_order("only", "next");
}

#[test]
fn an_exclusive_command_waits_for_shared_ones_and_later_shared_ones_wait_behind_it() {
    let place = Place::new();
    let a = place.hold(&["--shared"], "a");
    let (e, busy) = place.queue_up(&["--exclusive"], "hold", "e");
    assert!(busy.contains("(shared, 1 of 2: "), "{busy}");
    // There is room for a second shared holder, but the exclusive command came first.
    let (mut s, busy) = place.queue_up(&["--shared"], "go", "s");
    let ahead = "; 1 waiting ahead of you (1 exclusive, 0 shared); waiting ...";
    assert!(busy.contains(ahead), "{busy}");
    let (mut t, busy) = place.queue_up(&["--shared"], "go", "t");
    assert!(busy.contains("(1 exclusive, 1 shared)"), "{busy}");
    place.let_go("a", a);
    place.wait_for("e", "started");
    assert!(!place.has("s", "started"));
    place.let_go("e", e);
    s.succeed();
    t.succeed();
    place.assert_order("a", "e");
    place.assert_order("e", "s");
    place.assert_order("e", "t");
}

#[test]
fn an_exclusive_holder_keeps_shared_commands_out() {
    let place = Place::new();
    let e = place.hold(&[], "e");
    let (mut s, busy) = place.queue_up(&["--shared"], "go", "s");
    assert!(busy.contains("(exclusive: pid "), "{busy}");
    place.let_go("e", e);
    s.succeed();
    place.assert_order("e", "s");
}

#[test]
fn the_command_is_told_what_it_holds() {
    let place = Place::new();
    let cases: [(&[&str], &str); 3] = [
        (&["--shared"], "shared"),
        (&["--exclusive"], "exclusive"),
        (&[], "exclusive"),
    ];
    for (number, (options, kind)) in cases.into_iter().enumerate() {
        let name = format!("told{number}");
        let mut command = place.tool();
        command.env("MACHINE_LOCK_REQUESTER", std::process::id().to_string());
        command.args(options).args(place.helper("go", &name));
        let mut job = Job::new(command);
        job.succeed();
        let started = place.wait_for(&name, "started");
        assert_ne!(
            started.pid,
            job.child.id(),
            "the tool waits for the command"
        );
        let told = started.variables;
        let (id, rest) = told[0].split_once(':').unwrap();
        assert!(id.ends_with(&format!("-{}", job.child.id())), "{id}");
        assert_eq!(rest, format!("{kind}:{}", place.lock.display()));
        assert_eq!(told[1], kind);
        let jobs: usize = told[2].parse().expect("a number of jobs");
        assert!((1..=available_parallelism().unwrap().get()).contains(&jobs));
        assert_eq!(told.get(3).map_or("", String::as_str), "", "not passed on");
    }
}

/// `machine-lock OUTER machine-lock INNER helper go NAME`
fn nested(place: &Place, outer: &[&str], inner: &[&str], name: &str) -> Job {
    let mut command = place.tool();
    command.args(outer).arg(place.tool().get_program());
    command.args(inner).args(place.helper("go", name));
    Job::new(command)
}

#[test]
fn an_inner_call_runs_at_once_where_the_outer_hold_allows_it() {
    let place = Place::new();
    let cases: [(&[&str], &[&str], i32); 7] = [
        (&["--shared"], &[], 2),
        (&["--shared"], &["--exclusive"], 2),
        (&["--shared"], &["--shared"], 0),
        (&[], &[], 0),
        (&[], &["--shared"], 0),
        (&["--exclusive"], &["--exclusive"], 0),
        (&["--exclusive"], &["--shared"], 0),
    ];
    for (number, (outer, inner, expected)) in cases.into_iter().enumerate() {
        let name = format!("inner{number}");
        let mut job = nested(&place, outer, inner, &name);
        job.exit_with(expected);
        assert_eq!(place.has(&name, "started"), expected == 0);
        assert!(!job.messages.contains("busy"), "{}", job.messages);
        let refused = job.messages.contains("inside a shared hold of");
        assert_eq!(refused, expected == 2, "{}", job.messages);
    }
}

#[test]
fn a_marker_of_another_lock_or_of_a_holder_that_is_gone_does_not_count() {
    let place = Place::new();
    place.start(&[], "go", "gone").succeed();
    let marker_of = |name| place.wait_for(name, "started").variables[0].clone();
    let gone = marker_of("gone");
    let first = place.hold(&[], "first");
    let real = marker_of("first");

    let mut inner = place.tool();
    inner.env("MACHINE_LOCK_HELD", &real);
    inner.args(place.helper("go", "inner"));
    let mut inner = Job::new(inner);
    inner.succeed();
    assert_eq!(inner.messages, "", "the real marker counts");

    let pid = first.child.id();
    let lock = place.lock.display();
    let markers = [
        gone,
        // The pid of the holder, as a later process could have it, in a hold of another time.
        format!("01700000000000000-{pid}:exclusive:{lock}"),
        format!("{pid}:exclusive:{lock}"),
        format!(":exclusive:{lock}"),
        real.replace(":exclusive:", ":shared:"),
        format!("{real}.other"),
        lock.to_string(),
    ];
    let mut waiters = Vec::new();
    for (number, marker) in markers.into_iter().enumerate() {
        let mut command = place.tool();
        command.env("MACHINE_LOCK_HELD", marker);
        command.args(place.helper("go", &format!("waiter{number}")));
        let mut job = Job::new(command);
        job.busy();
        waiters.push(job);
    }
    place.let_go("first", first);
    waiters.iter_mut().for_each(Job::succeed);
    place.assert_order("first", "waiter0");
}
