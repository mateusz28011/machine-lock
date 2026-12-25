//! `machine-lock`: put it in front of a heavy command, and the machine runs heavy commands in a fair
//! order, whichever project, terminal or script started them.

mod lock;
#[cfg(unix)]
mod run_unix;
#[cfg(windows)]
mod run_windows;

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, exit};
use std::time::{Duration, SystemTime};

#[cfg(unix)]
use run_unix as system;
#[cfg(windows)]
use run_windows as system;

use lock::{Entry, Kind};
use system::Supervisor;

const USAGE: &str = "\
usage: machine-lock [--shared|--exclusive] [--timeout MINUTES] [--] <command> [args...]
       machine-lock status
       machine-lock --help | --version";

const HELP: &str = "
Runs <command> when no other command that was started this way is in its way.
Commands run in the order in which they arrived.

  --exclusive        alone on the machine (the default)
  --shared           beside other --shared commands, up to MACHINE_LOCK_SHARED_LIMIT at once
  --timeout MINUTES  give up with status 124 after waiting this long; 0 or none: never
  --                 the command follows; `machine-lock -- status` runs a program named status

  status             print who holds the lock and who waits for it

Environment:
  MACHINE_LOCK_FILE             absolute path of the lock file
  MACHINE_LOCK=off              run the command without the lock
  MACHINE_LOCK_SHARED_LIMIT     how many --shared commands run at once; 2 if not set
  MACHINE_LOCK_TIMEOUT_MINUTES  as --timeout; without either it is 45 when CI is set
  MACHINE_LOCK_REQUESTER        process id; stop waiting when that process ends

The command gets:
  MACHINE_LOCK_KIND             shared or exclusive
  MACHINE_LOCK_JOBS             a number of parallel jobs that suits the machine
  MACHINE_LOCK_HELD             lets a machine-lock inside the command run at once

Exit status: that of the command, or 2 wrong usage or unusable lock, 124 timeout,
126 command cannot be run, 127 command not found, 129 the process that asked is gone.";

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

enum Action {
    Print(String),
    Status,
    Run {
        kind: Kind,
        timeout: Option<String>,
        command: Vec<OsString>,
    },
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Action, String> {
    let mut kind = Kind::Exclusive;
    let mut timeout = None;
    let mut command = Vec::new();
    let mut first = true;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Action::Print(format!("{USAGE}\n{HELP}"))),
            Some("--version" | "-V") => {
                let version = env!("CARGO_PKG_VERSION");
                return Ok(Action::Print(format!("machine-lock {version}")));
            }
            // Only as the very first word; after an option or `--` it is a command.
            Some("status") if first => {
                return match args.next() {
                    None => Ok(Action::Status),
                    Some(_) => Err("status takes no arguments; to run a program named status, \
                                    use `machine-lock -- status`"
                        .to_owned()),
                };
            }
            Some("--shared") => kind = Kind::Shared,
            Some("--exclusive") => kind = Kind::Exclusive,
            Some("--timeout") => {
                let minutes = args.next().ok_or("--timeout needs a number of minutes")?;
                timeout = Some(minutes.to_string_lossy().into_owned());
            }
            Some("--") => break,
            Some(option) if option.starts_with('-') => {
                return Err(format!("unknown option {option}"));
            }
            _ => {
                command.push(arg);
                break;
            }
        }
        first = false;
    }
    command.extend(args);
    if command.is_empty() {
        return Err("no command given".to_owned());
    }
    Ok(Action::Run {
        kind,
        timeout,
        command,
    })
}

/// How long to wait at most. `option` is the command line's word on it.
fn wait_limit(option: Option<String>) -> Result<Option<Duration>, String> {
    let (source, minutes) = match (option, variable("MACHINE_LOCK_TIMEOUT_MINUTES")) {
        (Some(minutes), _) => ("--timeout", minutes),
        (None, Some(minutes)) => ("MACHINE_LOCK_TIMEOUT_MINUTES", minutes),
        (None, None) => {
            let ci = variable("CI").unwrap_or_default().to_lowercase();
            let bounded = !matches!(ci.as_str(), "" | "0" | "false");
            return Ok(bounded.then_some(Duration::from_secs(45 * 60)));
        }
    };
    if minutes == "none" {
        return Ok(None);
    }
    // Digits and a point only: parsing alone would accept "inf" and "1e3".
    let plain = minutes.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let limit = minutes
        .parse::<f64>()
        .ok()
        .filter(|_| plain)
        .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
        .ok_or(format!(
            "{source} must be a number of minutes, 0 or none, not '{minutes}'"
        ))?;
    Ok(Some(limit).filter(|limit| !limit.is_zero()))
}

/// The lock file, and the directory to create for it when it is the default one.
fn lock_file() -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(path) = env::var_os("MACHINE_LOCK_FILE").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        // A relative path would be another lock in every directory.
        if !path.is_absolute() {
            return Err(format!(
                "MACHINE_LOCK_FILE must be an absolute path, not '{}'",
                path.display()
            ));
        }
        return Ok((path, None));
    }
    let directory = system::default_directory()
        .ok_or("this user has no home directory for the lock; set MACHINE_LOCK_FILE")?;
    Ok((directory.join("machine.lock"), Some(directory)))
}

