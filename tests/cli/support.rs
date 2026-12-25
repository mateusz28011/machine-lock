//! What the tests share: a place for one lock, the commands that run under it, and their markers.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio, exit};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Far longer than anything here takes. Reaching it is a failure, never a result.
pub const HANG: Duration = Duration::from_secs(30);

/// Polls until `check` returns something.
pub fn wait_until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + HANG;
    loop {
        if let Some(result) = check() {
            return result;
        }
        assert!(Instant::now() < deadline, "waited too long for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn now() -> u128 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.expect("the clock is set").as_nanos()
}

/// The program under test. When the two executables were copied to another machine, it is the one
/// beside this test program.
fn tool() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_machine-lock"));
    if built.exists() {
        return built;
    }
    let name = format!("machine-lock{}", env::consts::EXE_SUFFIX);
    env::current_exe()
        .expect("this program has a path")
        .with_file_name(name)
}

/// One lock in a directory of its own, which is removed at the end. Helpers that a failed test left
/// behind notice that and end.
pub struct Place {
    pub root: PathBuf,
    pub lock: PathBuf,
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Place {
    pub fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("machine-lock-test-{}-{number}", std::process::id());
        let root = env::temp_dir().join(name);
        fs::create_dir(&root).expect("a new directory");
        let lock = root.join("test.lock");
        Place { root, lock }
    }

    /// `program` with nothing in its environment that would change how it locks.
    pub fn neutral(&self, program: impl Into<OsString>) -> Command {
        let mut command = Command::new(program.into());
        for (name, _) in env::vars_os() {
            if name.to_string_lossy().contains("MACHINE_LOCK") {
                command.env_remove(name);
            }
        }
        command.env_remove("CI").current_dir(&self.root);
        command
    }

    /// The program under test on this lock.
    pub fn tool(&self) -> Command {
        let mut command = self.neutral(tool());
        command.env("MACHINE_LOCK_FILE", &self.lock);
        command
    }

    /// The words that run `helper` in `mode` under `name`.
    pub fn helper(&self, mode: &str, name: &str) -> Vec<OsString> {
        let program = env::current_exe().expect("this program has a path");
        let mut words = vec![program.into_os_string()];
        words.extend(["helper", "--exact", "--nocapture", "--"].map(OsString::from));
        words.push(mode.into());
        words.push(self.root.clone().into());
        words.push(name.into());
        words
    }

    /// `start`, with one more word for the helper.
    pub fn start_with(&self, mode: &str, name: &str, word: &str) -> Command {
        let mut command = self.tool();
        command.args(self.helper(mode, name)).arg(word);
        command
    }

    /// Checks that a command which was interrupted and goes on still has its tool and the lock, and
    /// that its own exit code comes through in the end.
    pub fn assert_goes_on(&self, name: &str, mut job: Job, code: i32) {
        self.wait_for(name, "interrupted");
        let (mut next, _) = self.queue_up(&[], "go", "next");
        self.wait_for_an_attempt(&self.tickets()[0]);
        assert!(!self.has("next", "started"), "the lock was given up");
        assert!(job.child.try_wait().unwrap().is_none(), "the tool is gone");
        self.release(name);
        job.exit_with(code);
        next.succeed();
        self.assert_order(name, "next");
    }

    pub fn start(&self, options: &[&str], mode: &str, name: &str) -> Job {
        let mut command = self.tool();
        command.args(options).args(self.helper(mode, name));
        Job::new(command)
    }

    /// Starts a command that holds the lock until `release`.
    pub fn hold(&self, options: &[&str], name: &str) -> Job {
        let job = self.start(options, "hold", name);
        self.wait_for(name, "started");
        job
    }

    /// Starts a command and returns once it reports that it waits, with that report.
    pub fn queue_up(&self, options: &[&str], mode: &str, name: &str) -> (Job, String) {
        let mut job = self.start(options, mode, name);
        let busy = job.busy();
        assert!(!self.has(name, "started"), "{name} did not wait: {busy}");
        (job, busy)
    }

    pub fn release(&self, name: &str) {
        fs::write(self.marker(name, "release"), "").expect("a marker");
    }

    /// Releases a holder and checks that it ends well.
    pub fn let_go(&self, name: &str, mut job: Job) {
        self.release(name);
        job.succeed();
    }

