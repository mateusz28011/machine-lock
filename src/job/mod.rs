//! Jobs: commands that run on their own, with their output in a log and one short answer at the end.
//!
//! `run` starts a supervisor, which does everything (see `supervisor`), and from then on only
//! watches the job's record, as `wait` does. So killing either of them changes nothing for the job.

pub mod adaptive;
mod advice;
pub mod answer;
mod excerpt;
mod exclusive;
mod insights;
mod keep;
pub mod record;
mod supervisor;
mod tune;
#[cfg(unix)]
mod unix;
pub mod usage;
#[cfg(windows)]
mod windows;

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

use serde_json::json;

use crate::duration::{parse_limit, show, show_limit};
use crate::ledger::now;
use crate::options::{self, Given, Until, split_args};
use crate::owner::{self, Owner};
use crate::pool::{Pool, Snapshot, look_after};
use crate::project::Project;
use crate::request::Request;
use crate::settings::Settings;
use crate::{
    End, command_of, flags, open_for_control, print, report, requester, say, variable, wrong_usage,
};
use record::{Jobs, Record, State};
pub use supervisor::supervise;
use supervisor::{BY_CANCEL, BY_INTERRUPT, Word, cannot_start};
#[cfg(windows)]
pub use supervisor::{start_from_between, supervise_after_between};

/// The word that makes this program the supervisor of a job.
pub const SUPERVISE: &str = "__supervise";
/// The word that makes this program start the supervisor and end. On Windows a process keeps the number
/// of its parent, and agents stop a call together with all that they find below it by those numbers.
#[cfg(windows)]
pub const BETWEEN: &str = "__between";
/// As `SUPERVISE`, but there is no job before the process between is gone. During an update an earlier
/// version can start this one with `SUPERVISE`, and it stays there to wait for the job.
#[cfg(windows)]
pub const SUPERVISE_AFTER_BETWEEN: &str = "__supervise_after_between";
#[cfg(unix)]
const START: &str = SUPERVISE;
#[cfg(windows)]
const START: &str = BETWEEN;
/// The exit status for a job that is not known, or not any more.
const UNKNOWN: i32 = 3;
/// How many earlier jobs are looked at for the times of earlier runs, and how long that may take.
const EARLIER: usize = 500;
const EARLIER_LIMIT: Duration = Duration::from_millis(500);
/// How many jobs `status --recent` shows.
const RECENT: usize = 20;
/// A supervisor needs a moment to start. One that needs longer than this never will.
const START_LIMIT: Duration = Duration::from_secs(60);
/// Whoever wants an answer sooner than this still waits so long for the number of the job, because an
/// answer without it is worth nothing. A pool that lets nobody in names the reason after 10 s.
const LEAST_START_LIMIT: Duration = Duration::from_secs(15);
/// A supervisor accepts no job in this last part of the limit, so that its word comes in time.
const FOR_THE_WORD: Duration = Duration::from_secs(3);
/// What a supervisor needs to end a job besides the time that the job itself gets for it.
const SETTLING: Duration = Duration::from_secs(20);
/// The system frees the place of a process at its end, which may be a moment after a look at it.
const FOR_THE_PLACE: Duration = Duration::from_millis(500);
/// An answer takes a moment itself: the reasons and the log have to be looked up.
const FOR_THE_ANSWER: Duration = Duration::from_millis(500);

/// What `run` is asked for.
#[derive(Default)]
pub struct Options {
    /// What every command can be asked for.
    pub common: options::Options,
    outlive_session: bool,
    /// Outer nothing: not given. Inner nothing: `none`.
    answer_in: Option<Option<Duration>>,
    json: bool,
}

impl From<options::Options> for Options {
    fn from(common: options::Options) -> Self {
        Options {
            common,
            ..Options::default()
        }
    }
}

impl Options {
    fn take(&mut self, given: &mut Given) -> Result<bool, String> {
        match given.name {
            "--outlive-session" => self.outlive_session = true,
            "--answer-in" => self.answer_in = Some(given.limit()?),
            "--json" => self.json = true,
            _ => return self.common.take(given),
        }
        Ok(true)
    }
}

