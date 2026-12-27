//! Commands that are killed or stopped at any point, and what they leave in the pool.

use std::fs::{self, File};
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::support::{Job, Place};

/// Writes the files of a command as if a machine-lock had. The lease is locked for as long as the
/// returned file is open.
pub fn plant(place: &Place, id: u64, record: Option<&str>) -> File {
    fs::create_dir_all(place.requests()).unwrap();
    let lease = File::create(place.requests().join(format!("{id}.lease"))).unwrap();
    lease.lock().unwrap();
    if let Some(record) = record {
        fs::write(place.requests().join(format!("{id}.json")), record).unwrap();
    }
    lease
}

pub fn record(id: u64, state: &str, need: serde_json::Value) -> serde_json::Value {
    json!({
        "id": id, "state": state, "need": need, "priority": 0, "passed": 0, "project": "/p",
        "folder": "/p", "words": ["planted"], "pid": std::process::id(), "queued_at": 0,
    })
}

#[test]
fn what_a_killed_command_left_is_cleared_by_the_next_one() {
    let place = Place::new();
    let running = record(3, "running", json!("exclusive")).to_string();
    // Killed before its record was there, while it was written, while it waited, while it ran, and
    // while its files were removed.
    drop(plant(&place, 1, None));
    drop(plant(&place, 2, None));
    fs::write(place.requests().join("2.new"), &running[..40]).unwrap();
    drop(plant(&place, 3, Some(&running)));
    let waiting = record(4, "waiting", json!("exclusive")).to_string();
    drop(plant(&place, 4, Some(&waiting)));
    fs::write(place.requests().join("5.json"), "half a rec").unwrap();
    // Killed while a number was taken, and before that.
    fs::write(place.pool.join("next-id.new"), "").unwrap();
    fs::write(place.pool.join("next-id"), "").unwrap();

    let mut next = place.start(&["--exclusive"], "go", "next");
    next.succeed();
    assert_eq!(next.messages, "");
    let held = place.told("next", "MACHINE_LOCK_INSIDE");
    assert!(held.starts_with("6:"), "a number was given again: {held}");
    place.assert_empty();
}

#[test]
fn a_pass_that_breaks_off_has_started_the_first_ones_first() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut low, _) = place.queue_up(&[], "go", "low");
    let (mut high, _) = place.queue_up(&["--priority", "1"], "go", "high");
    // With this in its way nothing can be written about the one that came earlier.
    let obstacle = place.requests().join("2.new");
    fs::create_dir(&obstacle).unwrap();
    place.set("slots", "3");
    high.succeed();
    assert!(!place.has("low", "started"));
    fs::remove_dir(&obstacle).unwrap();
    low.succeed();
    place.let_go("first", first);
}

#[test]
fn a_number_that_may_have_been_given_already_is_not_given() {
    let place = Place::new();
    place.start(&[], "go", "first").succeed();
    let next = place.pool.join("next-id");
    // It is there, and nobody can say what it says.
    fs::rename(&next, place.root.join("moved")).unwrap();
    fs::hard_link(place.root.join("moved"), &next).unwrap();
    let errors = place.refused(&["some-program"], 2);
    let expected = format!("{}: not a regular file", next.display());
    assert!(errors.contains(&expected), "{errors}");

    fs::remove_file(&next).unwrap();
    fs::write(&next, u64::MAX.to_string()).unwrap();
    let errors = place.refused(&["some-program"], 2);
    assert!(errors.contains("no number is left"), "{errors}");

    // What is no number at all says nothing, and the numbers that are still known do.
    let running = record(41, "running", json!({ "use": { "gpu": 1 } })).to_string();
    let _lease = plant(&place, 41, Some(&running));
    fs::write(&next, [0xff, 0xfe, 0]).unwrap();
    place.start(&[], "go", "second").succeed();
    let held = place.told("second", "MACHINE_LOCK_INSIDE");
    assert!(held.starts_with("42:"), "{held}");
}

#[test]
fn a_refused_command_has_not_started() {
    let place = Place::new();
    let mut refused = record(1, "refused", json!({ "use": { "gpu": 3 } }));
    refused["reason"] = json!("it asks for too much");
    let _lease = plant(&place, 1, Some(&refused.to_string()));
    place.pass();
    let errors = place.refused(&["priority", "1", "5"], 2);
    let expected = "1 can never start any more: it asks for too much";
    assert!(errors.contains(expected), "{errors}");
}

