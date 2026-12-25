//! The pool, for a program that has a command to run: ask, wait, hold, let go.
//!
//!     let pool = Pool::open()?;
//!     let request = pool.resolve(&options, &words, &folder)?;
//!     let place = pool.enqueue(&request)?;                  // place.id() is the command's number
//!     match place.wait(request.timeout, &mut || true)? {
//!         Outcome::Granted(held) => ...                     // held.files(), held.env(), held.release()
//!
//! A waiting command only looks at its own record. When nobody has made a pass for a second, one of
//! those that wait makes it, because a killed command cannot.

use std::env;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::files::Stamp;
use crate::ledger::{Ledger, Mutex, PATIENCE, Passed, SHORT_PATIENCE, built_in_settings};
use crate::options::{Need, Options};
use crate::record::{Record, State};
use crate::request::Request;
use crate::schedule::{self, Policy, Waiting};
use crate::settings::Settings;
use crate::system;

const FIRST_LOOK_AFTER: Duration = Duration::from_millis(50);
const LONGEST_LOOK_AFTER: Duration = Duration::from_millis(250);

pub struct Pool {
    ledger: Ledger,
    /// As they were when the pool was opened.
    pub settings: Settings,
}

/// What `machine-lock status` shows.
pub struct Snapshot {
    pub running: Vec<Record>,
    /// From the first to the last.
    pub waiting: Vec<(Record, Waiting)>,
    /// Why nobody can start, if something is wrong with the pool.
    pub problem: Option<String>,
}

pub enum PriorityError {
    Unknown,
    Other(String),
}

impl Pool {
    /// The pool of `MACHINE_LOCK_DIR`, or of the user. It is created when the first command comes.
    pub fn open() -> Result<Self, String> {
        let directory = match env::var_os("MACHINE_LOCK_DIR").filter(|path| !path.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => system::default_directory()
                .ok_or("this user has no home directory for the pool; set MACHINE_LOCK_DIR")?,
        };
        // A relative path would be another pool in every directory.
        if !directory.is_absolute() {
            return Err(format!(
                "MACHINE_LOCK_DIR must be an absolute path, not '{}'",
                directory.display()
            ));
        }
        let ledger = Ledger { directory };
        ledger.check_version()?;
        let settings = ledger.settings()?;
        Ok(Pool { ledger, settings })
    }

    pub fn directory(&self) -> &Path {
        &self.ledger.directory
    }

    pub fn settings_file(&self) -> PathBuf {
        self.ledger.settings_file()
    }

    /// Decides what a command asks for.
    pub fn resolve(
        &self,
        options: &Options,
        words: &[String],
        folder: &Path,
    ) -> Result<Request, String> {
        Request::resolve(
            &self.settings,
            &self.settings_file(),
            options,
            words,
            folder,
        )
    }

    /// The running command that `MACHINE_LOCK_HELD` names, if this one is to run inside it. One that
    /// asks for more than the outer command has is refused: waiting for it could wait for ever.
    pub fn outer(&self, request: &Request) -> Result<Option<Record>, String> {
        let held = env::var("MACHINE_LOCK_HELD").unwrap_or_default();
        // A server that outlived its build may carry the number of a command that is gone.
        let outer = held
            .split_once(':')
            .filter(|(_, directory)| *directory == self.directory().to_string_lossy())
            .and_then(|(id, _)| self.ledger.live(id.parse().ok()?))
            .filter(|record| record.state == State::Running);
        match outer {
            Some(outer) if !request.fits_in(&outer.need) => Err(format!(
                "this command asks for {} ({}), but it runs inside command {}, which has only {}; \
                 ask for enough there, or for less here",
                request.need, request.sources[0], outer.id, outer.need
            )),
            outer => Ok(outer),
        }
    }

    /// Puts a command into the queue. It may have its place already when this returns.
    pub fn enqueue(&self, request: &Request) -> Result<Place, String> {
        self.check(&request.need)?;
        let mutex = self.ledger.lock_or_create()?;
        self.submit(&mutex, request)
    }

    /// Takes a place if there is one now, and leaves nothing behind if there is none.
    pub fn try_now(&self, request: &Request) -> Result<Result<Held, Waiting>, String> {
        self.check(&request.need)?;
        let mutex = self.ledger.lock_or_create()?;
        let mut place = self.submit(&mutex, request)?;
        match place.waiting.take() {
            None => Ok(Ok(place.held())),
            Some(waiting) => {
                place.entry.leave(&mutex);
                Ok(Err(waiting))
            }
        }
    }

