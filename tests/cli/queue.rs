//! Who waits, in which order, and who leaves the queue.

use std::fs;

use std::time::{Duration, SystemTime};

use crate::support::{Job, Place, age, stamp};

#[test]
fn a_command_waits_for_the_holder_and_the_busy_line_names_it() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let (mut second, busy) = place.queue_up(&[], "go", "second");
    let holder = format!("(exclusive: pid {} in ", first.child.id());
    assert!(busy.contains(&holder), "{busy}");
    assert!(busy.contains("hold"), "the command is named: {busy}");
    place.let_go("first", first);
    second.succeed();
    assert!(second.messages.contains("acquired"), "{}", second.messages);
    place.assert_order("first", "second");
    place.start(&[], "go", "third").succeed();
    assert!(place.tickets().is_empty(), "a ticket was left behind");
}

#[test]
fn waiters_get_the_lock_in_arrival_order() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    // Each one has reported that it waits before the next one starts.
    let mut waiters = ["a", "b", "c"].map(|name| place.queue_up(&[], "go", name).0);
    place.let_go("first", first);
    waiters.iter_mut().for_each(Job::succeed);
    place.assert_order("first", "a");
    place.assert_order("a", "b");
    place.assert_order("b", "c");
}

#[test]
fn a_newcomer_waits_behind_a_live_ticket_even_when_the_lock_is_free() {
    let place = Place::new();
    fs::create_dir(place.queue_directory()).unwrap();
    let ticket = place.queue_directory().join("00000000000000001-1");
    fs::write(&ticket, "pid 1 in /elsewhere: a waiting command\n").unwrap();
    let (mut newcomer, busy) = place.queue_up(&[], "go", "newcomer");
    assert!(busy.contains("no holder at this moment"), "{busy}");
    assert!(busy.contains("(1 exclusive, 0 shared)"), "{busy}");
    let own = place.tickets().pop().unwrap();
    place.wait_for_an_attempt(&own);
    assert!(!place.has("newcomer", "started"), "it jumped the queue");
    fs::remove_file(&ticket).unwrap();
    newcomer.succeed();
}

#[test]
fn an_expired_ticket_holds_nobody_up() {
    let place = Place::new();
    fs::create_dir(place.queue_directory()).unwrap();
    let ticket = place.queue_directory().join("00000000000000001-1");
    let minute = Duration::from_secs(60);
    // After the clock was set back, a ticket can be from the future.
    for time in [SystemTime::now() - minute, SystemTime::now() + minute] {
        fs::write(&ticket, "pid 1 in /elsewhere: a waiting command\n").unwrap();
        stamp(&ticket, time);
        let mut job = place.start(&[], "go", "past");
        job.succeed();
        assert!(!job.messages.contains("busy"), "{}", job.messages);
        assert!(!ticket.exists(), "the expired ticket was not cleared");
    }
}

#[test]
fn a_very_long_command_waits_with_a_ticket_that_says_its_kind() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let mut command = place.start_with("go", "long", &"\u{1f980}".repeat(5000));
    command.args(["more"; 100]);
    let mut words: Vec<_> = command.get_args().map(ToOwned::to_owned).collect();
    words.insert(0, "--shared".into());
    let mut command = place.tool();
    command.args(words);
    let mut long = Job::new(command);
    long.busy();
    let (mut next, busy) = place.queue_up(&[], "go", "next");
    assert!(busy.contains("(0 exclusive, 1 shared)"), "{busy}");
    place.let_go("first", first);
    long.succeed();
    next.succeed();
}

#[test]
fn a_killed_waiter_loses_its_place() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let (mut killed, _) = place.queue_up(&[], "go", "killed");
    killed.child.kill().unwrap();
    killed.finish();
    let tickets = place.tickets();
    assert_eq!(tickets.len(), 1, "a killed waiter cannot clean up");
    age(&tickets[0]);
    let (mut next, busy) = place.queue_up(&[], "go", "next");
    assert!(!busy.contains("ahead of you"), "{busy}");
    place.let_go("first", first);
    next.succeed();
    assert!(!place.has("killed", "started"));
}

#[test]
fn a_waiter_whose_parent_died_leaves_the_queue() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let mut words = place.helper("launch", "parent");
    words.push(place.tool().get_program().to_owned());
    words.extend(place.helper("go", "orphan"));
    let mut command = place.neutral(&words[0]);
    command.args(&words[1..]);
    command.env("MACHINE_LOCK_FILE", &place.lock);
    let mut parent = Job::new(command);
    parent.busy();
    parent.child.kill().unwrap();
    // The orphan writes to the same stream, so this waits for its end too.
    parent.finish();
    let messages = &parent.messages;
    assert!(
        messages.contains("is gone; leaving the queue"),
        "{messages}"
    );
    assert!(place.tickets().is_empty(), "the orphan left its ticket");
    place.let_go("first", first);
    place.start(&[], "go", "after").succeed();
    assert!(!place.has("orphan", "started"));
}

#[test]
fn a_waiter_whose_named_requester_died_ends_with_129() {
    let place = Place::new();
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
    waiter.busy();
    let ticket = place.tickets().pop().unwrap();
    place.wait_for_an_attempt(&ticket);
    requester.child.kill().unwrap();
    requester.child.wait().unwrap();
    waiter.exit_with(129);
    place.let_go("first", first);
    assert!(!place.has("unread", "started"));
}
