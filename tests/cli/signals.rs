//! Unix: signals, and a tool that is killed.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::thread::sleep;
use std::time::Duration;

use crate::support::{Job, Place, age};

fn send(pid: u32, signal: i32) {
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

fn ends_by(job: &mut Job, signal: i32) {
    let status = job.finish();
    assert_eq!(status.signal(), Some(signal), "{status}: {}", job.messages);
}

#[test]
fn when_the_tool_is_killed_its_command_keeps_the_lock_until_it_ends() {
    for options in [&[][..], &["--shared"]] {
        let place = Place::new();
        let mut first = place.hold(options, "first");
        send(first.child.id(), libc::SIGKILL);
        first.child.wait().unwrap();
        let (mut next, busy) = place.queue_up(&[], "go", "next");
        assert!(busy.contains("no longer running"), "{busy}");
        place.wait_for_an_attempt(&place.tickets()[0]);
        assert!(!place.has("next", "started"));
        place.release("first");
        next.succeed();
        place.assert_order("first", "next");
    }
}

#[test]
fn when_the_tool_and_its_command_are_killed_the_lock_is_free() {
    let place = Place::new();
    for name in ["a", "b"] {
        let job = place.hold(&["--shared"], name);
        send(job.child.id(), libc::SIGKILL);
        send(place.wait_for(name, "started").pid, libc::SIGKILL);
    }
    place.start(&[], "go", "after").succeed();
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
    place.start(&[], "go", "after").succeed();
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
    place.start(&[], "go", "after").succeed();
}

#[test]
fn a_command_that_goes_on_after_ctrl_c_keeps_its_tool_and_the_lock() {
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
fn a_signal_ends_a_waiter_and_its_ticket_goes_too() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let (mut waiter, _) = place.queue_up(&[], "go", "waiter");
        send(waiter.child.id(), signal);
        ends_by(&mut waiter, signal);
        assert!(place.tickets().is_empty(), "the waiter left its ticket");
    }
    place.let_go("first", first);
    assert!(!place.has("waiter", "started"));
}

fn suspend(pid: u32) {
    send(pid, libc::SIGSTOP);
    let mut state = 0;
    let stopped = unsafe { libc::waitpid(pid as i32, &mut state, libc::WUNTRACED) };
    assert!(stopped == pid as i32 && libc::WIFSTOPPED(state));
}

#[test]
fn a_waiter_that_wakes_after_its_time_gives_up_although_the_lock_is_free() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let (mut late, _) = place.queue_up(&["--timeout", "0.02"], "go", "late");
    suspend(late.child.id());
    // Longer than the 1.2 s that it may wait. Here time is what the test is about.
    sleep(Duration::from_millis(1300));
    place.let_go("first", first);
    send(late.child.id(), libc::SIGCONT);
    late.exit_with(124);
    assert!(!place.has("late", "started"));
}

#[test]
fn the_queue_passes_a_suspended_waiter_which_goes_on_when_it_wakes() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let (mut asleep, _) = place.queue_up(&[], "go", "asleep");
    let pid = asleep.child.id();
    suspend(pid);
    age(&place.tickets()[0]);
    let (mut next, _) = place.queue_up(&[], "go", "next");
    place.let_go("first", first);
    next.succeed();
    assert!(!place.has("asleep", "started"));
    send(pid, libc::SIGCONT);
    asleep.succeed();
    place.assert_order("next", "asleep");
}
