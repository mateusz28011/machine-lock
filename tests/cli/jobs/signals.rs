//! Unix: signals, and what a job has of its caller.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use super::beside::around;
use super::support::{Answer, OTHER_FILE, Watcher};
use super::within::assert_nothing_goes_on;
use crate::support::{Job, Place, wait_until};

fn send(pid: i32, signal: i32) {
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
}

pub fn is_gone(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) != 0 }
}

/// Of a process whose parent has ended. For a moment after its end the system still finds it.
pub fn assert_ends(name: &str, pid: u32) {
    wait_until(&format!("the end of {name}"), || is_gone(pid).then_some(()));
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

/// A process that does nothing until this is dropped, which happens also when the test fails.
struct Paused(i32);

impl Paused {
    fn new(pid: i32) -> Self {
        send(pid, libc::SIGSTOP);
        Paused(pid)
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        // It may have been killed.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

fn supervisor(place: &Place, id: u64) -> i32 {
    let record = place.job_record(id);
    record["request"]["pid"].as_i64().unwrap() as i32
}

/// Runs `cancel ID` and returns its answer and its errors.
fn cancel(place: &Place, id: u64) -> (Answer, String) {
    let errors = place.marker("cancel", "errors");
    let mut command = place.tool();
    command.args(["cancel", &id.to_string()]);
    command.stderr(fs::File::create(&errors).unwrap());
    let answer = Watcher::new(command).finish();
    (answer, fs::read_to_string(errors).unwrap())
}

#[test]
fn a_job_whose_supervisor_was_killed_is_interrupted() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&["--exclusive"], "job");
    send(supervisor(&place, 1), libc::SIGKILL);
    let text = "job 1 interrupted · nobody knows its result · look at machine-lock status before \
                you start it again";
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
fn a_job_of_another_session_stays_theirs_without_its_supervisor() {
    let place = Place::for_jobs();
    let mut command = place.run(&[], "hold", "job");
    // The first process lives as long as the machine, and is nobody's session here.
    command.env("MACHINE_LOCK_REQUESTER", "1");
    let mut watcher = Watcher::new(command);
    let command = place.wait_for("job", "started").pid;
    wait_until("the last word before the end", || {
        place.job_record(1)["process"].is_object().then_some(())
    });
    send(supervisor(&place, 1), libc::SIGKILL);
    watcher.finish().expect(125, "interrupted");
    let (answer, errors) = cancel(&place, 1);
    assert_eq!(answer.status, Some(2), "{errors}");
    assert!(errors.contains("it belongs to another session"), "{errors}");
    // The same for a command that has closed everything it was given, and so has lost its place.
    fs::remove_file(place.requests().join("1.lease")).unwrap();
    assert_eq!(cancel(&place, 1).0.status, Some(2));
    assert!(!is_gone(command));
    let answer = place.answer(&["cancel", "--force", "1"]);
    answer.expect(0, "interrupted");
    wait_until("the command to end", || is_gone(command).then_some(()));
    // Nothing is left that could be somebody's.
    cancel(&place, 1).0.expect(0, "interrupted");
}

#[test]
fn cancel_does_not_say_that_all_is_well_while_somebody_keeps_the_place() {
    let place = Place::for_jobs();
    let mut watcher = Watcher::new(place.run(&["--exclusive"], "tree", "job"));
    let child = place.wait_for("job-child", "started").pid;
    send(supervisor(&place, 1), libc::SIGKILL);
    // The first process of the command is gone, so its number could be that of another one by now.
    send(place.wait_for("job", "started").pid as i32, libc::SIGKILL);
    watcher.finish().expect(125, "interrupted");
    let (answer, errors) = cancel(&place, 1);
    answer.expect(
        2,
        "interrupted · nobody knows its result · some of its processes did not end",
    );
    let lease = place.requests().join("1.lease");
    let expected = format!("to see them: lsof '{}'", lease.display());
    assert!(errors.contains(&expected), "{errors}");
    assert!(!is_gone(child));
    place.release("job-child");
    place.wait_for("job-child", "done");
    wait_until("the child to end", || is_gone(child).then_some(()));
    let (answer, errors) = cancel(&place, 1);
    answer.expect(0, "interrupted · nobody knows its result · look at");
    assert_eq!(errors, "");
}

#[test]
fn cancel_says_so_when_it_does_not_know_the_command_of_a_killed_supervisor() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&[], "job");
    send(supervisor(&place, 1), libc::SIGKILL);
    watcher.finish().expect(125, "interrupted");
    // As if it had been killed right after it started the command.
    let mut record = place.job_record(1);
    record["process"] = serde_json::Value::Null;
    fs::write(place.pool.join("jobs/1/record.json"), record.to_string()).unwrap();
    let (answer, _) = cancel(&place, 1);
    answer.expect(2, "some of its processes did not end");
    place.release("job");
    place.wait_for("job", "done");
    let command = place.wait_for("job", "started").pid;
    wait_until("the command to end", || is_gone(command).then_some(()));
    cancel(&place, 1).0.expect(0, "interrupted");
}

