//! The parts that differ on Windows: Ctrl-C, the watched requester, and running the command.
//!
//! The lock belongs to the tool alone: the command inherits its standard streams and nothing that
//! the tool opened. The tool puts itself in a job that Windows ends together with the tool. What it
//! starts is in the job too, so a killed tool leaves no command running without a place.

use std::ffi::{OsStr, c_void};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::ptr::{null, null_mut};
use std::slice::from_raw_parts;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DELETE_PENDING, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES,
    ERROR_SHARING_VIOLATION, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, RtlNtStatusToDosError,
    STATUS_INFO_LENGTH_MISMATCH, STATUS_SUCCESS, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetDiskFreeSpaceExW, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetCurrentProcess, GetProcessTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;
use windows_sys::core::BOOL;

use crate::owner::{Process, Relative};
use crate::pool::Held;
use crate::{End, cannot_run, say};

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const SIGINT: i32 = 2;

/// Set by Ctrl-C and Ctrl-Break.
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// The console sends Ctrl-C to the command too, so the tool only notes it. A handler, unlike the
/// "ignore Ctrl-C" setting, is not inherited by the command. Closing the window keeps its default:
/// the tool ends, and the job with it.
unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
    let cancelled = event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT;
    if cancelled {
        CANCELLED.store(true, SeqCst);
    }
    cancelled.into()
}

pub fn pending_signal() -> Option<i32> {
    CANCELLED.load(SeqCst).then_some(SIGINT)
}

pub fn die_by(signal: i32) -> ! {
    exit(128 + signal)
}

pub fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    // A failed snapshot is -1, and every other failure is null.
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub fn succeeded(result: BOOL) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn set_job_limits(job: &OwnedHandle, flags: u32) -> io::Result<()> {
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    limits.BasicLimitInformation.LimitFlags = flags;
    succeeded(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast::<c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    })
}

/// The process in the system's list, which ends without it when it has just ended.
fn entry_of(pid: u32) -> io::Result<PROCESSENTRY32W> {
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    succeeded(unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) })?;
    while entry.th32ProcessID != pid {
        succeeded(unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) })?;
    }
    Ok(entry)
}

fn open_process(pid: u32) -> io::Result<OwnedHandle> {
    let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    owned(unsafe { OpenProcess(access, 0, pid) })
}

/// The bytes of memory that belong to this process alone.
pub fn memory_of(pid: u32) -> Option<u64> {
    let process = open_process(pid).ok()?;
    let mut data: PROCESS_MEMORY_COUNTERS = unsafe { zeroed() };
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let result = unsafe { K32GetProcessMemoryInfo(process.as_raw_handle(), &mut data, size) };
    (result != 0).then_some(data.PagefileUsage as u64)
}

fn start_time(process: HANDLE) -> Option<u64> {
    let [mut start, mut end, mut kernel, mut user]: [FILETIME; 4] = unsafe { zeroed() };
    let result = unsafe { GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user) };
    succeeded(result).ok()?;
    Some(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
}

fn nobody() -> io::Error {
    io::ErrorKind::NotFound.into()
}

/// What `process` says, from the list of all processes. It is for everybody, while a process of another
/// user can only be opened by an administrator.
fn process_of_anybody(pid: u32) -> io::Result<Relative> {
    // The entries begin at multiples of eight bytes.
    let mut list: Vec<u64> = Vec::new();
    let mut needed = 0;
    loop {
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                list.as_mut_ptr().cast(),
                size_of_val(&list[..]) as u32,
                &mut needed,
            )
        };
        match status {
            STATUS_SUCCESS => break,
            // With room for the processes that start meanwhile.
            STATUS_INFO_LENGTH_MISMATCH => list.resize(needed as usize / 8 + 8192, 0),
            _ => {
                let code = unsafe { RtlNtStatusToDosError(status) };
                return Err(io::Error::from_raw_os_error(code as i32));
            }
        }
    }
    let mut entry: *const SYSTEM_PROCESS_INFORMATION = list.as_ptr().cast();
    loop {
        let found = unsafe { &*entry };
        // One that has ended has no threads, and stays while somebody has a handle of it.
        if found.UniqueProcessId as usize == pid as usize && found.NumberOfThreads > 0 {
            let name = found.ImageName;
            let units = match name.Buffer.is_null() {
                true => &[],
                false => unsafe { from_raw_parts(name.Buffer, name.Length as usize / 2) },
            };
            // `windows-sys` has no name for it. It is what `start_time` says.
            let start = found.Reserved1[24..32].try_into().unwrap();
            let start = u64::from_ne_bytes(start);
            return Ok(Relative {
                process: Process { pid, start },
                parent: found.Reserved2 as usize as u32,
                names: vec![String::from_utf16_lossy(units)],
            });
        }
        if found.NextEntryOffset == 0 {
            return Err(nobody());
        }
        entry = unsafe { entry.byte_add(found.NextEntryOffset as usize) };
    }
}

