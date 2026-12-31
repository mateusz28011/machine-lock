//! `machine-lock`: put it in front of a heavy command, and as many of them run at once on the
//! machine as its owner allows, whichever project, terminal or agent started them.

mod conditions;
mod duration;
mod files;
mod guidance;
mod hook;
mod job;
mod ledger;
mod limited;
mod options;
mod owner;
mod parallel;
mod path_lock;
mod pool;
mod pressure;
mod project;
mod record;
mod report;
mod request;
mod rules;
#[cfg(unix)]
mod run_unix;
#[cfg(windows)]
mod run_windows;
mod schedule;
mod settings;
mod setup;
mod shell;

use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::process::{Command, exit};
use std::time::Instant;

#[cfg(unix)]
use run_unix as system;
#[cfg(windows)]
use run_windows as system;

use conditions::Conditions;
use job::record::Jobs;
use options::{Given, Options, Until, split_args};
use pool::{Held, Outcome, Pool, PriorityError};
use request::Request;
use system::Supervisor;

const USAGE: &str = "\
usage: machine-lock [run] [options] [--] <command> [args...]
Everything else is in `machine-lock --help`.";

const HELP: &str = "\
machine-lock queues builds, tests and benchmarks from all projects on this machine.
  machine-lock run [options] <command>   run it as a job, and print a short result when it has ended
  machine-lock wait ID                   the result of a job, if the call of `run` was cut off
  machine-lock log ID [--tail N]         everything that a job printed, or its last lines
  machine-lock cancel [--force] ID...    stop jobs; those of other sessions only with --force
  machine-lock status [--recent]         what runs, what waits and why, and which jobs have ended
  machine-lock insights [--json]         budgets, serial work even without CPU peaks, exclusive use and RAM history
  machine-lock usage                     what each command asked for and used, and what to correct
  machine-lock [options] <command>       run it here, for programs that need a terminal or input
  machine-lock explain [run] [options] <command>    what it would ask for and wait for; runs nothing
  machine-lock priority ID N             let a waiting command go earlier or later
  machine-lock settings                  every setting; to change one: machine-lock help settings
  machine-lock setup, machine-lock update    teach it to your agents, and get the newest version
  machine-lock hook                      guide subagents and check shell commands

`run` answers when the job has ended: start it in the background if you can, and leave it running. Its
first line has the ID. If the call is cut off or ends with status 75, the job goes on: `machine-lock
wait ID`. If the ID is lost: `machine-lock status --recent`. A job ends with the session that started it.

Options, with or without `run`:
  --use NAME[=N],...    what it needs, such as cores=4,memory=8. Who names cores takes no slot
  --lock-path PATH      reserve this exact path in the pool while running. Repeat for more paths
  --all NAME            all there is of one resource
  --use none            no room at all, for a script whose parts ask with machine-lock themselves
  --exclusive           block other heavy work for timing or isolation. Check fixed worker counts.
  --reason TEXT         why isolation is needed for an exclusive reservation (queue.reason_after)
  --priority N          go before waiting commands with a lower number; 0 if not given
  --timeout DURATION    give up after 90s, 5m or 1h in the queue
  --try                 do not wait in the queue: status 4 if there is no room now
  --label TEXT          a name to show in `status`
Options of `run`:
  --run-limit DURATION  end the job after this time; it counts as failed
  --answer-in DURATION  answer after this time at the latest; the job goes on. Also for `wait`
  --outlive-session     let the job go on when the session ends that started it
  --json                one object even on usage errors in run or wait. Also for status, usage, insights, settings

Do not set job counts: builds find theirs in MACHINE_LOCK_JOBS and in the variables of common tools.
Variables may stand before the command: `machine-lock run CI=true yarn test`. `--` ends the options.

