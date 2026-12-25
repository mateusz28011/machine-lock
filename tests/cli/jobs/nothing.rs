//! `--use none`: a script that takes no room itself, while what it starts asks for its own.

use std::fs;
use std::process::Command;

use super::beside::{around, assert_ended_with_the_outer_one};
use super::support::Watcher;
use super::survival::owned;
use crate::support::{Job, Place, wait_until};

const NONE: [&str; 2] = ["--use", "none"];

#[test]
fn it_starts_at_once_and_nobody_waits_for_it() {
    let place = Place::with("slots 1");
    let first = place.hold(&["--exclusive"], "first");
    let waiting = place.queue_up(&[], "go", "waiting");
    place.start(&NONE, "go", "beside").succeed();
    place.let_go("first", first);
    let (mut waiting, _) = waiting;
    waiting.succeed();

    place.set("slots", "0");
    let wrapped = place.hold(&NONE, "wrapped");
    let mut job = place.hold_job(&["--use", "none", "--try"], "job");
    let status = place.ask(&["status"]);
    let shown = status.lines().filter(|line| line.contains("  none  "));
    assert_eq!(shown.count(), 2, "{status}");
    assert!(status.contains("slots 0 of 0"), "{status}");
    place.set("slots", "1");
    let options = ["--exclusive", "--try"];
    place.start(&options, "go", "alone").succeed();
    place.let_go("wrapped", wrapped);
    place.release("job");
    job.finish().expect(0, "passed");
}

#[test]
fn what_it_starts_asks_for_itself() {
    let place = Place::with("slots 2");
    let mut inner = place.tool();
    inner.arg("--exclusive").args(place.helper("go", "inner"));
    let mut outer = around(place.run(&NONE, "launch", "outer"), &inner);
    // From a command that has ended.
    let stale = format!("99:{}", place.pool.display());
    outer.env("MACHINE_LOCK_HELD", stale);
    Watcher::new(outer).finish().expect(0, "job 1 passed");
    for variable in ["MACHINE_LOCK_HELD", "MACHINE_LOCK_JOBS", "CARGO_BUILD_JOBS"] {
        assert_eq!(place.told("outer", variable), "", "{variable}");
    }
    let held = format!("2:{}", place.pool.display());
    assert_eq!(place.told("inner", "MACHINE_LOCK_HELD"), held);
    let most = place.explain_jobs(&["--exclusive"]).to_string();
    assert_eq!(place.told("inner", "MACHINE_LOCK_JOBS"), most);

    // The same without `run`, and with a job inside.
    let mut outer = place.tool();
    outer.args(NONE).args(place.helper("launch", "wrapped"));
    let inner = place.run(&["--use", "slots=1"], "go", "job");
    Job::new(around(outer, &inner)).succeed();
    assert_eq!(place.told("wrapped", "MACHINE_LOCK_HELD"), "");
    let held = format!("4:{}", place.pool.display());
    assert_eq!(place.told("job", "MACHINE_LOCK_HELD"), held);

    // Without a queue there is nothing to ask for, but the number is still not the script's own.
    for run in [&["run"][..], &[]] {
        let name = format!("off{}", run.len());
        let mut command = place.tool();
        command.env("MACHINE_LOCK", "off").args(run).args(NONE);
        command.args(place.helper("go", &name));
        assert!(command.output().unwrap().status.success());
        assert_eq!(place.told(&name, "MACHINE_LOCK_JOBS"), "");
    }
}

#[test]
fn inside_another_command_it_is_like_any_other() {
    let place = Place::with("slots 1");
    let mut outer = place.tool();
    outer.args(place.helper("launch", "outer"));
    let mut inner = place.tool();
    inner.args(NONE).args(place.helper("go", "inner"));
    Job::new(around(outer, &inner)).succeed();
    let held = format!("1:{}", place.pool.display());
    assert_eq!(place.told("inner", "MACHINE_LOCK_HELD"), held);

    let mut outer = place.tool();
    outer.args(place.helper("launch", "outer"));
    let inner = place.run(&NONE, "go", "job");
    Job::new(around(outer, &inner)).succeed();
    let held = format!("2:{}", place.pool.display());
    assert_eq!(place.told("job", "MACHINE_LOCK_HELD"), held);
    assert_ne!(place.told("job", "MACHINE_LOCK_JOBS"), "");
}