/// The options of `run`, and the words of the command.
pub fn parse(args: &[OsString]) -> Result<(Options, Vec<OsString>), String> {
    let mut options = Options::default();
    let words = command_of(args, |given| options.take(given))?;
    Ok((options, words))
}

/// How long a call may last before it answers, and who says so.
fn answer_limit(
    given: Option<Option<Duration>>,
    pool: &Pool,
) -> Result<(Option<Duration>, &'static str), String> {
    const VARIABLE: &str = "MACHINE_LOCK_ANSWER_IN";
    if let Some(limit) = given {
        return Ok((limit, "the command line"));
    }
    // The usual limit is that of whoever called the outer command, and a script inside it would take
    // the early answer for a failure. If nobody can tell whether that has ended, it has not.
    if !pool.around().is_ok_and(|around| around.is_empty()) {
        return Ok((None, "inside another command"));
    }
    match variable(VARIABLE) {
        Some(text) => {
            let limit = parse_limit(&text).map_err(|error| format!("{VARIABLE}: {error}"))?;
            Ok((limit, VARIABLE))
        }
        None => Ok((pool.settings.answer_in, "defaults.answer_in")),
    }
}

/// With whom the job ends. The inner error says that the system refused to tell.
fn find_owner(options: &Options, settings: &Settings) -> Result<io::Result<Option<Owner>>, String> {
    if options.outlive_session {
        return Ok(Ok(None));
    }
    let Some(pid) = requester()? else {
        return Ok(owner::find(&settings.wrappers));
    };
    match Owner::with_pid(pid as u32) {
        Ok(None) => Err(format!(
            "MACHINE_LOCK_REQUESTER names process {pid}, which is gone"
        )),
        found => Ok(found),
    }
}

fn problem(json: bool, id: Option<u64>, status: i32, state: &str, reason: String) -> End {
    if json {
        print(&json!({ "id": id, "state": state, "reason": reason }).to_string());
        End::Exit(status)
    } else {
        End::Failed(status, reason)
    }
}

pub fn run(args: &[OsString]) -> Result<End, String> {
    let begun = Instant::now();
    let mut options = Options::default();
    let words = match command_of(args, |given| options.take(given)) {
        Ok(words) => words,
        Err(reason) => return Ok(problem(options.json, None, 2, "refused", reason)),
    };
    let no_job = |status, state, reason| problem(options.json, None, status, state, reason);
    let submitted = || {
        let pool = Pool::open()?;
        let (limit, _) = answer_limit(options.answer_in, &pool)?;
        let owner = find_owner(&options, &pool.settings)?;
        system::catch_interrupt();
        let is_refused = owner.is_err();
        let start_limit = start_limit(limit);
        let word = submit(args, owner.ok().flatten(), start_limit)?;
        Ok((pool, limit, is_refused, start_limit, word))
    };
    let (pool, limit, is_refused, start_limit, word) = match submitted() {
        Ok(submitted) => submitted,
        Err(reason) => return Ok(no_job(2, "refused", reason)),
    };
    let (id, why) = match word {
        Word::Accepted(id, why) => (id, why),
        Word::NoRoom(why) => return Ok(no_job(4, "refused", format!("no room now · {why}"))),
        Word::Refused(reason) => return Ok(no_job(2, "refused", reason)),
        Word::Silence => {
            let reason = format!(
                "the job's supervisor has not answered within {}; the command may have started: \
                 look at machine-lock status --recent before you start it again",
                show(start_limit)
            );
            return Ok(no_job(125, "unknown", reason));
        }
    };
    let mut watch = Watch::new(id, &pool, limit.map(|limit| begun + limit));
    watch.json = options.json;
    // The supervisor has found the same, and has no way to say it.
    let folder = std::env::current_dir().unwrap_or_default();
    let request = crate::request::Request::resolve(
        &pool.settings,
        &pool.settings_file(),
        &options.common,
        &crate::texts(&words),
        &folder,
    );
    if let Some(note) = request.ok().and_then(|request| request.note) {
        watch.mention(&note);
    }
    if let Some(job) = watch.jobs.look(id)
        && job.request.without_place.is_none()
        && job.request.around.is_empty()
    {
        for warning in
            crate::guidance::warnings(&job.request.words, &job.request.need, &pool.settings)
        {
            say(&warning);
        }
    }
    watch.announce_and_answer(why, is_refused)
}

