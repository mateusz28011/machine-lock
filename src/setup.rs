//! `setup` and `update`: teach the coding agents of this machine to use the queue, and bring both that and
//! this program up to date. The agents' own commands do the work, so that everything is where they
//! expect it and their users can remove it as any other plugin.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::pool::Pool;
use crate::{End, say, shell, system, wrong_usage};

/// The plugin, with the marketplace that this repository is for it.
const PLUGIN: &str = "machine-lock@machine-lock";

/// What Codex needs in its `config.toml` so that a command in its sandbox can write to the pool.
fn for_codex(pool: &Path) -> String {
    let pool = toml_edit::Value::from(pool.to_string_lossy().into_owned());
    format!("    [sandbox_workspace_write]\n    writable_roots = [{pool}]")
}

/// For an agent that cannot write to the pool. It can do nothing about that itself.
pub fn how_to_open_the_sandbox(pool: &Path) -> String {
    let of_claude = json!({"sandbox": {"filesystem": {"allowWrite": [pool.to_string_lossy()]}}});
    format!(
        "If this is a sandbox, ask your user to let it write there. For Codex, in its config.toml:\n{}\n\
         For Claude Code, in its settings.json:\n    {of_claude}\n\
         Until then `MACHINE_LOCK=off <command>`, without machine-lock, runs it beside the queue.",
        for_codex(pool)
    )
}

/// What to tell the user of Codex if its sandbox keeps commands from the pool.
fn about_the_sandbox_of_codex() -> Option<String> {
    let home = std::env::var_os("CODEX_HOME").filter(|home| !home.is_empty());
    let home = home.map(PathBuf::from);
    let file = home.or(std::env::home_dir().map(|home| home.join(".codex")))?;
    let file = file.join("config.toml");
    let pool = Pool::open_with_any_settings().ok()?;
    let pool = pool.directory();
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let config: toml_edit::DocumentMut = text.parse().unwrap_or_default();
    let mode = config.get("sandbox_mode").and_then(|mode| mode.as_str());
    let section = config.get("sandbox_workspace_write");
    let roots = section.and_then(|section| section.get("writable_roots"));
    let roots = roots
        .and_then(|roots| roots.as_array())
        .into_iter()
        .flatten();
    let mut roots = roots.filter_map(|root| shell::path(Path::new(""), root.as_str()?));
    if mode == Some("danger-full-access") || roots.any(|root| pool.starts_with(root)) {
        return None;
    }
    Some(format!(
        "In the sandbox of Codex no command can join the queue until {} lets it write to the pool:\n{}",
        file.display(),
        for_codex(pool)
    ))
}

/// How long a command of an agent may take. It loads this small repository at most.
const LIMIT: Duration = Duration::from_secs(120);

struct Agent {
    name: &'static str,
    program: &'static str,
    /// Prints its plugins as JSON.
    list: &'static [&'static str],
    /// They install the plugin, or bring it up to date.
    steps: &'static [&'static [&'static str]],
    then: &'static str,
}

const AGENTS: [Agent; 3] = [
    Agent {
        name: "Claude Code",
        program: "claude",
        list: &["list", "--json"],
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
        // Of all marketplaces it would ask the remote ones too, and may wait for them forever.
        list: &["list", "--marketplace", "machine-lock", "--json"],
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
        list: &["list", "--json"],
        steps: &[&["install", "https://github.com/mateusz28011/machine-lock"]],
        then: "it counts from the next session on",
    },
];

impl Agent {
    /// What `PROGRAM plugin ARGS` prints, or why it failed. None if there is no such program.
    fn plugin(&self, args: &[&str]) -> Option<Result<String, String>> {
        let mut command = Command::new(system::program(self.program.as_ref()));
        let output = match output_within(LIMIT, command.arg("plugin").args(args)) {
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
        let Some(list) = self.plugin(self.list) else {
            return Ok(false);
        };
        let read = |list: String| {
            let list: Value = serde_json::from_str(&list).map_err(|error| error.to_string())?;
            let plugins = list.get("installed").unwrap_or(&list).as_array().cloned();
            plugins.ok_or("it is no list".to_owned())
        };
        let plugins = list
            .and_then(read)
            .map_err(|error| self.failed(self.list, &error))?;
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
        let mut text = format!("{} has the plugin: {}", self.name, self.then);
        if self.program == "codex"
            && let Some(more) = about_the_sandbox_of_codex()
        {
            text += &format!("\n{more}");
        }
        Some(Ok(text))
    }
}

/// What the command prints, or an error and its end when it takes longer. What it leaves running may keep its
/// streams open, and nobody waits for that either.
fn output_within(limit: Duration, command: &mut Command) -> io::Result<Output> {
    let end = Instant::now() + limit;
    let command = command.stdin(Stdio::null());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut stream: Box<dyn Read + Send>| {
        let (sender, all) = channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stream.read_to_end(&mut bytes);
            sender.send(read.map(|_| bytes))
        });
        all
    };
    let stdout = read(Box::new(child.stdout.take().expect("a pipe")));
    let stderr = read(Box::new(child.stderr.take().expect("a pipe")));
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other(format!(
                "no answer in {} seconds",
                limit.as_secs()
            )));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let grace = || end.saturating_duration_since(Instant::now());
    let bytes =
        |all: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>| match all.recv_timeout(grace()) {
            Ok(read) => read,
            Err(_) => Err(io::Error::other("it ended and left its output open")),
        };
    Ok(Output {
        status,
        stdout: bytes(stdout)?,
        stderr: bytes(stderr)?,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_does_not_end_is_ended() {
        let words: &[&str] = match cfg!(windows) {
            true => &["ping", "-n", "60", "127.0.0.1"],
            false => &["sleep", "60"],
        };
        let start = Instant::now();
        let limit = Duration::from_millis(1100);
        let result = output_within(limit, Command::new(words[0]).args(&words[1..]));
        assert_eq!(result.unwrap_err().to_string(), "no answer in 1 seconds");
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn what_a_command_prints_is_there_even_if_it_is_much() {
        let many = "x".repeat(300_000);
        let mut command = Command::new(std::env::current_exe().unwrap());
        // This program again, which prints the variable in the test below.
        command.args(["--exact", "setup::tests::prints_much", "--nocapture"]);
        let output = output_within(LIMIT, command.env("PRINT_MUCH", many.len().to_string()));
        let text = String::from_utf8(output.unwrap().stdout).unwrap();
        assert!(text.contains(&many));
    }

    #[test]
    fn prints_much() {
        if let Ok(length) = std::env::var("PRINT_MUCH") {
            println!("{}", "x".repeat(length.parse().unwrap()));
        }
    }
}