/// A process that has not ended. When there is none the error is `NotFound`, and another one when the
/// system refuses to tell.
pub fn process(pid: u32) -> io::Result<Relative> {
    // Any other error is about the asking and says nothing about the process.
    let nobody_if = |code: u32| {
        move |error: io::Error| match error.raw_os_error() == Some(code as i32) {
            true => nobody(),
            false => error,
        }
    };
    // What the system says about a number that no process has.
    let process = match open_process(pid).map_err(nobody_if(ERROR_INVALID_PARAMETER)) {
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            return process_of_anybody(pid);
        }
        result => result?,
    };
    // Somebody may still have a handle of one that has ended.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
        return Err(nobody());
    }
    let start = start_time(process.as_raw_handle()).ok_or_else(io::Error::last_os_error)?;
    // It is not in the list any more if it has just ended.
    let entry = entry_of(pid).map_err(nobody_if(ERROR_NO_MORE_FILES))?;
    let name = entry.szExeFile.split(|unit| *unit == 0).next().unwrap();
    Ok(Relative {
        process: Process { pid, start },
        parent: entry.th32ParentProcessID,
        names: vec![String::from_utf16_lossy(name)],
    })
}

/// The parent, to be watched. One that is gone already is nobody to wait for (`start` ends like
/// that), and its pid may by now belong to a process that is younger than this one.
pub fn open_parent() -> Option<OwnedHandle> {
    let own = entry_of(std::process::id()).ok()?;
    let parent = open_process(own.th32ParentProcessID).ok()?;
    let is_older =
        start_time(parent.as_raw_handle())? <= start_time(unsafe { GetCurrentProcess() })?;
    is_older.then_some(parent)
}

/// Watches who queued the command, and runs it.
pub struct Supervisor {
    job: OwnedHandle,
    watched: Vec<OwnedHandle>,
    requester_was_gone: bool,
}

/// An orderly end leaves alone what the command left behind, such as a compiler server.
impl Drop for Supervisor {
    fn drop(&mut self) {
        if let Err(error) = set_job_limits(&self.job, 0) {
            say(&format!(
                "cannot let go of the job, so Windows ends what the command left behind: {error}"
            ));
        }
    }
}

/// From now on Ctrl-C is told by `pending_signal`.
pub fn notice_signals() {
    unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
}

impl Supervisor {
    /// Created before the command gets its number, so its place is never held outside the job.
    pub fn new(requester: Option<i32>) -> Result<Self, String> {
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })
            .and_then(|job| {
                set_job_limits(&job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
                succeeded(unsafe {
                    AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess())
                })?;
                Ok(job)
            })
            .map_err(|error| format!("cannot set up the job for the command: {error}"))?;
        // If this fails, Ctrl-C ends the tool at once, and the job ends the command.
        notice_signals();
        let mut watched: Vec<_> = open_parent().into_iter().collect();
        let mut requester_was_gone = false;
        if let Some(pid) = requester {
            match open_process(pid as u32) {
                Ok(process) => watched.push(process),
                // Windows says this when there is no such process.
                Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => {
                    requester_was_gone = true;
                }
                Err(error) => return Err(format!("cannot watch process {pid}: {error}")),
            }
        }
        Ok(Supervisor {
            job,
            watched,
            requester_was_gone,
        })
    }

    pub fn requester_is_gone(&self) -> bool {
        self.requester_was_gone
            || self.watched.iter().any(|process| {
                (unsafe { WaitForSingleObject(process.as_raw_handle(), 0) }) == WAIT_OBJECT_0
            })
    }

    /// Runs the command in its place and frees the place.
    pub fn run(self, mut command: Command, held: Held) -> End {
        let end = match pending_signal() {
            Some(signal) => End::Signal(signal),
            None => self.run_child(&mut command),
        };
        drop(self);
        held.release();
        end
    }

    fn run_child(&self, command: &mut Command) -> End {
        keep_streams_to_this_process();
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return cannot_run(command, &error),
        };
        // Ctrl-C may have come before the command existed, which then knows nothing of it.
        self.end_if_cancelled(130);
        let result = child.wait();
        let status = result.as_ref().ok().and_then(|status| status.code());
        self.end_if_cancelled(status.unwrap_or(130));
        match result {
            Ok(_) => End::Exit(status.unwrap_or(1)),
            Err(error) => cannot_run(command, &error),
        }
    }

    /// A cancelled command can leave parts of itself running. This ends them and the tool in one
    /// step. The lock is still held here, and Windows frees it as the tool ends.
    fn end_if_cancelled(&self, status: i32) {
        if CANCELLED.load(SeqCst) {
            unsafe { TerminateJobObject(self.job.as_raw_handle(), status as u32) };
            // Not reached unless that failed. The job then ends because its last handle closes.
            exit(status);
        }
    }
}