/// How long to wait for the number of a job whose answer has to come within `limit`.
fn start_limit(limit: Option<Duration>) -> Duration {
    limit.map_or(START_LIMIT, |limit| {
        limit.clamp(LEAST_START_LIMIT, START_LIMIT)
    })
}

/// What `explain` adds for a command that `run` would start.
pub fn explain(options: &Options, pool: &Pool, request: &Request) -> Result<String, String> {
    let (limit, source) = answer_limit(options.answer_in, pool)?;
    let answers = match limit {
        Some(limit) => format!("after {} at the latest", show(limit)),
        None => "when the job has ended".to_owned(),
    };
    let owner = match find_owner(options, &pool.settings)? {
        _ if options.outlive_session => Err("--outlive-session"),
        Ok(Some(owner)) => Ok(owner.describe()),
        Ok(None) => Err("no agent or terminal is behind this call"),
        Err(_) => Err("the system refuses information about processes"),
    };
    let nearest = request.around.last().map(|record| record.id);
    let ends_with = match (nearest, owner) {
        (None, Ok(owner)) => owner,
        (None, Err(why)) => format!("nobody  ({why})"),
        (Some(outer), Ok(owner)) => format!("command {outer}, around it, or {owner}"),
        (Some(outer), Err(_)) => format!("command {outer}, around it"),
    };
    let run_limit = show_limit(request.run_limit.value);
    let limit_from = request.run_limit.source();
    Ok(format!(
        "run limit   {run_limit}  ({limit_from})\n\
         answers     {answers}  ({source})\n\
         ends with   {ends_with}"
    ))
}

