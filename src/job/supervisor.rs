//! The process behind a job. It has the job's place in the queue, its command, its log and its
//! record, and it lives on when whoever asked for the job stops watching.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use super::keep;
use super::parse;
use super::record::{Jobs, Own, Record, State};
use super::system::{self, Group};
use crate::conditions::Watcher;
use crate::duration::show_limit;
use crate::ledger::now;
use crate::owner::Owner;
use crate::pool::{Held, Outcome, Place, Pool, look_after};
use crate::{is_off, report, say, texts};

/// What was killed needs a moment to be gone, and more of it on a machine that is busy.
const DYING: Duration = Duration::from_secs(5);

pub const BY_CANCEL: &str = "by `machine-lock cancel`";
pub const BY_INTERRUPT: &str = "by Ctrl-C";
pub const SESSION_ENDED: &str = "because its session ended";
const TOLD_TO_END: &str = "because its supervisor was told to end";

/// What the supervisor tells `run`, before it does anything else.
pub enum Word {
    /// The job is recorded under this number, and waits for this reason unless it starts at once.
    Accepted(u64, Option<String>),
    /// There is no room now, and the caller does not want to wait.
    NoRoom(String),
    Refused(String),
    /// Nothing came in time, and nobody knows whether there is a job.
    Silence,
}

impl From<String> for Word {
    fn from(error: String) -> Self {
        Word::Refused(error)
    }
}

impl Word {
    fn say(&self, mut to: File) -> io::Result<()> {
        let text = match self {
            Word::Accepted(id, None) => format!("job {id}\n"),
            Word::Accepted(id, Some(why)) => format!("job {id} {why}\n"),
            Word::NoRoom(why) => format!("no room {why}\n"),
            Word::Refused(text) => format!("refused {text}\n"),
            Word::Silence => return Ok(()),
        };
        to.write_all(text.as_bytes())
    }

    /// Only a refusal can have more than one line. Any other word is there after the first one, and
    /// nobody has to wait for the end of `from`.
    pub fn hear(mut from: impl io::BufRead) -> Self {
        let mut text = String::new();
        let _ = from.read_line(&mut text);
        if let Some(text) = text.strip_prefix("refused ") {
            let mut text = text.to_owned();
            let _ = from.read_to_string(&mut text);
            return Word::Refused(text.trim_end().to_owned());
        }
        let line = text.trim_end();
        if let Some(why) = line.strip_prefix("no room ") {
            return Word::NoRoom(why.to_owned());
        }
        let mut words = line.splitn(3, ' ').skip(1);
        match words.next().map(str::parse) {
            Some(Ok(id)) => Word::Accepted(id, words.next().map(str::to_owned)),
            _ => Word::Refused("the job's supervisor ended before it accepted the job".to_owned()),
        }
    }
}

/// How the job comes to its place.
enum Turn {
    Now(Held),
    Later(Place),
}