#[test]
fn a_live_record_that_cannot_be_read_lets_nobody_start() {
    for planted in [
        None,
        Some("half a rec"),
        // What a later version may ask for.
        Some(r#"{"id": 1, "state": "running", "need": {"some": "of it"}}"#),
    ] {
        let place = Place::new();
        let lease = plant(&place, 1, planted);
        let (mut waiter, report) = place.queue_up(&[], "go", "waiter");
        let expected = "nothing can start until command 1 has ended, because ";
        assert!(report.contains(expected), "{report}");
        let status = place.ask(&["status"]);
        assert!(status.contains(&format!("problem: {expected}")), "{status}");
        assert!(!place.has("waiter", "started"));
        drop(lease);
        waiter.succeed();
        place.assert_empty();
    }
}

#[test]
fn what_a_newer_version_wrote_into_a_record_stays() {
    let place = Place::with("slots 1");
    let mut planted = record(1, "waiting", json!({ "use": { "slots": 1 } }));
    planted["colour"] = json!({ "of": "the later version" });
    let _lease = plant(&place, 1, Some(&planted.to_string()));
    place.pass();
    let records = place.records();
    assert_eq!(records[0]["state"], "running");
    assert_eq!(records[0]["colour"], planted["colour"]);
}

#[test]
fn a_pool_of_a_newer_version_is_refused() {
    let place = Place::new();
    place.start(&[], "go", "first").succeed();
    fs::write(place.pool.join("version"), "3\n").unwrap();
    for args in [&["status"][..], &["set", "slots", "9"], &["some-program"]] {
        let errors = place.refused(args, 2);
        assert!(errors.contains("it is of version 3"), "{errors}");
    }
    fs::write(place.pool.join("version"), "1\n").unwrap();
    fs::write(place.pool.join("settings.toml"), "version = 2\n").unwrap();
    let errors = place.refused(&["some-program"], 2);
    assert!(
        errors.contains("settings.toml: it is of version 2"),
        "{errors}"
    );
}

#[test]
fn a_waiter_whose_record_is_gone_leaves_and_holds_nobody_up() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut robbed, _) = place.queue_up(&[], "go", "robbed");
    let (mut next, _) = place.queue_up(&[], "go", "next");
    fs::remove_file(place.requests().join("2.json")).unwrap();
    robbed.exit_with(2);
    assert!(
        robbed.messages.contains("2 left the queue"),
        "{}",
        robbed.messages
    );
    place.let_go("first", first);
    next.succeed();
    assert!(!place.has("robbed", "started"));
}

/// The test itself has the mutex, as a process has that was stopped in the middle of a pass.
#[test]
fn while_the_pool_is_locked_commands_end_and_status_answers() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut next, _) = place.queue_up(&[], "go", "next");
    let mutex = File::options()
        .read(true)
        .write(true)
        .open(place.pool.join("mutex"))
        .unwrap();
    mutex.lock().unwrap();
    let status = place.ask(&["status"]);
    assert!(status.contains(" has kept the pool "), "{status}");
    assert!(status.contains("running:\n"), "{status}");
    place.let_go("first", first);
    assert!(!place.has("next", "started"));
    drop(mutex);
    next.succeed();
    place.assert_order("first", "next");
    place.assert_empty();
}

/// Kills machine-locks at random moments while many of them come and go. Afterwards the others have
/// run, never more at once than there is room for, and the pool is as good as new.
#[test]
fn a_pool_survives_whatever_is_killed_in_it() {
    let place = Place::with("slots 2\nqueue.backfill true");
    let mut seed: u64 = 88172645463325252;
    let mut random = |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    let mut survivors = Vec::new();
    let names: Vec<_> = (0..45).map(|number| format!("storm{number}")).collect();
    for (number, name) in names.iter().enumerate() {
        let options = ["--exclusive"];
        let options = &options[..usize::from(random(4) == 0)];
        let mut job = place.start(options, "go", name);
        if number % 3 == 0 {
            survivors.push(job);
            continue;
        }
        // From the first instruction to well after its start, most often in the first pass.
        thread::sleep(Duration::from_micros(random(15_000)));
        job.child.kill().unwrap();
        job.child.wait().unwrap();
    }
    survivors.iter_mut().for_each(Job::succeed);
    let mut last = place.start(&["--exclusive"], "go", "last");
    last.succeed();
    place.assert_empty();

    let times = |name: &String| {
        // A killed tool may have taken its command with it, which then has no end.
        let is_whole = place.has(name, "started") && place.has(name, "done");
        is_whole.then(|| {
            let [start, end] = ["started", "done"].map(|event| place.wait_for(name, event).time);
            (start, end)
        })
    };
    let runs: Vec<_> = names.iter().filter_map(times).collect();
    assert!(runs.len() >= survivors.len());
    for (start, _) in &runs {
        let beside = runs.iter().filter(|(a, b)| a <= start && start < b);
        assert!(
            beside.count() <= 2,
            "more ran at once than there is room for"
        );
    }
}

