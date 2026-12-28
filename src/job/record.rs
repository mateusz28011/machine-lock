//! What is kept of a job, in `jobs/ID/` of the pool's directory: `record.json`, the `log` of the
//! command, `lock`, `cancel` once somebody wants the job to stop, and `reserve` until its end.
//!
//! The supervisor has `lock` locked for as long as it lives, and it alone writes the record. So a
//! record without an end whose lock is free was left by a supervisor that was killed, or that could
//! not write any more. In the second case the reserve is gone, whose room the end was to have.
//!
//! In a pool that others can write to, somebody can put something else where a job of this user was.
//! So only a real folder of this user is taken for a job, and no link in it is followed.

use std::cmp::Reverse;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::system;
use super::usage::Usage;
use crate::conditions::Conditions;
use crate::ledger::{self, Ledger, now};
use crate::owner::Process;
use crate::pool::Pool;
use crate::record::Origin;
use crate::{files, record};

/// Room for the end of a job on a disk that is full by then.
const RESERVE: usize = 32 * 1024;
/// More than any reason to cancel a job needs.
const LONGEST_REASON: u64 = 200;
const NOT_SAVED: &str = "its result could not be saved, maybe because the disk is full";
const FOUND_ENDED: &str = "found-ended";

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
    /// How much of that at least one of the commands inside of it waited in the queue.
    #[serde(default)]
    pub parts_waited_ms: Option<u64>,
    /// The first process of the command.
    pub process: Option<Process>,
    /// Some of its processes were still there after they were killed.
    #[serde(default)]
    pub is_left: bool,
    /// The worst of the time in which the command ran.
    #[serde(default)]
    pub conditions: Option<Conditions>,
    /// What the command took of the machine.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// Sample time and mean CPU cores since start, only while running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_mean: Option<(u64, f64)>,
    /// How many build jobs it was told to start.
    #[serde(default)]
    pub build_jobs: Option<u64>,
    /// The load of the machine before the command started.
    #[serde(default)]
    pub load_before: Option<f64>,
    #[serde(default)]
    pub origin: Option<Origin>,
    /// The main Git worktree when the job started, even if its own worktree has since been deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_root: Option<String>,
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
            parts_waited_ms: None,
            process: None,
            is_left: false,
            conditions: None,
            usage: None,
            running_mean: None,
            build_jobs: None,
            load_before: None,
            origin: None,
            history_root: None,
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
    ledger: Ledger,
}

impl Jobs {
    pub fn of_pool(pool: &Pool) -> Self {
        Self::of_directory(pool.directory())
    }

    pub fn of_directory(pool: &Path) -> Self {
        Jobs {
            directory: pool.join("jobs"),
            ledger: Ledger {
                directory: pool.to_owned(),
            },
        }
    }

    pub fn folder(&self, id: u64) -> PathBuf {
        self.directory.join(id.to_string())
    }

    /// The same, if a job of this user is there.
    fn own_folder(&self, id: u64) -> io::Result<PathBuf> {
        let folder = self.folder(id);
        system::check_own_directory(&folder)?;
        Ok(folder)
    }

    fn open(&self, id: u64, name: &str) -> io::Result<File> {
        files::open(File::options().read(true), &self.own_folder(id)?.join(name))
    }

    pub fn log(&self, id: u64) -> PathBuf {
        self.folder(id).join("log")
    }

    /// How long the command has printed nothing, in milliseconds. It has run since `since`, and its log
    /// is older if it had to wait.
    pub fn silent_for(&self, id: u64, since: u64) -> Option<u64> {
        let log = self.open_log(id).ok()?;
        let last = log.metadata().ok()?.modified().ok()?;
        let silent = last.elapsed().ok()?.as_millis() as u64;
        Some(silent.min(now().saturating_sub(since)))
    }

    pub fn open_log(&self, id: u64) -> io::Result<File> {
        self.open(id, "log")
    }

    /// Its path, or nothing once it was removed.
    pub fn kept_log(&self, id: u64) -> Option<String> {
        let log = self.open_log(id).ok();
        log.map(|_| self.log(id).to_string_lossy().into_owned())
    }

