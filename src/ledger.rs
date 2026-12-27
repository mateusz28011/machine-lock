//! The files of a pool, and the pass that changes them.
//!
//! Every command has two files in `requests/`. `ID.lease` is locked from before `ID.json` is there
//! until the command has ended. The system frees that lock when its process dies, so a record whose
//! lease is not locked is dead, and no clock is needed to tell.
//!
//! Everything that writes happens while the file `mutex` is locked, for some milliseconds at a time.
//! Whoever arrives, ends, gives up or changes a setting makes a pass: it removes the dead, gives
//! every command that may start now its place, and writes that into the records.
//!
//! A process can be killed at any point of this. Each file is replaced in one step, and the next pass
//! goes on from any mixture of old and new ones. A process that is stopped while it has the mutex
//! holds up every change, and nobody takes the mutex away from it, because it would go on where it
//! was. Running commands do not notice. New ones fail after a while and name the process.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::duration;
use crate::files::{self, Stamp};
use crate::record::{Record, State};
use crate::schedule;
use crate::settings::{Machine, Settings};
use crate::setup;
use crate::system;

// Older schedulers cannot enforce path locks or memory pressure.
const POOL_VERSION: i64 = 2;

/// How old the last pass may be before a waiting command makes one.
const PASS_EVERY: Duration = Duration::from_secs(1);
/// If the mutex does not change hands for this long, its holder is stopped.
pub const PATIENCE: Duration = Duration::from_secs(10);
/// The same for those who can do without a pass: their command has ended, or they only look.
pub const SHORT_PATIENCE: Duration = Duration::from_secs(1);
/// In milliseconds. A command that starts sooner did not wait, it was only looked at.
const SHORTEST_WAIT: u64 = 1000;

/// The right to change the pool, until it is dropped.
pub struct Mutex {
    version: Option<i64>,
    file: File,
    _not_now: system::NotStoppedByTerminal,
}

impl Drop for Mutex {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// The pool after a pass.
pub struct Passed {
    pub records: Vec<Record>,
    pub settings: Settings,
}

pub fn now() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.unwrap_or_default().as_millis() as u64
}

/// The settings of a pool that has no file for them.
pub fn built_in_settings() -> Settings {
    Settings::built_in(machine())
}

fn machine() -> Machine {
    Machine {
        cores: system::cores(),
        memory: system::memory().unwrap_or(0),
    }
}

#[derive(Clone)]
pub struct Ledger {
    pub directory: PathBuf,
}

impl Ledger {
    pub fn settings_file(&self) -> PathBuf {
        self.directory.join("settings.toml")
    }

    pub fn record_file(&self, id: u64) -> PathBuf {
        self.requests().join(format!("{id}.json"))
    }

    pub fn lease_file(&self, id: u64) -> PathBuf {
        self.requests().join(format!("{id}.lease"))
    }

    fn requests(&self) -> PathBuf {
        self.directory.join("requests")
    }

    fn mutex_file(&self) -> PathBuf {
        self.directory.join("mutex")
    }

    /// Its time is that of the last pass.
    fn last_pass(&self) -> PathBuf {
        self.directory.join("last-pass")
    }

