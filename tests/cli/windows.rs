//! Windows: what happens to the command when the tool is killed or interrupted.

use std::fs;
use std::io::Error;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent, GetConsoleCP,
};
use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

use crate::support::{Job, Place, wait_until};

/// The command and what it started end with the tool. They may take a moment longer than
/// the place.
/// This prints how long that was, as far as one sample every millisecond can tell.
#[test]
fn when_the_tool_is_killed_its_whole_tree_ends() {
    let place = Place::with("slots 1");
    let mut words = place.helper("launch", "parent");
    words.extend(place.helper("beat", "child"));
    let mut command = place.tool();
    command.args(words);
    let mut first = Job::new(command);
    let beats = || fs::read_to_string(place.marker("child", "beat")).unwrap_or_default();
    wait_until("a first beat", || beats().contains('\n').then_some(()));
    let (mut next, _) = place.queue_up(&[], "go", "next");
    first.child.kill().unwrap();
    next.succeed();
    // This returns only when no process of the tree has the stream open any more.
    first.finish();

    let last: u128 = beats().lines().flat_map(str::parse).max().expect("a beat");
    let start = place.wait_for("next", "started").time;
    let overlap = last.saturating_sub(start) / 1_000_000;
    println!("the killed command overlapped the next one by {overlap} ms");
    assert!(overlap < 1000, "{overlap} ms is no short overlap");
    assert!(!place.has("child", "done") && !place.has("parent", "done"));
}

/// Runs a command in a group of its own and interrupts it as soon as `event` is there. Only
/// Ctrl-Break can be sent to one group. None without a console, which then cannot send it.
fn interrupted(place: &Place, mode: &str, event: &str) -> Option<Job> {
    if unsafe { GetConsoleCP() } == 0 {
        println!("skipped: there is no console to send Ctrl-Break from");
        return None;
    }
    let mut command = place.start_with(mode, "first", "7");
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    let job = Job::new(command);
    place.wait_for("first", event);
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, job.child.id()) };
    assert_ne!(sent, 0, "Ctrl-Break: {}", Error::last_os_error());
    Some(job)
}

#[test]
fn an_interrupt_reaches_the_command_and_the_tool_passes_on_its_status() {
    let place = Place::new();
    let Some(mut job) = interrupted(&place, "hold", "started") else {
        return;
    };
    let control_c_exit = 0xC000_013A_u32 as i32;
    job.exit_with(control_c_exit);
    assert!(!place.has("first", "done"));
    place.start(&["--exclusive"], "go", "after").succeed();
}

#[test]
fn a_command_that_goes_on_after_an_interrupt_keeps_its_tool_and_its_place() {
    let place = Place::new();
    if let Some(job) = interrupted(&place, "insist", "ready") {
        place.assert_goes_on("first", job, 7);
    }
}

/// Git Bash looks at what it may do with a stream, and other programs write to the same one.
#[test]
fn a_job_keeps_what_git_bash_prints() {
    let git = Command::new("git").arg("--exec-path").output().unwrap();
    let folder = String::from_utf8(git.stdout).unwrap();
    let shell = Path::new(folder.trim()).join("../../../bin/sh.exe");
    let place = Place::new();
    let mut command = place.tool();
    command.arg("run").arg(shell);
    command.args([
        "-c",
        "echo one && cmd.exe //c echo two && echo three && echo four >&2",
    ]);
    let output = command.output().unwrap();
    let answer = String::from_utf8_lossy(&output.stdout);
    let printed: Vec<_> = answer.lines().map(str::trim_end).skip(2).take(4).collect();
    assert_eq!(printed, ["one", "two", "three", "four"], "{answer}");
    assert_eq!(output.status.code(), Some(0));
}