#[test]
fn a_supervisor_killed_while_it_is_asked_to_cancel_leaves_nothing_behind() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&[], "job");
    let mut other = place.hold_job(&[], "other");
    // Until then nobody but it knows the process of the command.
    wait_until("the last word before the end", || {
        place.job_record(1)["process"].is_object().then_some(())
    });
    // It hears of the request and cannot follow it.
    let _paused = Paused::new(supervisor(&place, 1));
    let mut command = place.tool();
    command.args(["cancel", "1", "2"]);
    let mut canceller = Watcher::new(command);
    let request = place.pool.join("jobs/1/cancel");
    wait_until("the request", || request.exists().then_some(()));
    send(supervisor(&place, 1), libc::SIGKILL);
    let answer = canceller.finish();
    answer.expect(0, "job 2 cancelled");
    assert!(answer.text.contains("job 1 interrupted"), "{answer:?}");
    assert_ends("job", place.wait_for("job", "started").pid);
    watcher.finish().expect(125, "interrupted");
    other.finish().expect(130, "cancelled");
}

/// The outer command has ended, and the inner job could not notice it yet.
#[test]
fn a_job_inside_keeps_the_place_of_a_command_that_has_ended() {
    let place = Place::with("slots 2\njobs.stop_after 0.3s");
    let options = ["--outlive-session", "--answer-in", "0s"];
    let inner = place.run(&options, "hold", "inner");
    let script = "\"$@\"; while [ ! -e go-on ]; do sleep 0.01; done";
    let mut outer = place.tool();
    outer.args(["--use", "slots=2", "sh", "-c", script, "sh"]);
    outer.arg(inner.get_program()).args(inner.get_args());
    let mut outer = Job::new(outer);
    place.wait_for("inner", "started");
    let paused = Paused::new(supervisor(&place, 2));
    let (mut next, _) = place.queue_up(&["--exclusive"], "go", "next");
    fs::write(place.root.join("go-on"), "").unwrap();
    outer.succeed();
    place.assert_waits("next");
    let status = place.ask(&["status"]);
    let note = "it still runs and keeps the place of 1, which has ended";
    assert!(status.contains(note), "{status}");
    assert!(status.contains("slots 2 of 2"), "{status}");
    drop(paused);
    next.succeed();
    place.wait(2).expect(130, "because command 1, around it");
}

/// Its command goes on without anybody who would end it.
#[test]
fn cancel_names_a_job_inside_whose_supervisor_was_killed() {
    let place = Place::for_jobs();
    let inner = place.run(&[], "hold", "inner");
    let mut outer = Watcher::new(around(place.run(&[], "launch", "outer"), &inner));
    place.wait_for("inner", "started");
    wait_until("the last word before the end", || {
        place.job_record(2)["process"].is_object().then_some(())
    });
    send(supervisor(&place, 2), libc::SIGKILL);
    let (answer, errors) = cancel(&place, 1);
    answer.expect(2, "some of its processes did not end");
    let expected = "machine-lock: what was started inside job 1 still runs: job 2 (machine-lock \
                    cancel 2)\n";
    assert_eq!(errors, expected);
    outer.finish();
    assert_eq!(place.live(), [2]);
    cancel(&place, 2).0.expect(0, "job 2 interrupted");
    let command = place.wait_for("inner", "started").pid;
    wait_until("the command to end", || is_gone(command).then_some(()));
    let (_, errors) = cancel(&place, 1);
    assert_eq!(errors, "");
}

#[test]
fn cancel_of_a_job_whose_supervisor_was_killed_also_ends_what_is_inside() {
    let place = Place::for_jobs();
    let inner = place.run(&["--outlive-session"], "stubborn", "inner");
    let mut outer = Watcher::new(around(place.run(&[], "launch", "outer"), &inner));
    place.wait_for("inner", "ready");
    wait_until("the last word before the end", || {
        place.job_record(1)["process"].is_object().then_some(())
    });
    send(supervisor(&place, 1), libc::SIGKILL);
    outer.finish().expect(125, "interrupted");
    let (answer, errors) = cancel(&place, 1);
    answer.expect(0, "job 1 interrupted");
    assert_eq!(errors, "");
    assert_nothing_goes_on(&place, "inner");
}

#[test]
fn a_supervisor_that_is_told_to_end_ends_its_job_and_says_so() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&[], "job");
    send(supervisor(&place, 1), libc::SIGTERM);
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