    fn cannot(&self, what: &str) -> impl Fn(io::Error) -> String + use<> {
        let text = format!("cannot {what} the pool {}", self.directory.display());
        let directory = self.directory.clone();
        move |error| {
            // An agent's sandbox often allows only the project.
            let hint = match error.kind() {
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
                    format!("\n{}", setup::how_to_open_the_sandbox(&directory))
                }
                _ => String::new(),
            };
            format!("{text}: {error}{hint}")
        }
    }

    pub fn exists(&self) -> bool {
        self.mutex_file().exists()
    }

    pub fn check_version(&self) -> Result<Option<i64>, String> {
        let text = match files::read(&self.directory.join("version")) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            result => result.map_err(self.cannot("read the version of"))?,
        };
        match text.trim().parse::<i64>() {
            Ok(version) if version > POOL_VERSION => Err(format!(
                "cannot use the pool {}: it is of version {version}, and this machine-lock knows {POOL_VERSION}; update it",
                self.directory.display()
            )),
            Ok(version) => Ok(Some(version)),
            Err(_) => Err(format!(
                "invalid pool version in {}",
                self.directory.display()
            )),
        }
    }

    pub fn settings_text(&self) -> Result<String, String> {
        let path = self.settings_file();
        match files::read_settings(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
            result => result.map_err(|error| format!("cannot read {}: {error}", path.display())),
        }
    }

    pub fn settings(&self) -> Result<Settings, String> {
        self.settings_for(None)
    }

    fn settings_for(&self, pass: Option<&Mutex>) -> Result<Settings, String> {
        let mut settings = Settings::parse(&self.settings_text()?, machine())
            .map_err(|error| format!("cannot use {}: {error}", self.settings_file().display()))?;
        // Each pass samples once. The scheduler uses the same observation to decide and explain.
        let minimum = settings.min_free_memory;
        settings.policy.memory_pressure = crate::pressure::blocked(minimum, |available| {
            if let Some(mutex) = pass {
                crate::pressure::remember(&self.directory, mutex, available, minimum);
            }
        });
        Ok(settings)
    }

    pub fn write_settings(&self, _mutex: &Mutex, text: &str) -> Result<(), String> {
        files::replace_settings(&self.settings_file(), text)
            .map_err(self.cannot("write the settings of"))
    }

    /// Waits for the right to change the pool. While others get it in turn, this goes on waiting.
    pub fn lock(&self, patience: Duration) -> Result<Mutex, String> {
        let file = files::open_or_create(&self.mutex_file()).map_err(self.cannot("lock"))?;
        let last_pass = || files::stamp(&self.last_pass()).ok();
        let mut last = last_pass();
        let mut since = Instant::now();
        let mut pause = Duration::from_micros(500);
        loop {
            {
                // Ctrl-Z in the terminal must not stop this process while it has the mutex.
                let not_now = system::NotStoppedByTerminal::new();
                if files::try_lock(&file).map_err(self.cannot("lock"))? {
                    let mutex = Mutex {
                        version: self.check_version()?,
                        file,
                        _not_now: not_now,
                    };
                    // Only for the message below.
                    let _ = write_pid(&mutex.file);
                    return Ok(mutex);
                }
            }
            let latest = last_pass();
            if latest != last {
                last = latest;
                since = Instant::now();
            }
            if since.elapsed() >= patience {
                return Err(self.stuck(patience));
            }
            thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(16));
        }
    }

    fn stuck(&self, patience: Duration) -> String {
        // On Windows nobody can read a locked file.
        let pid = files::read(&self.mutex_file()).unwrap_or_default();
        let who = match pid.trim() {
            "" => "a machine-lock process".to_owned(),
            pid => format!("process {pid}"),
        };
        format!(
            "{who} has kept the pool {} locked for {}, which should take milliseconds; if it is \
             stopped, let it go on (kill -CONT) or end it",
            self.directory.display(),
            duration::show(patience)
        )
    }

    pub fn lock_or_create(&self) -> Result<Mutex, String> {
        let cannot = self.cannot("create");
        system::create_private_directory(&self.directory).map_err(&cannot)?;
        if system::default_directory().as_ref() == Some(&self.directory) {
            system::make_private(&self.directory).map_err(&cannot)?;
        }
        system::create_shared_directory(&self.requests()).map_err(&cannot)?;
        let mutex = self.lock(PATIENCE)?;
        let version = self.directory.join("version");
        if mutex.version != Some(POOL_VERSION) {
            // A legacy waiter still needs to take the mutex to get its place.
            if mutex.version.is_some() {
                let (live, problem) = self.records(Some(&mutex))?;
                if !live.is_empty() || problem.is_some() {
                    return Err("let the old queue drain before upgrading the pool; check machine-lock status".into());
                }
            }
            files::replace(&version, &format!("{POOL_VERSION}\n")).map_err(&cannot)?;
        }
        Ok(mutex)
    }

    /// Writes a new command down, with the next number. Returns its locked lease.
    pub fn add(
        &self,
        mutex: &Mutex,
        record: impl FnOnce(u64) -> Record,
    ) -> Result<(u64, File), String> {
        let cannot = self.cannot("add a command to");
        let id = self.take_id(mutex).map_err(&cannot)?;
        let lease = files::create(&self.lease_file(id)).map_err(&cannot)?;
        // Free, but for the instant in which `status` may look at it.
        lease.lock().map_err(&cannot)?;
        self.write_record(mutex, &record(id)).map_err(&cannot)?;
        Ok((id, lease))
    }

    /// No number is ever given twice, so one means the same command for ever.
    fn take_id(&self, _mutex: &Mutex) -> io::Result<u64> {
        let path = self.directory.join("next-id");
        let last = || io::Error::other("no number is left");
        let next = match files::read(&path) {
            Ok(text) => text.trim().parse::<u64>().ok(),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
                None
            }
            // What it says may well be more than what is known otherwise.
            Err(error) => {
                let text = format!("{}: {error}", path.display());
                return Err(io::Error::other(text));
            }
        };
        let id = match next {
            Some(id) => id,
            // A new pool, or a file that was lost or damaged, for example when the power went: go on
            // after the highest number that is still known.
            None => {
                let known = numbers(&self.requests())?;
                let kept = numbers(&self.directory.join("jobs"))?;
                let highest = known.into_iter().chain(kept).max().unwrap_or(0);
                highest.checked_add(1).ok_or_else(last)?
            }
        };
        let after = id.checked_add(1).ok_or_else(last)?;
        files::replace(&path, &format!("{after}\n"))?;
        Ok(id)
    }

    pub fn read_record(&self, id: u64) -> io::Result<Record> {
        let record: Record = serde_json::from_str(&files::read(&self.record_file(id))?)?;
        if record.id != id {
            return Err(io::Error::other(format!("it is about {}", record.id)));
        }
        Ok(record)
    }

    fn write_record(&self, _mutex: &Mutex, record: &Record) -> io::Result<()> {
        let text = serde_json::to_string_pretty(record)?;
        // Leave room for the grant timestamp and pass count on a new request.
        let reserve = if record.state == State::Waiting {
            256
        } else {
            0
        };
        files::check_length(text.len() + reserve)?;
        files::replace(&self.record_file(record.id), &text)
    }

    /// Changes one record, in the list and on the disk.
    pub fn change(
        &self,
        mutex: &Mutex,
        record: &mut Record,
        edit: impl FnOnce(&mut Record),
    ) -> Result<(), String> {
        edit(record);
        self.write_record(mutex, record)
            .map_err(self.cannot("write to"))
    }

    /// Whether the command, or what is left of it, has its lease.
    pub fn is_held(&self, id: u64) -> io::Result<bool> {
        files::is_locked(&self.lease_file(id))
    }

    /// The record of a command, or nothing if it has ended. It is an error if nobody can say what a
    /// command has that has not ended.
    pub fn live(&self, id: u64) -> Result<Option<Record>, String> {
        let cannot = |path: PathBuf| {
            move |error| {
                let path = path.display();
                format!("command {id} has not ended, but {path} cannot be read: {error}")
            }
        };
        let is_live = || self.is_held(id).map_err(cannot(self.lease_file(id)));
        if !is_live()? {
            return Ok(None);
        }
        match self.read_record(id) {
            Ok(record) => Ok(Some(record)),
            // It can have ended just now.
            Err(_) if !is_live()? => Ok(None),
            Err(error) => Err(cannot(self.record_file(id))(error)),
        }
    }

    /// Tells whether a record was written since.
    pub fn stamp(&self, id: u64) -> io::Result<Stamp> {
        files::stamp(&self.record_file(id))
    }

    /// The records whose commands live, and the first thing that is wrong with one of them. `clean`
    /// also removes the dead.
    pub fn records(&self, clean: Option<&Mutex>) -> Result<(Vec<Record>, Option<String>), String> {
        let cannot = self.cannot("read");
        let mut records = Vec::new();
        let mut problem = None;
        for id in numbers(&self.requests()).map_err(&cannot)? {
            let record = match self.is_held(id) {
                Ok(true) => self.read_record(id),
                Ok(false) => {
                    if clean.is_some() {
                        self.clear(id).map_err(&cannot)?;
                    }
                    continue;
                }
                Err(error) => Err(error),
            };
            match record {
                Ok(record) => records.push(record),
                // Nobody knows what it uses. Counted as nothing, others would run beside it.
                Err(error) => {
                    problem.get_or_insert_with(|| {
                        format!(
                            "nothing can start until command {id} has ended, because {} cannot \
                             be read: {error}",
                            self.record_file(id).display()
                        )
                    });
                }
            }
        }
        Ok((records, problem))
    }

    /// Removes what a dead command left. The lease goes last, so that nothing of it is forgotten.
    fn clear(&self, id: u64) -> io::Result<()> {
        let record = self.record_file(id);
        files::remove(&files::draft(&record))?;
        files::remove(&record)?;
        files::remove(&self.lease_file(id))
    }

    /// Removes the dead and starts whoever may start. An error means that nobody can start now.
    pub fn pass(&self, mutex: &Mutex) -> Result<Passed, String> {
        // First, so that a pass that fails is not tried again by every command that waits.
        files::touch(&self.last_pass()).map_err(self.cannot("write to"))?;
        let (mut records, problem) = self.records(Some(mutex))?;
        if let Some(problem) = problem {
            return Err(problem);
        }
        let settings = self.settings_for(Some(mutex))?;
        let plan = schedule::plan(&records, &settings.policy);
        for record in &mut records {
            // The counts are written before the grants that they are about. If this process is
            // killed in between, a command counts one too many, never one too few.
            if let Some(passed) = plan.passed.get(&record.id) {
                self.change(mutex, record, |record| record.passed = *passed)?;
            }
            if let Some(reason) = plan.refused.get(&record.id) {
                self.change(mutex, record, |record| {
                    record.state = State::Refused;
                    record.reason = Some(reason.clone());
                })?;
            }
        }
        // The first ones first, in case that it is killed in between.
        let mut waits = Vec::new();
        for id in &plan.grants {
            if let Some(record) = records.iter_mut().find(|record| record.id == *id) {
                let now = now();
                self.change(mutex, record, |record| {
                    record.state = State::Running;
                    record.granted_at = Some(now);
                })?;
                if now.saturating_sub(record.queued_at) >= SHORTEST_WAIT {
                    waits.push((record.around.clone(), record.queued_at, now));
                }
            }
        }
        for (around, from, until) in waits {
            for record in records
                .iter_mut()
                .filter(|record| around.contains(&record.id))
            {
                // Only for people, so it must not keep anybody from starting.
                let _ = self.change(mutex, record, |record| {
                    let waited = record.parts_waited.get_or_insert_default();
                    waited.add(from, until);
                });
            }
        }
        Ok(Passed { records, settings })
    }

    /// How long the last pass is good for: nothing if it is time for the next one.
    pub fn next_pass_in(&self) -> Duration {
        let last = fs::metadata(self.last_pass()).and_then(|data| data.modified());
        // A time in the future says nothing: the clock was set back.
        let age = last.ok().and_then(|time| time.elapsed().ok());
        age.map_or(Duration::ZERO, |age| PASS_EVERY.saturating_sub(age))
    }
}

