//! What jobs need from Windows.
//!
//! The command is in a job object that Windows ends together with the supervisor, which is not in it.
//! The supervisor has a hidden console, so nothing opens a window, and Ctrl-Break can ask the command
//! to end.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsHandle, AsRawHandle, IntoRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, GenerateConsoleCtrlEvent, GetStdHandle, STD_ERROR_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList, QueryInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    GetCurrentProcess, GetProcessHandleCount, INFINITE, OpenThread, ResumeThread,
    THREAD_SUSPEND_RESUME, WaitForSingleObject,
};
use windows_sys::core::BOOL;

use super::usage::Spent;
use crate::owner::Process;
use crate::pool::Held;
use crate::system::{
    create_shared_directory, keep_to_this_process, memory_of, open_parent, owned, set_job_limits,
    succeeded,
};

/// The exit status of a command that was ended from outside, as `taskkill` sets it.
const ENDED: u32 = 1;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    // The second one ends this process as usual, and so does closing the window.
    let noted = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) && !INTERRUPTED.load(SeqCst);
    if noted {
        INTERRUPTED.store(true, SeqCst);
    }
    noted.into()
}

pub fn catch_interrupt() {
    // If this fails, Ctrl-C ends the watching and not the job.
    unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(SeqCst)
}

/// Lets no child inherit what this process has open. Its own standard streams come from the caller,
/// and more can have come by accident; a caller may wait for the end of such a pipe.
fn keep_handles_to_this_process() {
    let mut left = 0;
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut left) };
    // The numbers of handles are small multiples of four.
    for number in (4..1 << 20).step_by(4) {
        if left == 0 {
            break;
        }
        left -= keep_to_this_process(number as HANDLE) as u32;
    }
}

/// Starts `command` outside the caller's console, process group and, where that is allowed, job
/// object. It is still the caller's child, which is why a process `BETWEEN` starts the supervisor.
pub fn start_apart(command: &mut Command) -> io::Result<Child> {
    keep_handles_to_this_process();
    let apart = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    command.creation_flags(apart | CREATE_BREAKAWAY_FROM_JOB);
    // A job object that nobody may leave refuses this.
    command
        .spawn()
        .or_else(|_| command.creation_flags(apart).spawn())
}

/// Nothing to do: `start_apart` let nothing come here.
pub fn let_go_of_the_caller() {}

/// Until then, what ends all processes below the parent's parent finds this one too.
pub fn wait_until_the_parent_is_gone() {
    if let Some(parent) = open_parent() {
        unsafe { WaitForSingleObject(parent.as_raw_handle(), INFINITE) };
    }
}

/// The way to the caller, which stays open when the standard output becomes the log.
pub fn standard_output() -> io::Result<File> {
    Ok(io::stdout().as_handle().try_clone_to_owned()?.into())
}

/// Not opened for appending: the programs of Git Bash, `sh` among them, take a handle that can only do
/// that for one that nobody can write to. All writers have copies of this one, which share its position.
pub fn create_log(path: &Path) -> io::Result<File> {
    File::options().write(true).create_new(true).open(path)
}

/// Makes the log this process's standard output and error.
pub fn write_to(log: &File) -> io::Result<()> {
    for stream in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let new = log.try_clone()?.into_raw_handle();
        unsafe {
            let old = GetStdHandle(stream);
            succeeded(SetStdHandle(stream, new))?;
            CloseHandle(old);
        }
    }
    Ok(())
}

/// `JOBOBJECT_BASIC_PROCESS_ID_LIST` with room for more than one. If a job has more processes than fit,
/// the system tells nothing.
#[repr(C)]
struct ProcessList {
    assigned: u32,
    count: u32,
    pids: [usize; 4096],
}

/// The processes of a job's command.
pub struct Group {
    job: OwnedHandle,
    first: u32,
}

impl Group {
    /// Starts the command in a job object and a process group of its own. It inherits the log as its
    /// standard streams and nothing else, not even `held`: it ends together with the supervisor.
    pub fn start(command: &mut Command, _held: &Held) -> io::Result<(Child, Self)> {
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        set_job_limits(&job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // Suspended until it is in the job, so that nothing it starts can be outside.
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_SUSPENDED);
        let mut child = command.spawn()?;
        let first = child.id();
        let assigned = succeeded(unsafe {
            AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle())
        });
        if let Err(error) = assigned.and_then(|()| resume(first)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, Group { job, first }))
    }

    /// Nothing: the command ended with its supervisor.
    pub fn left_by_a_supervisor(_command: Process) -> Option<Self> {
        None
    }

    /// `T` is what the system has for this kind of information.
    fn ask<T>(&self, kind: JOBOBJECTINFOCLASS) -> Option<T> {
        let mut data: T = unsafe { zeroed() };
        let result = unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                kind,
                (&raw mut data).cast::<c_void>(),
                size_of::<T>() as u32,
                std::ptr::null_mut(),
            )
        };
        (result != 0).then_some(data)
    }

    fn accounts(&self) -> Option<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        self.ask(JobObjectBasicAccountingInformation)
    }

    pub fn is_alive(&self) -> bool {
        self.accounts().is_some_and(|data| data.ActiveProcesses > 0)
    }

    /// The time of all processes that were ever in the job, and the memory of those that live. What the
    /// system calls the peak of a job counts only what each process had at its start.
    pub fn spent(&self) -> Option<Spent> {
        let data = self.accounts()?;
        let list: Option<ProcessList> = self.ask(JobObjectBasicProcessIdList);
        let memory = list.map(|list| {
            let living = list.pids.iter().take(list.count as usize);
            living.filter_map(|pid| memory_of(*pid as u32)).sum()
        });
        // In steps of 100 ns.
        let time = (data.TotalUserTime + data.TotalKernelTime) as u64;
        Some(Spent {
            time: Duration::from_nanos(time * 100),
            memory: memory.filter(|bytes| *bytes > 0),
        })
    }

    pub fn ask_to_end(&self) {
        unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, self.first) };
    }

    pub fn kill(&self) {
        unsafe { TerminateJobObject(self.job.as_raw_handle(), ENDED) };
    }

    /// Lets what the command left behind live on.
    pub fn leave(&self) {
        // If this fails, Windows ends it, and nothing better can be done about it here.
        let _ = set_job_limits(&self.job, 0);
    }
}

/// Lets a process go on that was started suspended and so has one thread.
fn resume(pid: u32) -> io::Result<()> {
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry: THREADENTRY32 = unsafe { zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    succeeded(unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) })?;
    while entry.th32OwnerProcessID != pid {
        succeeded(unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) })?;
    }
    let thread = owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn signal_of(_status: ExitStatus) -> Option<i32> {
    None
}

pub fn signal_name(_signal: i32) -> Option<&'static str> {
    None
}

/// The directory of all jobs.
pub fn create_directory_of_jobs(path: &Path) -> io::Result<()> {
    create_shared_directory(path)
}

/// It takes its permissions from the directory above, and is an error if something is there already.
pub fn create_closed_directory(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Whether this is a directory. Whose it is, the permissions of the pool decide here.
pub fn check_own_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path)?.is_dir() {
        true => Ok(()),
        false => Err(io::Error::other("not a directory")),
    }
}