/// To Linux it looks like one that has ended.
#[cfg(target_os = "linux")]
#[test]
fn cancel_also_ends_a_command_whose_first_thread_has_ended() {
    let place = Place::for_jobs();
    let mut watcher = Watcher::new(place.run(&[], "headless", "job"));
    place.wait_for("job", "ready");
    place.answer(&["cancel", "1"]).expect(0, "job 1 cancelled");
    watcher.finish().expect(130, "cancelled");
    // It adds the time to its file for as long as it runs.
    place.start(&["--exclusive"], "go", "next").succeed();
    assert!(place.last_beat("job") < place.wait_for("next", "started").time);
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

/// The disk may be full, or somebody has changed the folder.
#[test]
fn ctrl_c_says_when_it_cannot_cancel_and_goes_on_trying() {
    let place = Place::for_jobs();
    let errors = place.marker("run", "errors");
    let mut command = place.run(&[], "hold", "job");
    command.stderr(fs::File::create(&errors).unwrap());
    let mut watcher = Watcher::new(command);
    place.wait_for("job", "started");
    let folder = place.pool.join("jobs/1");
    // The number of its process is saved after its start.
    wait_until("the last word before the end", || {
        place.job_record(1)["process"].is_object().then_some(())
    });
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    send(watcher.child.id() as i32, libc::SIGINT);
    wait_until("a complaint", || {
        let errors = fs::read_to_string(&errors).unwrap();
        let expected = "machine-lock: cannot cancel job 1, which goes on: ";
        errors.contains(expected).then_some(())
    });
    assert!(!is_gone(place.wait_for("job", "started").pid));
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    watcher.finish().expect(130, "cancelled · by Ctrl-C");
}

#[test]
fn a_result_that_cannot_be_saved_at_once_is_not_lost() {
    let place = Place::for_jobs();
    let mut watcher = place.hold_job(&[], "job");
    let folder = place.pool.join("jobs/1");
    wait_until("the last word before the end", || {
        place.job_record(1)["process"].is_object().then_some(())
    });
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    place.release("job");
    place.wait_for("job", "done");
    // Its place is free before its end is saved.
    place.start(&["--exclusive"], "go", "next").succeed();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    watcher.finish().expect(0, "passed");
}

#[test]
fn in_a_shared_pool_nobody_can_put_something_else_in_the_place_of_a_job() {
    let place = Place::new();
    fs::create_dir(&place.pool).unwrap();
    fs::set_permissions(&place.pool, fs::Permissions::from_mode(0o777)).unwrap();
    Watcher::new(place.run(&[], "go", "job"))
        .finish()
        .expect(0, "passed");
    let jobs = place.pool.join("jobs");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    assert_eq!((mode(&jobs), mode(&jobs.join("1"))), (0o1777, 0o700));

    // A link to a folder that looks like one of a job, and a job with a link as its log.
    let elsewhere = place.root.join("elsewhere");
    fs::rename(jobs.join("1"), &elsewhere).unwrap();
    symlink(&elsewhere, jobs.join("1")).unwrap();
    for word in ["wait", "cancel", "log"] {
        assert_eq!(place.answer(&[word, "1"]).status, Some(3), "{word}");
    }
    assert!(!place.ask(&["status", "--recent"]).contains("passed"));
    fs::remove_file(jobs.join("1")).unwrap();
    fs::rename(&elsewhere, jobs.join("1")).unwrap();
    let secret = place.root.join("secret");
    fs::write(&secret, "a secret").unwrap();
    fs::remove_file(jobs.join("1/log")).unwrap();
    symlink(&secret, jobs.join("1/log")).unwrap();
    let answer = place.answer(&["log", "1"]);
    assert_eq!((answer.status, &*answer.text), (Some(2), ""));
    place.wait(1).expect(0, "passed");
}

/// What `run` would hear from the supervisor of a job for which it waits until this time.
fn supervise(place: &Place, until: &str, out: Stdio) -> std::process::Child {
    let words = place.run(&[], "go", "job");
    let mut command = place.tool();
    command.args(["__supervise", until, "null"]);
    command.args(words.get_args().skip(1)).stdout(out);
    command.spawn().unwrap()
}

#[test]
fn a_supervisor_starts_nothing_once_its_caller_has_given_up() {
    let place = Place::for_jobs();
    let child = supervise(&place, "1000", Stdio::piped());
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let expected = "refused the job could not be submitted in time, and nothing was started\n";
    assert_eq!(text, expected);
    assert!(place.jobs().is_empty());
    assert!(!place.has("job", "started"));
}

#[test]
fn a_number_that_nobody_could_be_told_starts_no_job() {
    let place = Place::for_jobs();
    let mut pipe = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    unsafe { libc::close(pipe[0]) };
    // The supervisor, whose `run` is gone.
    let out = unsafe { <Stdio as std::os::fd::FromRawFd>::from_raw_fd(pipe[1]) };
    let until = (crate::support::now() / 1_000_000 + 60_000).to_string();
    let status = supervise(&place, &until, out).wait();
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
