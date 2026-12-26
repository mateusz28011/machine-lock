//! What there is, who may use it at the same time, and settings that change meanwhile.

use crate::support::{Job, Place};

#[test]
fn two_slots_let_two_run_and_a_third_wait() {
    let place = Place::with("slots 2");
    let a = place.hold(&[], "a");
    let b = place.hold(&[], "b"); // starts while a still runs
    let (c, report) = place.queue_up(&[], "hold", "c");
    let expected = "3 waiting · 0 ahead · needs slots=1, 0 of 2 free · in the way: 1, 2\n";
    assert!(report.ends_with(expected), "{report}");
    place.assert_waits("c");
    place.let_go("a", a);
    place.wait_for("c", "started"); // takes a's place while b still runs
    assert!(!place.has("b", "done"));
    place.let_go("b", b);
    place.let_go("c", c);
    place.assert_order("a", "c");
    place.assert_empty();
}

#[test]
fn twenty_run_at_the_same_time_if_there_is_room() {
    let place = Place::with("slots 20");
    let names: Vec<_> = (0..20).map(|number| format!("many{number}")).collect();
    let mut jobs: Vec<_> = names
        .iter()
        .map(|name| place.start(&[], "hold", name))
        .collect();
    for name in &names {
        place.wait_for(name, "started");
    }
    // Nobody has been released, so all of them run now.
    let (mut more, _) = place.queue_up(&[], "go", "more");
    names.iter().for_each(|name| place.release(name));
    jobs.iter_mut().for_each(Job::succeed);
    more.succeed();
}

#[test]
fn any_capacity_and_any_share_of_it() {
    let place = Place::with("resources.licenses 500");
    let most = place.hold(&["--use", "licenses=400"], "most");
    let rest = place.hold(&["--use", "licenses=100"], "rest");
    let (mut one, report) = place.queue_up(&["--use", "licenses=1"], "go", "one");
    assert!(
        report.contains("needs licenses=1, 0 of 500 free"),
        "{report}"
    );
    // It competes with them for nothing.
    place.start(&["--use", "cores=1"], "go", "other").succeed();
    place.assert_waits("one");
    place.let_go("rest", rest);
    one.succeed();
    place.let_go("most", most);
}

#[test]
fn an_exclusive_command_waits_for_the_others_and_later_ones_wait_behind_it() {
    let place = Place::with("slots 2\nbackfill false\nresources.port 2");
    let device = place.hold(&["--use", "port"], "device");
    let a = place.hold(&[], "a");
    let (e, report) = place.queue_up(&["--exclusive"], "hold", "e");
    assert!(
        report.contains("needs the machine alone · in the way: 2\n"),
        "{report}"
    );
    // There is room for a second one, but the exclusive command came first.
    let (mut s, report) = place.queue_up(&[], "go", "s");
    assert!(
        report.contains("1 ahead · others come first · in the way: 3"),
        "{report}"
    );
    place.assert_waits("s");
    place.let_go("a", a);
    place.wait_for("e", "started");
    place.assert_waits("s");
    // Who only holds a thing of its own, as the first one does, is no load.
    place.start(&["--use", "port"], "go", "beside").succeed();
    let options = ["--exclusive", "--use", "port=2"];
    let (mut both, report) = place.queue_up(&options, "go", "both");
    let why = "a command runs alone on the machine";
    assert!(report.contains(why), "{report}");
    place.let_go("e", e);
    s.succeed();
    place.assert_waits("both");
    let status = place.ask(&["status"]);
    let why = "needs port=2, 1 of 2 free · in the way: 1";
    assert!(
        status.contains(why) && status.contains("exclusive,port=2"),
        "{status}"
    );
    place.let_go("device", device);
    both.succeed();
    place.assert_order("a", "e");
    place.assert_order("e", "s");
}

#[test]
fn all_of_one_resource_leaves_the_others_alone() {
    let place = Place::with("resources.gpu 4");
    let all = place.hold(&["--all", "gpu"], "all");
    // Also when there is more of it by now.
    place.set("resources.gpu", "8");
    let (mut one, report) = place.queue_up(&["--use", "gpu"], "go", "one");
    assert!(report.contains("all of gpu is taken"), "{report}");
    place.assert_waits("one");
    place.start(&["--use", "cores=1"], "go", "other").succeed();
    place.let_go("all", all);
    one.succeed();
    place.assert_order("all", "one");
}

