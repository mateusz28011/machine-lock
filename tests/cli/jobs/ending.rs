//! `cancel`, and what a command leaves behind.

use std::fs::File;
use std::time::{Duration, SystemTime};

use super::support::Watcher;
use crate::support::{Place, wait_until};

#[test]
fn cancel_ends_every_process_of_a_job_and_frees_its_place() {
    let place = Place::for_jobs();
    let mut watcher = Watcher::new(place.run(&["--exclusive"], "tree", "job"));
    place.wait_for("job-child", "started");
    let answer = place.answer(&["cancel", "1"]);
    answer.expect(0, "job 1 cancelled · by `machine-lock cancel` · after ");
    assert_eq!(answer.text.lines().count(), 1, "{answer:?}");
    watcher.finish().expect(130, "cancelled");
    place.wait(1).expect(130, "cancelled");
    let next = Watcher::new(place.run(&["--try"], "go", "next")).finish();
    next.expect(0, "passed");
    // Neither of the two ended by itself.
    place.release("job");
    place.release("job-child");
    assert!(!place.has("job", "done") && !place.has("job-child", "done"));
    #[cfg(unix)]
    for name in ["job", "job-child"] {
        let pid = place.wait_for(name, "started").pid;
        assert!(super::signals::is_gone(pid), "{name} lives");
    }
}

#[cfg(unix)]
#[test]
fn a_job_of_another_session_is_cancelled_only_with_force() {
    let place = Place::for_jobs();
    let mut command = place.run(&[], "hold", "job");
    // The first process lives as long as the machine, and is nobody's session here.
    command.env("MACHINE_LOCK_REQUESTER", "1");
    let mut watcher = Watcher::new(command);
    place.wait_for("job", "started");
    let refusal = place.refused(&["cancel", "1"], 2);
    assert!(
        refusal.contains("job 1 goes on: it belongs to another session, "),
        "{refusal}"
    );
    assert!(
        refusal.contains("machine-lock cancel --force 1"),
        "{refusal}"
    );
    let status = place.answer(&["status"]).text;
    assert!(status.contains("  1  slots=1  "), "{status}");
    // Whoever cannot be found has no jobs, and `--force` does not ask.
    let of_nobody = |words: &[&str]| {
        let mut command = place.tool();
        command
            .args(words)
            .env("MACHINE_LOCK_REQUESTER", "999999999");
        Watcher::new(command).finish()
    };
    assert_eq!(of_nobody(&["cancel", "1"]).status, Some(2));
    of_nobody(&["cancel", "--force", "1"])
        .expect(0, "job 1 cancelled · by `machine-lock cancel` · after ");
    watcher.finish().expect(130, "cancelled");
}

#[test]
fn a_job_that_prints_nothing_for_long_is_shown_as_silent() {
    let place = Place::for_jobs();
    let mut job = place.hold_job(&[], "job");
    let line = || place.answer(&["status"]).text;
    assert!(!line().contains("silent"), "{}", line());
    let log = File::options()
        .append(true)
        .open(place.pool.join("jobs/1/log"))
        .unwrap();
    log.set_modified(SystemTime::now() - Duration::from_secs(25 * 60))
        .unwrap();
    // It has only waited so long, and just begun.
    assert!(!line().contains("silent"), "{}", line());
    let path = place.pool.join("requests/1.json");
    let record = std::fs::read_to_string(&path).unwrap();
    let mut record: serde_json::Value = serde_json::from_str(&record).unwrap();
    let hour = 60 * 60 * 1000;
    record["granted_at"] = (record["granted_at"].as_u64().unwrap() - hour).into();
    std::fs::write(&path, record.to_string()).unwrap();
    assert!(line().contains(", silent for 25m)"), "{}", line());
    place.release("job");
    job.finish().expect(0, "passed");
}

#[test]
fn cancel_takes_a_waiting_job_out_of_the_queue() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--exclusive"], "first");
    let mut second = place.queue_job(&["--exclusive"], "go", "second");
    let mut third = place.queue_job(&[], "go", "third");
    place
        .answer(&["cancel", "2"])
        .expect(0, "job 2 cancelled · ");
    second.finish().expect(130, "cancelled");
    place.release("first");
    first.finish().expect(0, "passed");
    third.finish().expect(0, "passed");
    assert!(!place.has("second", "started"));
}

#[test]
fn cancel_takes_several_jobs_and_leaves_those_that_are_over() {
    let place = Place::for_jobs();
    Watcher::new(place.run(&[], "go", "over")).finish();
    let mut a = place.hold_job(&[], "a");
    let mut b = place.hold_job(&[], "b");
    let answer = place.answer(&["cancel", "3", "1", "2"]);
    assert_eq!(answer.status, Some(0));
    let states: Vec<_> = answer
        .text
        .lines()
        .map(|line| line.split(' ').take(3).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(
        states,
        ["job 3 cancelled", "job 1 passed", "job 2 cancelled"]
    );
    a.finish().expect(130, "cancelled");
    b.finish().expect(130, "cancelled");
}

#[test]
fn what_a_job_left_behind_keeps_neither_its_place_nor_its_log() {
    let place = Place::for_jobs();
    let mut job = Watcher::new(place.run(&["--exclusive"], "serve", "job"));
    job.finish().expect(0, "passed");
    // As if it had ended long ago.
    let folder = place.pool.join("jobs/1");
    let record = File::options()
        .write(true)
        .open(folder.join("record.json"))
        .unwrap();
    let long_ago = SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
    record.set_modified(long_ago).unwrap();
    drop(record);
    let next = Watcher::new(place.run(&["--try", "--exclusive"], "go", "next")).finish();
    next.expect(0, "passed");
    wait_until("the old job to go", || (!folder.exists()).then_some(()));
    assert!(!place.has("job-left", "done"));
    place.release("job-left");
    place.wait_for("job-left", "done");
}