struct Job {
    own: Own,
    words: Vec<OsString>,
    pool: Pool,
    timeout: Option<Duration>,
    /// And who set it.
    run_limit: Option<(Duration, &'static str)>,
    owner: Option<Owner>,
    /// The commands around it, from the outermost.
    around: Vec<u64>,
    submitted: Instant,
}

/// How a command came to its end.
enum Ended {
    ByItself(ExitStatus),
    /// By this process, which makes this the job's result.
    Stopped(State),
}

pub fn cannot_start(error: io::Error) -> String {
    format!("cannot start the job's supervisor: {error}")
}

/// Starts the supervisor with these `args`. The end of this process then leaves nothing that leads from
/// the caller to it.
#[cfg(windows)]
pub fn start_from_between(args: &[OsString]) {
    let started = std::env::current_exe().and_then(|program| {
        let mut command = std::process::Command::new(program);
        command.arg(super::SUPERVISE_AFTER_BETWEEN).args(args);
        command.stdin(Stdio::null()).stderr(Stdio::null());
        system::start_apart(&mut command)
    });
    if let (Err(error), Ok(caller)) = (started, system::standard_output()) {
        let _ = Word::Refused(cannot_start(error)).say(caller);
    }
}

/// However long that takes: a job that comes too late for the caller is refused.
#[cfg(windows)]
pub fn supervise_after_between(args: &[OsString]) {
    system::wait_until_the_parent_is_gone();
    supervise(args);
}

/// The whole life of a supervisor. `args` are the time until which the caller listens, the owner, and
/// then those of `run`.
pub fn supervise(args: &[OsString]) {
    system::let_go_of_the_caller();
    crate::system::notice_signals();
    // Without a way to the caller there is nobody to do anything for.
    let Ok(caller) = system::standard_output() else {
        return;
    };
    let (job, turn) = match submit(args) {
        Ok(submitted) => submitted,
        Err(word) => {
            let _ = word.say(caller);
            return;
        }
    };
    let why = match &turn {
        Turn::Now(_) => None,
        Turn::Later(place) => {
            let jobs = Jobs::of_pool(&job.pool);
            place.waiting().map(|waiting| report::why(waiting, &jobs))
        }
    };
    // Whoever hears the number can rely on the job, so this comes last of all that can fail.
    let word = match job.is_ready(&args[0]) {
        Ok(()) => Word::Accepted(job.own.record.id(), why),
        Err(reason) => Word::Refused(reason),
    };
    let is_told = word.say(caller).is_ok();
    if !is_told || matches!(word, Word::Refused(_)) {
        // Nobody would know of it, and whoever asked may ask again.
        job.own.forget();
        return;
    }
    match turn {
        Turn::Now(held) => job.carry_out(held),
        Turn::Later(place) => job.wait_for(place),
    }
}

fn submit(args: &[OsString]) -> Result<(Job, Turn), Word> {
    let [until, owner, args @ ..] = args else {
        return Err("no owner given".to_owned().into());
    };
    // In the queue it could pass others, which only let so many go first.
    in_time(until)?;
    let (options, words) = parse(args)?;
    let owner: Option<Owner> = serde_json::from_str(&owner.to_string_lossy()).unwrap_or(None);
    let folder = std::env::current_dir()
        .map_err(|error| format!("cannot tell the current folder: {error}"))?;
    let pool = Pool::open()?;
    let mut request = pool.resolve(&options.common, &texts(&words), &folder)?;
    request.job = true;
    request.owner = owner.clone();

    let is_off = is_off()?;
    let outer = match is_off {
        true => None,
        false => pool.outer(&request)?,
    };
    let inside = match &outer {
        Some(outer) => pool.enter_inside(&request, outer)?,
        None => None,
    };
    if !is_off && inside.is_none() {
        request.check_isolation(&pool.settings, true)?;
    }
    let around = request.numbers_around();
    let turn = if is_off {
        Turn::Now(pool.enter_without_a_queue(&request)?)
    } else if let Some(held) = inside {
        Turn::Now(held)
    } else if request.need.value.is_nothing() {
        Turn::Now(pool.enter_for_nothing(&request)?)
    } else if request.only_now {
        match pool.try_now(&request)? {
            Ok(held) => Turn::Now(held),
            Err(waiting) => {
                let why = report::why(&waiting, &Jobs::of_pool(&pool));
                return Err(Word::NoRoom(why));
            }
        }
    } else {
        Turn::Later(pool.enqueue(&request)?)
    };

    let (id, has_its_place) = match &turn {
        Turn::Now(held) => (held.id(), true),
        Turn::Later(place) => (place.id(), place.waiting().is_none()),
    };
    let mut record = Record::new(request.record(id));
    let run_limit = request.limit_of_the_run();
    record.origin = Some(request.origin);
    record.request.words = request.words;
    record.history_root = super::adaptive::common_root(&record.request.project);
    if let Turn::Now(held) = &turn {
        record.request.without_place = held.without_place.clone();
        record.request.inside = held.inside.clone();
    }
    if has_its_place {
        record.starts();
    }
    let jobs = Jobs::of_pool(&pool);
    let own = jobs.create(record).map_err(|error| {
        let folder = jobs.folder(id);
        format!("cannot record the job in {}: {error}", folder.display())
    })?;
    let job = Job {
        own,
        words,
        pool,
        timeout: request.timeout.value,
        run_limit,
        owner,
        around,
        submitted: Instant::now(),
    };
    Ok((job, turn))
}

/// An error once the caller has given up. `until` is in milliseconds since 1970.
fn in_time(until: &OsString) -> Result<(), String> {
    let until = until.to_str().and_then(|until| until.parse::<u64>().ok());
    match until.is_none_or(|until| now() > until) {
        true => Err("the job could not be submitted in time, and nothing was started".into()),
        false => Ok(()),
    }
}

impl Job {
    /// From here on whatever this process says goes to the log.
    fn is_ready(&self, until: &OsString) -> Result<(), String> {
        system::write_to(&self.own.log)
            .map_err(|error| format!("cannot write to the log of the job: {error}"))?;
        in_time(until)
    }