/// Starts the supervisor and waits for its word.
fn submit(args: &[OsString], owner: Option<Owner>, limit: Duration) -> Result<Word, String> {
    let until = now() + (limit - FOR_THE_WORD).as_millis() as u64;
    let mut command = Command::new(std::env::current_exe().map_err(cannot_start)?);
    command
        .arg(START)
        .arg(until.to_string())
        .arg(serde_json::to_string(&owner).expect("numbers and text"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = system::start_apart(&mut command).map_err(cannot_start)?;
    let words = child.stdout.take().expect("a pipe was asked for");
    let (sender, word) = channel();
    thread::spawn(move || sender.send(Word::hear(BufReader::new(words))));
    Ok(word.recv_timeout(limit).unwrap_or(Word::Silence))
}

/// `ID`, and no other word.
fn number(word: &OsString) -> Result<u64, String> {
    let text = word.to_string_lossy();
    text.parse()
        .map_err(|_| wrong_usage(&format!("a job has a number, not '{text}'")))
}

/// Why there is nothing to say about a number.
fn no_job(pool: &Pool, id: u64) -> Result<String, String> {
    Ok(match pool.command(id)? {
        Some(record) if record.job => {
            format!("job {id} is another user's, and only they can ask for it or cancel it")
        }
        Some(record) => format!(
            "{id} is no job: it was started without `run`, and process {} runs it; to stop it, end \
             that process",
            record.pid
        ),
        None => format!("job {id} unknown · see machine-lock status --recent"),
    })
}

pub fn wait(args: &[OsString]) -> Result<End, String> {
    let mut answer_in = None;
    let mut json = false;
    let id = split_args(args, Until::TheEnd, |given| {
        match given.name {
            "--json" => json = true,
            "--answer-in" => answer_in = Some(given.limit()?),
            _ => return Ok(false),
        }
        Ok(true)
    })
    .map_err(|error| wrong_usage(&error))
    .and_then(|words| match &words[..] {
        [id] => number(id),
        _ => Err(wrong_usage("wait takes the number of one job")),
    });
    let id = match id {
        Ok(id) => id,
        Err(reason) => return Ok(problem(json, None, 2, "unknown", reason)),
    };
    let begun = Instant::now();
    let opened = open_for_control().and_then(|pool| {
        let (limit, _) = answer_limit(answer_in, &pool)?;
        Ok((pool, limit))
    });
    let (pool, limit) = match opened {
        Err(reason) => return Ok(problem(json, Some(id), 2, "unknown", reason)),
        Ok(opened) => opened,
    };
    let mut watch = Watch::new(id, &pool, limit.map(|limit| begun + limit));
    watch.json = json;
    watch.until_the_answer()
}

/// Looks at a job until there is something to say about it.
struct Watch<'a> {
    id: u64,
    pool: &'a Pool,
    jobs: Jobs,
    json: bool,
    until: Option<Instant>,
    over: Receiver<()>,
    /// Whether the job was asked to stop. Then its end is near, and that is the answer.
    is_asked: bool,
    /// Whether it was said that this is not possible.
    has_complained: bool,
    /// Next live warning check, or none if disabled or a warning was already printed.
    next_warning_check: Option<Instant>,
}

impl<'a> Watch<'a> {
    fn new(id: u64, pool: &'a Pool, until: Option<Instant>) -> Self {
        let jobs = Jobs::of_pool(pool);
        let until = until.map(|until| {
            let left = until.saturating_duration_since(Instant::now());
            until - (left / 10).min(FOR_THE_ANSWER)
        });
        Watch {
            id,
            pool,
            over: jobs.when_over(id),
            jobs,
            json: false,
            until,
            is_asked: false,
            has_complained: false,
            next_warning_check: pool.settings.warn_after.map(|_| Instant::now()),
        }
    }

    fn ask_to_cancel(&mut self, reason: &str) -> Result<(), String> {
        let id = self.id;
        self.jobs
            .ask_to_cancel(id, reason)
            .map_err(|error| format!("cannot cancel job {id}, which goes on: {error}"))?;
        self.is_asked = true;
        let limit = self.pool.settings.stop_after + SETTLING;
        self.until = Some(Instant::now() + limit);
        Ok(())
    }

    /// Returns the job as soon as `is_news` likes it, or as it is when the time is up. The end of a job
    /// is heard at once; the looks are for its start and for Ctrl-C.
    fn look_until(&mut self, is_news: impl Fn(&Record) -> bool) -> Option<Record> {
        let begun = Instant::now();
        loop {
            let record = self.jobs.look(self.id)?;
            if !self.is_asked
                && system::interrupted()
                && !record.is_over()
                && let Err(problem) = self.ask_to_cancel(BY_INTERRUPT)
                // The next look tries again.
                && !std::mem::replace(&mut self.has_complained, true)
            {
                say(&problem);
            }
            let left = self
                .until
                .map(|until| until.saturating_duration_since(Instant::now()));
            let is_late = left.is_some_and(|left| left.is_zero());
            if record.is_over() || is_late || (is_news(&record) && !self.is_asked) {
                return Some(record);
            }
            self.warn_if_blocking(&record, left);
            let pause = look_after(begun.elapsed());
            let pause = self.until.map_or(pause, |until| {
                until.saturating_duration_since(Instant::now()).min(pause)
            });
            if let Err(RecvTimeoutError::Disconnected) = self.over.recv_timeout(pause) {
                thread::sleep(pause);
            }
        }
    }

    fn warn_if_blocking(&mut self, record: &Record, left: Option<Duration>) {
        let Some(next) = self.next_warning_check else {
            return;
        };
        let instant = Instant::now();
        if self.is_asked
            || record.state() != State::Running
            || record.running_mean.is_none()
            || instant < next
            // A snapshot can briefly wait for the ledger lock.
            || left.is_some_and(|left| left <= 2 * crate::ledger::SHORT_PATIENCE)
        {
            return;
        }
        let Some(warn_after) = self.pool.settings.warn_after else {
            return;
        };
        self.next_warning_check = Some(instant + Duration::from_secs(10));
        if let Some(message) = report::blocked_waiter_warning(self.pool, record, warn_after) {
            say(&format!("warning: {message}"));
            self.next_warning_check = None;
        }
    }

    /// Says at once which job it is and `why` it waits, and then when it starts. `is_refused` when the
    /// system did not tell whose job it is.
    fn announce_and_answer(mut self, why: Option<String>, is_refused: bool) -> Result<End, String> {
        let id = self.id;
        if self.until.is_none_or(|until| until > Instant::now()) {
            let begins = answer::begins(id, why.as_deref());
            let starts = why.as_ref().map_or("", |_| " · starts by itself");
            self.mention(&format!(
                "{begins}{starts} · if this call is cut off: machine-lock wait {id}"
            ));
        }
        if is_refused {
            self.mention(&format!(
                "The job will not end with this session: the system refused information about its \
                 processes. To stop the job: machine-lock cancel {id}"
            ));
        }
        if let Some(same) = self.same_command() {
            self.mention(&format!(
                "{same} · this is a separate run; to stop it: machine-lock cancel {id}"
            ));
        }
        if why.is_some() {
            let next = self.look_until(|record| record.state() == State::Running);
            if next.is_some_and(|next| next.request.granted_at.is_some()) {
                self.mention(&answer::begins(id, None));
            }
        }
        self.until_the_answer()
    }

    fn until_the_answer(mut self) -> Result<End, String> {
        let last = self.look_until(|_| false);
        let last = last.map(|record| match self.is_asked {
            true => self.without_what_is_left(record),
            false => record,
        });
        let does_not_react = last.as_ref().filter(|record| !record.is_over());
        let does_not_react = does_not_react.filter(|_| self.is_asked).map(no_reaction);
        let end = self.answer(last)?;
        does_not_react.map_or(Ok(end), Err)
    }

    /// Something that is not the answer. With `--json` there is only the answer on stdout.
    fn mention(&self, text: &str) {
        // Whoever reads may be gone, and the job goes on.
        let _ = match self.json {
            true => writeln!(io::stderr(), "{text}"),
            false => writeln!(io::stdout(), "{text}"),
        };
    }

    fn answer(&self, record: Option<Record>) -> Result<End, String> {
        let Some(record) = record else {
            let text = match no_job(self.pool, self.id) {
                Ok(text) => text,
                Err(reason) => return Ok(problem(self.json, Some(self.id), 2, "unknown", reason)),
            };
            print(&match self.json {
                true => serde_json::json!({ "id": self.id, "state": "unknown", "reason": text })
                    .to_string(),
                false => text,
            });
            return Ok(End::Exit(UNKNOWN));
        };
        let advice = tune::advice(self.pool, &self.jobs, &record);
        let text = if self.json {
            let fields = answer::fields(&record, self.jobs.kept_log(self.id), now());
            let fields = answer::WithAdvice { fields, advice };
            serde_json::to_string(&fields).expect("numbers and text")
        } else {
            let log = self.jobs.open_log(self.id).ok();
            let note = self.note(&record);
            let lines = self.pool.settings.lines;
            answer::answer(&record, log, lines, note.as_deref(), advice, now())
        };
        print(&text);
        Ok(End::Exit(answer::status(&record)))
    }

    /// What else is known of a job that is not over.
    fn note(&self, record: &Record) -> Option<String> {
        match record.state() {
            State::Waiting => why_it_waits(self.id),
            State::Running => answer::earlier_runs(self.earlier_runs(record)),
            _ => None,
        }
    }

    /// The newest earlier jobs that do the same and are not over, and what they do.
    fn same_command(&self) -> Option<String> {
        let own = self.jobs.look(self.id)?;
        let snapshot = self.pool.snapshot().ok()?;
        let waiting = snapshot.waiting.iter().map(|(record, _)| record);
        let earlier =
            snapshot.running.iter().chain(waiting).filter(|other| {
                other.job && other.id < self.id && other.folder == own.request.folder
            });
        // The pool has only the beginning of a very long command.
        let mut same: Vec<Record> = earlier
            .filter_map(|other| self.jobs.look(other.id))
            .filter(|other| !other.is_over() && is_alike(other, &own))
            .collect();
        same.sort_unstable_by_key(|other| Reverse(other.id()));
        same.truncate(3);
        let runs = same.iter().any(|other| other.state() == State::Running);
        let ids: Vec<_> = same.iter().map(|other| other.id().to_string()).collect();
        let does = match (&ids[..], runs) {
            ([], _) => return None,
            ([_], true) => "runs",
            ([_], false) => "waits to run",
            (_, true) => "run",
            (_, false) => "wait to run",
        };
        let jobs = if ids.len() == 1 { "job" } else { "jobs" };
        Some(format!(
            "{jobs} {} {does} the same command here",
            ids.join(", ")
        ))
    }

    /// How long the earlier runs took that passed.
    fn earlier_runs(&self, record: &Record) -> Vec<u64> {
        let begun = Instant::now();
        let numbers = self.jobs.numbers().into_iter().rev();
        numbers
            .filter(|number| *number < self.id)
            .take(EARLIER)
            .take_while(|_| begun.elapsed() < EARLIER_LIMIT)
            .filter_map(|number| self.jobs.look(number))
            .filter(|other| other.state() == State::Passed && is_alike(other, record))
            .filter_map(|other| other.ran_ms)
            .collect()
    }
}

/// Whether two jobs run the same words in the same folder.
fn is_alike(a: &Record, b: &Record) -> bool {
    let (a, b) = (&a.request, &b.request);
    a.words == b.words && a.folder == b.folder
}

/// As it is now: the settings may have changed since this process began.
fn why_it_waits(id: u64) -> Option<String> {
    let pool = Pool::open_with_any_settings().ok()?;
    let snapshot = pool.snapshot().ok()?;
    let mut waiting = snapshot.waiting.iter();
    let why = waiting.find(|(record, _)| record.id == id);
    snapshot
        .problem
        .or(why.map(|(_, waiting)| report::why(waiting, &Jobs::of_pool(&pool))))
}

pub fn log(args: &[OsString]) -> Result<End, String> {
    let mut count = None;
    let words = split_args(args, Until::TheEnd, |given| {
        if given.name != "--tail" {
            return Ok(false);
        }
        let text = given.value("a number of lines")?;
        let number = text.parse::<usize>();
        count = Some(number.map_err(|_| format!("--tail: '{text}' is no number of lines"))?);
        Ok(true)
    })
    .map_err(|error| wrong_usage(&error))?;
    let [id] = &words[..] else {
        return Err(wrong_usage("log takes the number of one job"));
    };
    let id = number(id)?;
    let pool = open_for_control()?;
    let jobs = Jobs::of_pool(&pool);
    if jobs.look(id).is_none() {
        // Not on stdout, where the log would be.
        return Ok(End::Failed(UNKNOWN, no_job(&pool, id)?));
    }
    let path = jobs.log(id);
    let cannot = |error| format!("cannot read {}: {error}", path.display());
    let mut log = match jobs.open_log(id) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "the log of job {id} was removed to make room (answer.keep_mb)"
            ));
        }
        result => result.map_err(cannot)?,
    };
    let mut out = io::stdout().lock();
    let result = match count {
        Some(count) => excerpt::write_last(log, count, &mut out),
        None => io::copy(&mut log, &mut out).map(|_| ()),
    };
    match result {
        // A reader such as `head` has seen enough.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(cannot(error)),
        _ => Ok(End::Exit(0)),
    }
}