    fn read(&self, id: u64) -> Option<Record> {
        // Not as the files of the pool are read, which are never as long as some command lines.
        let mut text = Vec::new();
        let mut file = self.open(id, "record.json").ok()?;
        file.read_to_end(&mut text).ok()?;
        serde_json::from_slice(&text).ok()
    }

    /// Whether the job's supervisor lives. An error says that nobody can tell.
    fn is_supervised(&self, id: u64) -> io::Result<bool> {
        files::is_locked(&self.own_folder(id)?.join("lock"))
    }

    /// Whether anything of the job may still run. Its command can outlive its supervisor.
    pub fn may_be_live(&self, id: u64) -> bool {
        self.is_supervised(id).unwrap_or(true) || self.ledger.is_held(id).unwrap_or(true)
    }

    /// Hears when the job's supervisor is gone, right after the end was written. It never does when the
    /// job is not there.
    pub fn when_over(&self, id: u64) -> Receiver<()> {
        let (sender, over) = channel();
        if let Ok(lock) = self.open(id, "lock") {
            thread::spawn(move || lock.lock_shared().map(|()| sender.send(())));
        }
        over
    }

    /// The job as it is now, or nothing when it is unknown.
    pub fn look(&self, id: u64) -> Option<Record> {
        let record = self.read(id)?;
        if record.is_over() || self.is_supervised(id).unwrap_or(true) {
            return Some(record);
        }
        // The end may have been written since the first look. After this one it cannot be.
        let mut record = self.read(id)?;
        if !record.is_over() {
            record.result = Some(State::Interrupted);
            let is_spent = !self.folder(id).join("reserve").exists();
            record.request.reason = is_spent.then(|| NOT_SAVED.to_owned());
        }
        Some(record)
    }

    /// The numbers of the jobs, in order.
    pub fn numbers(&self) -> Vec<u64> {
        ledger::numbers(&self.directory).unwrap_or_default()
    }

    /// The last of these jobs, the newest first, as far as there is time to read about them.
    pub fn last(&self, count: usize, limit: Duration) -> Vec<Record> {
        let begun = Instant::now();
        let numbers = self.numbers().into_iter().rev().take(count);
        let numbers = numbers.take_while(|_| begun.elapsed() < limit);
        numbers.filter_map(|id| self.look(id)).collect()
    }

    /// The time of the last word about a job, which is its end if it has one. A folder without a
    /// record is of a job that is just being made, or whose supervisor was killed in that moment.
    pub fn last_word(&self, id: u64) -> io::Result<SystemTime> {
        let folder = self.own_folder(id)?;
        let data = fs::symlink_metadata(folder.join("record.json"));
        data.or_else(|_| fs::symlink_metadata(folder))?.modified()
    }

    /// Once the job and its command are gone, remember when an unsaved end was first noticed.
    /// Only call this when the last word is old enough for removal.
    pub fn can_remove(&self, id: u64, fresh: Duration) -> bool {
        if self.read(id).is_some_and(|record| record.is_over()) {
            return true;
        }
        let Ok(folder) = self.own_folder(id) else {
            return false;
        };
        age_after_unsaved_end(&folder).is_ok_and(|age| age > fresh)
    }

    /// The jobs of this user with the times of their last words, the last one first.
    pub fn by_last_word(&self) -> Vec<(SystemTime, u64)> {
        let numbers = self.numbers().into_iter();
        let mut jobs: Vec<_> = numbers
            .filter_map(|id| Some((self.last_word(id).ok()?, id)))
            .collect();
        jobs.sort_unstable_by_key(|job| Reverse(*job));
        jobs
    }

