//! What jobs need from Unix.

use std::collections::{HashMap, HashSet};
use std::fs::{DirBuilder, File, Permissions};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use super::usage::Spent;
use crate::owner::Process;
use crate::pool::Held;
use crate::system::{
    create_shared_directory, process, processes, share, spent_by, spent_by_the_ended,
    without_following_links,
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_signal: libc::c_int) {
    INTERRUPTED.store(true, SeqCst);
}

/// Notes the first Ctrl-C instead of ending by it. The second one ends this process as usual. Where
/// the caller ignores it, as a shell does for its background, it stays ignored.
pub fn catch_interrupt() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGINT, std::ptr::null(), &mut action);
        if action.sa_sigaction == libc::SIG_IGN {
            return;
        }
        action.sa_sigaction = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESETHAND | libc::SA_RESTART;
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(SeqCst)
}

/// Starts `command` outside the caller's session, process group and terminal, and as nobody's child:
/// what ends the caller, or all processes below it, does not find it.
pub fn start_apart(command: &mut Command) -> io::Result<Child> {
    unsafe {
        command.pre_exec(|| {
            let between = libc::getpid();
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(io::Error::last_os_error()),
                0 => {
                    // Until the process between is gone, it would still be taken for the parent.
                    while libc::getppid() == between {
                        libc::usleep(500);
                    }
                    Ok(())
                }
                _ => libc::_exit(0),
            }
        });
    }
    let mut between = command.spawn()?;
    // It ends at once. Without a status, the caller of this program ignores its children's ends.
    let _ = between.wait();
    Ok(between)
}