/// Why this caller should not stop a job without `--force`: another session that is still there waits for
/// its result. `own` is the caller's session.
fn whose_job(record: &Record, own: Option<&Owner>, jobs: &Jobs) -> Option<String> {
    // What was started inside of a job belongs to who started that one too.
    let around = record.request.around.iter().filter_map(|id| jobs.look(*id));
    let all = around.map(|job| job.request.owner);
    let all = all.chain([record.request.owner.clone()]).flatten();
    let owners: Vec<_> = all.filter(|owner| !owner.is_gone()).collect();
    let is_own = |owner: &Owner| own.is_some_and(|own| owner::is_one_session(own, owner));
    let owner = owners.first().filter(|_| !owners.iter().any(is_own))?;
    let (id, folder) = (record.id(), &record.request.folder);
    Some(format!(
        "job {id} goes on: it belongs to another session, {} in {folder}, which waits for its result; \
         if it has to end all the same: machine-lock cancel --force {id}",
        owner.describe()
    ))
}

/// Stops jobs and says how each of them ended. The status is 0 when nothing of them runs any more, and
/// nothing that was started inside of them.
pub fn cancel(args: &[OsString]) -> Result<End, String> {
    let mut force = false;
    let words = split_args(args, Until::TheEnd, |given| {
        force |= given.name == "--force";
        Ok(given.name == "--force")
    })
    .map_err(|error| wrong_usage(&error))?;
    if words.is_empty() {
        return Err(wrong_usage("cancel needs the number of a job"));
    }
    let ids: Vec<u64> = words.iter().map(number).collect::<Result<_, _>>()?;
    let pool = open_for_control()?;
    // If nobody can be found, all jobs are those of others.
    let own = find_owner(&Options::default(), &pool.settings);
    let own = own.ok().and_then(Result::ok).flatten();
    // All are asked first, so that they end side by side.
    let ask = |id| {
        let mut watch = Watch::new(id, &pool, None);
        let record = watch.jobs.look(id);
        let is_live = record.as_ref().is_some_and(|record| !record.is_over());
        // The command of a supervisor that was killed runs on, with its place or without.
        let runs_on = |record: &Record| {
            let group = record.process.and_then(system::Group::left_by_a_supervisor);
            !pool.has_ended(id) || record.state() == State::Interrupted && group.is_some()
        };
        let of_others = record.filter(|record| !force && (is_live || runs_on(record)));
        let of_others = of_others.and_then(|job| whose_job(&job, own.as_ref(), &watch.jobs));
        let asked = match of_others {
            Some(problem) => Err(problem),
            None if is_live => watch.ask_to_cancel(BY_CANCEL),
            None => Ok(()),
        };
        asked.map(|()| watch)
    };
    let (mut is_unknown, mut is_left) = (false, false);
    for watch in ids.into_iter().map(ask).collect::<Vec<_>>() {
        match watch.and_then(Watch::see_it_end) {
            Ok(is_known) => is_unknown |= !is_known,
            Err(problem) => {
                say(&problem);
                is_left = true;
            }
        }
    }
    // What still runs is worse than a wrong number.
    Ok(End::Exit(match (is_left, is_unknown) {
        (true, _) => 2,
        (false, true) => UNKNOWN,
        (false, false) => 0,
    }))
}