Exit status of `run` and `wait`: 0 passed, 1 failed, 2 wrong usage or an error of machine-lock, 3 no
such job, 4 no room now (--try), 75 still waiting or running, 124 gave up waiting, 125 nobody knows,
130 cancelled. Without `run`: that of the command, or 2, 4, 124, 126 it cannot be run, 127 not
found, 129 the process that asked is gone.
Environment: MACHINE_LOCK_DIR directory of the pool, MACHINE_LOCK=off run without a place,
MACHINE_LOCK_ANSWER_IN as --answer-in, MACHINE_LOCK_REQUESTER process that the command belongs to.";

const HELP_SETTINGS: &str = "\
Settings hold for everybody in the pool. `machine-lock settings` lists them with their values, and
`machine-lock set NAME VALUE` changes one at once: for those that wait too, if it is about how much there
is or who goes first. What a command asks for is settled when it joins the queue.
Edits that would make settings.toml larger than 1 MiB leave it unchanged.
`machine-lock unset NAME` takes one out of the file, so that its default counts again.

  resources.NAME       how much there is: of slots, cores, memory (in GB), gpu, or any other name.
                       The first three can be auto. `machine-lock set slots 0` pauses the queue
  pressure.min_free_memory  pause new load below this much available RAM (4GB, 512MiB or bytes, 0 off)
  adaptive.enabled      learn across Git worktrees for matching commands and directories (false)
  adaptive.min_samples  how many reliable measurements are needed (5)
  adaptive.headroom     multiply measured peaks by this factor before rounding up (1.25)
  queue.short_below    prefer known short jobs below this duration within the pass limit (30s, none off)
  queue.warn_after     warn in status and live on stderr in run/wait after this wait (5m, none off)
  queue.reason_after   require --reason for exclusive work unbounded or limited to this long or more (none off)
  queue.order          arrival, or fair: first the project with the fewest commands running
  queue.backfill       true: a command that fits may pass an earlier one that does not fit yet
  queue.max_passed     after being passed so often a command is passed no more; none: no limit
  defaults.use         what a command asks for if nobody says more, such as slots=1 or exclusive
  defaults.timeout     how long a command waits in the queue before it gives up
  defaults.answer_in   how long `run` and `wait` take at most before they answer
  defaults.run_limit   how long a job may run before it is ended and counts as failed
  jobs.overcommit      how many build jobs a core gets when all slots are taken
  jobs.memory          the GB that one build job is thought to need; with a higher number fewer start
  jobs.variables       the variables that tell a command how many build jobs to start
  jobs.stop_after      how long a cancelled job has to end by itself before it is killed
  jobs.keep_awake      true: the machine does not fall asleep while a command runs (not on Linux)
  answer.lines         lines of output in the answer about a job that failed
  answer.keep_days     how long jobs that ended are kept, with their logs
  answer.keep_mb       how much their logs may take together; the oldest go first
  answer.advise_after  how long a job has to run before its answer can say that the command asks for far
                       more or less than it uses; none: it never says so
  rules.wrappers       the programs that only start another one, such as env and time: a rule for what
                       follows counts for them too
  rules.interpreters   the programs that run a script: a rule for the script counts for `bash SCRIPT` too
  commands.WORDS       options for commands that begin with these words:
                       machine-lock set \"commands.cargo bench\" --exclusive

A file .machine-lock.toml in a repository says the same about the commands of that project:

  [commands]
  \"cargo bench\" = \"--exclusive\"
  \"./gradlew\" = \"--use cores=6,memory=8\"

The hook looks for calls in shell commands and ignores mentions in comments and messages.
If a pipeline mixes --use none and heavy commands, queue the whole pipeline in one shell.
A rule that asks for more than there is takes all there is; on the command line that is an error.
The command line goes before the project, and the project before the settings. `machine-lock explain
<command>` says which of them counted.";

/// Prints a message. A closed stderr is no reason to stop, so failures are ignored.
fn say(message: &str) {
    let _ = writeln!(io::stderr(), "machine-lock: {message}");
}

/// How this process ends.
enum End {
    Exit(i32),
    /// As if this signal had ended it.
    Signal(i32),
    /// With this status, after printing why.
    Failed(i32, String),
}