/// Closes what the caller had open besides the standard streams. It may wait for the end of a pipe
/// that would otherwise stay open here for as long as the job lasts. Signals that it ignores, as
/// `nohup` does and a shell for its background, mean nothing to a job either.
pub fn let_go_of_the_caller() {
    for signal in 1..32 {
        // Fails for the two that nobody can ignore.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    // As Rust has it, so that writing to a closed pipe is an error and not the end.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let numbers = std::fs::read_dir("/dev/fd").into_iter().flatten().flatten();
    let open: Vec<i32> = numbers
        .filter_map(|item| item.file_name().to_str()?.parse().ok())
        .collect();
    for number in open.into_iter().filter(|number| *number > 2) {
        unsafe { libc::close(number) };
    }
}

/// The way to the caller, which stays open when the standard output becomes the log.
pub fn standard_output() -> io::Result<File> {
    Ok(io::stdout().as_fd().try_clone_to_owned()?.into())
}

/// Every write goes to the end.
pub fn create_log(path: &Path) -> io::Result<File> {
    File::options().append(true).create_new(true).open(path)
}

/// Makes the log this process's standard output and error.
pub fn write_to(log: &File) -> io::Result<()> {
    for stream in [1, 2] {
        if unsafe { libc::dup2(log.as_raw_fd(), stream) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// No process has more of them above it.
const DEEPEST: usize = 1000;
/// After so many looks it is found out again which processes belong to others.
const FORGET_AFTER: u32 = 10;

/// The processes of a job's command.
pub struct Group {
    number: i32,
    /// How often somebody looked, and the processes that belonged to others at the last look.
    foreign: Mutex<(u32, HashSet<i32>)>,
}

impl Group {
    fn new(number: i32) -> Self {
        Group {
            number,
            foreign: Mutex::default(),
        }
    }

    /// Starts the command in a process group of its own. It keeps the place when only the supervisor is
    /// killed.
    pub fn start(command: &mut Command, held: &Held) -> io::Result<(Child, Self)> {
        share(held)?;
        let child = command.process_group(0).spawn()?;
        let group = Group::new(child.id() as i32);
        Ok((child, group))
    }

    /// The group that a supervisor left behind, as long as its first process lives.
    pub fn left_by_a_supervisor(command: Process) -> Option<Self> {
        let first = process(command.pid).ok()?;
        (first.process == command).then(|| Group::new(command.pid as i32))
    }

    pub fn is_alive(&self) -> bool {
        unsafe { libc::kill(-self.number, 0) == 0 && has_a_living_process(self.number) }
    }

    /// TERM, which a stopped process gets only when it goes on.
    pub fn ask_to_end(&self) {
        unsafe {
            libc::kill(-self.number, libc::SIGTERM);
            libc::kill(-self.number, libc::SIGCONT);
        }
    }

    pub fn kill(&self) {
        unsafe { libc::kill(-self.number, libc::SIGKILL) };
    }

    /// Lets what the command left behind live on.
    pub fn leave(&self) {}

    /// Of the processes of the group and all below them. The system counts the time of one that has
    /// ended for its parent, so nothing is lost of those that start and end between two looks.
    pub fn spent(&self) -> Option<Spent> {
        // First, so that a command which ends now is not counted twice.
        let ended = spent_by_the_ended();
        let mut foreign = self.foreign.lock().expect("nobody fails with it");
        let (looks, foreign) = &mut *foreign;
        // They stay with the others, but a number can get a new process.
        if looks.is_multiple_of(FORGET_AFTER) {
            foreign.clear();
        }
        *looks += 1;
        let relatives: HashMap<i32, (i32, i32)> = processes(foreign)
            .into_iter()
            .map(|[pid, parent, group]| (pid, (parent, group)))
            .collect();
        // How far below the first process of the system, for those that belong to the command.
        let depth = |pid: i32| {
            let (mut depth, mut next, mut is_ours) = (0, pid, false);
            // The list may have been made while a number changed hands, so nobody relies on an end.
            while let Some((parent, group)) = relatives.get(&next)
                && *parent != next
                && depth < DEEPEST
            {
                is_ours |= *group == self.number;
                (depth, next) = (depth + 1, *parent);
            }
            is_ours.then_some((depth, pid))
        };
        let mut ours: Vec<_> = relatives.keys().filter_map(|pid| depth(*pid)).collect();
        *foreign = relatives.keys().copied().collect();
        for (_, pid) in &ours {
            foreign.remove(pid);
        }
        // Parents first: the other way round, one that ends in between would be counted twice.
        ours.sort_unstable();
        let living: Vec<Spent> = ours.iter().filter_map(|(_, pid)| spent_by(*pid)).collect();
        // The command itself is one or the other. What it left behind lives on.
        if living.is_empty() && ended.is_zero() {
            return None;
        }
        let memory: u64 = living.iter().filter_map(|spent| spent.memory).sum();
        Some(Spent {
            time: ended + living.iter().map(|spent| spent.time).sum::<Duration>(),
            memory: (memory > 0).then_some(memory),
        })
    }
}

pub fn signal_of(status: ExitStatus) -> Option<i32> {
    status.signal()
}

pub fn signal_name(signal: i32) -> Option<&'static str> {
    Some(match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        _ => return None,
    })
}

/// macOS does not find those that have ended.
#[cfg(target_os = "macos")]
fn has_a_living_process(_group: i32) -> bool {
    true
}

/// Linux also finds those that have ended and that nobody has asked about. In a container there may
/// be nobody who ever does.
#[cfg(not(target_os = "macos"))]
fn has_a_living_process(group: i32) -> bool {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return true;
    };
    let mut numbers = processes
        .flatten()
        .filter_map(|item| item.file_name().to_str()?.parse::<u32>().ok());
    numbers.any(|pid| {
        let is_in_the_group = unsafe { libc::getpgid(pid as i32) } == group;
        // An error other than this one means that nobody can tell.
        let has_ended = |error: io::Error| error.kind() == io::ErrorKind::NotFound;
        is_in_the_group && !process(pid).is_err_and(has_ended)
    })
}

/// The directory of all jobs. Whoever may write to the pool can make a folder in it, and nobody can
/// remove or rename those of others.
pub fn create_directory_of_jobs(path: &Path) -> io::Result<()> {
    create_shared_directory(path)?;
    let directory = without_following_links(File::options().read(true)).open(path)?;
    let data = directory.metadata()?;
    let mode = data.mode() & 0o7777;
    if data.uid() == unsafe { libc::geteuid() } && mode & 0o1000 == 0 {
        // A file system without modes is no reason to stop.
        let _ = directory.set_permissions(Permissions::from_mode(mode | 0o1000));
    }
    Ok(())
}

/// It is an error if something is there already.
pub fn create_closed_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

/// Whether this is a directory, and this user's.
pub fn check_own_directory(path: &Path) -> io::Result<()> {
    let data = std::fs::symlink_metadata(path)?;
    if data.is_dir() && data.uid() == unsafe { libc::geteuid() } {
        return Ok(());
    }
    Err(io::Error::other("not a directory of this user"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only Linux is asked about each process. This starts none: a new process has all files of this one
    /// for a moment, and with them the locks of the other tests.
    #[test]
    fn a_process_with_the_number_of_another_one_is_found() {
        let own = std::process::id() as i32;
        let group = Group::new(unsafe { libc::getpgrp() });
        group.spent();
        group.foreign.lock().unwrap().1.insert(own);
        for _ in 0..FORGET_AFTER {
            group.spent();
        }
        assert!(!group.foreign.lock().unwrap().1.contains(&own));
    }
}
