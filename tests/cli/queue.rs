//! Who waits, in which order, who passes whom, and who leaves the queue.

use std::fs;

use crate::support::{Job, Place, wait_until};

#[test]
fn waiting_commands_start_in_the_order_in_which_they_came() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    // Each one has reported that it waits before the next one starts.
    let mut waiters = ["a", "b", "c"].map(|name| place.queue_up(&[], "go", name).0);
    place.let_go("first", first);
    waiters.iter_mut().for_each(Job::succeed);
    let messages = &waiters[0].messages;
    assert!(messages.contains("2 running · waited "), "{messages}");
    place.assert_order("first", "a");
    place.assert_order("a", "b");
    place.assert_order("b", "c");
}

/// Starts small commands one after another, each as soon as the last one has ended. Returns how many
/// ran before one had to wait, and that one.
fn flood(place: &Place) -> (usize, Job) {
    for count in 0.. {
        let name = format!("small{count}");
        let mut job = place.start(&["--use", "cores=1"], "go", &name);
        let is_waiting = || {
            let record = place.record(&name);
            record.is_some_and(|record| record["state"] == "waiting")
        };
        let ended = wait_until("a small command to end or wait", || {
            if job.child.try_wait().unwrap().is_some() {
                return Some(true);
            }
            // Its record says so for a moment even if it can start at once, until its own pass.
            let waits = is_waiting() && {
                place.pass();
                is_waiting()
            };
            waits.then_some(false)
        });
        if !ended {
            return (count, job);
        }
        job.succeed();
        assert!(count < 20, "nothing stops the small commands");
    }
    unreachable!()
}

#[test]
fn without_backfill_a_flood_of_small_commands_does_not_pass_a_big_one() {
    let place = Place::with("resources.cores 8\nqueue.backfill false");
    let a = place.hold(&["--use", "cores=4"], "a");
    let (mut big, _) = place.queue_up(&["--use", "cores=8"], "go", "big");
    let (before, mut small) = flood(&place);
    assert_eq!(before, 0);
    place.let_go("a", a);
    big.succeed();
    small.succeed();
    place.assert_order("big", "small0");
}

#[test]
fn small_commands_pass_a_big_one_a_limited_number_of_times() {
    let place = Place::with("resources.cores 8\nqueue.max_passed 3");
    let a = place.hold(&["--use", "cores=4"], "a");
    let (mut big, _) = place.queue_up(&["--use", "cores=8"], "go", "big");
    let (before, mut small) = flood(&place);
    assert_eq!(before, 3);
    assert_eq!(place.record("big").unwrap()["passed"], 3);
    // A higher priority does not help any more either.
    let options = ["--use", "cores=1", "--priority", "9"];
    let (mut urgent, _) = place.queue_up(&options, "go", "urgent");
    place.assert_waits("urgent");
    // Nobody competes with a command that asks for something else.
    place.start(&["--use", "gpu"], "go", "other").succeed();
    place.let_go("a", a);
    big.succeed();
    small.succeed();
    urgent.succeed();
    place.assert_order("big", "small3");
    place.assert_order("big", "urgent");
}

#[test]
fn a_higher_priority_goes_first_and_can_be_changed_while_waiting() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut a, _) = place.queue_up(&[], "go", "a");
    let (mut b, _) = place.queue_up(&["--priority", "2"], "go", "b");
    let (mut c, _) = place.queue_up(&[], "go", "c");
    let said = place.ask(&["priority", &place.id("c"), "5"]);
    assert_eq!(said, "4 has priority 5\n");
    place.let_go("first", first);
    for job in [&mut a, &mut b, &mut c] {
        job.succeed();
    }
    place.assert_order("c", "b");
    place.assert_order("b", "a");
}

#[test]
fn only_a_waiting_command_can_get_another_priority() {
    let place = Place::new();
    let missing = place.refused(&["priority", "1", "5"], 3);
    assert!(missing.contains("no command 1 waits"), "{missing}");
    let a = place.hold(&[], "a");
    let running = place.refused(&["priority", "1", "5"], 2);
    assert!(running.contains("1 has started already"), "{running}");
    place.let_go("a", a);
    place.refused(&["priority", "1", "5"], 3);
}

#[test]
fn a_fair_queue_serves_the_project_with_the_fewest_running() {
    let place = Place::with("slots 3\nqueue.order fair");
    let start = |project: &str, name: &str| {
        // A repository of its own, and a command somewhere inside it.
        let folder = place.root.join(project).join("src");
        fs::create_dir_all(place.root.join(project).join(".git")).unwrap();
        fs::create_dir_all(&folder).unwrap();
        let mut command = place.tool();
        command.current_dir(folder).args(place.helper("hold", name));
        Job::new(command)
    };
    let mut jobs = Vec::new();
    for name in ["a1", "a2", "a3"] {
        jobs.push(start("a", name));
        place.wait_for(name, "started");
    }
    for (project, name) in [("a", "a4"), ("a", "a5"), ("b", "b1")] {
        let mut job = start(project, name);
        job.waits();
        jobs.push(job);
    }
    let project = place.root.join("a");
    assert_eq!(
        place.record("a4").unwrap()["project"],
        project.to_str().unwrap()
    );
    place.release("a1");
    // Two of the other project run and none of this one, so its first command goes first.
    place.wait_for("b1", "started");
    place.assert_waits("a4");
    assert_eq!(place.record("a4").unwrap()["passed"], 1);
    for name in ["a2", "a3", "a4", "a5", "b1"] {
        place.release(name);
    }
    jobs.iter_mut().for_each(Job::succeed);
}