fn cannot_run(command: &Command, error: &io::Error) -> End {
    let status = if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    };
    let program = command.get_program().display();
    End::Failed(status, format!("cannot run {program}: {error}"))
}

/// An environment variable's text. Unset and empty are the same.
fn variable(name: &str) -> Option<String> {
    env::var_os(name)
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
}

fn print(text: &str) -> End {
    // A reader such as `head` may be gone already.
    let _ = writeln!(io::stdout(), "{text}");
    End::Exit(0)
}

fn wrong_usage(message: &str) -> String {
    format!("{message}\n{USAGE}")
}

/// The words of the command after the options, which `take` gets.
fn command_of(
    args: &[OsString],
    take: impl FnMut(&mut Given) -> Result<bool, String>,
) -> Result<Vec<OsString>, String> {
    let mut words =
        split_args(args, Until::FirstWord, take).map_err(|error| wrong_usage(&error))?;
    let options = &args[..args.len() - words.len()];
    // After `--` a program can have a name with `=` in it.
    if options.last().is_none_or(|word| word != "--") {
        while let Some((name, value)) = words
            .first()
            .and_then(|word| shell::assignment(word.to_str()?))
        {
            // It counts as if it stood before `machine-lock`. No other thread is there yet to read it.
            unsafe { env::set_var(name, value) };
            words.remove(0);
        }
    }
    match words.is_empty() {
        true => Err(wrong_usage("no command given")),
        false => Ok(words),
    }
}

/// The options and the words of a command that is wrapped.
fn parse(args: &[OsString]) -> Result<(Options, Vec<OsString>), String> {
    let mut options = Options::default();
    let words = command_of(args, |given| match given.name {
        // Whoever wraps a command sees it run and can stop it.
        options::RUN_LIMIT => Err(format!("{} is only for `machine-lock run`", given.name)),
        _ => options.take(given),
    })?;
    Ok((options, words))
}

/// The words of the command as the rules and the records have them.
fn texts(words: &[OsString]) -> Vec<String> {
    let texts = words.iter().map(|word| word.to_string_lossy());
    texts.map(|word| word.into_owned()).collect()
}

