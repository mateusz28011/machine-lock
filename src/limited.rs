//! Another program that may take only so long.

use std::io::{self, Read};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

/// What the command prints, or an error and its end when it takes longer. What it leaves running may keep its
/// streams open, and nobody waits for that either.
pub fn output_within(limit: Duration, command: &mut Command) -> io::Result<Output> {
    let end = Instant::now() + limit;
    let command = command.stdin(Stdio::null());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut stream: Box<dyn Read + Send>| {
        let (sender, all) = channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stream.read_to_end(&mut bytes);
            sender.send(read.map(|_| bytes))
        });
        all
    };
    let stdout = read(Box::new(child.stdout.take().expect("a pipe")));
    let stderr = read(Box::new(child.stderr.take().expect("a pipe")));
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other(format!(
                "no answer in {} seconds",
                limit.as_secs()
            )));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let grace = || end.saturating_duration_since(Instant::now());
    let bytes =
        |all: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>| match all.recv_timeout(grace()) {
            Ok(read) => read,
            Err(_) => Err(io::Error::other("it ended and left its output open")),
        };
    Ok(Output {
        status,
        stdout: bytes(stdout)?,
        stderr: bytes(stderr)?,
    })
}