impl Watch<'_> {
    /// Waits for the end of a job that was asked to stop and says how it ended. False if there is no
    /// such job, and an error if something of it may still run.
    fn see_it_end(mut self) -> Result<bool, String> {
        let Some(record) = self.look_until(|_| false) else {
            print(&no_job(self.pool, self.id)?);
            return Ok(false);
        };
        if !record.is_over() {
            return Err(no_reaction(&record));
        }
        let record = self.without_what_is_left(record);
        print(&answer::headline(&record, None, now()));
        match record.is_left {
            true => Err(how_to_find_what_is_left(self.id, self.pool)),
            false => Ok(true),
        }
    }

    /// Ends what is left of a job that is over: a supervisor that was killed left its command running,
    /// and even a killed process can stay. The record then says whether something is still there.
    fn without_what_is_left(&self, mut record: Record) -> Record {
        // One that was asked just now has done it all itself.
        let is_new = record.is_left && self.is_asked;
        if record.state() == State::Interrupted || (record.is_left && !is_new) {
            let group = record.process.and_then(system::Group::left_by_a_supervisor);
            let stop_after = self.pool.settings.stop_after;
            let has_stopped = group.is_none_or(|group| supervisor::stop(&group, stop_after));
            // Others than those of the group can have the place too.
            let is_free = || self.pool.has_ended(self.id);
            record.is_left =
                !(has_stopped && supervisor::comes_true_within(FOR_THE_PLACE, is_free));
        }
        record.is_left = record.is_left || !self.sees_the_end_of_all_inside();
        record
    }

    /// Waits for what was started inside of this job, which ends when the job has ended. False if
    /// something is still there.
    fn sees_the_end_of_all_inside(&self) -> bool {
        let inside = || self.pool.inside(self.id);
        // Nobody ends a command whose machine-lock was killed, so that is not waited for.
        let is_alive = |pid: u32| crate::system::is_alive(pid as i32);
        let may_end = || inside().is_ok_and(|left| left.iter().any(|record| is_alive(record.pid)));
        let limit = self.pool.settings.stop_after + SETTLING;
        supervisor::comes_true_within(limit, || !may_end());
        let is_over = || inside().is_ok_and(|left| left.is_empty());
        supervisor::comes_true_within(FOR_THE_PLACE, is_over)
    }
}

