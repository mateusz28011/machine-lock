//! What is kept of a job, in `jobs/ID/` of the pool's directory: `record.json`, the `log` of the
//! command, `lock`, and `cancel` once somebody wants the job to stop.
//!
//! The supervisor has `lock` locked for as long as it lives, and it alone writes the record. So a
//! record without an end whose lock is free was left by a supervisor that was killed.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::system;
use crate::ledger::{self, now};
use crate::owner::Process;
use crate::pool::Pool;
use crate::{files, record};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Waiting,
    Running,
    Passed,
    Failed,
    Cancelled,
    Interrupted,
    GaveUp,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    /// The command as it came into the queue, but with all of its words. `reason` also says why the
    /// job ended if that was not up to the command.
    pub request: record::Record,
    /// How the job ended.
    pub result: Option<State>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub ended_at: Option<u64>,
    /// These two are measured, so a clock that was set or a machine that slept does not change them.
    pub waited_ms: Option<u64>,
    pub ran_ms: Option<u64>,
    /// The first process of the command.
    pub process: Option<Process>,
}

impl Record {
    pub fn new(request: record::Record) -> Self {
        Record {
            request,
            result: None,
            exit_code: None,
            signal: None,
            ended_at: None,
            waited_ms: None,
            ran_ms: None,
            process: None,
        }
    }

    pub fn id(&self) -> u64 {
        self.request.id
    }

    pub fn state(&self) -> State {
        self.result.unwrap_or(match self.request.state {
            record::State::Running => State::Running,
            _ => State::Waiting,
        })
    }

    pub fn is_over(&self) -> bool {
        self.result.is_some()
    }

    /// The job has its place.
    pub fn starts(&mut self) {
        self.request.state = record::State::Running;
        self.request.granted_at.get_or_insert_with(now);
    }
}

/// The jobs of a pool.
pub struct Jobs {
    directory: PathBuf,
}

impl Jobs {
    pub fn of_pool(pool: &Pool) -> Self {
        Self::of_directory(pool.directory())
    }

    pub fn of_directory(pool: &Path) -> Self {
        Jobs {
            directory: pool.join("jobs"),
        }
    }

    pub fn folder(&self, id: u64) -> PathBuf {
        self.directory.join(id.to_string())
    }

    pub fn log(&self, id: u64) -> PathBuf {
        self.folder(id).join("log")
    }

    /// Its path, or nothing once it was removed.
    pub fn kept_log(&self, id: u64) -> Option<String> {
        let log = self.log(id);
        log.exists().then(|| log.to_string_lossy().into_owned())
    }

    fn read(&self, id: u64) -> Option<Record> {
        // Not as the files of the pool are read, which are never as long as some command lines.
        let text = fs::read(self.folder(id).join("record.json")).ok()?;
        serde_json::from_slice(&text).ok()
    }

    pub fn is_supervised(&self, id: u64) -> bool {
        files::is_locked(&self.folder(id).join("lock")).unwrap_or(false)
    }

    /// Hears when the job's supervisor is gone, right after the end was written. It never does when the
    /// job is not there.
    pub fn when_over(&self, id: u64) -> Receiver<()> {
        let (sender, over) = channel();
        if let Ok(lock) = File::open(self.folder(id).join("lock")) {
            thread::spawn(move || lock.lock_shared().map(|()| sender.send(())));
        }
        over
    }

    /// The job as it is now, or nothing when it is unknown.
    pub fn look(&self, id: u64) -> Option<Record> {
        let record = self.read(id)?;
        if record.is_over() || self.is_supervised(id) {
            return Some(record);
        }
        // The end may have been written since the first look. After this one it cannot be.
        let mut record = self.read(id)?;
        record.result.get_or_insert(State::Interrupted);
        Some(record)
    }

    /// The numbers of the jobs, newest first.
    pub fn numbers(&self) -> Vec<u64> {
        let mut numbers = ledger::numbers(&self.directory).unwrap_or_default();
        numbers.reverse();
        numbers
    }

