//! The pool, for a program that has a command to run: ask, wait, hold, let go.
//!
//!     let pool = Pool::open()?;
//!     let request = pool.resolve(&options, &words, &folder)?;
//!     let place = pool.enqueue(&request)?;                  // place.id() is the command's number
//!     match place.wait(request.timeout.value, &mut || true)? {
//!         Outcome::Granted(held) => ...                     // held.files(), held.tell(), held.release()
//!
//! A waiting command only looks at its own record. When nobody has made a pass for a second, one of
//! those that wait makes it, because a killed command cannot.

use std::env;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::files::Stamp;
use crate::ledger::{Ledger, Mutex, PATIENCE, Passed, SHORT_PATIENCE, built_in_settings, now};
use crate::options::{Amount, CORES, Need, Options};
use crate::record::{Outer, Record, State};
use crate::request::Request;
use crate::schedule::{self, Policy, Waiting};
use crate::settings::Settings;
use crate::system;

/// The numbers of the commands around a process, from the outermost, and the directory of their pool.
/// What room they have is in their records.
const INSIDE: &str = "MACHINE_LOCK_INSIDE";
const JOBS: &str = "MACHINE_LOCK_JOBS";
const FIRST_LOOK_AFTER: Duration = Duration::from_millis(50);

/// How long to sleep before the next look at something that was waited for this long already. Whoever
/// has waited for minutes does not mind another second.
pub fn look_after(waited: Duration) -> Duration {
    let longest = match waited.as_secs() {
        0..10 => 250,
        10..60 => 500,
        _ => 1000,
    };
    (waited / 10).clamp(FIRST_LOOK_AFTER, Duration::from_millis(longest))
}