    pub fn marker(&self, name: &str, event: &str) -> PathBuf {
        self.root.join(format!("{name}.{event}"))
    }

    pub fn has(&self, name: &str, event: &str) -> bool {
        self.marker(name, event).exists()
    }

    pub fn wait_for(&self, name: &str, event: &str) -> Marker {
        let path = self.marker(name, event);
        let text = wait_until(&format!("{name}.{event}"), || {
            fs::read_to_string(&path).ok()
        });
        let mut lines = text.lines().map(str::to_owned);
        let mut number = || lines.next().and_then(|line| line.parse().ok());
        Marker {
            pid: number().expect("a pid") as u32,
            time: number().expect("a time"),
            variables: lines.collect(),
        }
    }

    /// Checks that `earlier` had ended before `later` started.
    pub fn assert_order(&self, earlier: &str, later: &str) {
        let end = self.wait_for(earlier, "done").time;
        let start = self.wait_for(later, "started").time;
        assert!(end <= start, "{later} started before {earlier} ended");
    }

    pub fn queue_directory(&self) -> PathBuf {
        self.root.join("test.lock.queue")
    }

    /// The tickets in the queue, oldest first.
    pub fn tickets(&self) -> Vec<PathBuf> {
        let directory = fs::read_dir(self.queue_directory());
        let mut paths: Vec<_> = directory
            .into_iter()
            .flatten()
            .flatten()
            .map(|item| item.path())
            .collect();
        paths.sort();
        paths
    }

    /// Returns when the owner of `ticket` has been refused once more. It refreshes its ticket before
    /// each attempt, so there is one whole attempt between two refreshes seen from now on.
    pub fn wait_for_an_attempt(&self, ticket: &Path) {
        let refreshed = || fs::metadata(ticket).and_then(|data| data.modified()).ok();
        let mut last = refreshed();
        for _ in 0..2 {
            last = wait_until("a waiter to refresh its ticket", || {
                refreshed().filter(|time| Some(*time) != last).map(Some)
            });
        }
    }
}

/// What a helper wrote when it started or ended.
pub struct Marker {
    pub pid: u32,
    pub time: u128,
    pub variables: Vec<String>,
}

/// Sets the time when a ticket was refreshed.
pub fn stamp(ticket: &Path, time: SystemTime) {
    let file = fs::File::options().write(true).open(ticket);
    file.and_then(|file| file.set_modified(time))
        .expect("a ticket to change");
}

/// Makes a ticket look as if its owner had stopped refreshing it a minute ago.
pub fn age(ticket: &Path) {
    stamp(ticket, SystemTime::now() - Duration::from_secs(60));
}

