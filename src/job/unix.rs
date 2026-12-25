//! What jobs need from Unix.

use std::fs::{DirBuilder, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use crate::owner::Process;
use crate::pool::Held;
use crate::system::{process, share};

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

/// Makes the log this process's standard output and error.
pub fn write_to(log: &File) -> io::Result<()> {
    for stream in [1, 2] {
        if unsafe { libc::dup2(log.as_raw_fd(), stream) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The processes of a job's command.
pub struct Group(i32);

impl Group {
    /// Starts the command in a process group of its own. It keeps the place when only the supervisor is
    /// killed.
    pub fn start(command: &mut Command, held: &Held) -> io::Result<(Child, Self)> {
        share(held)?;
        let child = command.process_group(0).spawn()?;
        let group = Group(child.id() as i32);
        Ok((child, group))
    }

    /// The group that a supervisor left behind, as long as its first process lives.
    pub fn left_by_a_supervisor(command: Process) -> Option<Self> {
        let first = process(command.pid).ok()?;
        (first.process == command).then_some(Group(command.pid as i32))
    }

    pub fn is_alive(&self) -> bool {
        unsafe { libc::kill(-self.0, 0) == 0 }
    }

    /// TERM, which a stopped process gets only when it goes on.
    pub fn ask_to_end(&self) {
        unsafe {
            libc::kill(-self.0, libc::SIGTERM);
            libc::kill(-self.0, libc::SIGCONT);
        }
    }

    pub fn kill(&self) {
        unsafe { libc::kill(-self.0, libc::SIGKILL) };
    }

    /// Lets what the command left behind live on.
    pub fn leave(self) {}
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

/// It is an error if something is there already.
pub fn create_closed_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}