#[test]
fn what_can_never_fit_is_refused_at_once() {
    let place = Place::with("resources.gpu 2");
    let mut never = place.start(&["--use", "gpu=3"], "go", "never");
    never.exit_with(2);
    let expected = "machine-lock: it asks for gpu=3, and there are only 2\n";
    assert_eq!(never.messages, expected);
    let mut unknown = place.start(&["--use", "tape"], "go", "never");
    unknown.exit_with(2);
    let expected = "there is no resource named tape, only cores, gpu, memory, slots; \
                    `machine-lock set resources.tape N` adds it";
    assert!(unknown.messages.contains(expected), "{}", unknown.messages);
    assert!(!place.has("never", "started"));
}

#[test]
fn more_room_lets_the_waiting_ones_start() {
    let place = Place::with("slots 1");
    let a = place.hold(&[], "a");
    let waiters = ["b", "c", "d"].map(|name| place.queue_up(&[], "hold", name).0);
    place.set("slots", "3");
    // One pass gave both of them their places, and a still runs.
    place.wait_for("b", "started");
    place.wait_for("c", "started");
    place.assert_waits("d");
    let [b, c, mut d] = waiters;
    place.let_go("a", a);
    place.release("d");
    d.succeed();
    place.let_go("b", b);
    place.let_go("c", c);
}

#[test]
fn less_room_ends_nobody_and_lets_nobody_start() {
    let place = Place::with("slots 3");
    let [a, b, c] = ["a", "b", "c"].map(|name| place.hold(&[], name));
    place.set("slots", "1");
    let (mut d, report) = place.queue_up(&[], "go", "d");
    assert!(report.contains("needs slots=1, 0 of 1 free"), "{report}");
    place.let_go("a", a);
    place.assert_waits("d");
    place.let_go("b", b);
    place.assert_waits("d"); // c alone uses all there is
    place.let_go("c", c);
    d.succeed();
    place.assert_order("c", "d");
}

#[test]
fn a_waiting_command_that_can_never_fit_any_more_ends_with_the_reason() {
    let place = Place::with("resources.gpu 4");
    let a = place.hold(&["--use", "gpu=4"], "a");
    let (mut big, _) = place.queue_up(&["--use", "gpu=3"], "go", "big");
    let (mut small, _) = place.queue_up(&["--use", "gpu=2"], "go", "small");
    place.set("resources.gpu", "2");
    big.exit_with(2);
    let expected = "2 can never start any more: it asks for gpu=3, and there are only 2";
    assert!(big.messages.contains(expected), "{}", big.messages);
    place.assert_waits("small");
    place.let_go("a", a);
    small.succeed();
    assert!(!place.has("big", "started"));
    place.assert_empty();
}

#[test]
fn no_slots_pause_the_queue() {
    let place = Place::with("slots 2");
    let a = place.hold(&[], "a");
    place.set("slots", "0");
    let expected = "the queue is paused: slots is set to 0";
    let waiters = [
        ("slot", &[][..]),
        ("cores", &["--use", "cores=1"]),
        ("alone", &["--exclusive"]),
    ]
    .map(|(name, options)| {
        let (job, report) = place.queue_up(options, "go", name);
        assert!(report.contains(expected), "{name}: {report}");
        job
    });
    place.let_go("a", a); // it was not disturbed
    for name in ["slot", "cores", "alone"] {
        place.assert_waits(name);
    }
    place.set("slots", "2");
    for mut job in waiters {
        job.succeed();
    }
}

#[cfg(unix)]
#[test]
fn who_may_not_write_to_the_pool_is_told_what_the_sandbox_needs() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::with("slots 1");
    place.start(&[], "go", "first").succeed();
    let mode = |mode| std::fs::set_permissions(place.requests(), PermissionsExt::from_mode(mode));
    mode(0o500).unwrap();
    // Nothing forbids it to root.
    let is_forbidden = std::fs::write(place.requests().join("x"), "").is_err();
    let mut job = place.start(&[], "go", "never");
    let answer = place.run(&[], "go", "never").output().unwrap();
    mode(0o700).unwrap();
    if !is_forbidden {
        return;
    }
    job.exit_with(2);
    let pool = place.pool.display();
    for text in [&job.messages, &*String::from_utf8_lossy(&answer.stderr)] {
        for expected in [
            format!("[sandbox_workspace_write]\n    writable_roots = [\"{pool}\"]\n"),
            format!("{{\"sandbox\":{{\"filesystem\":{{\"allowWrite\":[\"{pool}\"]}}}}}}\n"),
            "MACHINE_LOCK=off <command>".to_owned(),
        ] {
            assert!(text.contains(&expected), "{text}");
        }
    }
}
