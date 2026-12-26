//! What the tests share: a place for one pool, the commands that run in it, and their markers.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio, exit};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::jobs::{flood, look, work};

/// Far longer than anything here takes. Reaching it is a failure, never a result.
pub const HANG: Duration = Duration::from_secs(30);

/// The variables that a command may be told, in the order in which its markers have them.
const TOLD: [&str; 7] = [
    "MACHINE_LOCK_INSIDE",
    "MACHINE_LOCK_JOBS",
    "MACHINE_LOCK_REQUESTER",
    "CMAKE_BUILD_PARALLEL_LEVEL",
    "CARGO_BUILD_JOBS",
    "PYTEST_XDIST_AUTO_NUM_WORKERS",
    "OWN_JOBS",
];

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

/// In nanoseconds since 1970.
pub fn now() -> u128 {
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

/// One pool in a directory of its own, which is removed at the end. Helpers that a failed test left
/// behind notice that and end.
pub struct Place {
    pub root: PathBuf,
    pub pool: PathBuf,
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
        // The real path, as programs see it that ask where they are.
        let parent = fs::canonicalize(env::temp_dir()).expect("a temporary directory");
        // Windows would give it in a form that few programs understand.
        let parent = if cfg!(windows) {
            env::temp_dir()
        } else {
            parent
        };
        let root = parent.join(name);
        fs::create_dir(&root).expect("a new directory");
        let pool = root.join("pool");
        Place { root, pool }
    }

    /// A pool with these settings, one per line: `NAME VALUE`.
    pub fn with(settings: &str) -> Self {
        let place = Place::new();
        for line in settings.lines() {
            let (name, value) = line.trim().split_once(' ').expect("a name and a value");
            place.set(name, value);
        }
        place
    }

    /// `program` with nothing in its environment that would change what the tool does.
    pub fn neutral(&self, program: impl Into<OsString>) -> Command {
        let mut command = Command::new(program.into());
        for (name, _) in env::vars_os() {
            if name.to_string_lossy().contains("MACHINE_LOCK") {
                command.env_remove(name);
            }
        }
        for name in TOLD {
            command.env_remove(name);
        }
        command.current_dir(&self.root);
        command
    }

    /// The program under test in this pool.
    pub fn tool(&self) -> Command {
        let mut command = self.neutral(tool());
        command.env("MACHINE_LOCK_DIR", &self.pool);
        command
    }

    pub fn output(&self, args: &[&str]) -> Output {
        self.tool().args(args).output().expect("the tool runs")
    }

    /// What the tool prints, if it ends well.
    pub fn ask(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).expect("text")
    }

    /// The end of the tool with this status, and what it says.
    pub fn refused(&self, args: &[&str], status: i32) -> String {
        let output = self.output(args);
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(status), "{args:?}: {errors}");
        errors
    }

    /// The number of build jobs that `explain` names for these options.
    pub fn explain_jobs(&self, options: &[&str]) -> u64 {
        let text = self.ask(&[&["explain"], options, &["x"]].concat());
        let line = text
            .lines()
            .find_map(|line| line.strip_prefix("build jobs"));
        line.and_then(|jobs| jobs.trim().parse().ok())
            .expect("a number")
    }

    pub fn set(&self, name: &str, value: &str) {
        self.ask(&["set", name, value]);
    }

    /// Has a pass made. When this returns, everybody who may start has a grant in their record, so
    /// whoever has none does not start.
    pub fn pass(&self) {
        self.set("answer.lines", "20");
    }

    /// The records of all commands, in the order of their numbers.
    pub fn records(&self) -> Vec<Value> {
        let items = fs::read_dir(self.requests())
            .into_iter()
            .flatten()
            .flatten();
        let paths = items.map(|item| item.path());
        let mut records: Vec<Value> = paths
            .filter(|path| path.extension().is_some_and(|name| name == "json"))
            .filter_map(|path| serde_json::from_str(&fs::read_to_string(path).ok()?).ok())
            .collect();
        records.sort_by_key(|record| record["id"].as_u64());
        records
    }

    /// The record of the command that runs the helper `name`.
    pub fn record(&self, name: &str) -> Option<Value> {
        let is_its = |record: &Value| {
            let words = record["words"].as_array().expect("words");
            words.iter().any(|word| word == name)
        };
        self.records().into_iter().find(is_its)
    }

    pub fn id(&self, name: &str) -> String {
        self.record(name).expect("a record")["id"].to_string()
    }

    /// Checks that nobody lets this command start.
    pub fn assert_waits(&self, name: &str) {
        self.pass();
        let record = self.record(name).expect("a record");
        assert_eq!(record["state"], "waiting", "{record}");
        assert!(!self.has(name, "started"), "{name} started without a grant");
    }

    pub fn requests(&self) -> PathBuf {
        self.pool.join("requests")
    }

    /// Checks that no command left any file.
    pub fn assert_empty(&self) {
        let items = fs::read_dir(self.requests()).expect("a directory");
        let names: Vec<_> = items.flatten().map(|item| item.file_name()).collect();
        assert!(names.is_empty(), "{names:?} were left");
    }

    /// The words that run `helper` in `mode` under `name`.
    pub fn helper(&self, mode: &str, name: &str) -> Vec<OsString> {
        let program = env::current_exe().expect("this program has a path");
        let mut words = vec![program.into_os_string()];
        // Without the third one, the first lines of the output are not the command's.
        let options = ["helper", "--exact", "--nocapture", "--quiet", "--"];
        words.extend(options.map(OsString::from));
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

    /// Checks that a command which was interrupted and goes on still has its tool and its place, and
    /// that its own exit code comes through in the end.
    pub fn assert_goes_on(&self, name: &str, mut job: Job, code: i32) {
        self.wait_for(name, "interrupted");
        let (mut next, _) = self.queue_up(&["--exclusive"], "go", "next");
        self.assert_waits("next");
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

    /// Starts a command that runs until `release`.
    pub fn hold(&self, options: &[&str], name: &str) -> Job {
        let job = self.start(options, "hold", name);
        self.wait_for(name, "started");
        job
    }

    /// Starts a command and returns once it reports that it waits, with that report.
    pub fn queue_up(&self, options: &[&str], mode: &str, name: &str) -> (Job, String) {
        let mut job = self.start(options, mode, name);
        let report = job.waits();
        assert!(!self.has(name, "started"), "{name} did not wait: {report}");
        (job, report)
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
            told: lines.collect(),
        }
    }

    /// What the command `name` was told in this variable.
    pub fn told(&self, name: &str, variable: &str) -> String {
        let place = TOLD.iter().position(|told| *told == variable);
        let told = self.wait_for(name, "started").told;
        let value = told.get(place.expect("one of the variables"));
        value.cloned().unwrap_or_default()
    }

    /// When a command that adds the time to its file did so last.
    pub fn last_beat(&self, name: &str) -> u128 {
        let beats = fs::read_to_string(self.marker(name, "beat")).expect("a file");
        // The last line may be cut.
        let whole = beats.rsplit_once('\n').expect("a line").0;
        let last = whole.lines().last().expect("a line");
        last.parse().expect("a time")
    }

    /// Checks that `earlier` had ended before `later` started.
    pub fn assert_order(&self, earlier: &str, later: &str) {
        let end = self.wait_for(earlier, "done").time;
        let start = self.wait_for(later, "started").time;
        assert!(end <= start, "{later} started before {earlier} ended");
    }
}