fn resolve(options: &Options, words: &[OsString]) -> Result<(Pool, Request), String> {
    let pool = Pool::open()?;
    let folder = env::current_dir().unwrap_or_default();
    let mut request = pool.resolve(options, &texts(words), &folder)?;
    if !is_off()? && request.around.is_empty() {
        let warnings = guidance::warnings(&request.words, &request.need.value, &pool.settings);
        if !warnings.is_empty() {
            request.note = Some(
                request
                    .note
                    .into_iter()
                    .chain(warnings)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
    }
    Ok((pool, request))
}

/// The pool for somebody who starts nothing. What runs already must stay under control, whatever
/// somebody wrote into the settings.
fn open_for_control() -> Result<Pool, String> {
    let pool = Pool::open_with_any_settings()?;
    if let Some(problem) = &pool.problem {
        say(&format!(
            "{problem}; until that is mended this goes by the built-in settings"
        ));
    }
    Ok(pool)
}

/// The number of jobs for a command that runs without the pool, also if the pool is unusable. None
/// if it asks for nothing: then the number is for what it starts.
fn jobs(options: &Options, words: &[OsString]) -> Option<u64> {
    match resolve(options, words) {
        Ok((_, request)) if request.need.value.is_nothing() => None,
        Ok((pool, request)) => Some(pool.settings.jobs(&request.need.value)),
        Err(_) => {
            let settings = ledger::built_in_settings();
            Some(settings.jobs(&settings.need))
        }
    }
}

/// The process that the command belongs to, if the caller names one.
fn requester() -> Result<Option<i32>, String> {
    let pid = |text: String| match text.parse::<i32>() {
        Ok(pid) if pid > 0 => Ok(pid),
        _ => Err(format!(
            "MACHINE_LOCK_REQUESTER must be a process id, not '{text}'"
        )),
    };
    variable("MACHINE_LOCK_REQUESTER").map(pid).transpose()
}

/// Whether the command is to run without a place.
fn is_off() -> Result<bool, String> {
    match variable("MACHINE_LOCK").as_deref() {
        None => Ok(false),
        Some("off") => Ok(true),
        Some(value) => Err(format!(
            "MACHINE_LOCK can only be 'off', not '{value}'; MACHINE_LOCK_DIR sets the pool"
        )),
    }
}

fn run(options: &Options, words: &[OsString]) -> Result<End, String> {
    let requester = requester()?;
    let mut command = Command::new(system::program(&words[0]));
    command
        .args(&words[1..])
        .env_remove("MACHINE_LOCK_REQUESTER");
    if is_off()? {
        if variable("MACHINE_LOCK_JOBS").is_none()
            && let Some(jobs) = jobs(options, words)
        {
            command.env("MACHINE_LOCK_JOBS", jobs.to_string());
        }
        return Ok(system::run_without_lock(command));
    }
    let (pool, mut request) = resolve(options, words)?;
    if pool.outer(&request)?.is_some() {
        return Ok(system::run_without_lock(command));
    }
    request.check_isolation(&pool.settings, false)?;
    if let Some(note) = &request.note {
        say(note);
    }
    // Only shown, so it does not matter if the system refuses to tell.
    request.owner = owner::find(&pool.settings.wrappers).ok().flatten();

    let supervisor = Supervisor::new(requester)?;
    if request.need.value.is_nothing() {
        let held = pool.enter_for_nothing(&request)?;
        return Ok(start(&pool, supervisor, command, held));
    }
    if !request.only_now {
        return wait_and_run(&pool, &request, supervisor, command);
    }
    Ok(match pool.try_now(&request)? {
        Ok(held) => start(&pool, supervisor, command, held),
        Err(waiting) => {
            let why = report::why(&waiting, &Jobs::of_pool(&pool));
            End::Failed(4, format!("no room now · {why}"))
        }
    })
}

fn start(pool: &Pool, supervisor: Supervisor, mut command: Command, held: Held) -> End {
    if supervisor.requester_is_gone() {
        let text = "the process that asked for the command is gone";
        return End::Failed(129, text.to_owned());
    }
    if pool.settings.keep_awake {
        system::keep_awake();
    }
    held.tell(&mut command);
    supervisor.run(command, held)
}

fn wait_and_run(
    pool: &Pool,
    request: &Request,
    supervisor: Supervisor,
    command: Command,
) -> Result<End, String> {
    let arrived = Instant::now();
    let place = pool.enqueue(request)?;
    let id = place.id();
    let had_to_wait = place.waiting().is_some();
    if let Some(waiting) = place.waiting() {
        let why = report::why(waiting, &Jobs::of_pool(pool));
        say(&format!("{id} waiting · {why}"));
    }
    let mut go_on = || system::pending_signal().is_none() && !supervisor.requester_is_gone();
    let outcome = place.wait(request.timeout.value, &mut go_on)?;
    let waited = duration::show(arrived.elapsed());
    Ok(match outcome {
        Outcome::Granted(held) => {
            if had_to_wait {
                say(&format!("{id} running · waited {waited}"));
            }
            start(pool, supervisor, command, held)
        }
        Outcome::GaveUp(waiting) => {
            let why = report::why(&waiting, &Jobs::of_pool(pool));
            End::Failed(124, format!("{id} gave up · waited {waited} · {why}"))
        }
        Outcome::Refused(reason) => {
            End::Failed(2, format!("{id} can never start any more: {reason}"))
        }
        Outcome::Stopped => match system::pending_signal() {
            Some(signal) => End::Signal(signal),
            None => {
                let text = format!("{id} left the queue: the process that asked for it is gone");
                End::Failed(129, text)
            }
        },
    })
}

/// What `machine-lock ARGS` would do, or `machine-lock run ARGS`.
fn explain(args: &[OsString]) -> Result<End, String> {
    let is_job = args.first().is_some_and(|word| word == "run");
    let (options, words) = match is_job {
        true => job::parse(&args[1..])?,
        false => {
            let (common, words) = parse(args)?;
            (job::Options::from(common), words)
        }
    };
    let (pool, request) = resolve(&options.common, &words)?;
    let is_off = is_off()?;
    let outer = match is_off {
        true => None,
        false => pool.outer(&request)?.map(|outer| outer.id),
    };
    let now = if is_off {
        "it would start at once, without a place (MACHINE_LOCK=off)".to_owned()
    } else if let Some(outer) = outer {
        format!("it would run at once, inside command {outer}")
    } else if let Err(reason) = request.check_isolation(&pool.settings, is_job) {
        format!("it would be refused: {reason}")
    } else if request.need.value.is_nothing() {
        "it would start at once, without a place".to_owned()
    } else if let Some(waiting) = pool.would_wait(&request)? {
        let what = match request.only_now {
            true => "end at once with status 4",
            false => "wait",
        };
        let why = report::why(&waiting, &Jobs::of_pool(&pool));
        format!("it would {what} · {why}")
    } else {
        "it would start at once".to_owned()
    };
    let mut text = report::explain(&pool, &request, outer.is_some(), &now);
    if let Some(reason) = &request.exclusive_reason {
        text += &format!("\nisolation   {reason}");
    }
    if is_job {
        text += &format!("\n{}", job::explain(&options, &pool, &request)?);
    }
    Ok(print(&text))
}

/// Which of the options that `word` knows are among `args`, which have to be nothing else.
fn flags<const N: usize>(
    word: &str,
    args: &[OsString],
    known: [&str; N],
) -> Result<[bool; N], String> {
    let mut found = [false; N];
    let others = split_args(args, Until::TheEnd, |given| {
        let place = known.iter().position(|name| *name == given.name);
        if let Some(place) = place {
            found[place] = true;
        }
        Ok(place.is_some())
    });
    match others.is_ok_and(|others| others.is_empty()) {
        true => Ok(found),
        false => Err(wrong_usage(&format!(
            "{word} takes only {}; to run a program named {word}, use `machine-lock -- {word}`",
            known.join(" and ")
        ))),
    }
}

fn status(args: &[OsString]) -> Result<End, String> {
    let [json, recent] = flags("status", args, ["--json", "--recent"])?;
    let pool = open_for_control()?;
    let snapshot = pool.snapshot()?;
    let jobs = Jobs::of_pool(&pool);
    // Where the caller would start a command, if there is such a folder.
    let folder = env::current_dir().unwrap_or(pool.directory().to_owned());
    let recent = recent.then(|| job::recent(&jobs, &snapshot, &folder));
    let recent = recent.as_deref();
    let machine = Conditions::now(&folder);
    Ok(print(&match json {
        true => report::status_json(&pool, &snapshot, recent, &jobs, &machine).to_string(),
        false => report::status(&pool, &snapshot, recent, &jobs, &machine),
    }))
}

fn settings(args: &[OsString]) -> Result<End, String> {
    let [json] = flags("settings", args, ["--json"])?;
    let pool = Pool::open()?;
    Ok(print(&match json {
        true => report::settings_json(&pool).to_string(),
        false => report::settings(&pool),
    }))
}

fn set(words: &[String]) -> Result<End, String> {
    let [_, name, value] = words else {
        return Err(wrong_usage("set needs the name of a setting and a value"));
    };
    let name = Pool::open()?.set(name, value)?;
    print_setting(&name)
}

fn unset(words: &[String]) -> Result<End, String> {
    let [_, name] = words else {
        return Err(wrong_usage("unset needs the name of a setting"));
    };
    let name = Pool::open()?.unset(name)?;
    print_setting(&name)
}

/// The value that counts now.
fn print_setting(name: &str) -> Result<End, String> {
    let rows = Pool::open()?.settings.rows();
    let row = rows.iter().find(|row| row.name == name);
    Ok(print(&match row {
        Some(row) => format!("{name} = {}", row.value),
        None => format!("{name} is gone"),
    }))
}

fn priority(words: &[String]) -> Result<End, String> {
    let wrong = || wrong_usage("priority needs the number of a waiting command and a priority");
    let [_, id, number] = words else {
        return Err(wrong());
    };
    let id = id.parse().map_err(|_| wrong())?;
    let number = options::parse_priority(number)?;
    match Pool::open()?.set_priority(id, number) {
        Ok(()) => Ok(print(&format!("{id} has priority {number}"))),
        Err(PriorityError::Unknown) => {
            let text = format!("no command {id} waits; `machine-lock status` lists those that do");
            Ok(End::Failed(3, text))
        }
        Err(PriorityError::Other(text)) => Err(text),
    }
}

/// Answers the event of an agent's program that is on stdin.
fn hook() -> End {
    let mut event = String::new();
    let is_read = io::stdin().read_to_string(&mut event).is_ok();
    match hook::answer(&event).filter(|_| is_read) {
        Some(answer) => print(&answer),
        None => End::Exit(0),
    }
}

/// The words that are no programs when they come first.
const OWN_WORDS: [&str; 16] = [
    "run", "wait", "log", "cancel", "status", "settings", "set", "unset", "priority", "explain",
    "setup", "update", "hook", "help", "usage", "insights",
];

/// The help that the first words ask for, if they do.
fn help(first: &str, second: &str) -> Option<&'static str> {
    let is_asked_for = |word: &str| matches!(word, "--help" | "-h");
    if !(first == "help" || is_asked_for(first))
        && !(OWN_WORDS.contains(&first) && is_asked_for(second))
    {
        return None;
    }
    let is_about_settings = |word: &str| matches!(word, "settings" | "set" | "unset");
    match is_about_settings(first) || is_about_settings(second) {
        true => Some(HELP_SETTINGS),
        false => Some(HELP),
    }
}

/// The first word decides. After an option or `--` it is always a command.
fn dispatch(words: &[OsString]) -> Result<End, String> {
    let texts = texts(words);
    let word = |place: usize| texts.get(place).map_or("", String::as_str);
    if let Some(text) = help(word(0), word(1)) {
        return Ok(print(text));
    }
    let args = words.get(1..).unwrap_or_default();
    match word(0) {
        "--version" | "-V" => Ok(print(concat!("machine-lock ", env!("CARGO_PKG_VERSION")))),
        "run" => job::run(args),
        "wait" => job::wait(args),
        "log" => job::log(args),
        "cancel" => job::cancel(args),
        "status" => status(args),
        "usage" => job::usage(args),
        "insights" => job::insights(args),
        "settings" => settings(args),
        "set" => set(&texts),
        "unset" => unset(&texts),
        "priority" => priority(&texts),
        "explain" => explain(args),
        "setup" => setup::setup(&texts[1..]),
        "update" => setup::update(args),
        "hook" => Ok(hook()),
        #[cfg(windows)]
        job::BETWEEN => {
            job::start_from_between(args);
            Ok(End::Exit(0))
        }
        #[cfg(windows)]
        job::SUPERVISE_AFTER_BETWEEN => {
            job::supervise_after_between(args);
            Ok(End::Exit(0))
        }
        job::SUPERVISE => {
            job::supervise(args);
            Ok(End::Exit(0))
        }
        _ => {
            let (options, words) = parse(words)?;
            run(&options, &words)
        }
    }
}

fn main() {
    let words: Vec<OsString> = env::args_os().skip(1).collect();
    match dispatch(&words).unwrap_or_else(|message| End::Failed(2, message)) {
        End::Exit(status) => exit(status),
        End::Signal(signal) => system::die_by(signal),
        End::Failed(status, message) => {
            say(&message);
            exit(status)
        }
    }
}
