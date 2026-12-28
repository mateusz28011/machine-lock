//! Runs the real program, each test in a pool in its own temporary directory.
//!
//! Order is never proven by sleeping. A test waits for a file that a command writes or for the
//! report that a command waits, and it reads the records of the pool. Every wait gives up after
//! `support::HANG`.

mod batch;
mod command_line;
mod crash;
mod documents;
mod hook;
mod inside;
mod jobs;
mod parallel;
mod path_locks;
mod pressure;
mod processes;
mod queue;
mod resources;
mod rules;
mod settings;
mod setup;
#[cfg(unix)]
mod signals;
mod status;
mod support;
#[cfg(windows)]
mod windows;

/// Not a test: the program that the other tests run in the pool. See `support::helper`.
#[test]
fn helper() {
    support::helper();
}