/// How many shared commands run at once.
fn shared_limit() -> Result<usize, String> {
    let Some(text) = variable("MACHINE_LOCK_SHARED_LIMIT") else {
        return Ok(2);
    };
    match text.parse() {
        Ok(limit) if limit > 0 => Ok(limit),
        _ => Err(format!(
            "MACHINE_LOCK_SHARED_LIMIT must be a whole number from 1 up, not '{text}'"
        )),
    }
}

/// Every core, or one job per 2 GB of memory where that is fewer.
fn jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
    let by_memory = system::memory().map_or(cores, |bytes| (bytes / 2_000_000_000) as usize);
    cores.min(by_memory).max(1)
}

fn run(kind: Kind, timeout: Option<String>, words: Vec<OsString>) -> Result<End, String> {
    let requester = variable("MACHINE_LOCK_REQUESTER")
        .map(|text| match text.parse::<i32>() {
            Ok(pid) if pid > 0 => Ok(pid),
            _ => Err(format!(
                "MACHINE_LOCK_REQUESTER must be a process id, not '{text}'"
            )),
        })
        .transpose()?;
    let limit = wait_limit(timeout)?;
    let places = shared_limit()?;
    let mut command = Command::new(system::program(&words[0]));
    command
        .args(&words[1..])
        .env_remove("MACHINE_LOCK_REQUESTER")
        .env("MACHINE_LOCK_JOBS", jobs().to_string());

    match variable("MACHINE_LOCK").as_deref() {
        None => {}
        Some("off") => return Ok(system::run_without_lock(command)),
        Some(value) => {
            return Err(format!(
                "MACHINE_LOCK can only be 'off', not '{value}'; MACHINE_LOCK_FILE sets the lock file"
            ));
        }
    }

    let (lock, new_directory) = lock_file()?;
    let outer = variable("MACHINE_LOCK_HELD").and_then(|held| lock::held_by(&held, &lock));
    match outer {
        Some(Kind::Shared) if kind == Kind::Exclusive => {
            return Err(format!(
                "an exclusive call (no option or --exclusive) inside a shared hold of {} would run \
                 beside another shared holder; take the exclusive lock outside the shared one",
                lock.display()
            ));
        }
        Some(_) => return Ok(system::run_without_lock(command)),
        None => {}
    }

    let supervisor = Supervisor::new(requester)?;
    if let Some(directory) = new_directory {
        system::create_private_directory(&directory)
            .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    }
    let who = lock::describe(&words);
    let held = match lock::acquire(&lock, kind, places, limit, &who, &supervisor) {
        Ok(held) => held,
        Err(end) => return Ok(end),
    };
    let (id, name) = (&held.id, kind.name());
    command
        .env(
            "MACHINE_LOCK_HELD",
            format!("{id}:{name}:{}", lock.display()),
        )
        .env("MACHINE_LOCK_KIND", name);
    Ok(supervisor.run(command, held))
}

fn since(time: Option<SystemTime>) -> String {
    let seconds = time
        .and_then(|time| time.elapsed().ok())
        .unwrap_or_default()
        .as_secs();
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

fn print(text: &str) -> End {
    // A reader such as `head` may be gone already.
    let _ = writeln!(io::stdout(), "{text}");
    End::Exit(0)
}

fn status() -> Result<End, String> {
    let (lock, _) = lock_file()?;
    let line = |entry: &Entry, who: &str| {
        let kind = entry.kind.name();
        format!("{kind:9}  for {:>7}  {who}\n", since(entry.since))
    };
    let cannot = |error| format!("cannot read {}: {error}", lock.display());
    let holders = lock::holders(&lock).map_err(cannot)?;
    let waiting = lock::waiting(&lock).map_err(cannot)?;
    let mut text = format!("lock: {}\nheld by", lock.display());
    text += if holders.is_empty() {
        " nobody\n"
    } else {
        ":\n"
    };
    for holder in &holders {
        let who = system::with_liveness(&holder.who, &lock);
        text += &format!("  {}", line(holder, &who));
    }
    text += match waiting.len() {
        0 => "nobody waits",
        _ => "waiting, first to last:\n",
    };
    for (index, entry) in waiting.iter().enumerate() {
        text += &format!("  {}. {}", index + 1, line(entry, &entry.who));
    }
    Ok(print(text.trim_end()))
}

fn main() {
    let result = match parse(env::args_os().skip(1)) {
        Err(message) => Err(format!("{message}\n{USAGE}")),
        Ok(Action::Print(text)) => Ok(print(&text)),
        Ok(Action::Status) => status(),
        Ok(Action::Run {
            kind,
            timeout,
            command,
        }) => run(kind, timeout, command),
    };
    match result.unwrap_or_else(|message| End::Failed(2, message)) {
        End::Exit(status) => exit(status),
        End::Signal(signal) => system::die_by(signal),
        End::Failed(status, message) => {
            say(&message);
            exit(status)
        }
    }
}
