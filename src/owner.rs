//! Whose command it is: the agent, terminal or other program behind the shells that asked for it. Its
//! jobs end together with it.

use std::io;

use serde::{Deserialize, Serialize};

use crate::system;

/// Programs that only stand between a session and its command, and that end with a single call.
const BETWEEN: [&str; 30] = [
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ash",
    "ksh",
    "mksh",
    "csh",
    "tcsh",
    "nu",
    "busybox",
    "cmd",
    "powershell",
    "pwsh",
    "env",
    "nohup",
    "setsid",
    "timeout",
    "gtimeout",
    "nice",
    "ionice",
    "stdbuf",
    "time",
    "gtime",
    "caffeinate",
    "sudo",
    "doas",
    "conhost",
    "winpty",
];
/// Programs that start commands on their own. No session stands behind those.
const NOBODY: [&str; 6] = ["launchd", "systemd", "init", "cron", "crond", "atd"];

/// A process. The number alone could by now belong to another one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// In the system's own units.
    pub start: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Owner {
    pub name: String,
    #[serde(flatten)]
    process: Process,
}

impl Owner {
    /// The process with this number, or nothing if there is none.
    pub fn with_pid(pid: u32) -> io::Result<Option<Self>> {
        match system::process(pid) {
            Ok(found) => Ok(Some(Owner::from(found))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn from(mut found: Relative) -> Self {
        Owner {
            name: found.names.pop().unwrap_or_default(),
            process: found.process,
        }
    }

    pub fn is_gone(&self) -> bool {
        match system::process(self.process.pid) {
            Ok(found) => found.process != self.process,
            // A refusal to tell does not mean that it ended.
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    /// `agent 4711`
    pub fn describe(&self) -> String {
        format!("{} {}", self.name, self.process.pid)
    }
}

/// A process and where it comes from.
pub struct Relative {
    pub process: Process,
    pub parent: u32,
    /// The names by which it may be known.
    pub names: Vec<String>,
}

impl Relative {
    fn is_one_of(&self, programs: &[&str]) -> bool {
        self.names.iter().any(|name| {
            // A login shell has a dash in front.
            let name = name.trim_start_matches('-').to_lowercase();
            programs.contains(&name.strip_suffix(".exe").unwrap_or(&name))
        })
    }
}

/// The nearest ancestor that is more than a shell or a small wrapper: an agent, a terminal, or a tool
/// such as make. An error says that the system refused to tell about a process on the way there.
pub fn find() -> io::Result<Option<Owner>> {
    let found = find_from(std::process::id(), system::process)?;
    Ok(found.map(Owner::from))
}

fn find_from(
    pid: u32,
    process: impl Fn(u32) -> io::Result<Relative>,
) -> io::Result<Option<Relative>> {
    let mut child = process(pid)?;
    // The first process is the system's own.
    while child.parent > 1 {
        let parent = match process(child.parent) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            result => result?,
        };
        // A younger "parent" has only got the number of one that is gone.
        if parent.process.start > child.process.start || parent.is_one_of(&NOBODY) {
            break;
        }
        if !parent.is_one_of(&BETWEEN) {
            return Ok(Some(parent));
        }
        child = parent;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Processes as `(name, start)`, each the child of the one before it.
    type Chain<'a> = &'a [(&'a str, u64)];

    /// The owner of a job that the last process of the chain starts.
    fn owner_in(chain: Chain) -> Option<String> {
        let process = |pid: u32| {
            let (name, start) = chain[pid as usize - 1];
            Ok(Relative {
                process: Process { pid, start },
                parent: pid - 1,
                names: name.split('=').map(str::to_owned).collect(),
            })
        };
        let owner = find_from(chain.len() as u32, process).unwrap();
        owner.map(|owner| owner.names[0].clone())
    }

    #[test]
    fn a_refusal_to_tell_is_not_taken_for_nobody() {
        let found_behind_a_shell = |error: io::ErrorKind| {
            let process = |pid: u32| match pid {
                7 => Err(error.into()),
                _ => Ok(Relative {
                    process: Process { pid, start: 5 },
                    parent: pid - 1,
                    names: vec!["sh".to_owned()],
                }),
            };
            let owner = find_from(9, process).map_err(|error| error.kind());
            owner.map(|owner| owner.is_some())
        };
        let refused = io::ErrorKind::PermissionDenied;
        assert_eq!(found_behind_a_shell(refused), Err(refused));
        assert_eq!(found_behind_a_shell(io::ErrorKind::NotFound), Ok(false));
    }

    #[test]
    fn the_nearest_ancestor_that_is_no_shell_owns_the_job() {
        let run = ("machine-lock", 90);
        let cases: [(Chain, Option<&str>); 13] = [
            (&[("init", 0), ("agent", 5), ("zsh", 9), run], Some("agent")),
            (&[("init", 0), ("agent", 5), run], Some("agent")),
            (
                &[("init", 0), ("agent", 5), ("make", 9), ("sh", 9), run],
                Some("make"),
            ),
            (
                &[("init", 0), ("login", 5), ("-zsh", 6), ("time", 9), run],
                Some("login"),
            ),
            (
                &[
                    ("init", 0),
                    ("agent.exe", 5),
                    ("CMD.EXE", 6),
                    ("bash.exe", 9),
                    run,
                ],
                Some("agent.exe"),
            ),
            // A script, which the system knows by its own name.
            (
                &[("init", 0), ("agent", 5), ("verify=bash", 9), run],
                Some("agent"),
            ),
            (
                &[("init", 0), ("agent", 5), ("bashful", 9), run],
                Some("bashful"),
            ),
            (&[("init", 0), ("cron", 5), ("sh", 9), run], None),
            (
                &[("init", 0), ("systemd", 5), ("tool", 6), ("sh", 9), run],
                Some("tool"),
            ),
            (&[("init", 0), ("systemd", 5), ("sh", 9), run], None),
            // The first process, whatever it is, ends only with everything else.
            (&[("agent", 0), ("sh", 9), run], None),
            (&[("init", 0), run], None),
            // The number of a parent that is gone, now used by a younger process.
            (&[("init", 0), ("browser", 95), run], None),
        ];
        for (chain, expected) in cases {
            assert_eq!(owner_in(chain).as_deref(), expected, "{chain:?}");
        }
    }

    #[test]
    fn a_process_with_the_same_number_is_another_one() {
        let mut own = Owner {
            process: system::process(std::process::id()).unwrap().process,
            name: "a: b".to_owned(),
        };
        assert!(!own.is_gone());
        let text = serde_json::to_string(&own).unwrap();
        assert_eq!(serde_json::from_str::<Owner>(&text).unwrap(), own);
        own.process.start += 1;
        assert!(own.is_gone());
    }
}