    fn reason_to_stop(&self) -> Option<String> {
        if let Some(reason) = self.own.cancel_request() {
            return Some(reason);
        }
        if self.owner.as_ref().is_some_and(Owner::is_gone) {
            return Some(SESSION_ENDED.to_owned());
        }
        // An error means that it has not ended.
        let has_ended = |id: &&u64| matches!(self.pool.command(**id), Ok(None));
        if let Some(outer) = self.around.iter().rev().find(has_ended) {
            return Some(format!("because command {outer}, around it, ended"));
        }
        crate::system::pending_signal().map(|_| TOLD_TO_END.to_owned())
    }

    /// For the log: the wrong process may have been taken for the session.
    fn whose_session(&self, reason: &str) -> String {
        let owner = self.owner.iter().filter(|_| reason == SESSION_ENDED);
        owner
            .map(|owner| format!(" ({})", owner.describe()))
            .collect()
    }

    fn wait_for(mut self, place: Place) {
        let mut reason = None;
        let outcome = place.wait(self.timeout, &mut || {
            reason = self.reason_to_stop();
            reason.is_none()
        });
        let (result, reason) = match outcome {
            Ok(Outcome::Granted(held)) => return self.carry_out(held),
            Ok(Outcome::Stopped) => (State::Cancelled, reason),
            Ok(Outcome::GaveUp(waiting)) => {
                let why = report::why(&waiting, &Jobs::of_pool(&self.pool));
                (State::GaveUp, Some(why))
            }
            Ok(Outcome::Refused(reason)) => {
                let text = format!("it can never start any more: {reason}");
                (State::Failed, Some(text))
            }
            Err(error) => (State::Failed, Some(error)),
        };
        self.own.record.request.reason = reason;
        self.end(result);
    }

    fn end(mut self, result: State) {
        let waited = self.submitted.elapsed().as_millis() as u64;
        self.own.record.waited_ms.get_or_insert(waited);
        self.own.record.ended_at = Some(now());
        self.own.record.result = Some(result);
        // The settings may have been changed since the job began.
        let pool = Pool::open().unwrap_or(self.pool);
        let tidy = || keep::tidy(&Jobs::of_pool(&pool), &pool.settings);
        self.own.save_end(tidy);
        // The job is over, and nobody waits for this.
        drop(self.own);
        tidy();
    }

    fn carry_out(mut self, held: Held) {
        // Much can have happened since the last look, and a command that nobody wants must not start.
        if let Some(reason) = self.reason_to_stop() {
            held.release();
            self.own.record.request.reason = Some(reason);
            return self.end(State::Cancelled);
        }
        self.own.record.waited_ms = Some(self.submitted.elapsed().as_millis() as u64);
        self.own.record.starts();
        let started = Instant::now();
        let ended = self.run_command(&held);
        let own = self.pool.command(self.own.record.id()).ok().flatten();
        // First the place and then the end: whoever hears of the end can have the place.
        match self.own.record.is_left {
            true => held.leave_to_the_heirs(),
            false => held.release(),
        }
        let record = &mut self.own.record;
        let ran = started.elapsed().as_millis() as u64;
        record.ran_ms = Some(ran);
        // The clock may have been set meanwhile.
        let parts_waited = own.and_then(|own| own.parts_waited);
        record.parts_waited_ms = parts_waited.map(|waited| waited.milliseconds().min(ran));
        let result = match ended {
            Ok(Ended::Stopped(result)) => result,
            Ok(Ended::ByItself(status)) => {
                record.exit_code = status.code();
                record.signal = system::signal_of(status);
                match status.success() {
                    true => State::Passed,
                    false => State::Failed,
                }
            }
            // As a shell has it.
            Err(error) => {
                let missing = error.kind() == ErrorKind::NotFound;
                record.exit_code = Some(if missing { 127 } else { 126 });
                let program = self.words[0].display();
                say(&format!("cannot run {program}: {error}"));
                State::Failed
            }
        };
        self.end(result);
    }

