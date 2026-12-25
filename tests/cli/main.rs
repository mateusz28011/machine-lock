//! Runs the real program, each test on a lock file in its own temporary directory.
//!
//! Order is never proven by sleeping. A test waits for a file that a command writes, for the busy
//! line, or for a waiter to refresh its ticket, and every wait gives up after `support::HANG`.

mod command_line;
mod kinds;
mod processes;
mod queue;
#[cfg(unix)]
mod signals;
mod status;
mod support;
mod timeout;
#[cfg(windows)]
mod windows;

/// Not a test: the program that the other tests run under the lock. See `support::helper`.
#[test]
fn helper() {
    support::helper();
}
