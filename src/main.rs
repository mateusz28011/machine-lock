//! `machine-lock`: put it in front of a heavy command, and as many of them run at once on the
//! machine as its owner allows, whichever project, terminal or agent started them.

mod duration;
mod files;
mod ledger;
mod options;
mod pool;
mod project;
mod record;
mod report;
mod request;
#[cfg(unix)]
mod run_unix;
#[cfg(windows)]
mod run_windows;
mod schedule;
mod settings;

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::{Command, exit};
use std::time::Instant;

#[cfg(unix)]
use run_unix as system;
#[cfg(windows)]
use run_windows as system;

use options::Options;
use pool::{Held, Outcome, Pool, PriorityError};
use request::Request;
use system::Supervisor;

const USAGE: &str = "\
usage: machine-lock [options] [--] <command> [args...]
       machine-lock explain [options] [--] <command> [args...]
       machine-lock status [--json]
       machine-lock settings [--json]
       machine-lock set NAME VALUE
       machine-lock priority ID N
       machine-lock --help | --version";

const HELP: &str = "
Runs <command> as soon as there is room for it. All commands that are started this way share the
machine's slots, cores, memory and whatever else its owner lists in the settings.

  --use NAME[=N],...   ask for this much of these resources, such as cores=4,memory=8
  --all NAME           ask for all of one resource
  --exclusive          run alone
                       (without any of these: what the project's .machine-lock.toml or the settings
                       say about the command, else one slot)
  --priority N         go before waiting commands with a lower number; 0 if not given
  --timeout DURATION   give up waiting after 90s, 5m, 1h; none: never
  --try                do not wait: status 4 if there is no room now
  --label TEXT         a text to show in status
  --                   the command follows; `machine-lock -- status` runs a program named status

  explain              say what the command would ask for and why, and what it would wait for
  status               what runs, what waits, and why
  settings             every setting, its value and where it comes from
  set                  change a setting for everybody: set slots 4, set resources.gpu 2
  priority             change the priority of a waiting command

Environment:
  MACHINE_LOCK_DIR        absolute path of the pool's directory
  MACHINE_LOCK=off        run the command at once and without a place
  MACHINE_LOCK_REQUESTER  process id; stop waiting when that process ends

The command gets:
  MACHINE_LOCK_JOBS       how many parallel jobs a build should start; also in the variables that
                          the setting jobs.variables lists, unless they are set already
  MACHINE_LOCK_HELD       lets a machine-lock inside the command run at once

Exit status: that of the command, or 2 wrong usage or an unusable pool, 3 no such command (priority),
4 no room now (--try), 124 gave up waiting, 126 command cannot be run, 127 command not found,
129 the process that asked is gone.";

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

/// Splits the arguments into options and the words of the command.
fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Options, Vec<OsString>), String> {
    let mut options = Options::default();
    let mut words = Vec::new();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if text == "--" {
            break;
        }
        if !text.starts_with('-') {
            words.push(arg);
            break;
        }
        let mut value = || {
            args.next()
                .map(|value| value.to_string_lossy().into_owned())
        };
        if !options.take(&text, &mut value)? {
            return Err(format!("unknown option {text}"));
        }
    }
    words.extend(args);
    match words.is_empty() {
        true => Err("no command given".to_owned()),
        false => Ok((options, words)),
    }
}

/// The words of the command as the rules and the records have them.
fn texts(words: &[OsString]) -> Vec<String> {
    let texts = words.iter().map(|word| word.to_string_lossy());
    texts.map(|word| word.into_owned()).collect()
}

fn resolve(options: &Options, words: &[OsString]) -> Result<(Pool, Request), String> {
    let pool = Pool::open()?;
    let folder = env::current_dir().unwrap_or_default();
    let request = pool.resolve(options, &texts(words), &folder)?;
    Ok((pool, request))
}

/// The number of jobs for a command that runs without the pool, also if the pool is unusable.
fn jobs(options: &Options, words: &[OsString]) -> u64 {
    match resolve(options, words) {
        Ok((pool, request)) => pool.settings.jobs(&request.need),
        Err(_) => {
            let settings = ledger::built_in_settings();
            settings.jobs(&settings.need)
        }
    }
}

