//! The parts that differ on Unix: signals, the watched requester, and running the command.
//!
//! The command runs as a child that inherits the locked files. When it ends, the tool unlocks them,
//! so a server that it left behind holds nothing. If the tool is killed instead, the inherited files
//! keep the place until the command is gone.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::mem::zeroed;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};
use std::time::Duration;

use crate::job::usage::Spent;
use crate::owner::{Process, Relative};
use crate::pool::Held;
use crate::{End, cannot_run};

/// The running command's pid, or 0.
static CHILD: AtomicI32 = AtomicI32::new(0);
/// A signal that arrived before the command ran, or 0.
static PENDING: AtomicI32 = AtomicI32::new(0);

/// Before the command runs, a signal ends the wait. While it runs, Ctrl-C and Ctrl-\ reach it from
/// the terminal, which signals the whole process group, so only TERM and HUP are passed on.
extern "C" fn on_signal(signal: libc::c_int) {
    let child = CHILD.load(SeqCst);
    if child == 0 {
        PENDING.store(signal, SeqCst);
    } else if signal == libc::SIGTERM || signal == libc::SIGHUP {
        unsafe { libc::kill(child, signal) };
    }
}

pub fn pending_signal() -> Option<i32> {
    Some(PENDING.load(SeqCst)).filter(|signal| *signal != 0)
}