fn no_reaction(record: &Record) -> String {
    let (id, supervisor) = (record.id(), record.request.pid);
    format!(
        "job {id} does not end: its supervisor, process {supervisor}, does not react; end that process \
         and cancel the job again"
    )
}

fn how_to_find_what_is_left(id: u64, pool: &Pool) -> String {
    if cfg!(unix) && !pool.has_ended(id) {
        return format!(
            "job {id} still has its place, and only you can tell whether its processes may be killed; \
             to see them: lsof '{}'",
            pool.lease_file(id).display()
        );
    }
    let inside = match pool.inside(id) {
        Ok(inside) => inside,
        Err(problem) => {
            return format!("nobody can tell what still runs inside job {id}: {problem}");
        }
    };
    if inside.is_empty() {
        return format!("some processes of job {id} did not end when they were killed");
    }
    let name_it = |record: &crate::record::Record| match record.job {
        true => format!("job {0} (machine-lock cancel {0})", record.id),
        false => format!("command {} (process {})", record.id, record.pid),
    };
    let names: Vec<_> = inside.iter().map(name_it).collect();
    let names = names.join(", ");
    format!("what was started inside job {id} still runs: {names}")
}

pub fn insights(args: &[OsString]) -> Result<End, String> {
    let [json] = flags("insights", args, ["--json"])?;
    let pool = open_for_control()?;
    Ok(print(&insights::report(&pool, json)))
}