    /// Asks the job's supervisor to stop it. The first reason counts.
    pub fn ask_to_cancel(&self, id: u64, reason: &str) -> io::Result<()> {
        let folder = self.own_folder(id)?;
        let _not_stopped = crate::system::NotStoppedByTerminal::new();
        let Some(_reserve) = lock_reserve(&folder)? else {
            // It was used for a request or for writing the end.
            return Ok(());
        };
        let cancel = folder.join("cancel");
        if cancel.exists() || !folder.join("reserve").exists() {
            return Ok(());
        }
        // Renamed, so that the supervisor never reads half a reason.
        let draft = folder.join(format!("cancel-{}", std::process::id()));
        let written = files::create(&draft).and_then(|mut file| file.write_all(reason.as_bytes()));
        let result = written.and_then(|()| fs::rename(&draft, &cancel));
        let _ = fs::remove_file(draft);
        // A new name needs no room on a disk that is full. The reason is lost, and not the request.
        result.or_else(|error| fs::rename(folder.join("reserve"), cancel).map_err(|_| error))
    }

    /// Makes the folder of a new job, which belongs to this process from now on. Only its user can
    /// read it, even when the pool is shared.
    pub fn create(&self, record: Record) -> io::Result<Own> {
        system::create_directory_of_jobs(&self.directory)?;
        let folder = self.folder(record.id());
        system::create_closed_directory(&folder)?;
        // Without this, a job that was refused would be shown as interrupted.
        Self::furnish(&folder, record).inspect_err(|_| {
            let _ = fs::remove_dir_all(&folder);
        })
    }

    fn furnish(folder: &Path, record: Record) -> io::Result<Own> {
        let lock = File::create_new(folder.join("lock"))?;
        lock.lock()?;
        let log = system::create_log(&folder.join("log"))?;
        let own = Own {
            folder: folder.to_owned(),
            record,
            log,
            _lock: lock,
        };
        let text = serde_json::to_string(&own.record)?;
        let mut reserve = File::create_new(own.reserve())?;
        reserve.write_all(&vec![b' '; text.len() + RESERVE])?;
        // Make room for noticing an unsaved end even if the disk is full by then.
        File::create_new(folder.join(FOUND_ENDED))?.write_all(&[0])?;
        // A caller can ask to stop the job as soon as it sees the record.
        files::replace(&folder.join("record.json"), &text)?;
        Ok(own)
    }
}

fn age_after_unsaved_end(folder: &Path) -> io::Result<Duration> {
    let path = folder.join(FOUND_ENDED);
    let marker = match files::open(File::options().read(true).write(true), &path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Older jobs did not reserve a place for this.
            File::create_new(path)?;
            return Ok(Duration::ZERO);
        }
        marker => marker?,
    };
    if !files::try_lock(&marker)? {
        return Ok(Duration::ZERO);
    }
    let data = marker.metadata()?;
    if data.len() > 0 {
        // An empty marker has the time of detection. Set the time before emptying it.
        marker.set_modified(SystemTime::now())?;
        marker.set_len(0)?;
        return Ok(Duration::ZERO);
    }
    Ok(data.modified()?.elapsed().unwrap_or_default())
}