    /// Why the command must not go on, and what the job's result is then.
    fn verdict(&self, ran: Duration) -> Option<(State, String)> {
        if let Some(reason) = self.reason_to_stop() {
            return Some((State::Cancelled, reason));
        }
        let (limit, source) = self.run_limit.filter(|(limit, _)| ran >= *limit)?;
        let limit = show_limit(Some(limit));
        Some((State::Failed, format!("after {limit} ({source})")))
    }

    fn run_command(&mut self, held: &Held) -> io::Result<Ended> {
        let mut command = std::process::Command::new(crate::system::program(&self.words[0]));
        command
            .args(&self.words[1..])
            .env_remove("MACHINE_LOCK_REQUESTER")
            .stdin(Stdio::null())
            .stdout(self.own.log.try_clone()?)
            .stderr(self.own.log.try_clone()?);
        held.tell(&mut command);
        self.own.record.build_jobs = held.build_jobs();
        self.own.record.load_before = crate::system::load();
        if self.pool.settings.keep_awake {
            crate::system::keep_awake();
        }
        // Before the command, so that it cannot take more time than there was.
        let started = Instant::now();
        let (mut child, group) = Group::start(&mut command, held)?;
        drop(command);
        let first = crate::system::process(child.id()).ok();
        self.own.record.process = first.map(|found| found.process);
        // If this fails the job may be shown as waiting until its end, which is written with more care.
        let _ = self.own.save();
        let (sender, ended) = channel();
        thread::spawn(move || sender.send(child.wait()));
        let group = Arc::new(group);
        let watched = group.clone();
        let folder = std::env::current_dir().unwrap_or_default();
        let watcher = Watcher::start(folder, started, move || watched.spent());
        let mut next_sample = Duration::from_secs(30);
        let result = loop {
            let ran = started.elapsed();
            if ran >= next_sample && self.pool.settings.warn_after.is_some() {
                next_sample = ran + Duration::from_secs(30);
                if let Some(mean) = watcher.running_mean() {
                    self.own.record.running_mean = Some((now(), mean));
                    let _ = self.own.save();
                }
            }
            let left = self.run_limit.map(|(limit, _)| limit.saturating_sub(ran));
            let pause = look_after(ran);
            match ended.recv_timeout(left.map_or(pause, |left| left.min(pause))) {
                Ok(status) => break status.map(Ended::ByItself),
                Err(RecvTimeoutError::Timeout) => {}
                Err(error) => break Err(io::Error::other(error)),
            }
            if let Some((result, reason)) = self.verdict(started.elapsed()) {
                say(&format!("stopped {reason}{}", self.whose_session(&reason)));
                // It may have been changed since the job began.
                let settings = Pool::open().map(|pool| pool.settings);
                let settings = settings.unwrap_or(self.pool.settings.clone());
                self.own.record.is_left = !stop(&group, settings.stop_after);
                self.own.record.request.reason = Some(match result {
                    State::Failed => format!("stopped {reason}"),
                    _ => reason,
                });
                break Ok(Ended::Stopped(result));
            }
        };
        group.leave();
        self.own.record.running_mean = None;
        (self.own.record.conditions, self.own.record.usage) = watcher.stop();
        result
    }
}

/// Asks all processes of the command to end, and after `patience` ends those that still live. False
/// if some are there even then.
pub fn stop(group: &Group, patience: Duration) -> bool {
    let has_ended = || !group.is_alive();
    group.ask_to_end();
    if comes_true_within(patience, has_ended) {
        return true;
    }
    group.kill();
    comes_true_within(DYING, has_ended)
}

pub fn comes_true_within(limit: Duration, is_true: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !is_true() {
        let waited = start.elapsed();
        if waited >= limit {
            return false;
        }
        // Most end at once, and a look can cost more than a moment.
        let pause = (waited / 10).clamp(Duration::from_millis(5), Duration::from_millis(100));
        thread::sleep(pause.min(limit - waited));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_that_has_given_up_gets_no_job() {
        let until = |time: u64| in_time(&time.to_string().into());
        assert!(until(now() - 1000).is_err());
        assert!(until(now() + 60_000).is_ok());
        assert!(in_time(&"soon".into()).is_err());
    }
}
