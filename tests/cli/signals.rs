//! Unix: signals, and a tool that is killed.

use std::os::unix::process::{CommandExt, ExitStatusExt};

use crate::support::{Job, Place};

pub fn send(pid: u32, signal: i32) {
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

fn ends_by(job: &mut Job, signal: i32) {
    let status = job.finish();
    assert_eq!(status.signal(), Some(signal), "{status}: {}", job.messages);
}

#[test]
fn when_the_tool_is_killed_its_command_keeps_the_place_until_it_ends() {
    let place = Place::with("slots 1");
    let mut first = place.hold(&[], "first");
    send(first.child.id(), libc::SIGKILL);
    first.child.wait().unwrap();
    let (mut next, _) = place.queue_up(&[], "go", "next");
    let status = place.ask(&["status"]);
    assert!(status.contains("its machine-lock is gone"), "{status}");
    place.assert_waits("next");
    place.release("first");
    next.succeed();
    place.assert_order("first", "next");
    place.assert_empty();
}

#[test]
fn when_the_tool_and_its_command_are_killed_the_place_is_free() {
    let place = Place::with("slots 2");
    for name in ["a", "b"] {
        let job = place.hold(&[], name);
        send(job.child.id(), libc::SIGKILL);
        send(place.wait_for(name, "started").pid, libc::SIGKILL);
    }
    place.start(&["--exclusive"], "go", "after").succeed();
}

#[test]
fn a_command_killed_by_a_signal_ends_the_tool_by_the_same_signal() {
    let place = Place::new();
    for signal in [libc::SIGTERM, libc::SIGKILL, libc::SIGINT] {
        let name = format!("killed{signal}");
        let mut job = place.hold(&[], &name);
        send(place.wait_for(&name, "started").pid, signal);
        ends_by(&mut job, signal);
    }
    place.start(&["--exclusive"], "go", "after").succeed();
}

#[test]
fn the_tool_leaves_interrupts_to_the_command_and_passes_on_term_and_hup() {
    let place = Place::new();
    let patient = place.hold(&[], "patient");
    send(patient.child.id(), libc::SIGINT);
    send(patient.child.id(), libc::SIGQUIT);
    place.let_go("patient", patient);

    for signal in [libc::SIGTERM, libc::SIGHUP] {
        let name = format!("told{signal}");
        let mut job = place.hold(&[], &name);
        send(job.child.id(), signal);
        ends_by(&mut job, signal);
        assert!(!place.has(&name, "done"));
    }
}

#[test]
fn ctrl_c_ends_the_command_and_then_the_tool() {
    let place = Place::new();
    let mut command = place.tool();
    command.args(place.helper("hold", "first")).process_group(0);
    let mut job = Job::new(command);
    place.wait_for("first", "started");
    // A terminal signals the whole group.
    let group = -(job.child.id() as i32);
    assert_eq!(unsafe { libc::kill(group, libc::SIGINT) }, 0);
    ends_by(&mut job, libc::SIGINT);
    assert!(!place.has("first", "done"));
    place.start(&["--exclusive"], "go", "after").succeed();
}

#[test]
fn a_command_that_goes_on_after_ctrl_c_keeps_its_tool_and_its_place() {
    let place = Place::new();
    let mut command = place.start_with("insist", "first", "7");
    command.process_group(0);
    let job = Job::new(command);
    place.wait_for("first", "ready");
    let group = -(job.child.id() as i32);
    assert_eq!(unsafe { libc::kill(group, libc::SIGINT) }, 0);
    place.assert_goes_on("first", job, 7);
}

#[test]
fn a_signal_that_the_caller_ignores_stays_ignored() {
    let place = Place::new();
    let mut command = place.tool();
    command.args(place.helper("hold", "kept"));
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let job = Job::new(command);
    let command = place.wait_for("kept", "started").pid;
    send(job.child.id(), libc::SIGHUP);
    send(command, libc::SIGHUP);
    place.let_go("kept", job);
}

#[test]
fn a_signal_ends_a_waiter_and_its_record_goes_too() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let (mut waiter, _) = place.queue_up(&[], "go", "waiter");
        send(waiter.child.id(), signal);
        ends_by(&mut waiter, signal);
        assert_eq!(place.records().len(), 1, "the waiter left its record");
    }
    place.let_go("first", first);
    assert!(!place.has("waiter", "started"));
}

pub fn suspend(pid: u32) {
    send(pid, libc::SIGSTOP);
    let mut state = 0;
    let stopped = unsafe { libc::waitpid(pid as i32, &mut state, libc::WUNTRACED) };
    assert!(stopped == pid as i32 && libc::WIFSTOPPED(state));
}

/// Ctrl-Z must not stop a command while it has the mutex, or it would hold up everybody.
#[test]
fn a_waiter_that_the_terminal_stops_does_not_hold_up_the_others() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut asleep, _) = place.queue_up(&[], "go", "asleep");
    for _ in 0..20 {
        send(asleep.child.id(), libc::SIGTSTP);
        // This needs the mutex, and fails if it does not get it.
        place.pass();
        send(asleep.child.id(), libc::SIGCONT);
    }
    place.let_go("first", first);
    asleep.succeed();
}