/// The command gets copies of the standard streams, and besides them every handle that can be
/// inherited: with the originals among those, a server that it leaves behind would keep the caller's
/// pipes open without knowing it, and whoever reads them would wait for the end of the server.
fn keep_streams_to_this_process() {
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        keep_to_this_process(unsafe { GetStdHandle(stream) });
    }
}

/// Lets no child inherit this. False if nothing is open under this handle.
pub fn keep_to_this_process(handle: HANDLE) -> bool {
    unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) != 0 }
}

pub fn run_without_lock(mut command: Command) -> End {
    // As in a place, Ctrl-C is the command's to handle. Without this the tool would end first.
    notice_signals();
    keep_streams_to_this_process();
    match command.status() {
        Ok(status) => End::Exit(status.code().unwrap_or(1)),
        Err(error) => cannot_run(&command, &error),
    }
}

/// Windows itself adds only `.exe` to a name, but npm, gradle and many others are `.cmd` or `.bat`
/// files, which a shell finds through PATHEXT.
pub fn program(name: &OsStr) -> PathBuf {
    let given = Path::new(name);
    let extensions = std::env::var("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD".to_owned());
    let extensions: Vec<_> = extensions
        .split(';')
        .filter(|text| !text.is_empty())
        .collect();
    let own = given.extension().unwrap_or_default();
    if extensions
        .iter()
        .any(|text| own.eq_ignore_ascii_case(text.trim_start_matches('.')))
    {
        return given.to_owned();
    }
    let directories: Vec<PathBuf> = match given.parent() {
        Some(parent) if parent != Path::new("") => vec![PathBuf::new()],
        _ => std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect(),
    };
    for directory in directories {
        for extension in &extensions {
            let mut candidate = directory.join(given).into_os_string();
            candidate.push(extension);
            if Path::new(&candidate).is_file() {
                return candidate.into();
            }
        }
    }
    given.to_owned()
}

pub fn without_following_links(options: &mut OpenOptions) -> &mut OpenOptions {
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
}

/// How many names (hard links) the file has.
pub fn names(file: &File, _data: &Metadata) -> io::Result<u64> {
    let mut data: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    succeeded(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut data) })?;
    Ok(data.nNumberOfLinks.into())
}

/// Files that follow each other under one name differ in their times, which are exact here.
pub fn number(_data: &Metadata) -> u64 {
    0
}

/// Whether two paths lead to one directory. A path that leads nowhere is no directory.
pub fn is_same_directory(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Not looked at here. On Unix this tells a file that was deleted or replaced from the one at `path`.
pub fn is_still_at(_file: &File, _path: &Path) -> bool {
    true
}

/// Somebody else has the file open in a way that keeps this process out, or it is being deleted.
pub fn will_pass(error: &io::Error) -> bool {
    let errors = [
        ERROR_ACCESS_DENIED,
        ERROR_SHARING_VIOLATION,
        ERROR_DELETE_PENDING,
    ];
    let code = error.raw_os_error();
    errors.iter().any(|known| code == Some(*known as i32))
}

/// Files here take their permissions from the directory.
pub fn share_like_directory(_path: &Path, _file: &File) {}

pub fn create_shared_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// No terminal stops a process here.
pub struct NotStoppedByTerminal;

impl NotStoppedByTerminal {
    pub fn new() -> Self {
        NotStoppedByTerminal
    }
}

/// A command never outlives its tool here, so a tool that has a place is running.
pub fn is_alive(_pid: i32) -> bool {
    true
}

pub fn default_directory() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("machine-lock"))
}

/// It takes its permissions from the directory above.
pub fn create_private_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// The local application data of a user is closed to other users already.
pub fn make_private(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Bytes of memory in the machine, if the system says.
pub fn memory() -> Option<u64> {
    let mut status: MEMORYSTATUSEX = unsafe { zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    succeeded(unsafe { GlobalMemoryStatusEx(&mut status) }).ok()?;
    Some(status.ullTotalPhys)
}

/// The cores of the machine, in all of its processor groups.
pub fn cores() -> u64 {
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }
        .max(1)
        .into()
}

/// Windows has no such number.
pub fn load() -> Option<f64> {
    None
}

/// Bytes that this user can still write into the folder.
pub fn disk_free(folder: &Path) -> Option<u64> {
    let folder: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    let result = unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, null_mut(), null_mut()) };
    succeeded(result).ok().map(|()| free)
}

/// Keeps the machine from falling asleep until this process has ended.
pub fn keep_awake() {
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one may write down whose job it is, and the other look for it later.
    #[test]
    fn both_ways_say_the_same_about_a_process() {
        let own = std::process::id();
        let (one, other) = (process(own).unwrap(), process_of_anybody(own).unwrap());
        assert_eq!((one.process, one.parent), (other.process, other.parent));
        assert_eq!(one.names, other.names);
        // All numbers of processes are multiples of four.
        let error = process_of_anybody(own + 1).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
