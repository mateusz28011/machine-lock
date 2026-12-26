//! `src/limited.rs` in a process of its own. The unit tests must not start programs: until a new process runs
//! its program, it has the files of the other tests open, and what those have locked stays locked.

use std::process::Command;
use std::time::{Duration, Instant};

#[path = "../src/limited.rs"]
mod limited;

use limited::output_within;

#[test]
fn a_command_that_does_not_end_is_ended() {
    let words: &[&str] = match cfg!(windows) {
        true => &["ping", "-n", "60", "127.0.0.1"],
        false => &["sleep", "60"],
    };
    let start = Instant::now();
    let limit = Duration::from_millis(1100);
    let result = output_within(limit, Command::new(words[0]).args(&words[1..]));
    assert_eq!(result.unwrap_err().to_string(), "no answer in 1 seconds");
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn what_a_command_prints_is_there_even_if_it_is_much() {
    let many = "x".repeat(300_000);
    let mut command = Command::new(std::env::current_exe().unwrap());
    // This program again, which prints the variable in the test below.
    command.args(["--exact", "prints_much", "--nocapture"]);
    let output = output_within(
        Duration::from_secs(120),
        command.env("PRINT_MUCH", many.len().to_string()),
    );
    let text = String::from_utf8(output.unwrap().stdout).unwrap();
    assert!(text.contains(&many));
}

#[test]
fn prints_much() {
    if let Ok(length) = std::env::var("PRINT_MUCH") {
        println!("{}", "x".repeat(length.parse().unwrap()));
    }
}
