//! The lock: who may run, in which order, and who holds it now.
//!
//! An exclusive holder locks `<lock>` exclusively. A shared holder locks `<lock>` shared and one of
//! `<lock>.slot1`, `<lock>.slot2` and so on exclusively, so the system keeps the two kinds apart and
//! the number of slots limits the shared holders. The system frees these locks when a process dies,
//! so nothing has to be repaired.
//!
//! `<lock>.queue/` holds one ticket per waiting command, named by its arrival time. Only the oldest
//! ticket may try the lock. A waiter refreshes its ticket; one left alone for 10 s is cleared.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::system::{self, Supervisor};
use crate::{End, say};

const TICKET_EXPIRES_AFTER: Duration = Duration::from_secs(10);
const RETRY_EVERY: Duration = Duration::from_millis(200);
const UNKNOWN: &str = "unknown";
/// Longer files are cut off when they are read, and `describe` keeps ours well below it.
const LONGEST_FILE: u64 = 4096;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Shared,
    Exclusive,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Shared => "shared",
            Kind::Exclusive => "exclusive",
        }
    }
}

/// A command that holds the lock or waits for it.
pub struct Entry {
    /// The name of its ticket, which no other command ever has. An older shell version of this tool
    /// does not write it for a holder.
    id: Option<String>,
    pub kind: Kind,
    /// `pid N in DIR: COMMAND`
    pub who: String,
    pub since: Option<SystemTime>,
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// The slots, without an end. They are taken from the first on, so the first file that is not there
/// is behind the last one that was ever used.
fn slots(lock: &Path) -> impl Iterator<Item = PathBuf> {
    (1..).map(move |number: usize| beside(lock, &format!(".slot{number}")))
}

fn queue_directory(lock: &Path) -> PathBuf {
    beside(lock, ".queue")
}

/// Where the holder of `file` writes who it is. On Windows a locked file cannot be read by others,
/// so the text is in a file next to it.
fn description_file(file: &Path) -> PathBuf {
    if cfg!(windows) {
        beside(file, ".holder")
    } else {
        file.to_owned()
    }
}

/// Opens a file of the lock. The directory may be shared with other users, so a link to another file
/// is refused, and so is anything that is not a regular file. A second name (a hard link) could be a
/// trap: writing to the lock file would empty somebody's other file.
fn open(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    let mut tries = 0;
    let file = loop {
        match system::without_following_links(options).open(path) {
            // A sharing violation: on Windows a scanner can have a file to itself for a moment.
            Err(error) if cfg!(windows) && error.raw_os_error() == Some(32) && tries < 20 => {
                tries += 1;
                thread::sleep(Duration::from_millis(50));
            }
            result => break result?,
        }
    };
    if !file.metadata()?.is_file() || system::names(&file)? > 1 {
        return Err(io::Error::other(
            "not a regular file, or one with two names",
        ));
    }
    Ok(file)
}

fn open_or_create(path: &Path) -> io::Result<File> {
    loop {
        match open(File::options().read(true).write(true), path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            result => return result,
        }
        // Not found: create it, unless another command does so first.
        match create(path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
}

/// The users of a machine can share a lock file, so all of them may write to a new one. The mode of
/// a file that is already there is left alone.
fn create(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    system::allow_everyone(&file, 0o666);
    Ok(file)
}

/// Descriptions are printed on one line, and other users may have written them.
fn one_line(text: &str) -> String {
    let printable: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    printable.trim().to_owned()
}

/// `pid N in DIR: COMMAND` for this process, short enough for `LONGEST_FILE` in any alphabet.
pub fn describe(command: &[std::ffi::OsString]) -> String {
    let directory = std::env::current_dir().unwrap_or_default();
    let words: Vec<_> = command.iter().map(|word| word.to_string_lossy()).collect();
    let text = format!(
        "pid {} in {}: {}",
        std::process::id(),
        directory.display(),
        words.join(" ")
    );
    one_line(&text).chars().take(1000).collect()
}

fn read(path: &Path) -> String {
    let mut bytes = Vec::new();
    let result = open(File::options().read(true), path)
        .and_then(|file| file.take(LONGEST_FILE).read_to_end(&mut bytes));
    // A file that is gone or unreadable says nothing, and the caller prints "unknown".
    if result.is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn write_description(file: &Path, text: &str) -> io::Result<()> {
    let mut file = open_or_create(&description_file(file))?;
    file.set_len(0)?;
    file.write_all(text.as_bytes())
}

fn taken(result: Result<(), TryLockError>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Whether some process has `path` locked exclusively. This takes the lock shared for an instant,
/// so at worst a waiter that tries at the same moment tries again 0.2 s later.
fn is_held(path: &Path) -> io::Result<bool> {
    let file = match open(File::options().read(true), path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    Ok(!taken(file.try_lock_shared())?)
}

/// The commands that hold the lock now.
pub fn holders(lock: &Path) -> io::Result<Vec<Entry>> {
    let entry = |kind, file: &Path| {
        let file = description_file(file);
        let text = read(&file);
        let mut lines = text.lines();
        let who = one_line(lines.next().unwrap_or_default());
        let id = lines.next().and_then(|line| line.strip_prefix("id: "));
        Entry {
            id: id.map(str::to_owned),
            kind,
            who: if who.is_empty() {
                UNKNOWN.to_owned()
            } else {
                who
            },
            // A holder writes its description once, when it takes the lock.
            since: fs::metadata(&file).and_then(|data| data.modified()).ok(),
        }
    };
    if is_held(lock)? {
        return Ok(vec![entry(Kind::Exclusive, lock)]);
    }
    let mut shared = Vec::new();
    for slot in slots(lock).take_while(|slot| slot.exists()) {
        if is_held(&slot)? {
            shared.push(entry(Kind::Shared, &slot));
        }
    }
    Ok(shared)
}

/// Whether the holder that `held` names (`ID:KIND:PATH`, given to a command under the lock) still
/// has this lock. A server that outlived its build may carry the name of a holder that is gone.
pub fn held_by(held: &str, lock: &Path) -> Option<Kind> {
    let (id, rest) = held.split_once(':')?;
    let (kind, path) = rest.split_once(':')?;
    if path != lock.to_string_lossy() {
        return None;
    }
    let holder = holders(lock)
        .ok()?
        .into_iter()
        .find(|holder| holder.kind.name() == kind && holder.id.as_deref() == Some(id))?;
    Some(holder.kind)
}

/// The names of the live tickets, oldest first. `clear` removes the expired ones: their waiters were
/// killed and will not come back for the lock.
fn live_tickets(queue: &Path, clear: bool) -> io::Result<Vec<String>> {
    let mut live = Vec::new();
    for item in fs::read_dir(queue)? {
        let item = item?;
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        if !name
            .split_once('-')
            .is_some_and(|(time, pid)| time.len() == 17 && digits(time) && digits(pid))
        {
            continue;
        }
        // A ticket that vanished meanwhile belongs to a waiter that has just left.
        let Ok(refreshed) = fs::symlink_metadata(item.path()).and_then(|data| data.modified())
        else {
            continue;
        };
        // A time in the future is as old: the clock was set back, and a live waiter refreshes soon.
        let age = refreshed.elapsed().unwrap_or_else(|ahead| ahead.duration());
        if age > TICKET_EXPIRES_AFTER {
            if clear {
                let _ = fs::remove_file(item.path());
            }
            continue;
        }
        live.push(name);
    }
    live.sort();
    Ok(live)
}

fn read_ticket(queue: &Path, name: &str) -> Entry {
    let text = read(&queue.join(name));
    // Without the line about its kind, a ticket counts as exclusive.
    let (who, kind) = match text.trim_end().rsplit_once('\n') {
        Some((who, "kind: shared")) => (who, Kind::Shared),
        Some((who, "kind: exclusive")) => (who, Kind::Exclusive),
        _ => (text.as_str(), Kind::Exclusive),
    };
    let arrived = name
        .split_once('-')
        .and_then(|(time, _)| time.parse().ok())
        .map(|time| UNIX_EPOCH + Duration::from_micros(time));
    Entry {
        id: Some(name.to_owned()),
        kind,
        who: one_line(who),
        since: arrived,
    }
}

/// The commands that wait for the lock, in the order in which they will get it.
pub fn waiting(lock: &Path) -> io::Result<Vec<Entry>> {
    let queue = queue_directory(lock);
    let names = match live_tickets(&queue, false) {
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        result => result?,
    };
    Ok(names.iter().map(|name| read_ticket(&queue, name)).collect())
}

/// This command's place in the queue, given up when dropped.
struct Ticket {
    queue: PathBuf,
    name: String,
    text: String,
}

impl Ticket {
    fn take(lock: &Path, kind: Kind, who: &str) -> io::Result<Self> {
        let queue = queue_directory(lock);
        match system::create_shared_directory(&queue) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        if !fs::symlink_metadata(&queue)?.is_dir() {
            return Err(io::Error::other("not a directory"));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let ticket = Ticket {
            queue,
            name: format!("{:017}-{}", now.as_micros(), std::process::id()),
            text: format!("{who}\nkind: {}\n", kind.name()),
        };
        ticket.refresh()?;
        Ok(ticket)
    }

    fn path(&self) -> PathBuf {
        self.queue.join(&self.name)
    }

    /// Says that this command still waits. While it was suspended another waiter may have cleared
    /// the ticket; it then gets its old place back.
    fn refresh(&self) -> io::Result<()> {
        match open(File::options().write(true), &self.path()) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                create(&self.path())?.write_all(self.text.as_bytes())
            }
            result => result?.set_modified(SystemTime::now()),
        }
    }

    fn ahead(&self) -> io::Result<Vec<String>> {
        let mut names = live_tickets(&self.queue, true)?;
        names.retain(|name| *name < self.name);
        Ok(names)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path());
    }
}

/// The lock, held by this process and by whoever inherits the files.
pub struct Held {
    lock: File,
    slot: Option<File>,
    described_in: PathBuf,
    pub id: String,
}

impl Held {
    #[cfg(unix)]
    pub fn files(&self) -> impl Iterator<Item = &File> {
        std::iter::once(&self.lock).chain(&self.slot)
    }

    fn describe(&self, lock: &Path, who: &str) -> io::Result<()> {
        write_description(&self.described_in, &format!("{who}\nid: {}\n", self.id))?;
        if cfg!(unix) && self.slot.is_some() {
            // An older shell version of this tool names the holders from the lock file alone.
            let names: String = holders(lock)?
                .iter()
                .filter(|holder| holder.who != UNKNOWN)
                .map(|holder| format!("{} (shared)\n", holder.who))
                .collect();
            write_description(lock, &names)?;
        }
        Ok(())
    }

    /// Frees the lock even if a process that the command left behind still has the files open.
    pub fn release(self) {
        // Until the next holder has written its own, there is no wrong description to read.
        let _ = write_description(&self.described_in, "");
        if let Some(slot) = &self.slot {
            let _ = slot.unlock();
        }
        let _ = self.lock.unlock();
    }
}

/// One attempt, which never blocks.
fn attempt(lock: &Path, kind: Kind, places: usize, id: &str) -> io::Result<Option<Held>> {
    let mut held = Held {
        lock: open_or_create(lock)?,
        slot: None,
        described_in: lock.to_owned(),
        id: id.to_owned(),
    };
    if kind == Kind::Exclusive {
        return Ok(taken(held.lock.try_lock())?.then_some(held));
    }
    if taken(held.lock.try_lock_shared())? {
        for path in slots(lock).take(places) {
            let slot = open_or_create(&path)?;
            if taken(slot.try_lock())? {
                held.slot = Some(slot);
                held.described_in = path;
                return Ok(Some(held));
            }
        }
    }
    Ok(None)
}

/// Who holds the lock, and how many commands are in front.
fn describe_wait(lock: &Path, places: usize, ahead: &[String]) -> String {
    let holders = holders(lock).unwrap_or_default();
    let names: Vec<_> = holders
        .iter()
        .map(|holder| system::with_liveness(&holder.who, lock))
        .collect();
    let holders = match holders.first().map(|holder| holder.kind) {
        None => "no holder at this moment".to_owned(),
        Some(Kind::Exclusive) => format!("exclusive: {}", names[0]),
        Some(Kind::Shared) => format!("shared, {} of {places}: {}", names.len(), names.join("; ")),
    };
    let mut text = format!("{} is busy ({holders})", lock.display());
    if !ahead.is_empty() {
        let queue = queue_directory(lock);
        let is_shared = |name: &&String| read_ticket(&queue, name).kind == Kind::Shared;
        let shared = ahead.iter().filter(is_shared).count();
        let (all, exclusive) = (ahead.len(), ahead.len() - shared);
        text += &format!("; {all} waiting ahead of you ({exclusive} exclusive, {shared} shared)");
    }
    text
}

/// Waits until this command is first in the queue and the lock is free for its kind. `places` is the
/// number of shared holders at a time.
pub fn acquire(
    lock: &Path,
    kind: Kind,
    places: usize,
    limit: Option<Duration>,
    who: &str,
    supervisor: &Supervisor,
) -> Result<Held, End> {
    let cannot = |what: &'static str| {
        move |error: io::Error| End::Failed(2, format!("cannot {what} {}: {error}", lock.display()))
    };
    // A lock file that cannot be used is reported before this command queues.
    open_or_create(lock).map_err(cannot("open"))?;
    let ticket = Ticket::take(lock, kind, who).map_err(cannot("queue for"))?;
    let mut waiting_since: Option<Instant> = None;
    loop {
        // A failure costs this command its place, never the lock's rules, so it keeps waiting.
        let _ = ticket.refresh();
        let ahead = ticket.ahead().map_err(cannot("read the queue of"))?;
        // Checked before each new attempt: much can have happened while this process slept, and a
        // command that nobody waits for any more must not start.
        if let Some(since) = waiting_since {
            if let Some(signal) = system::pending_signal() {
                return Err(End::Signal(signal));
            }
            if supervisor.requester_is_gone() {
                let text = "the process that queued this command is gone; leaving the queue";
                return Err(End::Failed(129, text.to_owned()));
            }
            if let Some(limit) = limit
                && since.elapsed() >= limit
            {
                let state = describe_wait(lock, places, &ahead);
                let text = format!("gave up after {limit:?}: {state}; this command: {who}");
                return Err(End::Failed(124, text));
            }
        }
        if ahead.is_empty()
            && let Some(held) = attempt(lock, kind, places, &ticket.name).map_err(cannot("lock"))?
        {
            held.describe(lock, who).map_err(cannot("write to"))?;
            if waiting_since.is_some() {
                say("acquired");
            }
            return Ok(held);
        }
        if waiting_since.is_none() {
            say(&format!(
                "{}; waiting ...",
                describe_wait(lock, places, &ahead)
            ));
            waiting_since = Some(Instant::now());
        }
        thread::sleep(RETRY_EVERY);
    }
}
