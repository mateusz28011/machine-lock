//! The parts that differ on Unix: signals, the watched requester, and running the command.
//!
//! The command runs as a child that inherits the locked files. When it ends, the tool unlocks them,
//! so a server that it left behind holds nothing. If the tool is killed instead, the inherited files
//! keep the lock until the command is gone.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::mem::zeroed;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};

use crate::lock::Held;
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

fn is_alive(pid: i32) -> bool {
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Watches who queued the command, and runs it.
pub struct Supervisor {
    parent: i32,
    requester: Option<i32>,
}

impl Supervisor {
    pub fn new(requester: Option<i32>) -> Result<Self, String> {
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

    /// Runs the command under the lock and frees the lock.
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
    for file in held.files() {
        // Opened files are closed in a command unless this flag is cleared.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) } == -1 {
            let error = io::Error::last_os_error();
            return End::Failed(
                2,
                format!("cannot share the lock with the command: {error}"),
            );
        }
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

/// Becomes the command: without a lock of its own, the tool has nothing to wait for.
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
pub fn names(file: &File) -> io::Result<u64> {
    Ok(file.metadata()?.nlink())
}

/// Works on the open file, because another user could put a link in the place of its path.
pub fn allow_everyone(file: &File, mode: u32) {
    // A file system without modes is no reason to stop.
    let _ = file.set_permissions(Permissions::from_mode(mode));
}

pub fn create_shared_directory(path: &Path) -> io::Result<()> {
    fs::create_dir(path)?;
    let directory = without_following_links(File::options().read(true)).open(path)?;
    allow_everyone(&directory, 0o777);
    Ok(())
}

/// The holder's pid is the tool's. If it was killed, say who has the lock now.
pub fn with_liveness(who: &str, lock: &Path) -> String {
    let pid = who
        .strip_prefix("pid ")
        .and_then(|rest| rest.split(' ').next())
        .and_then(|pid| pid.parse().ok());
    if pid.is_none_or(is_alive) {
        return who.to_owned();
    }
    let lock = lock.display();
    format!(
        "{who}; that pid is no longer running, so a process it started still holds the lock: \
         `lsof {lock}` names it"
    )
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

pub fn create_private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    // The directory is this tool's own, and one that was there already may be open to others. If the
    // user put a link in its place, the mode of the directory behind it is theirs to choose.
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