/// What each command asked for and used.
pub fn usage(args: &[OsString]) -> Result<End, String> {
    let [json] = flags("usage", args, ["--json"])?;
    let pool = open_for_control()?;
    let rows = tune::rows(&pool, &Jobs::of_pool(&pool));
    Ok(print(&match json {
        true => json!(rows).to_string(),
        false => tune::text(&rows),
    }))
}

/// The jobs that ended last, newest first, and behind those of everybody more of the repository of `folder`,
/// which others would have pushed out. A command that has lost its supervisor and still runs is in the
/// snapshot.
pub fn recent(jobs: &Jobs, snapshot: &Snapshot, folder: &Path) -> Vec<Record> {
    let running = snapshot.running.iter().map(|record| record.id);
    let live: Vec<u64> = running
        .chain(snapshot.waiting.iter().map(|(record, _)| record.id))
        .collect();
    let numbers = jobs.by_last_word().into_iter().map(|(_, id)| id);
    let mut ended = numbers
        .filter(|id| !live.contains(id))
        .filter_map(|id| jobs.look(id))
        .filter(Record::is_over);
    let mut recent: Vec<_> = ended.by_ref().take(RECENT).collect();
    let repository = |folder: &Path| {
        let project = Project::of(folder);
        project.common_name(&project.root)
    };
    let own = repository(folder);
    let mut known = BTreeMap::new();
    let mut is_own = |record: &Record| {
        let project = &record.request.project;
        let of = || {
            let root = Path::new(project);
            // A worktree that is gone cannot say any more to which repository it belonged.
            let origin = record.origin.as_ref().filter(|_| !root.exists());
            repository(root) == own
                || origin.is_some_and(|origin| Path::new(&origin.scope).starts_with(&own))
        };
        *known.entry(project.clone()).or_insert_with(of)
    };
    recent.extend(ended.filter(|record| is_own(record)).take(RECENT));
    recent
}