#[test]
fn a_rule_can_say_so_and_explain_shows_it() {
    let place = Place::with("slots 0");
    let program = place.helper("go", "ruled").remove(0);
    let rule = format!("[commands]\n'{}' = '--use none'\n", program.display());
    fs::write(place.root.join(".machine-lock.toml"), rule).unwrap();
    place.start(&[], "go", "wrapped").succeed();
    Watcher::new(place.run(&[], "go", "job"))
        .finish()
        .expect(0, "passed");
    let mut command = place.tool();
    command.args(["explain"]).arg(program);
    let text = Watcher::new(command).finish().text;
    let lines: Vec<_> = text.lines().collect();
    assert!(lines[0].starts_with("asks for    none  (\""), "{text}");
    let expected = [
        "build jobs  not set, so that what it starts gets its own",
        "now         it would start at once, without a place",
    ];
    assert_eq!(lines[3..], expected);
}

/// Starts three scripts that take no room. The first one has a command inside that runs, the second
/// one a command that waits, and the third one a job.
fn three_scripts(place: &Place, start: impl Fn(&Command) -> Watcher) -> Vec<Watcher> {
    let wrapped = |mode: &str, name: &str| {
        let mut command = place.tool();
        command.args(place.helper(mode, name));
        command
    };
    let script = |name: &str, inner: &Command| {
        let options = ["--use", "none", "--label", name];
        start(&around(place.run(&options, "launch", name), inner))
    };
    let first = script("first", &wrapped("hold", "runs"));
    place.wait_for("runs", "started");
    let second = script("second", &wrapped("go", "waits"));
    wait_until("a command that waits", || place.record("waits"));
    let third = script("third", &place.run(&["--priority", "-1"], "go", "job"));
    wait_until("a job that waits", || {
        let mut records = place.records().into_iter();
        records.find(|record| record["job"] == true && record["state"] == "waiting")
    });
    vec![first, second, third]
}

/// Waits until only so many are left of the scripts and of what they started.
fn wait_for_the_end_of_all_but(place: &Place, count: usize) {
    let is_held = |record: serde_json::Value| {
        let lease = place.requests().join(format!("{}.lease", record["id"]));
        let lease = fs::File::open(lease);
        lease.is_ok_and(|lease| lease.try_lock_shared().is_err())
    };
    wait_until("the end of the others", || {
        let left = place.records().into_iter().map(is_held);
        (left.filter(|is_held| *is_held).count() == count).then_some(())
    });
}

/// Ends the scripts with `end`: first those whose commands wait, as they would start after the other
/// one, and then that.
fn end_all(place: &Place, mut scripts: Vec<Watcher>, end: impl Fn(&mut Watcher)) {
    let mut first = scripts.remove(0);
    scripts.iter_mut().for_each(&end);
    // The script itself and what it runs.
    wait_for_the_end_of_all_but(place, 2);
    end(&mut first);
    wait_for_the_end_of_all_but(place, 0);
    #[cfg(unix)]
    assert!(super::signals::is_gone(
        place.wait_for("runs", "started").pid
    ));
    for name in ["waits", "job"] {
        assert!(!place.has(name, "started"), "{name} started");
    }
    assert!(!place.has("runs", "done"));
}

#[test]
fn cancel_also_ends_what_it_started() {
    let place = Place::with("slots 1\njobs.stop_after 0.3s");
    let scripts = three_scripts(&place, |command| {
        let mut copy = place.tool();
        copy.args(command.get_args());
        Watcher::new(copy)
    });
    end_all(&place, scripts, |script| {
        script.expect_line("running");
        let id = script.id().to_string();
        place.answer(&["cancel", &id]).expect(0, "cancelled");
        script.finish().expect(130, "cancelled");
    });

    // And a job inside that runs already.
    let inner = place.run(&[], "hold", "inner");
    let outer = around(place.run(&NONE, "launch", "outer"), &inner);
    let mut outer = Watcher::new(outer);
    outer.expect_line("running");
    place.wait_for("inner", "started");
    let id = outer.id();
    place
        .answer(&["cancel", &id.to_string()])
        .expect(0, "cancelled");
    outer.finish().expect(130, "cancelled");
    assert_ended_with_the_outer_one(&place, id + 1);
    assert!(!place.has("inner", "done"));
    place.start(&["--exclusive"], "go", "next").succeed();
}

#[test]
fn the_end_of_the_session_also_ends_what_it_started() {
    let place = Place::with("slots 1\njobs.stop_after 0.3s");
    let sessions = three_scripts(&place, |command| owned(&place, command));
    end_all(&place, sessions, |session| session.child.kill().unwrap());
}