/// Serializes requests with a file that already exists, even when the disk has no room left.
fn lock_reserve(folder: &Path) -> io::Result<Option<File>> {
    let reserve = files::open(
        File::options().read(true).write(true),
        &folder.join("reserve"),
    );
    match reserve {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        reserve => {
            let reserve = reserve?;
            let started = Instant::now();
            while !files::try_lock(&reserve)? {
                if started.elapsed() >= ledger::SHORT_PATIENCE {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "another cancel request has kept the job locked",
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Ok(Some(reserve))
        }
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
    fn reserve(&self) -> PathBuf {
        self.folder.join("reserve")
    }

    pub fn save(&self) -> io::Result<()> {
        let text = serde_json::to_string(&self.record)?;
        files::replace(&self.folder.join("record.json"), &text)
    }

    /// Writes the end into the room of the reserve. If that is not enough, `make_room` can help, or
    /// somebody else does while this goes on trying.
    pub fn save_end(&self, make_room: impl Fn()) {
        let _ = files::remove(&self.reserve());
        // It can be the reserve under another name, and nobody asks for it any more.
        let _ = files::remove(&self.folder.join("cancel"));
        for _ in 0..20 {
            if self.save().is_ok() {
                return;
            }
            make_room();
            if self.save().is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Why somebody wants the job to stop, if so.
    pub fn cancel_request(&self) -> Option<String> {
        let path = self.folder.join("cancel");
        let cancel = files::open(File::options().read(true), &path).ok()?;
        let mut reason = String::new();
        let _ = cancel.take(LONGEST_REASON).read_to_string(&mut reason);
        Some(match reason.trim() {
            "" => "on request".to_owned(),
            reason => reason.to_owned(),
        })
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
        assert_eq!(jobs.look(7).unwrap().request.reason, None);
        passed.record.result = Some(State::Passed);
        passed.save_end(|| panic!("there is room"));
        drop(passed);
        assert_eq!(jobs.look(8).unwrap().state(), State::Passed);
        assert_eq!(jobs.numbers(), [7, 8]);
        assert!(jobs.look(9).is_none());
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn an_end_that_finds_no_room_waits_for_it_and_is_told_from_a_kill() {
        let pool = std::env::temp_dir().join(format!("machine-lock-room-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let mut own = jobs.create(record(1, State::Running)).unwrap();
        // Nothing can be written while this is in the way.
        let obstacle = jobs.folder(1).join("record.new");
        fs::create_dir(&obstacle).unwrap();
        own.record.result = Some(State::Passed);
        own.save_end(|| fs::remove_dir(&obstacle).unwrap());
        assert_eq!(jobs.look(1).unwrap().state(), State::Passed);

        // As if it had given up.
        let own = jobs.create(record(2, State::Running)).unwrap();
        fs::remove_file(own.reserve()).unwrap();
        assert_eq!(jobs.look(2).unwrap().state(), State::Running);
        drop(own);
        let left = jobs.look(2).unwrap();
        assert_eq!(left.state(), State::Interrupted);
        assert_eq!(left.request.reason.as_deref(), Some(NOT_SAVED));
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn a_request_to_cancel_needs_no_room() {
        let pool = std::env::temp_dir().join(format!("machine-lock-ask-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let own = jobs.create(record(1, State::Running)).unwrap();
        let draft = format!("cancel-{}", std::process::id());
        fs::create_dir(jobs.folder(1).join(draft)).unwrap();
        jobs.ask_to_cancel(1, "a reason").unwrap();
        jobs.ask_to_cancel(1, "a later reason").unwrap();
        assert_eq!(own.cancel_request().as_deref(), Some("on request"));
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

    #[test]
    fn a_cancel_request_waits_for_the_writer_before_checking_for_a_reason() {
        let pool =
            std::env::temp_dir().join(format!("machine-lock-cancel-race-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let own = jobs.create(record(1, State::Running)).unwrap();
        let folder = jobs.folder(1);
        let guard = lock_reserve(&folder).unwrap().unwrap();
        let reserve = fs::File::options()
            .write(true)
            .open(folder.join("reserve"))
            .unwrap();
        assert!(!files::try_lock(&reserve).unwrap());
        drop(reserve);
        thread::scope(|scope| {
            let (started, ready) = channel();
            let jobs = &jobs;
            let second = scope.spawn(move || {
                started.send(()).unwrap();
                jobs.ask_to_cancel(1, "second")
            });
            ready.recv().unwrap();
            let first = fs::write(folder.join("cancel"), "first");
            drop(guard);
            first.unwrap();
            second.join().unwrap().unwrap();
        });
        assert_eq!(own.cancel_request().as_deref(), Some("first"));
        drop(own);
        fs::remove_dir_all(pool).unwrap();
    }

    #[test]
    fn a_cancel_request_times_out_if_the_writer_is_stuck() {
        let pool =
            std::env::temp_dir().join(format!("machine-lock-cancel-stuck-{}", std::process::id()));
        fs::create_dir(&pool).unwrap();
        let jobs = Jobs::of_directory(&pool);
        let own = jobs.create(record(1, State::Running)).unwrap();
        let guard = lock_reserve(&jobs.folder(1)).unwrap().unwrap();
        let error = jobs.ask_to_cancel(1, "second").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(own.cancel_request(), None);
        drop(guard);
        jobs.ask_to_cancel(1, "second").unwrap();
        assert_eq!(own.cancel_request().as_deref(), Some("second"));
        drop(own);
        fs::remove_dir_all(pool).unwrap();
    }
}