pub struct Pool {
    ledger: Ledger,
    /// As they were when the pool was opened.
    pub settings: Settings,
    /// Why these are only the built-in settings, if the file cannot be used.
    pub problem: Option<String>,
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
        let pool = Self::open_with_any_settings()?;
        match pool.problem {
            Some(problem) => Err(problem),
            None => Ok(pool),
        }
    }

    /// The same for those who start nothing. A file with a mistake in it must not take away the
    /// control over what runs already.
    pub fn open_with_any_settings() -> Result<Self, String> {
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
        let (settings, problem) = match ledger.settings() {
            Ok(settings) => (settings, None),
            Err(problem) => (built_in_settings(), Some(problem)),
        };
        Ok(Pool {
            ledger,
            settings,
            problem,
        })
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
        let mut request = Request::resolve(
            &self.settings,
            &self.settings_file(),
            options,
            words,
            folder,
        )?;
        request.around = self.around()?;
        if self.settings.adaptive_enabled {
            crate::job::adaptive::apply(self, &mut request);
        }
        Ok(request)
    }

    /// The running commands that this process is inside of, from the outermost.
    pub fn around(&self) -> Result<Vec<Record>, String> {
        let inside = env::var(INSIDE).unwrap_or_default();
        let (ids, _) = inside
            .split_once(':')
            .filter(|(_, directory)| self.is_in(directory))
            .unwrap_or_default();
        let mut around = Vec::new();
        for id in ids.split(',').filter_map(|id| id.parse().ok()) {
            // A server that outlived its build may carry the number of a command that is gone.
            let live = self.ledger.live(id)?;
            around.extend(live.filter(|record| record.state == State::Running));
        }
        Ok(around)
    }

    /// The nearest one of them that has a place, for the command to run in. One that asks for more
    /// than that has is refused: waiting for it could wait for ever.
    pub fn outer<'a>(&self, request: &'a Request) -> Result<Option<&'a Record>, String> {
        let mut around = request.around.iter().rev();
        let outer = around.find(|record| record.without_place.is_none());
        if let Some(outer) = outer.filter(|_| request.need.is_explicit()) {
            self.check_inside(&outer.need, request)?;
        }
        let Some(outer) = outer else {
            return Ok(None);
        };
        if let Some(path) = request
            .lock_paths
            .iter()
            .find(|path| !outer.lock_paths.contains(path))
        {
            return Err(format!(
                "command {} has no lock on {path}; add --lock-path to the outer command",
                outer.id
            ));
        }
        let has = self.settings.policy.holds(&outer.need);
        if request.fits_in(&has) {
            return Ok(Some(outer));
        }
        // The cores that go with its slots are not in what it asked for.
        let share = has.amount(CORES).filter(|_| {
            request.need.value.amount(CORES).is_some() && outer.need.amount(CORES).is_none()
        });
        let share = share.map(|cores| format!(", and with that {CORES}={cores}"));
        Err(format!(
            "this command asks for {} ({}), but it runs inside command {}, which has only {}{}; \
             ask for enough there, or start that one with --use none if its parts are to queue \
             for themselves",
            request.need.value,
            request.need.source(),
            outer.id,
            outer.need,
            share.unwrap_or_default()
        ))
    }

    /// Whether this directory is the pool's, which may have several names.
    fn is_in(&self, directory: &str) -> bool {
        let own = self.directory();
        // The second one is for a name that is no text and was changed in the variable.
        system::is_same_directory(Path::new(directory), own) || directory == own.to_string_lossy()
    }

    /// Nobody has more of a resource than there is, also who has all of it.
    fn check_inside(&self, outer: &Need, request: &Request) -> Result<(), String> {
        let mut need = request.need.value.clone();
        if let (Need::Use(outer), Need::Use(amounts)) = (outer, &mut need) {
            // Who got a number of something keeps it, even if there is less by now.
            amounts.retain(|name, asked| match (outer.get(name), asked) {
                (Some(Amount::Units(has)), Amount::Units(asked)) => *asked > *has,
                (Some(Amount::Units(_)), Amount::All) => false,
                _ => true,
            });
        }
        self.check(&need, request)
    }

    /// Writes a command down that starts now and takes no room from anybody, because the caller has
    /// switched the queue off.
    pub fn enter_without_a_queue(&self, request: &Request) -> Result<Held, String> {
        let mutex = self.ledger.lock_or_create()?;
        self.write_down(&mutex, request, "MACHINE_LOCK=off", None)
    }

    /// The same for one that asks for nothing. What it starts asks for itself.
    pub fn enter_for_nothing(&self, request: &Request) -> Result<Held, String> {
        let mutex = self.ledger.lock_or_create()?;
        self.write_down(&mutex, request, &request.need.value.to_string(), None)
    }

    /// The same for one that runs in the place of `outer`. Nothing if that has ended meanwhile.
    pub fn enter_inside(&self, request: &Request, outer: &Record) -> Result<Option<Held>, String> {
        let mutex = self.ledger.lock_or_create()?;
        // Nobody gets the place of a command that ended without a pass, and that needs the mutex.
        if self.ledger.live(outer.id)?.is_none() {
            return Ok(None);
        }
        let reason = format!("inside {}", outer.id);
        let outer = Outer {
            id: outer.id,
            need: outer.need.clone(),
        };
        let held = self.write_down(&mutex, request, &reason, Some(outer));
        held.map(Some)
    }

    fn write_down(
        &self,
        mutex: &Mutex,
        request: &Request,
        reason: &str,
        inside: Option<Outer>,
    ) -> Result<Held, String> {
        // What asks for nothing has no share, and what it starts gets its own.
        let has_a_share = !request.need.value.is_nothing() || inside.is_some();
        // An inner job can outlive its parent. Its lease then protects all the parent's locks.
        let inherited = inside
            .as_ref()
            .and_then(|outer| request.around.iter().find(|record| record.id == outer.id));
        let running = |id| Record {
            lock_paths: inherited
                .map(|record| record.lock_paths.clone())
                .unwrap_or_default(),
            state: State::Running,
            granted_at: Some(now()),
            without_place: Some(reason.to_owned()),
            inside: inside.clone(),
            ..request.record(id)
        };
        let (id, lease) = self.ledger.add(mutex, running)?;
        Ok(Held {
            entry: Entry {
                ledger: self.ledger.clone(),
                id,
                around: request.numbers_around(),
                lease: Some(lease),
            },
            jobs: has_a_share.then(|| self.settings.jobs(&request.need.value)),
            variables: Vec::new(),
            without_place: Some(reason.to_owned()),
            inside,
        })
    }

    /// The commands that wait or run and were started inside of this one, at any depth. It is an
    /// error if there may be some that nobody can read about.
    pub fn inside(&self, id: u64) -> Result<Vec<Record>, String> {
        let (mut records, unreadable) = self.ledger.records(None)?;
        records.retain(|record| record.around.contains(&id));
        match unreadable {
            Some(problem) if records.is_empty() => Err(problem),
            _ => Ok(records),
        }
    }

    /// The command with this number, if it waits or runs. For the error see `Ledger::live`.
    pub fn command(&self, id: u64) -> Result<Option<Record>, String> {
        self.ledger.live(id)
    }

    /// Whoever has this file open keeps the place of the command.
    pub fn lease_file(&self, id: u64) -> PathBuf {
        self.ledger.lease_file(id)
    }

    /// Whether nothing of the command keeps its place any more. False also if nobody can tell.
    pub fn has_ended(&self, id: u64) -> bool {
        matches!(self.ledger.is_held(id), Ok(false))
    }

    /// Puts a command into the queue. It may have its place already when this returns.
    pub fn enqueue(&self, request: &Request) -> Result<Place, String> {
        self.check(&request.need.value, request)?;
        let mutex = self.ledger.lock_or_create()?;
        self.submit(&mutex, request)
    }

    /// Takes a place if there is one now, and leaves nothing behind if there is none.
    pub fn try_now(&self, request: &Request) -> Result<Result<Held, Waiting>, String> {
        self.check(&request.need.value, request)?;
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

    fn check(&self, need: &Need, request: &Request) -> Result<(), String> {
        let policy = &self.settings.policy;
        let unknown = || schedule::unknown(need, policy).filter(|_| !request.is_of_project);
        match unknown().or_else(|| schedule::impossible(need, policy)) {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }

    fn submit(&self, mutex: &Mutex, request: &Request) -> Result<Place, String> {
        let (id, lease) = self.ledger.add(mutex, |id| request.record(id))?;
        let mut entry = Entry {
            ledger: self.ledger.clone(),
            id,
            around: request.numbers_around(),
            lease: Some(lease),
        };
        let decision = match self.ledger.pass(mutex) {
            Ok(passed) => passed.decision(id),
            Err(problem) => Ok(Some(blocked_by_problem(problem))),
        };
        let waiting = decision.inspect_err(|_| entry.leave(mutex))?;
        Ok(Place {
            entry,
            need: request.need.value.clone(),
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
        let problem = problem.or(self.problem.clone());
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
        self.check(&request.need.value, request)?;
        let snapshot = self.snapshot()?;
        if let Some(problem) = snapshot.problem {
            return Ok(Some(blocked_by_problem(problem)));
        }
        let mut records = snapshot.running;
        records.extend(snapshot.waiting.into_iter().map(|(record, _)| record));
        let id = records.iter().map(|record| record.id).max().unwrap_or(0) + 1;
        records.push(request.record(id));
        let policy = &self.settings.policy;
        let plan = schedule::plan(&records, policy);
        if plan.grants.contains(&id) {
            return Ok(None);
        }
        // A command may have ended without a pass, and then others would start first.
        for record in &mut records {
            if let Some(passed) = plan.passed.get(&record.id) {
                record.passed = *passed;
            }
            if plan.grants.contains(&record.id) {
                record.state = State::Running;
            } else if plan.refused.contains_key(&record.id) {
                record.state = State::Refused;
            }
        }
        Ok(why(&records, policy, id))
    }

    /// Changes the priority of a waiting command.
    pub fn set_priority(&self, id: u64, priority: i64) -> Result<(), PriorityError> {
        if !self.ledger.exists() {
            return Err(PriorityError::Unknown);
        }
        let mutex = self.ledger.lock(PATIENCE).map_err(PriorityError::Other)?;
        let record = self.ledger.live(id).map_err(PriorityError::Other)?;
        let mut record = record.ok_or(PriorityError::Unknown)?;
        let text = match record.state {
            State::Waiting => None,
            State::Running => Some(format!(
                "{id} has started already; a priority only matters in the queue"
            )),
            State::Refused => Some(format!(
                "{id} can never start any more: {}",
                record.reason.as_deref().unwrap_or_default()
            )),
        };
        if let Some(text) = text {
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
        self.edit(|text| self.settings.change(text, name, value))
    }

    /// Takes a setting out of the file. Returns its full name.
    pub fn unset(&self, name: &str) -> Result<String, String> {
        self.edit(|text| self.settings.remove(text, name))
    }

    /// `change` gives the new text of the settings and the full name of the one that it changed.
    fn edit(
        &self,
        change: impl FnOnce(&str) -> Result<(String, String), String>,
    ) -> Result<String, String> {
        let mutex = self.ledger.lock_or_create()?;
        let path = self.settings_file();
        if path.is_symlink() {
            return Err(format!(
                "{} is a link; change the file that it points to",
                path.display()
            ));
        }
        let text = self.ledger.settings_text()?;
        let (text, name) = change(&text)?;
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
    /// Nothing if the command has its place, else why it waits. It is an error if it can never
    /// start: the settings may have changed since this process read them.
    fn decision(&self, id: u64) -> Result<Option<Waiting>, String> {
        let record = self.records.iter().find(|record| record.id == id);
        match record.map(|record| (record.state, &record.reason)) {
            Some((State::Running, _)) => Ok(None),
            Some((State::Waiting, _)) => Ok(Some(self.why(id).unwrap_or_default())),
            Some((State::Refused, Some(reason))) => Err(reason.clone()),
            _ => Err(format!("command {id} has lost its place in the queue")),
        }
    }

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
    around: Vec<u64>,
    lease: Option<File>,
}

impl Entry {
    fn has_its_files(&self) -> bool {
        let path = self.ledger.lease_file(self.id);
        let lease = self.lease.as_ref();
        lease.is_some_and(|lease| system::is_still_at(lease, &path))
    }

    /// From here on the command is dead, whatever happens to its files, and also if a process that it
    /// left behind still has the lease open.
    fn unlock(&mut self) {
        if let Some(lease) = self.lease.take() {
            let _ = lease.unlock();
        }
    }

    /// Whoever inherited the lease keeps it, and the place with it, until they have ended.
    fn leave_to_the_heirs(&mut self) {
        self.lease = None;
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

    /// Waits until the command may start. `go_on` is asked at every look (see `look_after`), and also
    /// before a grant is taken: much can have happened while this process slept, and a command
    /// that nobody waits for any more must not start.
    pub fn wait(
        mut self,
        limit: Option<Duration>,
        go_on: &mut dyn FnMut() -> bool,
    ) -> Result<Outcome, String> {
        if self.waiting.is_none() {
            // It may have waited for others who changed the pool.
            return Ok(match go_on() {
                true => Outcome::Granted(self.held()),
                false => Outcome::Stopped,
            });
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
            let pause = look_after(waited);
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
        // In a new pool in the same directory the number may be somebody else's.
        if !self.entry.has_its_files() {
            return Err(format!(
                "{id} left the queue, because its files in the pool {} were deleted",
                ledger.directory.display()
            ));
        }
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
        self.next_pass = Instant::now() + ledger.next_pass_in().max(FIRST_LOOK_AFTER);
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
            jobs: Some(settings.jobs(&self.need)),
            variables: settings.variables,
            entry: self.entry,
            without_place: None,
            inside: None,
        }
    }
}

/// What a command holds while it runs. It is free again when this is dropped, or when this process
/// and everybody who inherited the files are gone.
pub struct Held {
    entry: Entry,
    /// How many jobs the command should start, if it has a share of the machine.
    jobs: Option<u64>,
    variables: Vec<String>,
    /// These two are as in its record.
    pub without_place: Option<String>,
    pub inside: Option<Outer>,
}

impl Held {
    /// The number of the command.
    pub fn id(&self) -> u64 {
        self.entry.id
    }

    /// The files that keep the place. Whoever inherits them open keeps it too.
    #[cfg(unix)]
    pub fn files(&self) -> impl Iterator<Item = &File> {
        self.entry.lease.iter()
    }

    /// How many build jobs the command is told to start, if it is told any number.
    pub fn build_jobs(&self) -> Option<u64> {
        // Whoever set this number means it for all of the variables.
        let given = env::var(JOBS).ok().and_then(|jobs| jobs.parse().ok());
        self.jobs.map(|share| given.unwrap_or(share))
    }

    /// Sets the variables of the command. What the caller set itself stays.
    pub fn tell(&self, command: &mut Command) {
        let entry = &self.entry;
        let numbers = entry.around.iter().chain([&entry.id]).map(u64::to_string);
        let numbers = numbers.collect::<Vec<_>>().join(",");
        let directory = entry.ledger.directory.display();
        command.env(INSIDE, format!("{numbers}:{directory}"));

        // Any number would be taken for the caller's own by everything inside.
        let Some(jobs) = self.build_jobs() else {
            return;
        };
        let jobs = jobs.to_string();
        let given = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
        let names = self.variables.iter().map(String::as_str);
        for name in names.chain([JOBS]).filter(|name| given(name).is_none()) {
            command.env(name, &jobs);
        }
    }

    /// Frees the place, even if a process that the command left behind still has the files open.
    pub fn release(self) {}

    /// Lets the processes that this one could not end keep the place for as long as they are there.
    pub fn leave_to_the_heirs(mut self) {
        self.entry.leave_to_the_heirs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A pool in a directory of its own, which this process opened when it had these settings.
    fn pool(name: &str, settings: &str) -> Pool {
        let name = format!("machine-lock-{name}-{}", std::process::id());
        let directory = env::temp_dir().join(name);
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("settings.toml"), settings).unwrap();
        let ledger = Ledger { directory };
        let settings = ledger.settings().unwrap();
        Pool {
            ledger,
            settings,
            problem: None,
        }
    }

    fn request(pool: &Pool, options: &str) -> Request {
        let options = Options::parse(options).unwrap();
        let words = ["program".to_owned()];
        pool.resolve(&options, &words, pool.directory()).unwrap()
    }

    #[test]
    fn oversized_paths_cannot_leave_an_unreadable_live_request() {
        let pool = pool("huge-paths", "");
        let mut huge = request(&pool, "");
        huge.lock_paths = vec!["x".repeat(1024 * 1024)];
        assert!(
            pool.enqueue(&huge)
                .err()
                .unwrap()
                .contains("larger than 1 MB")
        );
        assert!(pool.try_now(&request(&pool, "")).unwrap().is_ok());
        fs::remove_dir_all(pool.directory()).unwrap();
    }

    #[test]
    fn a_command_refused_by_newer_settings_gets_no_place() {
        let pool = pool("refused", "resources.cores = 8");
        let request = request(&pool, "--use cores=8");
        // Somebody else changes them before the command comes.
        fs::write(pool.settings_file(), "resources.cores = 4").unwrap();
        let reason = "it asks for cores=8, and there are only 4";
        assert_eq!(pool.enqueue(&request).err().as_deref(), Some(reason));
        assert_eq!(pool.try_now(&request).err().as_deref(), Some(reason));
        let left = fs::read_dir(pool.directory().join("requests")).unwrap();
        assert_eq!(left.count(), 0);
        fs::remove_dir_all(pool.directory()).unwrap();
    }

    #[test]
    fn a_place_that_nobody_waits_for_any_more_is_not_taken() {
        let pool = pool("unwanted", "resources.slots = 1");
        let request = request(&pool, "--use slots=1");
        let place = pool.enqueue(&request).ok().unwrap();
        assert!(place.waiting().is_none());
        let outcome = place.wait(None, &mut || false);
        assert!(matches!(outcome, Ok(Outcome::Stopped)));
        assert!(pool.try_now(&request).unwrap().is_ok(), "it is not free");
        fs::remove_dir_all(pool.directory()).unwrap();
    }

    #[test]
    fn explain_names_the_command_that_gets_the_free_place_first() {
        let settings = "resources.slots = 1\nqueue.backfill = true";
        let pool = pool("explained", settings);
        let request = request(&pool, "--use slots=1");
        let mut first = pool.enqueue(&request).ok().unwrap();
        let second = pool.enqueue(&request).ok().unwrap();
        // As if it was killed: nobody has made a pass since.
        first.entry.unlock();
        let waiting = pool.would_wait(&request).unwrap().unwrap();
        assert_eq!(waiting.blocked_by.len(), 1);
        assert_eq!(waiting.blocked_by[0].id, second.id());
        assert_eq!(waiting.blocked_on, "needs slots=1, 0 of 1 free");
        drop(second);
        fs::remove_dir_all(pool.directory()).unwrap();
    }
}