    fn check(&self, need: &Need) -> Result<(), String> {
        match schedule::impossible(need, &self.settings.policy) {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    fn submit(&self, mutex: &Mutex, request: &Request) -> Result<Place, String> {
        let (id, lease) = self.ledger.add(mutex, |id| request.record(id))?;
        let waiting = match self.ledger.pass(mutex) {
            Ok(passed) => passed.why(id),
            Err(problem) => Some(blocked_by_problem(problem)),
        };
        Ok(Place {
            entry: Entry {
                ledger: self.ledger.clone(),
                id,
                lease: Some(lease),
            },
            need: request.need.clone(),
            waiting,
            seen: None,
            next_pass: Instant::now(),
        })
    }

    /// The pool as it is now. This changes nothing, and it answers even if somebody keeps the pool
    /// locked.
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let mutex = match self.ledger.exists() {
            true => Some(self.ledger.lock(SHORT_PATIENCE)),
            false => None,
        };
        let (records, unreadable) = self.ledger.records(None)?;
        let problem = mutex.and_then(Result::err).or(unreadable);
        let waiting = schedule::waiting(&records, &self.settings.policy);
        let is_running = |record: &&Record| record.state == State::Running;
        Ok(Snapshot {
            running: records.iter().filter(is_running).cloned().collect(),
            waiting: waiting
                .into_iter()
                .map(|(record, why)| (record.clone(), why))
                .collect(),
            problem,
        })
    }

    /// What a command would wait for if it came now. Nothing if it would start.
    pub fn would_wait(&self, request: &Request) -> Result<Option<Waiting>, String> {
        self.check(&request.need)?;
        let snapshot = self.snapshot()?;
        if let Some(problem) = snapshot.problem {
            return Ok(Some(blocked_by_problem(problem)));
        }
        let mut records = snapshot.running;
        records.extend(snapshot.waiting.into_iter().map(|(record, _)| record));
        let id = records.iter().map(|record| record.id).max().unwrap_or(0) + 1;
        records.push(request.record(id));
        let policy = &self.settings.policy;
        if schedule::plan(&records, policy).grants.contains(&id) {
            return Ok(None);
        }
        Ok(why(&records, policy, id))
    }

    /// Changes the priority of a waiting command.
    pub fn set_priority(&self, id: u64, priority: i64) -> Result<(), PriorityError> {
        if !self.ledger.exists() {
            return Err(PriorityError::Unknown);
        }
        let mutex = self.ledger.lock(PATIENCE).map_err(PriorityError::Other)?;
        let mut record = self.ledger.live(id).ok_or(PriorityError::Unknown)?;
        if record.state != State::Waiting {
            let text = format!("{id} has started already; a priority only matters in the queue");
            return Err(PriorityError::Other(text));
        }
        self.ledger
            .change(&mutex, &mut record, |record| record.priority = priority)
            .and_then(|()| self.ledger.pass(&mutex))
            .map_err(PriorityError::Other)?;
        Ok(())
    }

    /// Changes a setting for everybody. Returns its full name.
    pub fn set(&self, name: &str, value: &str) -> Result<String, String> {
        let mutex = self.ledger.lock_or_create()?;
        let path = self.settings_file();
        if path.is_symlink() {
            return Err(format!(
                "{} is a link; change the file that it points to",
                path.display()
            ));
        }
        let text = self.ledger.settings_text()?;
        let (text, name) = self.settings.change(&text, name, value)?;
        self.ledger.write_settings(&mutex, &text)?;
        // The setting is saved. If something else is wrong with the pool, `status` tells.
        let _ = self.ledger.pass(&mutex);
        Ok(name)
    }
}

fn blocked_by_problem(problem: String) -> Waiting {
    Waiting {
        blocked_on: problem,
        ..Waiting::default()
    }
}

impl Passed {
    fn why(&self, id: u64) -> Option<Waiting> {
        why(&self.records, &self.settings.policy, id)
    }
}

/// Why this command still waits, or nothing if it does not.
fn why(records: &[Record], policy: &Policy, id: u64) -> Option<Waiting> {
    let mut waiting = schedule::waiting(records, policy).into_iter();
    let (_, why) = waiting.find(|(record, _)| record.id == id)?;
    Some(why)
}

/// The files of this process's command. When it is dropped, others may start.
struct Entry {
    ledger: Ledger,
    id: u64,
    lease: Option<File>,
}

impl Entry {
    /// From here on the command is dead, whatever happens to its files, and also if a process that it
    /// left behind still has the lease open.
    fn unlock(&mut self) {
        if let Some(lease) = self.lease.take() {
            let _ = lease.unlock();
        }
    }

    fn leave(&mut self, mutex: &Mutex) {
        self.unlock();
        let _ = self.ledger.pass(mutex);
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if self.lease.is_none() {
            return;
        }
        self.unlock();
        // If somebody keeps the pool locked, a later pass clears the rest.
        if let Ok(mutex) = self.ledger.lock(SHORT_PATIENCE) {
            self.leave(&mutex);
        }
    }
}

pub enum Outcome {
    Granted(Held),
    /// The time to wait was over.
    GaveUp(Waiting),
    /// It can never start any more, because the settings changed.
    Refused(String),
    /// The caller did not want to wait any longer.
    Stopped,
}

/// A command's place in the queue. Dropping it leaves the queue.
pub struct Place {
    entry: Entry,
    need: Need,
    waiting: Option<Waiting>,
    /// The record as this process read it last.
    seen: Option<Stamp>,
    next_pass: Instant,
}

impl Place {
    /// The number of the command, which no other one ever gets.
    pub fn id(&self) -> u64 {
        self.entry.id
    }