/// The numbers that the names in a directory begin with, in order.
pub fn numbers(directory: &Path) -> io::Result<Vec<u64>> {
    let items = match fs::read_dir(directory) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let mut numbers = Vec::new();
    for item in items {
        let name = item?.file_name();
        let number = name.to_str().and_then(|name| name.split('.').next());
        numbers.extend(number.and_then(|number| number.parse::<u64>().ok()));
    }
    numbers.sort_unstable();
    numbers.dedup();
    Ok(numbers)
}

fn write_pid(mut file: &File) -> io::Result<()> {
    use std::io::{Seek, Write};
    file.set_len(0)?;
    file.rewind()?;
    write!(file, "{}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tool itself waits 10 s before it says this.
    #[test]
    fn a_stopped_holder_of_the_mutex_is_named() {
        let name = format!("machine-lock-ledger-{}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        let ledger = Ledger {
            directory: directory.clone(),
        };
        let mutex = ledger.lock_or_create().unwrap();
        let error = ledger.lock(Duration::from_millis(20)).err().unwrap();
        let who = match cfg!(windows) {
            true => "a machine-lock process".to_owned(),
            false => format!("process {}", std::process::id()),
        };
        assert!(error.starts_with(&who), "{error}");
        drop(mutex);
        assert!(ledger.lock(Duration::from_millis(20)).is_ok());
        fs::remove_dir_all(directory).unwrap();
    }
}
