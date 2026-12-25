//! Jobs of a pool: how they are started, and what the tool says about them.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::support::{HANG, Place, wait_until, without_times};

impl Place {
    /// A pool with two slots, in which nobody waits long for a cancelled command.
    pub fn for_jobs() -> Self {
        Place::with("slots 2\njobs.stop_after 0.3s")
    }

    /// `machine-lock run` with these options and the helper.
    pub fn run(&self, options: &[&str], mode: &str, name: &str) -> Command {
        let mut command = self.tool();
        command.arg("run").args(options);
        command.args(self.helper(mode, name));
        command
    }

    /// Starts a job that holds its place until `release`.
    pub fn hold_job(&self, options: &[&str], name: &str) -> Watcher {
        let mut watcher = Watcher::new(self.run(options, "hold", name));
        watcher.expect_line("running");
        self.wait_for(name, "started");
        watcher
    }

    /// Starts a job and returns once it says that it waits.
    pub fn queue_job(&self, options: &[&str], mode: &str, name: &str) -> Watcher {
        let mut watcher = Watcher::new(self.run(options, mode, name));
        watcher.expect_line("waiting");
        watcher
    }

    /// The answer of the tool to these words.
    pub fn answer(&self, words: &[&str]) -> Answer {
        let mut command = self.tool();
        command.args(words);
        Watcher::new(command).finish()
    }

    pub fn wait(&self, id: u64) -> Answer {
        self.answer(&["wait", &id.to_string()])
    }

    pub fn job_record(&self, id: u64) -> Value {
        let path = self.pool.join(format!("jobs/{id}/record.json"));
        let text = fs::read(path).expect("a record");
        serde_json::from_slice(&text).expect("a whole record")
    }

    /// The numbers of the commands that wait or run, or of which something is left.
    pub fn live(&self) -> Vec<u64> {
        let is_held = |id: &u64| {
            let lease = fs::File::open(self.requests().join(format!("{id}.lease")));
            lease.is_ok_and(|lease| lease.try_lock_shared().is_err())
        };
        let records = self.records().into_iter();
        let numbers = records.map(|record| record["id"].as_u64().unwrap());
        numbers.filter(is_held).collect()
    }

    pub fn jobs(&self) -> Vec<u64> {
        let items = fs::read_dir(self.pool.join("jobs")).into_iter().flatten();
        let mut numbers: Vec<u64> = items
            .map(|item| item.unwrap().file_name().to_str().unwrap().parse().unwrap())
            .collect();
        numbers.sort_unstable();
        numbers
    }
}

/// What a command wrote to its stdout, `without_times`, and its exit status.
#[derive(Debug)]
pub struct Answer {
    pub status: Option<i32>,
    pub text: String,
}

impl Answer {
    pub fn last_line(&self) -> &str {
        self.text.lines().last().unwrap_or_default()
    }

    /// Checks the status and the line of the answer that begins with `job`.
    pub fn expect(&self, status: i32, headline: &str) -> &Self {
        assert_eq!(self.status, Some(status), "{self:?}");
        let mut lines = self.text.lines().rev();
        let found = lines.find(|line| line.starts_with("job "));
        assert!(
            found.is_some_and(|line| line.contains(headline)),
            "{self:?}"
        );
        self
    }
}

/// A running tool. What it writes is read as it comes, and it is killed if the test fails.
pub struct Watcher {
    pub child: Child,
    lines: Receiver<String>,
    pub text: String,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Watcher {
    pub fn new(mut command: Command) -> Self {
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        let mut child = command.spawn().expect("the program starts");
        let out = child.stdout.take().expect("a pipe");
        let (sender, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        Watcher {
            child,
            lines,
            text: String::new(),
        }
    }

    fn read_line(&mut self) -> Option<String> {
        match self.lines.recv_timeout(HANG) {
            Ok(line) => {
                self.text += &format!("{line}\n");
                Some(line)
            }
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("nothing came: {}", self.text),
        }
    }

    /// Reads up to a line with this text.
    pub fn expect_line(&mut self, text: &str) {
        loop {
            match self.read_line() {
                Some(line) if line.contains(text) => return,
                Some(_) => {}
                None => panic!("no '{text}' in: {}", self.text),
            }
        }
    }

    /// The number in the first line, when that is one of `run`.
    pub fn id(&self) -> u64 {
        let word = self.text.split(' ').nth(1);
        word.and_then(|word| word.parse().ok()).expect("a number")
    }

    /// Waits until nobody writes to its stdout any more, and for its end.
    pub fn finish(&mut self) -> Answer {
        while self.read_line().is_some() {}
        let status = wait_until("the tool to end", || self.child.try_wait().unwrap());
        Answer {
            status: status.code(),
            text: without_times(&self.text),
        }
    }
}

pub fn flood() {
    let line = [&[b'x'; 99][..], b"\n"].concat();
    let block = line.repeat(10_000);
    let mut out = std::io::stdout().lock();
    for number in 0..200 {
        if number == 170 {
            writeln!(out, "error: the needle").unwrap();
        }
        out.write_all(&block).unwrap();
    }
    writeln!(out, "the last line").unwrap();
}

pub fn work() {
    let begun = Instant::now();
    // Not all the same, or the system could keep it in less room.
    let memory: Vec<u64> = (0..12_500_000).map(|n| n * 0x9E37_79B9).collect();
    let is_over = || begun.elapsed() >= Duration::from_secs(2);
    thread::scope(|threads| {
        for _ in 0..2 {
            threads.spawn(|| while !is_over() {});
        }
    });
    assert_eq!(std::hint::black_box(memory)[1], 0x9E37_79B9);
}

pub fn look() {
    let mut input = String::new();
    let read = std::io::stdin().read_line(&mut input).unwrap();
    println!("input: {read} bytes");
    println!("folder: {}", env::current_dir().unwrap().display());
    let word = env::var_os("WORD_OF_THE_CALLER").unwrap_or_default();
    println!("word: {}", word.display());
    let jobs = env::var_os("MACHINE_LOCK_JOBS").unwrap_or_default();
    println!("has a number of jobs: {}", jobs != OsStr::new(""));
    #[cfg(unix)]
    {
        let terminal = unsafe { libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR) };
        println!("terminal: {}", terminal != -1);
        // Those of the lock are there on purpose.
        let others = unsafe { libc::fcntl(OTHER_FILE, libc::F_GETFD) };
        println!("the caller's file: {}", others != -1);
        let hangup = unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
        println!("HUP is ignored: {}", hangup == libc::SIG_IGN);
    }
}

/// A file number that no program gives out by itself in these tests.
#[cfg(unix)]
pub const OTHER_FILE: i32 = 77;
