//! Who may die, and what becomes of the job then.

use std::io::{Read, read_to_string};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::thread;

use super::support::Watcher;
use crate::support::{HANG, Place};

/// Runs the command below a helper, which owns the job. On Unix there is a shell between them.
pub fn owned(place: &Place, command: &Command) -> Watcher {
    let words = place.helper("launch", "owner");
    let mut owner = Command::new(&words[0]);
    owner.args(&words[1..]);
    if cfg!(unix) {
        owner.args(["sh", "-c", "\"$@\"; exit $?", "sh"]);
    }
    owner.arg(command.get_program()).args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => owner.env(name, value),
            None => owner.env_remove(name),
        };
    }
    owner.current_dir(&place.root);
    Watcher::new(owner)
}

/// Reads both pipes of a call to their end, as the shell of an agent does before it goes on.
fn read_to_the_end(call: &mut Child) {
    let (sender, ended) = channel();
    let pipes: [Box<dyn Read + Send>; 2] = [
        Box::new(call.stdout.take().unwrap()),
        Box::new(call.stderr.take().unwrap()),
    ];
    for pipe in pipes {
        let sender = sender.clone();
        thread::spawn(move || sender.send(read_to_string(pipe)));
    }
    for _ in 0..2 {
        let text = ended.recv_timeout(HANG);
        text.expect("nobody has the pipe any more").unwrap();
    }
}

#[test]
fn whoever_reads_the_pipes_of_run_does_not_wait_for_the_job() {
    let place = Place::for_jobs();
    for (id, is_killed) in [(1, false), (2, true)] {
        let name = format!("job{id}");
        let options: &[&str] = if is_killed {
            &[]
        } else {
            &["--answer-in", "0s"]
        };
        let mut call = place.run(options, "tree", &name);
        call.stdin(Stdio::piped());
        call.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut call = call.spawn().unwrap();
        place.wait_for(&format!("{name}-child"), "started");
        if is_killed {
            call.kill().unwrap();
        }
        read_to_the_end(&mut call);
        let status = call.wait().unwrap();
        assert!(is_killed || status.code() == Some(75), "{status}");
        assert!(!place.has(&name, "done"), "the job runs");
        place.release(&name);
        place.release(&format!("{name}-child"));
        place.wait(id).expect(0, "passed");
        place.wait_for(&format!("{name}-child"), "done");
    }
}

#[test]
fn a_waiting_job_keeps_its_place_when_run_is_killed() {
    let place = Place::for_jobs();
    let mut first = place.hold_job(&["--exclusive"], "first");
    let mut second = place.queue_job(&[], "go", "second");
    second.child.kill().unwrap();
    place.release("first");
    first.finish().expect(0, "passed");
    place.wait(2).expect(0, "passed");
}

/// An agent on Windows stops a call together with all processes below it, which it finds by their parents.
#[cfg(windows)]
#[test]
fn jobs_go_on_when_run_is_killed_with_all_processes_below_it() {
    let place = Place::for_jobs();
    let mut running = place.hold_job(&["--exclusive"], "running");
    let mut waiting = place.queue_job(&[], "go", "waiting");
    for call in [&mut running, &mut waiting] {
        let mut kill = Command::new("taskkill");
        kill.args(["/T", "/F", "/PID", &call.child.id().to_string()]);
        let killed = kill.output().unwrap();
        assert!(killed.status.success(), "{killed:?}");
        call.child.wait().unwrap();
    }
    place.release("running");
    place.wait(1).expect(0, "passed");
    place.wait(2).expect(0, "passed");
}

#[test]
fn a_job_ends_with_the_session_that_started_it() {
    let place = Place::for_jobs();
    let mut session = owned(&place, &place.run(&["--exclusive"], "tree", "job"));
    session.expect_line("running");
    place.wait_for("job-child", "started");
    let mut waiting = owned(&place, &place.run(&[], "go", "never"));
    waiting.expect_line("waiting");
    // Nobody asks for their status yet, and still they count as gone.
    for session in [&mut session, &mut waiting] {
        session.child.kill().unwrap();
    }
    let reason = "cancelled · because its session ended · after ";
    place.wait(1).expect(130, reason);
    place.wait(2).expect(130, reason);
    let answer = place.wait(1).text;
    assert!(
        answer.contains("machine-lock run --outlive-session"),
        "{answer}"
    );
    #[cfg(unix)]
    for name in ["job", "job-child"] {
        super::signals::assert_ends(name, place.wait_for(name, "started").pid);
    }
    assert!(!place.has("never", "started"));
    let owner = format!(" {})", session.child.id());
    let log = place.answer(&["log", "1", "--tail", "1"]).text;
    assert!(log.contains(&owner), "{log}");
}

#[test]
fn a_job_outlives_its_session_on_request() {
    let place = Place::for_jobs();
    let mut session = owned(&place, &place.run(&["--outlive-session"], "hold", "job"));
    session.expect_line("running");
    place.wait_for("job", "started");
    let mut other = owned(&place, &place.run(&[], "hold", "other"));
    place.wait_for("other", "started");
    session.child.kill().unwrap();
    other.child.kill().unwrap();
    // The other one shows that the end of a session was noticed.
    place.wait(2).expect(130, "session ended");
    place.release("job");
    place.wait(1).expect(0, "passed");
}