/// A running command. Its messages are read as they come, and it is killed if the test fails.
pub struct Job {
    pub child: Child,
    lines: Receiver<String>,
    pub messages: String,
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Job {
    pub fn new(mut command: Command) -> Self {
        command.stdin(Stdio::null()).stdout(Stdio::null());
        let mut child = command
            .stderr(Stdio::piped())
            .spawn()
            .expect("the program starts");
        let errors = child.stderr.take().expect("a pipe");
        let (sender, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        Job {
            child,
            lines,
            messages: String::new(),
        }
    }

    /// Adds the next line to `messages`. False at the end of the stream.
    fn read_line(&mut self) -> bool {
        match self.lines.recv_timeout(HANG) {
            Ok(line) => {
                self.messages += &line;
                self.messages += "\n";
                true
            }
            Err(RecvTimeoutError::Disconnected) => false,
            Err(RecvTimeoutError::Timeout) => panic!("no message came: {}", self.messages),
        }
    }

    /// The report that the command waits. An older program may need more than one line for it.
    pub fn busy(&mut self) -> String {
        while !self.messages.contains("waiting ...") {
            assert!(self.read_line(), "it did not wait: {}", self.messages);
        }
        assert!(self.messages.contains("is busy"), "{}", self.messages);
        self.messages.clone()
    }

    /// Waits for the end of the command and of everything else that writes to its stderr.
    pub fn finish(&mut self) -> ExitStatus {
        let status = wait_until("a command to end", || self.child.try_wait().unwrap());
        while self.read_line() {}
        status
    }

    pub fn succeed(&mut self) {
        self.exit_with(0);
    }

    pub fn exit_with(&mut self, code: i32) {
        let status = self.finish();
        assert_eq!(status.code(), Some(code), "{status}: {}", self.messages);
    }
}

/// The helper program. Its words after `--` are a mode, the test's directory and a name:
///
/// - `go`: writes `NAME.started` and `NAME.done`, and ends
/// - `hold`: the same, but waits for `NAME.release` in between
/// - `exit CODE`: `go`, then ends with that code
/// - `insist CODE`: `hold`, but an interrupt only makes it write `NAME.interrupted`, and it ends with
///   that code
/// - `leave`: starts `hold` as `NAME-left`, which nobody waits for, and ends
/// - `launch WORDS`: runs the words as a command of its own and waits for it
/// - `beat`: adds the time to `NAME.beat` every millisecond for as long as it runs
pub fn helper() {
    let mut words = env::args().skip_while(|word| word != "--").skip(1);
    let Some(mode) = words.next() else {
        return; // `cargo test` runs this as if it were a test.
    };
    let root = PathBuf::from(words.next().expect("a directory"));
    let name = words.next().expect("a name");
    let place = std::mem::ManuallyDrop::new(Place {
        lock: root.join("test.lock"),
        root,
    });
    let mark = |event: &str| {
        let variables = ["HELD", "KIND", "JOBS", "REQUESTER"]
            .map(|name| env::var(format!("MACHINE_LOCK_{name}")).unwrap_or_default());
        let text = format!(
            "{}\n{}\n{}",
            std::process::id(),
            now(),
            variables.join("\n")
        );
        // Renamed, so that nobody reads half of it.
        let draft = place.marker(&name, &format!("{event}-draft"));
        if fs::write(&draft, text).is_err()
            || fs::rename(&draft, place.marker(&name, event)).is_err()
        {
            exit(90); // The test is over and its directory is gone.
        }
    };
    mark("started");
    let deadline = Instant::now() + 2 * HANG;
    let mut code = 0;
    match mode.as_str() {
        "go" => {}
        "exit" => code = words.next().and_then(|word| word.parse().ok()).unwrap(),
        "hold" | "insist" => {
            if mode == "insist" {
                code = words.next().and_then(|word| word.parse().ok()).unwrap();
                interrupts::catch();
                mark("ready");
            }
            while !place.has(&name, "release") {
                if interrupts::CAUGHT.swap(false, Ordering::SeqCst) {
                    mark("interrupted");
                }
                if !place.root.exists() || Instant::now() > deadline {
                    exit(91);
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        "leave" => {
            let left = format!("{name}-left");
            let words = place.helper("hold", &left);
            let mut command = Command::new(&words[0]);
            command.args(&words[1..]).stdin(Stdio::null());
            command.stdout(Stdio::null()).stderr(Stdio::null());
            // Not waited for on purpose. The helper itself ends at once.
            #[expect(clippy::zombie_processes)]
            command.spawn().expect("a process to leave behind");
            place.wait_for(&left, "started");
        }
        "launch" => {
            let program = words.next().expect("a program");
            let status = Command::new(program).args(words).status();
            code = status.expect("a command").code().unwrap_or(92);
        }
        "beat" => {
            let mut beats = fs::File::create(place.marker(&name, "beat")).expect("a file");
            while place.root.exists() && Instant::now() < deadline {
                let _ = writeln!(beats, "{}", now());
                thread::sleep(Duration::from_millis(1));
            }
        }
        _ => panic!("no mode {mode}"),
    }
    mark("done");
    exit(code);
}

/// Notes Ctrl-C or, on Windows, Ctrl-Break instead of ending by it.
mod interrupts {
    use super::{AtomicBool, Ordering};

    pub static CAUGHT: AtomicBool = AtomicBool::new(false);

    #[cfg(unix)]
    pub fn catch() {
        extern "C" fn note(_signal: i32) {
            CAUGHT.store(true, Ordering::SeqCst);
        }
        let note = note as extern "C" fn(i32);
        unsafe { libc::signal(libc::SIGINT, note as libc::sighandler_t) };
    }

    #[cfg(windows)]
    pub fn catch() {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe extern "system" fn note(_event: u32) -> i32 {
            CAUGHT.store(true, Ordering::SeqCst);
            1
        }
        assert_ne!(unsafe { SetConsoleCtrlHandler(Some(note), 1) }, 0);
    }
}