    /// Why the command had to wait when it came, or nothing if it did not have to.
    pub fn waiting(&self) -> Option<&Waiting> {
        self.waiting.as_ref()
    }

    /// Waits until the command may start. `go_on` is asked at every look, several times a second, and
    /// also before a grant is taken: much can have happened while this process slept, and a command
    /// that nobody waits for any more must not start.
    pub fn wait(
        mut self,
        limit: Option<Duration>,
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Outcome, String> {
        if self.waiting.is_none() {
            return Ok(Outcome::Granted(self.held()));
        }
        let since = Instant::now();
        loop {
            if !go_on() {
                return Ok(Outcome::Stopped);
            }
            if let Some(record) = self.news()? {
                match record.state {
                    State::Running => return Ok(Outcome::Granted(self.held())),
                    State::Refused => {
                        return Ok(Outcome::Refused(record.reason.unwrap_or_default()));
                    }
                    State::Waiting => {}
                }
            }
            let waited = since.elapsed();
            if limit.is_some_and(|limit| waited >= limit) {
                match self.give_up() {
                    Some(waiting) => return Ok(Outcome::GaveUp(waiting)),
                    // It got its place, or was refused, in this very moment.
                    None => continue,
                }
            }
            self.pass_if_nobody_does();
            let pause = (waited / 10).clamp(FIRST_LOOK_AFTER, LONGEST_LOOK_AFTER);
            let left = limit.map_or(pause, |limit| limit.saturating_sub(waited));
            thread::sleep(pause.min(left));
        }
    }

    /// The command's own record, if it was written since the last look. If it cannot be read, the
    /// command has to go: nobody can start as long as one with such a record is there.
    fn news(&mut self) -> Result<Option<Record>, String> {
        let (ledger, id) = (&self.entry.ledger, self.entry.id);
        let cannot = |error| {
            let path = ledger.record_file(id);
            format!(
                "{id} left the queue, because {} cannot be read: {error}",
                path.display()
            )
        };
        let stamp = ledger.stamp(id).map_err(cannot)?;
        if self.seen.as_ref() == Some(&stamp) {
            return Ok(None);
        }
        let record = ledger.read_record(id).map_err(cannot)?;
        self.seen = Some(stamp);
        Ok(Some(record))
    }

    fn pass_if_nobody_does(&mut self) {
        if Instant::now() < self.next_pass {
            return;
        }
        let ledger = &self.entry.ledger;
        // Whoever has the mutex now makes a pass anyway, and another one may just have made it.
        if ledger.next_pass_in().is_zero()
            && let Ok(mutex) = ledger.lock(Duration::ZERO)
            && ledger.next_pass_in().is_zero()
        {
            let _ = ledger.pass(&mutex);
        }
        self.next_pass = Instant::now() + ledger.next_pass_in().max(LONGEST_LOOK_AFTER);
    }

    /// Leaves the queue and says why the command still had to wait, unless it does not any more.
    fn give_up(&mut self) -> Option<Waiting> {
        let ledger = self.entry.ledger.clone();
        let mutex = match ledger.lock(SHORT_PATIENCE) {
            Ok(mutex) => mutex,
            Err(problem) => {
                self.entry.unlock();
                return Some(blocked_by_problem(problem));
            }
        };
        let waiting = match ledger.pass(&mutex) {
            Ok(passed) => passed.why(self.entry.id)?,
            Err(problem) => blocked_by_problem(problem),
        };
        self.entry.leave(&mutex);
        Some(waiting)
    }

    fn held(self) -> Held {
        // They may have changed since the command came.
        let settings = self.entry.ledger.settings();
        let settings = settings.unwrap_or_else(|_| built_in_settings());
        Held {
            jobs: settings.jobs(&self.need),
            variables: settings.variables,
            entry: self.entry,
        }
    }
}

/// What a command holds while it runs. It is free again when this is dropped, or when this process
/// and everybody who inherited the files are gone.
pub struct Held {
    entry: Entry,
    jobs: u64,
    variables: Vec<String>,
}

impl Held {
    /// The files that keep the place. Whoever inherits them open keeps it too.
    #[cfg(unix)]
    pub fn files(&self) -> impl Iterator<Item = &File> {
        self.entry.lease.iter()
    }

    /// The variables for the command. What the caller set itself stays.
    pub fn env(&self) -> Vec<(String, String)> {
        let directory = self.entry.ledger.directory.display();
        let held = format!("{}:{directory}", self.entry.id);
        let mut env = vec![
            ("MACHINE_LOCK_HELD".to_owned(), held),
            ("MACHINE_LOCK_JOBS".to_owned(), self.jobs.to_string()),
        ];
        let is_free = |name: &&String| env::var_os(name).is_none_or(|value| value.is_empty());
        let free = self.variables.iter().filter(is_free);
        env.extend(free.map(|name| (name.clone(), self.jobs.to_string())));
        env
    }

    /// Frees the place, even if a process that the command left behind still has the files open.
    pub fn release(self) {}
}