/// Ends the tool by `signal`, so that its caller sees what it would see from the command itself.
pub fn die_by(signal: i32) -> ! {
    unsafe {
        // The command has written its core file already; one of the tool could replace it.
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
    exit(128 + signal)
}

pub fn is_alive(pid: i32) -> bool {
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Watches who queued the command, and runs it.
pub struct Supervisor {
    parent: i32,
    requester: Option<i32>,
}

/// From now on a signal is told by `pending_signal` until a command runs.
pub fn notice_signals() {
    let handler = on_signal as extern "C" fn(libc::c_int);
    for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP] {
        unsafe {
            // A caught signal is back to its default in the command. One that the caller
            // ignores, as nohup does, stays ignored in the tool and in the command.
            if libc::signal(signal, handler as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
    // If the caller ignores this one, the system throws the command's exit status away.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
}

/// Lets the command inherit the files that keep its place.
pub fn share(held: &Held) -> io::Result<()> {
    for file in held.files() {
        // Opened files are closed in a command unless this flag is cleared.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

impl Supervisor {
    pub fn new(requester: Option<i32>) -> Result<Self, String> {
        notice_signals();
        Ok(Supervisor {
            parent: unsafe { libc::getppid() },
            requester,
        })
    }

    /// An orphan gets a new parent, so a changed one means that the old one is gone.
    pub fn requester_is_gone(&self) -> bool {
        self.parent != unsafe { libc::getppid() }
            || self.requester.is_some_and(|pid| !is_alive(pid))
    }

    /// Runs the command in its place and frees the place.
    pub fn run(self, mut command: Command, held: Held) -> End {
        let end = run_child(&mut command, &held);
        held.release();
        end
    }
}

fn run_child(command: &mut Command, held: &Held) -> End {
    if let Some(signal) = pending_signal() {
        return End::Signal(signal);
    }
    if let Err(error) = share(held) {
        let text = format!("cannot share the place with the command: {error}");
        return End::Failed(2, text);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return cannot_run(command, &error),
    };
    let pid = child.id() as i32;
    CHILD.store(pid, SeqCst);
    if let Some(signal) = pending_signal() {
        unsafe { libc::kill(pid, signal) };
    }
    // The first wait leaves the pid taken, so that no signal is passed on to a later process with
    // the same one.
    let options = libc::WEXITED | libc::WNOWAIT;
    let ended = || unsafe { libc::waitid(libc::P_PID, pid as _, &mut zeroed(), options) } == 0;
    while !ended() && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
    CHILD.store(0, SeqCst);
    match child.wait() {
        Ok(status) => match status.signal() {
            Some(signal) => End::Signal(signal),
            None => End::Exit(status.code().unwrap_or(1)),
        },
        Err(error) => cannot_run(command, &error),
    }
}

/// Becomes the command: without a place of its own, the tool has nothing to wait for.
pub fn run_without_lock(mut command: Command) -> End {
    let error = command.exec();
    cannot_run(&command, &error)
}

pub fn program(name: &std::ffi::OsStr) -> PathBuf {
    name.into()
}

pub fn without_following_links(options: &mut OpenOptions) -> &mut OpenOptions {
    // Without O_NONBLOCK, opening a named pipe would wait for its other end.
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
}

/// How many names (hard links) the file has.
pub fn names(_file: &File, data: &Metadata) -> io::Result<u64> {
    Ok(data.nlink())
}

/// Tells files apart that follow each other under one name.
pub fn number(data: &Metadata) -> u64 {
    data.ino()
}

fn is_same(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// Whether two paths lead to one directory. A path that leads nowhere is no directory.
pub fn is_same_directory(a: &Path, b: &Path) -> bool {
    matches!((fs::metadata(a), fs::metadata(b)), (Ok(a), Ok(b)) if is_same(&a, &b))
}

/// Whether the open file is still the one with this path, and not deleted or replaced.
pub fn is_still_at(file: &File, path: &Path) -> bool {
    matches!((file.metadata(), fs::symlink_metadata(path)), (Ok(a), Ok(b)) if is_same(&a, &b))
}

/// Nothing that fails here gets better by itself.
pub fn will_pass(_error: &io::Error) -> bool {
    false
}

/// Whoever may write into the directory may also use the files in it, whatever this user's umask is.
/// Works on the open file, because another user could put a link in the place of its path.
pub fn share_like_directory(path: &Path, file: &File) {
    let directory = path.parent().map(fs::metadata);
    if let Some(Ok(directory)) = directory
        && directory.mode() & 0o022 != 0
        && let Ok(own) = file.metadata()
    {
        let mask = if own.is_dir() { 0o7777 } else { 0o666 };
        // A file system without modes is no reason to stop.
        let _ = file.set_permissions(Permissions::from_mode(directory.mode() & mask));
    }
}

pub fn create_shared_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        Err(_) if fs::symlink_metadata(path)?.is_dir() => return Ok(()),
        Err(_) => {
            let text = format!("{} is no directory", path.display());
            return Err(io::Error::other(text));
        }
        Ok(()) => {}
    }
    let directory = without_following_links(File::options().read(true)).open(path)?;
    share_like_directory(path, &directory);
    Ok(())
}

/// While this exists, Ctrl-Z in the terminal does not stop the process. It stops when this is gone.
pub struct NotStoppedByTerminal(libc::sigset_t);

impl NotStoppedByTerminal {
    pub fn new() -> Self {
        unsafe {
            let (mut stops, mut before) = (zeroed(), zeroed());
            libc::sigemptyset(&mut stops);
            for signal in [libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU] {
                libc::sigaddset(&mut stops, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &stops, &mut before);
            NotStoppedByTerminal(before)
        }
    }
}

impl Drop for NotStoppedByTerminal {
    fn drop(&mut self) {
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
    }
}

pub fn default_directory() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let home = absolute("HOME");
    let base = if cfg!(target_os = "macos") {
        home?.join("Library/Application Support")
    } else {
        absolute("XDG_STATE_HOME").or(home.map(|home| home.join(".local/state")))?
    };
    Some(base.join("machine-lock"))
}

/// Creates the directory, for this user alone, if it is not there.
pub fn create_private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Closes the tool's own directory to others, who may have been let in before. If the user put a link
/// in its place, the mode of the directory behind it is theirs to choose.
pub fn make_private(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_symlink() {
        return Ok(());
    }
    fs::set_permissions(path, Permissions::from_mode(0o700))
}

/// Bytes of memory in the machine, if the system says.
pub fn memory() -> Option<u64> {
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    Some(u64::try_from(pages).ok()? * u64::try_from(size).ok()?)
}

/// The cores of the machine. Everybody in a pool has to see the same number, so the limits of one
/// process, such as a container's or `taskset`, are left out.
pub fn cores() -> u64 {
    let cores = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    u64::try_from(cores).unwrap_or(1).max(1)
}

/// How many processes ran or wanted to run during the last minute, on average.
pub fn load() -> Option<f64> {
    let mut load = 0.0;
    (unsafe { libc::getloadavg(&mut load, 1) } == 1).then_some(load)
}

/// Bytes that this user can still write into the folder.
pub fn disk_free(folder: &Path) -> Option<u64> {
    let folder = CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut data = unsafe { zeroed::<libc::statvfs>() };
    if unsafe { libc::statvfs(folder.as_ptr(), &mut data) } != 0 {
        return None;
    }
    // Their types differ between systems.
    #[allow(clippy::useless_conversion)]
    Some(u64::from(data.f_bavail) * u64::from(data.f_frsize))
}

/// Keeps the machine from falling asleep until this process has ended. Closing a laptop still sends it
/// to sleep. Linux has no way that is there on every machine.
pub fn keep_awake() {
    if cfg!(target_os = "macos") {
        let _ = Command::new("/usr/bin/caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Why the system told nothing about a process. A sandbox may refuse in the same words whether there
/// is one or not, but a signal finds none only when there is none.
fn why_nothing_was_told(pid: u32) -> io::Error {
    let is_there = unsafe { libc::kill(pid as i32, 0) } == 0
        || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    match is_there {
        true => io::ErrorKind::PermissionDenied.into(),
        false => io::ErrorKind::NotFound.into(),
    }
}

/// A process that has not ended. When there is none the error is `NotFound`, and another one when the
/// system refuses to tell.
#[cfg(target_os = "macos")]
pub fn process(pid: u32) -> io::Result<Relative> {
    // Every waiting job asks this all the time. The other way goes through all processes there are.
    let mut data: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of_val(&data) as i32;
    let read = unsafe {
        let data = (&raw mut data).cast();
        libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, data, size)
    };
    if read != size {
        return process_of_anybody(pid);
    }
    let name = data.pbi_name.iter().map(|byte| *byte as u8);
    let name: Vec<u8> = name.take_while(|byte| *byte != 0).collect();
    Ok(Relative {
        process: Process {
            pid,
            start: data.pbi_start_tvsec * 1_000_000 + data.pbi_start_tvusec,
        },
        parent: data.pbi_ppid,
        names: vec![String::from_utf8_lossy(&name).into_owned()],
    })
}

/// The number, the parent and the group of each process, also of those that have ended and that nobody
/// has asked about. Nothing if the system does not tell. Those in `known` need no parent and no group.
#[cfg(target_os = "macos")]
pub fn processes(_known: &HashSet<i32>) -> Vec<[i32; 3]> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
    let mut list = |data: *mut libc::c_void, mut size: usize| {
        let none = std::ptr::null_mut();
        let count = name.len() as u32;
        let result = unsafe { libc::sysctl(name.as_mut_ptr(), count, data, &mut size, none, 0) };
        (result == 0).then_some(size)
    };
    // The system adds room for some that start meanwhile.
    let size = list(std::ptr::null_mut(), 0).unwrap_or(0);
    let mut data = vec![0_u8; size];
    let size = list(data.as_mut_ptr().cast(), size).unwrap_or(0);
    let whole = data[..size].as_chunks::<{ kinfo::SIZE }>().0.iter();
    whole
        .map(|one| {
            [kinfo::PID, kinfo::PARENT, kinfo::GROUP]
                .map(|at| i32::from_ne_bytes(one[at..at + 4].try_into().unwrap()))
        })
        .collect()
}

/// What a process has taken, with those of its children that have ended.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // The other crate has nothing else that is needed here.
pub fn spent_by(pid: i32) -> Option<Spent> {
    let mut data: libc::rusage_info_v1 = unsafe { zeroed() };
    let mut ticks = libc::mach_timebase_info { numer: 0, denom: 0 };
    let result = unsafe {
        libc::mach_timebase_info(&mut ticks);
        libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V1, (&raw mut data).cast())
    };
    let own = data.ri_user_time + data.ri_system_time;
    let time = own + data.ri_child_user_time + data.ri_child_system_time;
    let time = u128::from(time) * u128::from(ticks.numer) / u128::from(ticks.denom.max(1));
    (result == 0).then(|| Spent {
        time: Duration::from_nanos(time as u64),
        memory: Some(data.ri_phys_footprint),
    })
}

/// The number, the parent and the group of each process, also of those that have ended and that nobody
/// has asked about. Nothing if the system does not tell. Those in `known` need no parent and no group:
/// to read about every process once a second would cost too much.
#[cfg(not(target_os = "macos"))]
pub fn processes(known: &HashSet<i32>) -> Vec<[i32; 3]> {
    let numbers = fs::read_dir("/proc").into_iter().flatten().flatten();
    let numbers = numbers.filter_map(|item| item.file_name().to_str()?.parse().ok());
    let relatives = |pid: i32| {
        if known.contains(&pid) {
            return Some([pid, 0, 0]);
        }
        let fields = stat(pid)?;
        Some([pid, *fields.first()? as i32, *fields.get(1)? as i32])
    };
    numbers.filter_map(relatives).collect()
}

/// The numbers behind the state in `/proc/PID/stat`: the parent, the group and so on.
#[cfg(not(target_os = "macos"))]
fn stat(pid: i32) -> Option<Vec<i64>> {
    let text = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let text = String::from_utf8_lossy(&text);
    let (_, fields) = text.rsplit_once(") ")?;
    let numbers = fields.split_ascii_whitespace().skip(1).take(14);
    Some(numbers.map(|field| field.parse().unwrap_or(0)).collect())
}

/// What a process has taken, with those of its children that have ended.
#[cfg(not(target_os = "macos"))]
pub fn spent_by(pid: i32) -> Option<Spent> {
    let ticks: i64 = stat(pid)?.get(10..14)?.iter().sum();
    let (each, page) = unsafe {
        (
            libc::sysconf(libc::_SC_CLK_TCK),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    // Without the pages of files, which many processes have in common and the system can drop.
    let pages = fs::read_to_string(format!("/proc/{pid}/statm")).ok();
    let pages = pages.and_then(|text| {
        let mut fields = text
            .split(' ')
            .skip(1)
            .map(|field| field.parse::<u64>().ok());
        Some(fields.next()??.saturating_sub(fields.next()??))
    });
    Some(Spent {
        time: Duration::from_secs_f64(ticks as f64 / each as f64),
        memory: pages.map(|pages| pages * page as u64),
    })
}

/// The processor time of the processes that this one started and that have ended, with all below them.
pub fn spent_by_the_ended() -> Duration {
    let mut data: libc::rusage = unsafe { zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut data) };
    let time = |time: libc::timeval| {
        Duration::from_secs(time.tv_sec as u64) + Duration::from_micros(time.tv_usec as u64)
    };
    time(data.ru_utime) + time(data.ru_stime)
}

/// Where things are in `struct kinfo_proc`, which the libc crate does not have.
#[cfg(target_os = "macos")]
mod kinfo {
    pub const SIZE: usize = 648;
    pub const STATE: usize = 36;
    pub const PID: usize = 40;
    pub const NAME: std::ops::Range<usize> = 243..260;
    pub const PARENT: usize = 560;
    pub const GROUP: usize = 564;
}

/// The same, also for another user's process, such as the `login` between a terminal and its shell.
#[cfg(target_os = "macos")]
fn process_of_anybody(pid: u32) -> io::Result<Relative> {
    use kinfo::{NAME, PARENT, PID, SIZE, STATE};
    const ZOMBIE: u8 = 5;
    let mut name = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        pid as i32,
    ];
    let mut data = [0_u8; SIZE];
    let mut size = SIZE;
    let result = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as u32,
            data.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    let number = |at: usize| u32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
    if result != 0 || size != SIZE || number(PID) != pid {
        return Err(why_nothing_was_told(pid));
    }
    if data[STATE] == ZOMBIE {
        return Err(io::ErrorKind::NotFound.into());
    }
    let seconds = u64::from_ne_bytes(data[..8].try_into().unwrap());
    let name = data[NAME].split(|byte| *byte == 0).next().unwrap();
    Ok(Relative {
        process: Process {
            pid,
            start: seconds * 1_000_000 + u64::from(number(8)),
        },
        parent: number(PARENT),
        names: vec![String::from_utf8_lossy(name).into_owned()],
    })
}

/// A process that has not ended. When there is none the error is `NotFound`, and another one when the
/// system refuses to tell.
#[cfg(not(target_os = "macos"))]
pub fn process(pid: u32) -> io::Result<Relative> {
    let folder = Path::new("/proc").join(pid.to_string());
    let text = std::fs::read(folder.join("stat")).map_err(|_| why_nothing_was_told(pid))?;
    // A long name is cut, maybe inside a character.
    let text = String::from_utf8_lossy(&text);
    let mut found = from_stat(pid, &text).ok_or(io::ErrorKind::NotFound)?;
    // For a script the name is the script's, and the program is the shell that runs it.
    if let Ok(program) = std::fs::read_link(folder.join("exe"))
        && let Some(name) = program.file_name()
    {
        let name = name.to_string_lossy();
        let name = name.strip_suffix(" (deleted)").unwrap_or(&name);
        found.names.push(name.to_owned());
    }
    Ok(found)
}

/// `PID (NAME) STATE PARENT … START …`, where the name can contain anything.
#[cfg(any(test, not(target_os = "macos")))]
fn from_stat(pid: u32, text: &str) -> Option<Relative> {
    let (front, rest) = text.rsplit_once(") ")?;
    let (_, name) = front.split_once(" (")?;
    let fields: Vec<&str> = rest.split_ascii_whitespace().collect();
    // The state is that of the first thread, and the others can go on without it.
    let threads: u32 = fields.get(17)?.parse().ok()?;
    if matches!(*fields.first()?, "Z" | "X") && threads <= 1 {
        return None;
    }
    Some(Relative {
        process: Process {
            pid,
            start: fields.get(19)?.parse().ok()?,
        },
        parent: fields.get(1)?.parse().ok()?,
        names: vec![name.to_owned()],
    })
}

// None of these may start a process: until that runs its own program, it has the files of the other
// tests open, and what those have locked stays locked.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_proc_is_read_whatever_the_name_is() {
        let numbers = "7 7 7 0 -1 4194304 1 0 0 0 5 6 0 0 20 0 1 0 98765 1000 2";
        let text = format!("42 (a) b (c) S 7 {}", &numbers[2..]);
        let found = from_stat(42, &text).unwrap();
        assert_eq!((found.process.pid, found.process.start), (42, 98765));
        assert_eq!((found.parent, found.names), (7, vec!["a) b (c".to_owned()]));
        assert!(from_stat(42, &text.replace(" S ", " Z ")).is_none());
        let others_go_on = text.replace(" S ", " Z ").replace(" 20 0 1 ", " 20 0 2 ");
        assert_eq!(from_stat(42, &others_go_on).unwrap().process.pid, 42);
        assert!(from_stat(42, "").is_none());
    }

    /// The one may write down whose job it is, and the other look for it later.
    #[cfg(target_os = "macos")]
    #[test]
    fn both_ways_say_the_same_about_a_process() {
        let (own, same) = (std::process::id(), process_of_anybody(std::process::id()));
        let (own, same) = (process(own).unwrap(), same.unwrap());
        assert_eq!((own.process, own.parent), (same.process, same.parent));
        // This way cuts a long name later.
        assert!(own.names[0].starts_with(&same.names[0]), "{:?}", own.names);
    }

    #[test]
    fn this_process_and_its_parent_are_found() {
        let own = process(std::process::id()).unwrap();
        assert_eq!(own.parent, std::os::unix::process::parent_id());
        assert!(own.process.start >= process(own.parent).unwrap().process.start);
        assert_eq!(process(own.process.pid).unwrap().process, own.process);
        assert!(own.names[0].starts_with("machine"), "{:?}", own.names);
        // Belongs to another user, unless the tests run as root.
        assert!(process(1).is_ok());
        // Larger than any system's numbers.
        let nobody = process(i32::MAX as u32).map(|found| found.process);
        assert_eq!(nobody.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(
            why_nothing_was_told(1).kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
