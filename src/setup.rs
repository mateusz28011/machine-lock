//! `setup` and `update`: teach the coding agents of this machine to use the queue, and bring both that and
//! this program up to date. The agents' own commands do the work, so that everything is where they
//! expect it and their users can remove it as any other plugin.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::{End, say, system, wrong_usage};

/// The plugin, with the marketplace that this repository is for it.
const PLUGIN: &str = "machine-lock@machine-lock";

struct Agent {
    name: &'static str,
    program: &'static str,
    /// They install the plugin, or bring it up to date.
    steps: &'static [&'static [&'static str]],
    then: &'static str,
}

const AGENTS: [Agent; 3] = [
    Agent {
        name: "Claude Code",
        program: "claude",
        steps: &[
            &["marketplace", "add", "mateusz28011/machine-lock"],
            &["marketplace", "update", "machine-lock"],
            &["install", PLUGIN],
            &["update", PLUGIN],
        ],
        then: "it counts from the next session on",
    },
    Agent {
        name: "Codex",
        program: "codex",
        steps: &[
            &["marketplace", "add", "mateusz28011/machine-lock"],
            &["marketplace", "upgrade", "machine-lock"],
            &["add", PLUGIN],
        ],
        then: "it counts from the next session on, which asks once whether you trust its hook",
    },
    Agent {
        name: "Antigravity",
        program: "agy",
        steps: &[&["install", "https://github.com/mateusz28011/machine-lock"]],
        then: "it counts from the next session on",
    },
];

impl Agent {
    /// What `PROGRAM plugin ARGS` prints, or why it failed. None if there is no such program.
    fn plugin(&self, args: &[&str]) -> Option<Result<String, String>> {
        let mut command = Command::new(system::program(self.program.as_ref()));
        let output = command.arg("plugin").args(args).stdin(Stdio::null());
        let output = match output.output() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => return Some(Err(error.to_string())),
            Ok(output) => output,
        };
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
        Some(match output.status.success() {
            true => Ok(text(&output.stdout)),
            false => Err(format!(
                "{}\n{}",
                text(&output.stdout),
                text(&output.stderr)
            )),
        })
    }

    /// An error says that it is here and does not tell.
    fn has_plugin(&self) -> Result<bool, String> {
        let args = ["list", "--json"];
        let Some(list) = self.plugin(&args) else {
            return Ok(false);
        };
        let read = |list: String| {
            let list: Value = serde_json::from_str(&list).map_err(|error| error.to_string())?;
            let plugins = list.get("installed").unwrap_or(&list).as_array().cloned();
            plugins.ok_or("it is no list".to_owned())
        };
        let plugins = list
            .and_then(read)
            .map_err(|error| self.failed(&args, &error))?;
        Ok(plugins.iter().any(|plugin| {
            let names = ["id", "pluginId", "name"].map(|key| plugin[key].as_str());
            names.contains(&Some(PLUGIN)) || names.contains(&Some("machine-lock"))
        }))
    }

    fn failed(&self, args: &[&str], error: &str) -> String {
        let call = format!("{} plugin {}", self.program, args.join(" "));
        format!("{}: `{call}` failed: {}", self.name, error.trim())
    }

    /// What there is to say, or why it failed. None if there is no such program.
    fn set_up(&self) -> Option<Result<String, String>> {
        for step in self.steps {
            if let Err(error) = self.plugin(step)? {
                return Some(Err(self.failed(step, &error)));
            }
        }
        Some(Ok(format!("{} has the plugin: {}", self.name, self.then)))
    }
}

/// Those that have the plugin already, for `update`: the new program knows best who can have it.
const INSTALLED: &str = "--installed";

/// `setup [PROGRAM...]`: gives them the plugin; without a name, all that are here.
pub fn setup(names: &[String]) -> Result<End, String> {
    if names == [INSTALLED] {
        return bring_up_to_date();
    }
    let programs = AGENTS.map(|agent| agent.program);
    if let Some(name) = names.iter().find(|name| !programs.contains(&name.as_str())) {
        let known = programs.join(", ");
        return Err(wrong_usage(&format!("setup knows {known}, but not {name}")));
    }
    let is_asked_for =
        |agent: &&Agent| names.is_empty() || names.iter().any(|name| name == agent.program);
    let (mut found, mut is_well) = (false, true);
    for agent in AGENTS.iter().filter(is_asked_for) {
        match agent.set_up() {
            Some(Ok(text)) => println!("{text}"),
            Some(Err(text)) => {
                say(&text);
                is_well = false;
            }
            None if names.is_empty() => continue,
            None => {
                say(&format!(
                    "{} is not here: no {} in the PATH",
                    agent.name, agent.program
                ));
                is_well = false;
            }
        }
        found = true;
    }
    match (found, is_well) {
        (true, true) => Ok(End::Exit(0)),
        (true, false) => Ok(End::Exit(1)),
        (false, _) => Ok(End::Failed(
            1,
            format!("none of {} is in the PATH", programs.join(", ")),
        )),
    }
}

/// `update`: runs the installer for the folder of this program, and `setup` of the program that is then
/// there for those that have the plugin.
pub fn update(args: &[OsString]) -> Result<End, String> {
    if !args.is_empty() {
        return Err(wrong_usage("update takes nothing"));
    }
    let program = own_program()?;
    let folder = program.parent().ok_or("this program is in no folder")?;
    let failed = |error: std::io::Error| format!("cannot run the installer: {error}");
    let installed = installer()
        .env("MACHINE_LOCK_BIN", folder)
        .status()
        .map_err(failed)?;
    if !installed.success() {
        return Ok(End::Exit(1));
    }
    let set_up = Command::new(&program).args(["setup", INSTALLED]).status();
    let set_up = set_up.map_err(|error| format!("cannot run {}: {error}", program.display()))?;
    Ok(End::Exit(i32::from(!set_up.success())))
}

fn bring_up_to_date() -> Result<End, String> {
    let mut is_well = true;
    for agent in &AGENTS {
        let set_up = match agent.has_plugin() {
            Ok(true) => agent.set_up(),
            Ok(false) => None,
            Err(problem) => Some(Err(problem)),
        };
        match set_up {
            Some(Ok(text)) => println!("{text}"),
            Some(Err(problem)) => {
                say(&problem);
                is_well = false;
            }
            None => {}
        }
    }
    Ok(End::Exit(i32::from(!is_well)))
}

/// Where this program is, and not a link to it.
fn own_program() -> Result<PathBuf, String> {
    let program = std::env::current_exe();
    // Windows would answer with a path that other programs do not understand.
    #[cfg(unix)]
    let program = program.and_then(std::fs::canonicalize);
    program.map_err(|error| format!("cannot find out where this program is: {error}"))
}

#[cfg(unix)]
fn installer() -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", include_str!("../install.sh")]);
    command
}

/// In a variable, because PowerShell reads quotes in its arguments in its own way.
#[cfg(windows)]
fn installer() -> Command {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command"]);
    command.arg(
        "try { Invoke-Expression $env:MACHINE_LOCK_INSTALLER } \
         catch { [Console]::Error.WriteLine(\"machine-lock: $_\"); exit 1 }",
    );
    command.env("MACHINE_LOCK_INSTALLER", include_str!("../install.ps1"));
    command
}