#[test]
fn a_command_that_gives_up_says_why_and_lets_the_others_go() {
    let place = Place::with("slots 2\nbackfill false");
    let first = place.hold(&[], "first");
    let options = ["--exclusive", "--timeout", "0.3s"];
    let (mut late, _) = place.queue_up(&options, "go", "late");
    // It could start, but came later.
    let (mut next, _) = place.queue_up(&[], "go", "next");
    late.exit_with(124);
    let last = late.messages.lines().last().unwrap();
    let expected = "machine-lock: 2 gave up · waited 0s · 0 ahead · needs the machine alone · \
                    in the way: 1";
    assert_eq!(last, expected);
    next.succeed();
    assert!(!place.has("first", "done"));
    place.let_go("first", first);
    assert!(!place.has("late", "started"));
    place.assert_empty();
}

#[test]
fn how_long_to_wait_can_be_a_setting_which_an_option_overrides() {
    let place = Place::with("slots 1\ntimeout 0.1s");
    let first = place.hold(&[], "first");
    place.start(&[], "go", "late").exit_with(124);
    let (mut patient, _) = place.queue_up(&["--timeout", "none"], "go", "patient");
    place.start(&[], "go", "late").exit_with(124);
    place.assert_waits("patient");
    place.let_go("first", first);
    patient.succeed();
    assert!(!place.has("late", "started"));
}

#[test]
fn try_takes_a_place_or_leaves_nothing() {
    let place = Place::with("slots 1");
    Job::new({
        let mut command = place.tool();
        command
            .arg("--try")
            .args(place.helper("exit", "first"))
            .arg("5");
        command
    })
    .exit_with(5);
    let holder = place.hold(&["--try"], "holder");
    let mut refused = place.start(&["--try"], "go", "refused");
    refused.exit_with(4);
    let expected = "machine-lock: no room now · 0 ahead · needs slots=1, 0 of 1 free · \
                    in the way: 2\n";
    assert_eq!(refused.messages, expected);
    assert_eq!(place.records().len(), 1);
    place.let_go("holder", holder);
    assert!(!place.has("refused", "started"));
    place.assert_empty();
}

#[test]
fn a_killed_waiter_loses_its_place() {
    let place = Place::with("slots 2\nbackfill false");
    let first = place.hold(&[], "first");
    let (mut killed, _) = place.queue_up(&["--exclusive"], "go", "killed");
    let (mut next, _) = place.queue_up(&[], "go", "next");
    killed.child.kill().unwrap();
    // Nothing else happens in the pool, so the waiting command itself has to find out.
    next.succeed();
    assert!(!place.has("first", "done"));
    place.let_go("first", first);
    assert!(!place.has("killed", "started"));
    place.assert_empty();
}

#[test]
fn a_waiter_whose_parent_died_leaves_the_queue() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let mut words = place.helper("launch", "parent");
    words.push(place.tool().get_program().to_owned());
    words.extend(place.helper("go", "orphan"));
    let mut command = place.neutral(&words[0]);
    command.args(&words[1..]);
    command.env("MACHINE_LOCK_DIR", &place.pool);
    let mut parent = Job::new(command);
    parent.waits();
    parent.child.kill().unwrap();
    // The orphan writes to the same stream, so this waits for its end too.
    parent.finish();
    let messages = &parent.messages;
    assert!(messages.contains("2 left the queue: "), "{messages}");
    assert_eq!(place.records().len(), 1, "the orphan left its record");
    place.let_go("first", first);
    assert!(!place.has("orphan", "started"));
}

#[test]
fn a_waiter_whose_named_requester_died_ends_with_129() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let words = place.helper("hold", "requester");
    let mut command = place.neutral(&words[0]);
    command.args(&words[1..]);
    let mut requester = Job::new(command);
    place.wait_for("requester", "started");

    let mut command = place.tool();
    command.env("MACHINE_LOCK_REQUESTER", requester.child.id().to_string());
    command.args(place.helper("go", "unread"));
    let mut waiter = Job::new(command);
    waiter.waits();
    place.assert_waits("unread");
    requester.child.kill().unwrap();
    requester.child.wait().unwrap();
    waiter.exit_with(129);
    place.let_go("first", first);
    assert!(!place.has("unread", "started"));
    place.assert_empty();
}

#[test]
fn a_very_long_command_waits_and_its_record_is_cut() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let mut command = place.start_with("go", "long", &"\u{1f980}".repeat(5000));
    command.args(["more"; 100]);
    let mut long = Job::new(command);
    long.waits();
    let record = place.record("long").unwrap().to_string();
    assert!(record.len() < 6000, "{} bytes", record.len());
    place.let_go("first", first);
    long.succeed();
}

#[test]
fn a_command_whose_requester_is_gone_does_not_start_even_if_there_is_room() {
    let place = Place::new();
    let words = place.helper("go", "requester");
    let mut command = place.neutral(&words[0]);
    command.args(&words[1..]);
    let mut requester = Job::new(command);
    requester.succeed();
    for options in [&[][..], &["--try"]] {
        let mut command = place.tool();
        command.env("MACHINE_LOCK_REQUESTER", requester.child.id().to_string());
        command.args(options).args(place.helper("go", "unread"));
        Job::new(command).exit_with(129);
    }
    assert!(!place.has("unread", "started"));
    place.assert_empty();
}
