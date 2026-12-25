//! Jobs: commands that run on their own, with their output in a log and one short answer at the end.
//!
//! `run` starts a supervisor, which does everything (see `supervisor`), and from then on only
//! watches the job's record, as `wait` does. So killing either of them changes nothing for the job.

pub mod answer;
mod excerpt;
mod keep;
pub mod record;
mod supervisor;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

use crate::duration::{parse_limit, show};
use crate::ledger::now;
use crate::options::{self, Given, Until, split_args};
use crate::owner::{self, Owner};
use crate::pool::{Pool, Snapshot, look_after};
use crate::{End, command_of, print, report, requester, variable, wrong_usage};
use record::{Jobs, Record, State};
pub use supervisor::supervise;
use supervisor::{BY_CANCEL, BY_INTERRUPT, Word};

/// The word that makes this program the supervisor of a job.
pub const SUPERVISE: &str = "__supervise";
/// The exit status for a job that is not known, or not any more.
const UNKNOWN: i32 = 3;
/// How many earlier jobs are looked at for the times of earlier runs and for the same command.
const EARLIER: usize = 500;
/// How many jobs `status --recent` shows.
const RECENT: usize = 20;
/// A supervisor needs a moment to start. One that needs longer than this never will.
const START_LIMIT: Duration = Duration::from_secs(60);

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
    // the early answer for a failure.
    if variable("MACHINE_LOCK_HELD").is_some() {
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
fn find_owner(options: &Options) -> Result<io::Result<Option<Owner>>, String> {
    if options.outlive_session {
        return Ok(Ok(None));
    }
    let Some(pid) = requester()? else {
        return Ok(owner::find());
    };
    match Owner::with_pid(pid as u32) {
        Ok(None) => Err(format!(
            "MACHINE_LOCK_REQUESTER names process {pid}, which is gone"
        )),
        found => Ok(found),
    }
}

pub fn run(args: &[OsString]) -> Result<End, String> {
    let begun = Instant::now();
    let (options, _) = parse(args)?;
    let pool = Pool::open()?;
    let (limit, _) = answer_limit(options.answer_in, &pool)?;
    let owner = find_owner(&options)?;
    system::catch_interrupt();
    let is_refused = owner.is_err();
    let (id, why) = match submit(args, owner.ok().flatten())? {
        Word::Accepted(id, why) => (id, why),
        Word::NoRoom(why) => return Ok(End::Failed(4, format!("no room now · {why}"))),
        Word::Refused(text) => return Err(text),
    };
    let mut watch = Watch::new(id, &pool, limit.map(|limit| begun + limit));
    watch.json = options.json;
    watch.announce_and_answer(why, is_refused)
}

/// What `explain` adds for a command that `run` would start.
pub fn explain(options: &Options, pool: &Pool) -> Result<String, String> {
    let (limit, source) = answer_limit(options.answer_in, pool)?;
    let answers = match limit {
        Some(limit) => format!("after {} at the latest", show(limit)),
        None => "when the job has ended".to_owned(),
    };
    let ends_with = match find_owner(options)? {
        _ if options.outlive_session => "nobody  (--outlive-session)".to_owned(),
        Ok(Some(owner)) => owner.describe(),
        Ok(None) => "nobody  (no agent or terminal is behind this call)".to_owned(),
        Err(_) => "nobody  (the system refuses information about processes)".to_owned(),
    };
    Ok(format!(
        "answers     {answers}  ({source})\n\
         ends with   {ends_with}"
    ))
}

/// Starts the supervisor and waits for its word.
fn submit(args: &[OsString], owner: Option<Owner>) -> Result<Word, String> {
    let cannot = |error| format!("cannot start the job's supervisor: {error}");
    let mut command = Command::new(std::env::current_exe().map_err(cannot)?);
    command
        .arg(SUPERVISE)
        .arg(serde_json::to_string(&owner).expect("numbers and text"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = system::start_apart(&mut command).map_err(cannot)?;
    let words = child.stdout.take().expect("a pipe was asked for");
    let (sender, word) = channel();
    thread::spawn(move || sender.send(Word::hear(BufReader::new(words))));
    // Without its word there is no job: the supervisor cannot give it once this process is gone.
    word.recv_timeout(START_LIMIT).map_err(|_| {
        let limit = show(START_LIMIT);
        format!("the job's supervisor did not answer within {limit}; no job was started")
    })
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
    let words = split_args(args, Until::TheEnd, |given| {
        match given.name {
            "--json" => json = true,
            "--answer-in" => answer_in = Some(given.limit()?),
            _ => return Ok(false),
        }
        Ok(true)
    })
    .map_err(|error| wrong_usage(&error))?;
    let [id] = &words[..] else {
        return Err(wrong_usage("wait takes the number of one job"));
    };
    let id = number(id)?;
    let pool = Pool::open()?;
    let (limit, _) = answer_limit(answer_in, &pool)?;
    let mut watch = Watch::new(id, &pool, limit.map(|limit| Instant::now() + limit));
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
}

impl<'a> Watch<'a> {
    fn new(id: u64, pool: &'a Pool, until: Option<Instant>) -> Self {
        let jobs = Jobs::of_pool(pool);
        Watch {
            id,
            pool,
            over: jobs.when_over(id),
            jobs,
            json: false,
            until,
        }
    }

    /// Returns the job as soon as `is_news` likes it, or as it is when the time is up. The end of a job
    /// is heard at once; the looks are for its start and for Ctrl-C.
    fn look_until(&self, is_news: impl Fn(&Record) -> bool) -> Option<Record> {
        let begun = Instant::now();
        let mut asked = false;
        loop {
            let record = self.jobs.look(self.id)?;
            if !asked && system::interrupted() && !record.is_over() {
                // From now on the end is near, and it is the answer.
                asked = self.jobs.ask_to_cancel(self.id, BY_INTERRUPT).is_ok();
            }
            let left = self
                .until
                .map(|until| until.saturating_duration_since(Instant::now()));
            let is_late = left.is_some_and(|left| left.is_zero()) && !asked;
            if record.is_over() || is_late || (is_news(&record) && !asked) {
                return Some(record);
            }
            let pause = look_after(begun.elapsed());
            let pause = left.filter(|_| !asked).unwrap_or(pause).min(pause);
            if let Err(RecvTimeoutError::Disconnected) = self.over.recv_timeout(pause) {
                thread::sleep(pause);
            }
        }
    }

    /// Says at once which job it is and `why` it waits, and then when it starts. `is_refused` when the
    /// system did not tell whose job it is.
    fn announce_and_answer(self, why: Option<String>, is_refused: bool) -> Result<End, String> {
        let id = self.id;
        if self.until.is_none_or(|until| until > Instant::now()) {
            let begins = answer::begins(id, why.as_deref());
            self.mention(&format!(
                "{begins} · if this call is cut off: machine-lock wait {id}"
            ));
        }
        if is_refused {
            self.mention(&format!(
                "The job will not end with this session: the system refused information about its \
                 processes. To stop the job: machine-lock cancel {id}"
            ));
        }
        let same = self.same_command();
        if !same.is_empty() {
            self.mention(&format!("The same command in this folder: {same}"));
        }
        if why.is_some() {
            let next = self.look_until(|record| record.state() == State::Running);
            if next.is_some_and(|next| next.request.granted_at.is_some()) {
                self.mention(&answer::begins(id, None));
            }
        }
        self.until_the_answer()
    }

    fn until_the_answer(self) -> Result<End, String> {
        let last = self.look_until(|_| false);
        self.answer(last)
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
            let text = no_job(self.pool, self.id)?;
            print(&match self.json {
                true => serde_json::json!({ "id": self.id, "state": "unknown", "reason": text })
                    .to_string(),
                false => text,
            });
            return Ok(End::Exit(UNKNOWN));
        };
        let text = if self.json {
            let fields = answer::fields(&record, self.jobs.kept_log(self.id), now());
            serde_json::to_string(&fields).expect("numbers and text")
        } else {
            let log = File::open(self.jobs.log(self.id)).ok();
            let note = self.note(&record);
            let lines = self.pool.settings.lines;
            answer::answer(&record, log, lines, note.as_deref(), now())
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

    /// Other jobs with the same words in the same folder, newest first.
    fn alike(&self, record: &Record) -> impl Iterator<Item = Record> {
        let (id, words) = (self.id, record.request.words.clone());
        let folder = record.request.folder.clone();
        let numbers = self.jobs.numbers().into_iter();
        numbers
            .filter(move |number| *number < id)
            .take(EARLIER)
            .filter_map(|number| self.jobs.look(number))
            .filter(move |other| other.request.words == words && other.request.folder == folder)
    }

    /// The newest jobs that do the same and are not over, in words.
    fn same_command(&self) -> String {
        let Some(record) = self.jobs.look(self.id) else {
            return String::new();
        };
        let live = self.alike(&record).filter(|other| !other.is_over());
        let name = |other: Record| {
            let why = (other.state() == State::Waiting).then_some("");
            answer::begins(other.id(), why)
        };
        live.take(3).map(name).collect::<Vec<_>>().join(", ")
    }

    /// How long the earlier runs took that passed.
    fn earlier_runs(&self, record: &Record) -> Vec<u64> {
        let passed = self
            .alike(record)
            .filter(|other| other.state() == State::Passed);
        passed.filter_map(|other| other.ran_ms).collect()
    }
}

/// As it is now: the settings may have changed since this process began.
fn why_it_waits(id: u64) -> Option<String> {
    let snapshot = Pool::open().ok()?.snapshot().ok()?;
    let mut waiting = snapshot.waiting.iter();
    let why = waiting.find(|(record, _)| record.id == id);
    snapshot
        .problem
        .or(why.map(|(_, waiting)| report::why(waiting)))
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
    let pool = Pool::open()?;
    let jobs = Jobs::of_pool(&pool);
    if jobs.look(id).is_none() {
        // Not on stdout, where the log would be.
        return Ok(End::Failed(UNKNOWN, no_job(&pool, id)?));
    }
    let path = jobs.log(id);
    let cannot = |error| format!("cannot read {}: {error}", path.display());
    let mut log = match File::open(&path) {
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

/// Stops jobs and says how each of them ended. The status is 0 when none of them runs any more.
pub fn cancel(args: &[OsString]) -> Result<End, String> {
    if args.is_empty() {
        return Err(wrong_usage("cancel needs the number of a job"));
    }
    let ids: Vec<u64> = args.iter().map(number).collect::<Result<_, _>>()?;
    let pool = Pool::open()?;
    let jobs = Jobs::of_pool(&pool);
    let mut status = 0;
    // All are asked first, so that they end side by side.
    let mut asked = Vec::new();
    for id in ids {
        match jobs.look(id) {
            None => {
                status = UNKNOWN;
                print(&no_job(&pool, id)?);
            }
            Some(record) if record.is_over() => {
                stop_what_is_left(&record, &pool);
                print(&answer::headline(&record, None, now()));
            }
            Some(_) => {
                jobs.ask_to_cancel(id, BY_CANCEL)
                    .map_err(|error| format!("cannot cancel job {id}: {error}"))?;
                asked.push(id);
            }
        }
    }
    for id in asked {
        let limit = pool.settings.stop_after + Duration::from_secs(10);
        let watch = Watch::new(id, &pool, Some(Instant::now() + limit));
        if let Some(record) = watch.look_until(|_| false) {
            if !record.is_over() {
                let supervisor = record.request.pid;
                return Err(format!(
                    "job {id} did not end; its supervisor, process {supervisor}, does not react"
                ));
            }
            watch.answer(Some(record))?;
        }
    }
    Ok(End::Exit(status))
}

/// A supervisor that was killed left its command running, which still has its place.
fn stop_what_is_left(record: &Record, pool: &Pool) {
    if record.state() == State::Interrupted
        && let Some(group) = record.process.and_then(system::Group::left_by_a_supervisor)
    {
        supervisor::stop(&group, pool.settings.stop_after);
    }
}

/// The jobs that ended last, newest first. A command that has lost its supervisor and still runs is
/// in the snapshot.
pub fn recent(jobs: &Jobs, snapshot: &Snapshot) -> Vec<Record> {
    let running = snapshot.running.iter().map(|record| record.id);
    let live: Vec<u64> = running
        .chain(snapshot.waiting.iter().map(|(record, _)| record.id))
        .collect();
    let numbers = jobs.numbers().into_iter();
    numbers
        .filter(|id| !live.contains(id))
        .filter_map(|id| jobs.look(id))
        .filter(Record::is_over)
        .take(RECENT)
        .collect()
}
