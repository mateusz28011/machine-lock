//! The process behind a job. It has the job's place in the queue, its command, its log and its
//! record, and it lives on when whoever asked for the job stops watching.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use super::keep;
use super::parse;
use super::record::{Jobs, Own, Record, State};
use super::system::{self, Group};
use crate::ledger::now;
use crate::owner::Owner;
use crate::pool::{Held, Outcome, Place, Pool, look_after};
use crate::{is_off, report, say, texts};

pub const BY_CANCEL: &str = "by `machine-lock cancel`";
pub const BY_INTERRUPT: &str = "by Ctrl-C";
const SESSION_ENDED: &str = "because its session ended";
const TOLD_TO_END: &str = "because its supervisor was told to end";

/// What the supervisor tells `run`, before it does anything else.
pub enum Word {
    /// The job is recorded under this number, and waits for this reason unless it starts at once.
    Accepted(u64, Option<String>),
    /// There is no room now, and the caller does not want to wait.
    NoRoom(String),
    Refused(String),
}

impl From<String> for Word {
    fn from(error: String) -> Self {
        Word::Refused(error)
    }
}

impl Word {
    fn say(&self) -> io::Result<()> {
        let mut out = io::stdout();
        match self {
            Word::Accepted(id, None) => writeln!(out, "job {id}"),
            Word::Accepted(id, Some(why)) => writeln!(out, "job {id} {why}"),
            Word::NoRoom(why) => writeln!(out, "no room {why}"),
            Word::Refused(text) => writeln!(out, "refused {text}"),
        }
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
    owner: Option<Owner>,
    /// The command in whose place it runs.
    outer: Option<u64>,
    submitted: Instant,
}

/// The whole life of a supervisor. `args` are the owner, and then those of `run`.
pub fn supervise(args: &[OsString]) {
    system::let_go_of_the_caller();
    crate::system::notice_signals();
    let (job, turn) = match submit(args) {
        Ok(submitted) => submitted,
        Err(word) => {
            let _ = word.say();
            return;
        }
    };
    let why = match &turn {
        Turn::Now(_) => None,
        Turn::Later(place) => place.waiting().map(report::why),
    };
    if !job.is_accepted(why) {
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
    let (owner, args) = args.split_first().ok_or("no owner given".to_owned())?;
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
        false => pool.outer(&request)?.map(|outer| outer.id),
    };
    let turn = if is_off {
        Turn::Now(pool.enter(&request, "MACHINE_LOCK=off".to_owned())?)
    } else if let Some(outer) = outer {
        Turn::Now(pool.enter(&request, format!("inside {outer}"))?)
    } else if request.only_now {
        match pool.try_now(&request)? {
            Ok(held) => Turn::Now(held),
            Err(waiting) => return Err(Word::NoRoom(report::why(&waiting))),
        }
    } else {
        Turn::Later(pool.enqueue(&request)?)
    };

    let (id, has_its_place) = match &turn {
        Turn::Now(held) => (held.id(), true),
        Turn::Later(place) => (place.id(), place.waiting().is_none()),
    };
    let mut record = Record::new(request.record(id));
    record.request.words = request.words;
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
        timeout: request.timeout,
        owner,
        outer,
        submitted: Instant::now(),
    };
    Ok((job, turn))
}

impl Job {
    /// Tells `run` the number. From then on whatever this process still says goes to the log.
    fn is_accepted(&self, why: Option<String>) -> bool {
        let accepted = Word::Accepted(self.own.record.id(), why).say().is_ok();
        accepted && system::write_to(&self.own.log).is_ok()
    }

    fn reason_to_stop(&self) -> Option<String> {
        if let Some(reason) = self.own.cancel_request() {
            return Some(reason);
        }
        if self.owner.as_ref().is_some_and(Owner::is_gone) {
            return Some(SESSION_ENDED.to_owned());
        }
        if let Some(outer) = self.outer
            // An error means that it has not ended.
            && matches!(self.pool.command(outer), Ok(None))
        {
            return Some(format!(
                "because command {outer}, in whose place it ran, ended"
            ));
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
            Ok(Outcome::GaveUp(waiting)) => (State::GaveUp, Some(report::why(&waiting))),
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
        self.own.save_end();
        // The job is over, and nobody waits for this.
        drop(self.own);
        let pool = Pool::open().unwrap_or(self.pool);
        keep::tidy(&Jobs::of_pool(&pool), &pool.settings);
    }

    fn carry_out(mut self, held: Held) {
        // Much can have happened since the last look, and a command that nobody wants must not start.
        if let Some(reason) = self.reason_to_stop() {
            held.release();
            self.own.record.request.reason = Some(reason);
            return self.end(State::Cancelled);
        }
        // The queue may have said something. The log is for the command.
        let _ = self.own.empty_log();
        self.own.record.waited_ms = Some(self.submitted.elapsed().as_millis() as u64);
        self.own.record.starts();
        let started = Instant::now();
        let status = self.run_command(&held);
        // First the place and then the end: whoever hears of the end can have the place.
        held.release();
        let record = &mut self.own.record;
        record.ran_ms = Some(started.elapsed().as_millis() as u64);
        let result = match status {
            _ if record.request.reason.is_some() => State::Cancelled,
            Ok(status) => {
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

    fn run_command(&mut self, held: &Held) -> io::Result<ExitStatus> {
        let mut command = std::process::Command::new(crate::system::program(&self.words[0]));
        command
            .args(&self.words[1..])
            .env_remove("MACHINE_LOCK_REQUESTER")
            .envs(held.env())
            .stdin(Stdio::null())
            .stdout(self.own.log.try_clone()?)
            .stderr(self.own.log.try_clone()?);
        let (mut child, group) = Group::start(&mut command, held)?;
        drop(command);
        let first = crate::system::process(child.id()).ok();
        self.own.record.process = first.map(|found| found.process);
        // If this fails the job may be shown as waiting until its end, which is written with more care.
        let _ = self.own.save();
        let started = Instant::now();
        let (sender, ended) = channel();
        thread::spawn(move || sender.send(child.wait()));
        let status = loop {
            if let Ok(status) = ended.recv_timeout(look_after(started.elapsed())) {
                break status;
            }
            if let Some(reason) = self.reason_to_stop() {
                say(&format!("stopped {reason}{}", self.whose_session(&reason)));
                self.own.record.request.reason = Some(reason);
                // It may have been changed since the job began.
                let settings = Pool::open().map(|pool| pool.settings);
                stop(
                    &group,
                    settings.unwrap_or(self.pool.settings.clone()).stop_after,
                );
                break end_of(&ended);
            }
        };
        group.leave();
        status
    }
}

fn end_of(ended: &Receiver<io::Result<ExitStatus>>) -> io::Result<ExitStatus> {
    ended
        .recv()
        .unwrap_or_else(|error| Err(io::Error::other(error)))
}

/// Asks all processes of the command to end, and after `patience` ends those that still live.
pub fn stop(group: &Group, patience: Duration) {
    group.ask_to_end();
    if !ends_within(group, patience) {
        group.kill();
        ends_within(group, Duration::from_secs(1));
    }
}

fn ends_within(group: &Group, limit: Duration) -> bool {
    let start = Instant::now();
    while group.is_alive() {
        if start.elapsed() >= limit {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
    true
}