fn run(options: &Options, words: &[OsString]) -> Result<End, String> {
    let requester = variable("MACHINE_LOCK_REQUESTER")
        .map(|text| match text.parse::<i32>() {
            Ok(pid) if pid > 0 => Ok(pid),
            _ => Err(format!(
                "MACHINE_LOCK_REQUESTER must be a process id, not '{text}'"
            )),
        })
        .transpose()?;
    let mut command = Command::new(system::program(&words[0]));
    command
        .args(&words[1..])
        .env_remove("MACHINE_LOCK_REQUESTER");
    match variable("MACHINE_LOCK").as_deref() {
        None => {}
        Some("off") => {
            if variable("MACHINE_LOCK_JOBS").is_none() {
                command.env("MACHINE_LOCK_JOBS", jobs(options, words).to_string());
            }
            return Ok(system::run_without_lock(command));
        }
        Some(value) => {
            return Err(format!(
                "MACHINE_LOCK can only be 'off', not '{value}'; MACHINE_LOCK_DIR sets the pool"
            ));
        }
    }
    let (pool, request) = resolve(options, words)?;
    if pool.outer(&request)?.is_some() {
        return Ok(system::run_without_lock(command));
    }

    let supervisor = Supervisor::new(requester)?;
    if !request.only_now {
        return wait_and_run(&pool, &request, supervisor, command);
    }
    Ok(match pool.try_now(&request)? {
        Ok(held) => start(supervisor, command, held),
        Err(waiting) => End::Failed(4, format!("no room now · {}", report::why(&waiting))),
    })
}

fn start(supervisor: Supervisor, mut command: Command, held: Held) -> End {
    if supervisor.requester_is_gone() {
        let text = "the process that asked for the command is gone";
        return End::Failed(129, text.to_owned());
    }
    command.envs(held.env());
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
        say(&format!("{id} waiting · {}", report::why(waiting)));
    }
    let mut go_on = || system::pending_signal().is_none() && !supervisor.requester_is_gone();
    let outcome = place.wait(request.timeout, &mut go_on)?;
    let waited = duration::show(arrived.elapsed());
    Ok(match outcome {
        Outcome::Granted(held) => {
            if had_to_wait {
                say(&format!("{id} running · waited {waited}"));
            }
            start(supervisor, command, held)
        }
        Outcome::GaveUp(waiting) => {
            let why = report::why(&waiting);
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

fn explain(options: &Options, words: &[OsString]) -> Result<End, String> {
    let (pool, request) = resolve(options, words)?;
    let now = match pool.outer(&request)? {
        Some(outer) => format!("it would run at once, inside command {}", outer.id),
        None => match pool.would_wait(&request)? {
            Some(waiting) => {
                let what = match request.only_now {
                    true => "end at once with status 4",
                    false => "wait",
                };
                format!("it would {what} · {}", report::why(&waiting))
            }
            None => "it would start at once".to_owned(),
        },
    };
    Ok(print(&report::explain(&pool, &request, &now)))
}

/// Whether `status` or `settings` is asked for JSON.
fn wants_json(words: &[String]) -> Result<bool, String> {
    match words {
        [_] => Ok(false),
        [_, option] if option == "--json" => Ok(true),
        _ => Err(wrong_usage(&format!(
            "{0} takes only --json; to run a program named {0}, use `machine-lock -- {0}`",
            words[0]
        ))),
    }
}

fn status(words: &[String]) -> Result<End, String> {
    let json = wants_json(words)?;
    let pool = Pool::open()?;
    let snapshot = pool.snapshot()?;
    Ok(print(&match json {
        true => report::status_json(&pool, &snapshot).to_string(),
        false => report::status(&pool, &snapshot),
    }))
}

fn settings(words: &[String]) -> Result<End, String> {
    let json = wants_json(words)?;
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
    let pool = Pool::open()?;
    let rows = pool.settings.rows();
    let row = rows.iter().find(|row| row.name == name);
    let value = row.map(|row| row.value.to_string()).unwrap_or_default();
    Ok(print(&format!("{name} = {value}")))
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

/// The first word decides. After an option or `--` it is always a command.
fn dispatch(words: Vec<OsString>) -> Result<End, String> {
    let texts = texts(&words);
    match texts.first().map_or("", String::as_str) {
        "--help" | "-h" => Ok(print(&format!("{USAGE}\n{HELP}"))),
        "--version" | "-V" => Ok(print(concat!("machine-lock ", env!("CARGO_PKG_VERSION")))),
        "status" => status(&texts),
        "settings" => settings(&texts),
        "set" => set(&texts),
        "priority" => priority(&texts),
        "explain" => {
            let (options, words) =
                parse(words.into_iter().skip(1)).map_err(|error| wrong_usage(&error))?;
            explain(&options, &words)
        }
        word @ ("run" | "wait" | "log" | "cancel") => Err(format!(
            "this version has no `{word}` yet; `machine-lock <command>` runs a command, and \
             `machine-lock -- {word}` a program of that name"
        )),
        _ => {
            let (options, words) = parse(words.into_iter()).map_err(|error| wrong_usage(&error))?;
            run(&options, &words)
        }
    }
}

fn main() {
    let words = env::args_os().skip(1).collect();
    match dispatch(words).unwrap_or_else(|message| End::Failed(2, message)) {
        End::Exit(status) => exit(status),
        End::Signal(signal) => system::die_by(signal),
        End::Failed(status, message) => {
            say(&message);
            exit(status)
        }
    }
}