#[cfg(unix)]
mod stopped {
    use super::*;
    use crate::signals::{send, suspend};
    use crate::support::{now, wait_until};

    #[test]
    fn a_stopped_command_that_gets_its_place_keeps_it_and_blocks_only_its_own_share() {
        let place = Place::with("resources.gpu 1\nslots 1");
        let options = ["--use", "gpu,slots"];
        let first = place.hold(&options, "first");
        let (mut asleep, _) = place.queue_up(&["--use", "gpu"], "go", "asleep");
        suspend(asleep.child.id());
        let (mut next, _) = place.queue_up(&["--use", "gpu"], "go", "next");
        place.let_go("first", first);
        // It cannot notice, and yet the place is its own.
        assert_eq!(place.record("asleep").unwrap()["state"], "running");
        place.assert_waits("next");
        place.start(&[], "go", "other").succeed();
        assert!(!place.has("asleep", "started"));
        send(asleep.child.id(), libc::SIGCONT);
        asleep.succeed();
        next.succeed();
        place.assert_order("asleep", "next");
    }

    #[test]
    fn a_command_killed_before_it_noticed_its_place_frees_it() {
        let place = Place::with("slots 1");
        let first = place.hold(&[], "first");
        let (mut killed, _) = place.queue_up(&[], "go", "killed");
        suspend(killed.child.id());
        let (mut next, _) = place.queue_up(&[], "go", "next");
        place.let_go("first", first);
        assert_eq!(place.record("killed").unwrap()["state"], "running");
        killed.child.kill().unwrap();
        next.succeed();
        assert!(!place.has("killed", "started"));
        place.assert_empty();
    }

    #[test]
    fn a_command_does_not_take_the_place_of_another_one_in_a_new_pool() {
        let place = Place::with("slots 1");
        let first = place.hold(&[], "first");
        let (mut asleep, _) = place.queue_up(&[], "go", "asleep");
        suspend(asleep.child.id());
        fs::remove_dir_all(&place.pool).unwrap();
        // In the new pool there are at least two slots, and the numbers start again.
        let others = ["one", "two"].map(|name| place.hold(&[], name));
        assert_eq!(place.id("two"), "2");
        send(asleep.child.id(), libc::SIGCONT);
        asleep.exit_with(2);
        let expected = "2 left the queue, because its files in the pool";
        assert!(asleep.messages.contains(expected), "{}", asleep.messages);
        assert!(!place.has("asleep", "started"));
        for (name, job) in ["one", "two"].into_iter().zip(others) {
            place.let_go(name, job);
        }
        place.let_go("first", first);
    }

    #[test]
    fn a_stopped_command_in_the_queue_keeps_its_turn() {
        let place = Place::with("slots 1");
        let first = place.hold(&[], "first");
        let (mut asleep, _) = place.queue_up(&["--timeout", "0.2s"], "go", "asleep");
        suspend(asleep.child.id());
        // Its time runs out meanwhile, which it finds when it goes on.
        wait_until("its time to run out", || {
            let queued = place.record("asleep")?["queued_at"].as_u64()?;
            (now() / 1_000_000 > u128::from(queued) + 300).then_some(())
        });
        place.assert_waits("asleep");
        send(asleep.child.id(), libc::SIGCONT);
        asleep.exit_with(124);
        place.let_go("first", first);
        assert!(!place.has("asleep", "started"));
    }
}

#[test]
fn old_waiters_can_finish_before_the_pool_excludes_legacy_schedulers() {
    let place = Place::with("slots 2");
    let version = place.pool.join("version");
    fs::write(&version, "1\n").unwrap();
    let old = record(1, "waiting", json!({"use":{"slots":1}}));
    let lease = plant(&place, 1, Some(&old.to_string()));
    let error = place.refused(&["--lock-path", "out", "never"], 2);
    assert!(error.contains("old queue"), "{error}");
    assert_eq!(fs::read_to_string(&version).unwrap().trim(), "1");
    drop(lease);
    let holder = place.hold(&["--lock-path", "out"], "holder");
    assert_eq!(fs::read_to_string(&version).unwrap().trim(), "2");
    place.let_go("holder", holder);
}
