//! Unix: signals, and what a job has of its caller.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::Command;

use super::support::{OTHER_FILE, Watcher};
use crate::support::{Place, wait_until};

fn send(pid: i32, signal: i32) {
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

pub fn is_gone(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) != 0 }
}

#[test]
fn whatever_kills_run_or_its_group_the_job_goes_on_and_wait_answers() {
    let place = Place::for_jobs();
    let deaths = [
        (1, libc::SIGTERM, 1),
        (2, libc::SIGHUP, 1),
        (3, libc::SIGKILL, 1),
        // Everything in the group of `run`.
        (4, libc::SIGKILL, -1),
    ];
    for (id, signal, whom) in deaths {
        let name = format!("job{id}");
        let mut command = place.run(&[], "hold", &name);
        command.process_group(0);
        let mut watcher = Watcher::new(command);
        watcher.expect_line("running");
        place.wait_for(&name, "started");
        send(whom * watcher.child.id() as i32, signal);
        assert_eq!(watcher.finish().status, None);
        place
            .answer(&["wait", &id.to_string(), "--answer-in", "0s"])
            .expect(75, "running");
        place.release(&name);
        place.wait(id).expect(0, "passed");
        assert!(place.has(&name, "done"));
    }
}

#[test]
fn the_shell_of_a_call_is_not_the_session() {
    let place = Place::for_jobs();
    let run = place.run(&["--answer-in", "0s"], "hold", "job");
    let mut command = place.tool();
    // The shell ends at once, and this test is the one who owns the job.
    let words = [run.get_program()].into_iter().chain(run.get_args());
    let mut shell = Command::new("sh");
    shell.args(["-c", "\"$@\"; exit $?", "sh"]).args(words);
    for (name, value) in command.args(["status"]).get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    shell.current_dir(&place.root);
    Watcher::new(shell).finish().expect(75, "job 1");
    place.wait_for("job", "started");
    place.release("job");
    place.wait(1).expect(0, "passed");
}

#[test]
fn a_job_whose_supervisor_was_killed_is_interrupted() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&["--exclusive"], "job");
    send(
        place.job_record(1)["request"]["pid"].as_i64().unwrap() as i32,
        libc::SIGKILL,
    );
    let text = "job 1 interrupted · its supervisor disappeared; the result is unknown";
    watcher.finish().expect(125, text);
    let answer = place.wait(1);
    assert_eq!((answer.status, answer.text.trim_end()), (Some(125), text));
    // The command goes on and so keeps its place, until somebody cancels it.
    let command = place.wait_for("job", "started").pid;
    assert!(!is_gone(command));
    let next = Watcher::new(place.run(&["--try"], "go", "next")).finish();
    assert_eq!(next.status, Some(4));
    place.answer(&["cancel", "1"]).expect(0, "interrupted");
    wait_until("the command to end", || is_gone(command).then_some(()));
    let next = Watcher::new(place.run(&["--try"], "go", "next")).finish();
    next.expect(0, "passed");
}

#[test]
fn a_supervisor_that_is_told_to_end_ends_its_job_and_says_so() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&[], "job");
    send(
        place.job_record(1)["request"]["pid"].as_i64().unwrap() as i32,
        libc::SIGTERM,
    );
    watcher
        .finish()
        .expect(130, "because its supervisor was told to end");
    assert!(is_gone(place.wait_for("job", "started").pid));
}

#[test]
fn cancel_also_ends_a_command_that_does_not_listen_or_was_stopped() {
    let place = Place::for_jobs();
    let mut deaf = Watcher::new(place.run(&[], "stubborn", "deaf"));
    let mut asleep = place.hold_job(&[], "asleep");
    place.wait_for("deaf", "ready");
    send(
        place.wait_for("asleep", "started").pid as i32,
        libc::SIGSTOP,
    );
    place
        .answer(&["cancel", "1", "2"])
        .expect(0, "job 2 cancelled");
    deaf.finish().expect(130, "cancelled");
    asleep.finish().expect(130, "cancelled");
    for name in ["deaf", "asleep"] {
        assert!(is_gone(place.wait_for(name, "started").pid), "{name} lives");
    }
}

#[test]
fn ctrl_c_on_run_cancels_the_job() {
    let place = Place::for_jobs();
    let mut running = place.hold_job(&["--exclusive"], "running");
    let mut waiting = place.queue_job(&["--answer-in", "1h"], "go", "waiting");
    for watcher in [&mut waiting, &mut running] {
        send(watcher.child.id() as i32, libc::SIGINT);
        watcher
            .finish()
            .expect(130, "cancelled · by Ctrl-C · after ");
    }
    assert!(is_gone(place.wait_for("running", "started").pid));
    assert!(!place.has("waiting", "started"));
}

#[test]
fn ctrl_c_on_wait_only_ends_the_watching() {
    let place = Place::for_jobs();
    let mut job = place.hold_job(&[], "job");
    let mut command = place.tool();
    command.args(["wait", "1"]);
    let mut watcher = Watcher::new(command);
    send(watcher.child.id() as i32, libc::SIGINT);
    assert_eq!(watcher.finish().status, None);
    place.release("job");
    job.finish().expect(0, "passed");
}

#[test]
fn a_command_killed_by_a_signal_has_failed() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&[], "job");
    send(place.wait_for("job", "started").pid as i32, libc::SIGKILL);
    watcher.finish().expect(1, "failed · killed by SIGKILL · ");
    assert_eq!(place.job_record(1)["signal"], libc::SIGKILL);
}

#[test]
fn a_job_has_no_terminal_and_nothing_else_of_its_caller() {
    let place = Place::for_jobs();
    let mut command = place.run(&[], "look", "job");
    unsafe {
        command.pre_exec(|| {
            assert_eq!(libc::dup2(0, OTHER_FILE), OTHER_FILE);
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    Watcher::new(command).finish().expect(0, "passed");
    let log = place.answer(&["log", "1"]).text;
    let expected = "terminal: false\nthe caller's file: false\nHUP is ignored: false";
    assert!(log.contains(expected), "{log}");
}

#[test]
fn a_number_that_nobody_could_be_told_starts_no_job() {
    let place = Place::for_jobs();
    let mut command = place.tool();
    let words = place.run(&[], "go", "job");
    let words: Vec<_> = words.get_args().skip(1).map(ToOwned::to_owned).collect();
    let mut pipe = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    unsafe { libc::close(pipe[0]) };
    // The supervisor, whose `run` is gone.
    let out = unsafe { <std::process::Stdio as std::os::fd::FromRawFd>::from_raw_fd(pipe[1]) };
    let status = command
        .args(["__supervise", "null"])
        .args(words)
        .stdout(out)
        .status();
    assert!(status.unwrap().success());
    assert!(place.jobs().is_empty());
    assert!(!place.has("job", "started"));
}

#[test]
fn the_usual_pool_is_made_for_the_user_alone() {
    let place = Place::for_jobs();
    let mut command = place.run(&["--json"], "go", "job");
    command
        .env_remove("MACHINE_LOCK_DIR")
        .env_remove("XDG_STATE_HOME")
        .env("HOME", &place.root);
    let answer = Watcher::new(command).finish();
    let json: serde_json::Value = serde_json::from_str(&answer.text).unwrap();
    let log = std::path::Path::new(json["log"].as_str().unwrap());
    let pool = log.ancestors().nth(3).unwrap();
    assert!(pool.starts_with(&place.root) && pool.ends_with("machine-lock"));
    for private in [pool, log.parent().unwrap()] {
        let mode = std::fs::metadata(private).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}", private.display());
    }
}