/// What a helper wrote when it started or ended.
pub struct Marker {
    #[cfg_attr(windows, expect(dead_code))]
    pub pid: u32,
    pub time: u128,
    told: Vec<String>,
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

    /// The report that the command waits.
    pub fn waits(&mut self) -> String {
        while !self.messages.contains(" waiting · ") {
            assert!(self.read_line(), "it did not wait: {}", self.messages);
        }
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

/// The text with every time of whole seconds as `0s`: nobody knows how busy the machine is.
pub fn without_times(text: &str) -> String {
    let word = |word: &str| {
        let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
        let is_time = rest.len() < word.len() && rest.trim_end() == "s";
        match is_time {
            true => format!("0{rest}"),
            false => word.to_owned(),
        }
    };
    text.split_inclusive([' ', '\n']).map(word).collect()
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
/// - `stubborn`: `hold`, but it does not listen to TERM once it wrote `NAME.ready`, and it adds the
///   time to `NAME.beat` for as long as it runs
/// - `headless`: `stubborn`, but its first thread has ended when it writes `NAME.ready`
/// - `tree`: `hold` together with a child that holds as `NAME-child`
/// - `serve`: `leave`, and what stays keeps the output open
/// - `say CODE LINES`: writes the lines to its output and ends with that code
/// - `flood`: writes 200 MB in lines, one of which names an error
/// - `look`: writes what it finds around itself
/// - `work`: has two threads busy for two seconds, in a child with 100 MB of memory
/// - `part`: takes 0.4 s of processor time, as does its child, which lives on when it ends
/// - `beat`: adds the time to `NAME.beat` every millisecond for as long as it runs
pub fn helper() {
    let mut words = env::args().skip_while(|word| word != "--").skip(1);
    let Some(mode) = words.next() else {
        return; // `cargo test` runs this as if it were a test.
    };
    let root = PathBuf::from(words.next().expect("a directory"));
    let name = words.next().expect("a name");
    let place = std::mem::ManuallyDrop::new(Place {
        pool: root.join("pool"),
        root,
    });
    let mark = |event: &str| {
        let variables = TOLD.map(|name| env::var(name).unwrap_or_default());
        let text = format!(
            "{}\n{}\n{}",
            std::process::id(),
            now(),
            variables.join("\n")
        );
        // Renamed, so that nobody reads half of it.
        let draft = format!("{event}-draft-{}", std::process::id());
        let draft = place.marker(&name, &draft);
        if fs::write(&draft, text).is_err()
            || fs::rename(&draft, place.marker(&name, event)).is_err()
        {
            exit(90); // The test is over and its directory is gone.
        }
    };
    // Not waited for on purpose: it holds until it is released, or the test is over.
    let start = |name: &str, output: Stdio| {
        let words = place.helper("hold", name);
        let mut command = Command::new(&words[0]);
        command.args(&words[1..]).stdin(Stdio::null());
        command.stdout(output).stderr(Stdio::null());
        #[cfg(windows)]
        keep_stderr_to_this_process();
        #[expect(clippy::zombie_processes)]
        command.spawn().expect("a process");
        place.wait_for(name, "started");
    };
    mark("started");
    let deadline = Instant::now() + 2 * HANG;
    let mut code = 0;
    let beats = || fs::File::create(place.marker(&name, "beat")).expect("a file");
    match mode.as_str() {
        "go" => {}
        "exit" => code = words.next().and_then(|word| word.parse().ok()).unwrap(),
        "hold" | "insist" | "stubborn" | "headless" | "tree" => {
            let is_stubborn = ["stubborn", "headless"].contains(&mode.as_str());
            #[cfg(unix)]
            if is_stubborn {
                unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
                #[cfg(target_os = "linux")]
                if mode == "headless" {
                    end_the_first_thread();
                }
                mark("ready");
            }
            if mode == "tree" {
                start(&format!("{name}-child"), Stdio::null());
            }
            if mode == "insist" {
                code = words.next().and_then(|word| word.parse().ok()).unwrap();
                interrupts::catch();
                mark("ready");
            }
            let mut beats = is_stubborn.then(beats);
            while !place.has(&name, "release") {
                if let Some(beats) = &mut beats {
                    let _ = writeln!(beats, "{}", now());
                }
                if interrupts::CAUGHT.swap(false, Ordering::SeqCst) {
                    mark("interrupted");
                }
                if !place.root.exists() || Instant::now() > deadline {
                    exit(91);
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        "leave" => start(&format!("{name}-left"), Stdio::null()),
        "serve" => start(&format!("{name}-left"), Stdio::inherit()),
        "say" => {
            code = words.next().and_then(|word| word.parse().ok()).unwrap();
            words.for_each(|line| println!("{line}"));
        }
        "flood" => flood(),
        "look" => look(),
        #[cfg(unix)]
        "part" => {
            // The child has ended its part when the command ends, but it still lives.
            let is_child = words.next().is_some();
            if !is_child {
                let words = place.helper("part", &format!("{name}-left"));
                let mut child = Command::new(&words[0]);
                child.args(&words[1..]).arg("child").stdout(Stdio::null());
                #[expect(clippy::zombie_processes)]
                child.stderr(Stdio::null()).spawn().expect("a process");
            }
            busy_for(Duration::from_millis(400));
            mark("ready");
            match is_child {
                true => thread::sleep(Duration::from_secs(5)),
                false => drop(place.wait_for(&format!("{name}-left"), "ready")),
            }
        }
        "work" if words.next().is_some() => work(),
        "work" => {
            let words = place.helper("work", &name);
            let child = Command::new(&words[0])
                .args(&words[1..])
                .arg("itself")
                .status();
            assert!(child.expect("a process").success());
        }
        "launch" => {
            let program = words.next().expect("a program");
            let status = Command::new(program).args(words).status();
            code = status.expect("a command").code().unwrap_or(92);
        }
        "beat" => {
            let mut beats = beats();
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

/// Takes that much processor time, however long it lasts.
#[cfg(unix)]
fn busy_for(time: Duration) {
    let spent = || {
        let mut data: libc::timespec = unsafe { std::mem::zeroed() };
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut data) };
        Duration::new(data.tv_sec as u64, data.tv_nsec as u32)
    };
    while spent() < time {}
}

/// What a program does whose `main` calls `pthread_exit`. A test runs in a thread of its own.
#[cfg(target_os = "linux")]
fn end_the_first_thread() {
    extern "C" fn end_this_thread(_: libc::c_int) {
        unsafe { libc::syscall(libc::SYS_exit, 0) };
    }
    let process = std::process::id();
    unsafe {
        let handler = end_this_thread as extern "C" fn(libc::c_int);
        libc::signal(libc::SIGUSR1, handler as libc::sighandler_t);
        libc::syscall(libc::SYS_tgkill, process, process, libc::SIGUSR1);
    }
    wait_until("the end of the first thread", || {
        let state = fs::read_to_string("/proc/self/stat").unwrap();
        state.contains(") Z ").then_some(())
    });
}

/// Windows gives a new process every handle that can be inherited, also when its own stderr is another
/// one. What is left behind would keep the pipe open whose end the test waits for.
#[cfg(windows)]
fn keep_stderr_to_this_process() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let stderr = std::io::stderr().as_raw_handle();
    assert_ne!(
        unsafe { SetHandleInformation(stderr, HANDLE_FLAG_INHERIT, 0) },
        0
    );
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