    /// Asks the job's supervisor to stop it. The first reason counts.
    pub fn ask_to_cancel(&self, id: u64, reason: &str) -> io::Result<()> {
        let folder = self.folder(id);
        // Renamed, so that the supervisor never reads half a reason.
        let draft = folder.join(format!("cancel-{}", std::process::id()));
        fs::write(&draft, reason)?;
        let result = match folder.join("cancel") {
            path if path.exists() => Ok(()),
            path => fs::rename(&draft, path),
        };
        let _ = fs::remove_file(draft);
        result
    }

    /// Makes the folder of a new job, which belongs to this process from now on. Only its user can
    /// read it, even when the pool is shared.
    pub fn create(&self, record: Record) -> io::Result<Own> {
        crate::system::create_shared_directory(&self.directory)?;
        let folder = self.folder(record.id());
        system::create_closed_directory(&folder)?;
        let lock = File::create_new(folder.join("lock"))?;
        lock.lock()?;
        let log = File::options()
            .append(true)
            .create_new(true)
            .open(folder.join("log"))?;
        let own = Own {
            folder,
            record,
            log,
            _lock: lock,
        };
        own.save()?;
        Ok(own)
    }
}

/// A job in the hands of its supervisor.
pub struct Own {
    folder: PathBuf,
    pub record: Record,
    pub log: File,
    _lock: File,
}

impl Own {
    pub fn save(&self) -> io::Result<()> {
        let text = serde_json::to_string(&self.record)?;
        files::replace(&self.folder.join("record.json"), &text)
    }

    /// Writes the end. A disk that is full for a moment must not turn it into an interruption.
    pub fn save_end(&self) {
        for _ in 0..20 {
            if self.save().is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn empty_log(&self) -> io::Result<()> {
        // Windows does not let a file that is open for appending be cut.
        let log = File::options().write(true).open(self.folder.join("log"))?;
        log.set_len(0)
    }

    /// Why somebody wants the job to stop, if so.
    pub fn cancel_request(&self) -> Option<String> {
        fs::read_to_string(self.folder.join("cancel")).ok()
    }

    /// Takes back a job that nobody was told about.
    pub fn forget(self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A job that was submitted at 1,000,000 ms.
    pub fn record(id: u64, state: State) -> Record {
        let request = serde_json::json!({
            "id": id,
            "state": "waiting",
            "need": { "use": { "slots": 1 } },
            "priority": 0,
            "passed": 0,
            "project": "/work/app",
            "folder": "/work/app",
            "words": ["cargo", "test"],
            "job": true,
            "pid": 1,
            "queued_at": 1_000_000,
        });
        let mut record = Record::new(serde_json::from_value(request).unwrap());
        match state {
            State::Waiting => {}
            State::Running => record.starts(),
            _ => record.result = Some(state),
        }
        record
    }

    #[test]
    fn a_job_without_an_end_is_interrupted_once_its_supervisor_is_gone() {
        let pool = std::env::temp_dir().join(format!("machine-lock-record-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let running = jobs.create(record(7, State::Running)).unwrap();
        let mut passed = jobs.create(record(8, State::Running)).unwrap();
        assert!(jobs.create(record(8, State::Running)).is_err());
        assert_eq!(jobs.look(7).unwrap().state(), State::Running);
        drop(running);
        assert_eq!(jobs.look(7).unwrap().state(), State::Interrupted);
        passed.record.result = Some(State::Passed);
        passed.save_end();
        drop(passed);
        assert_eq!(jobs.look(8).unwrap().state(), State::Passed);
        assert_eq!(jobs.numbers(), [8, 7]);
        assert!(jobs.look(9).is_none());
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn the_first_reason_to_stop_counts() {
        let pool = std::env::temp_dir().join(format!("machine-lock-reason-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let own = jobs.create(record(1, State::Running)).unwrap();
        assert_eq!(own.cancel_request(), None);
        jobs.ask_to_cancel(1, "first").unwrap();
        jobs.ask_to_cancel(1, "second").unwrap();
        assert_eq!(own.cancel_request().as_deref(), Some("first"));
        own.forget();
        assert!(jobs.numbers().is_empty());
        assert!(jobs.ask_to_cancel(1, "late").is_err());
        fs::remove_dir_all(pool).unwrap();
    }
}
