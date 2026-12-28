//! `machine-lock hook`, as the programs of agents call it, and the plugin that makes them do so.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::support::Place;

const REASON: &str = "`cargo test` goes through the queue that all agents on this machine share. Call \
    `machine-lock run cargo test --all` instead, in the background if you can. `run` prints a short result \
    when its job has ended, so `| tail` is not needed.";

/// What Claude Code tells before a command. Codex tells the same and more.
pub fn event(command: &str, folder: &Path) -> Value {
    json!({
        "session_id": "1",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": command, "description": "Run it"},
        "cwd": folder,
    })
}

/// What Antigravity tells before a command.
fn antigravity_event(command: &str, folder: &Path) -> Value {
    json!({
        "toolCall": {"id": "1", "name": "run_command", "args": {"CommandLine": command}},
        "stepIdx": 19,
        "hookEventName": "PreToolUse",
        "cwd": "",
        "workspacePaths": [folder],
    })
}

fn subagent_event(folder: &Path) -> Value {
    json!({
        "session_id": "1",
        "hook_event_name": "SubagentStart",
        "agent_id": "a1",
        "agent_type": "general-purpose",
        "cwd": folder,
    })
}

fn assert_subagent_guidance(output: &str) {
    let response = parse(output);
    let hook = &response["hookSpecificOutput"];
    assert_eq!(hook["hookEventName"], "SubagentStart");
    let text = hook["additionalContext"].as_str().expect("guidance");
    for instruction in [
        "machine-lock run",
        "--use",
        "--exclusive",
        "--reason",
        "MACHINE_LOCK_JOBS",
        "short batches",
        "assigned scope",
    ] {
        assert!(
            text.contains(instruction),
            "missing {instruction} in {text}"
        );
    }
}

#[test]
fn subagents_receive_queue_guidance_even_before_a_pool_exists() {
    let place = Place::new();
    let mut event = subagent_event(&place.root);
    assert_subagent_guidance(&place.hook(&event));
    event["turn_id"] = json!("2"); // Codex adds the current turn.
    assert_subagent_guidance(&place.hook(&event));
    assert_eq!(
        place.hook_with(&event.to_string(), &[("MACHINE_LOCK", "off")]),
        ""
    );
    assert!(!place.pool.exists());
}

fn denied(reason: &str) -> Value {
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }})
}

/// What a program answers to an event. It has to end well and to say nothing on stderr, whatever comes.
fn answer(mut command: Command, event: &str) -> String {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.stderr(Stdio::piped()).spawn().expect("a process");
    // Who does not want the event may end before it is written.
    let _ = child.stdin.take().unwrap().write_all(event.as_bytes());
    let output = child.wait_with_output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && errors.is_empty(), "{output:?}");
    let text = String::from_utf8(output.stdout).expect("text");
    text.trim_end().to_owned()
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {text:?}"))
}

impl Place {
    /// A command that finds the program under test in its `PATH`.
    fn with_tool_in_path(&self, mut command: Command) -> Command {
        let folder = self.program().parent().unwrap().to_owned();
        let others = std::env::var_os("PATH").unwrap_or_default();
        let folders = std::iter::once(folder).chain(std::env::split_paths(&others));
        command.env("PATH", std::env::join_paths(folders).unwrap());
        command
    }

    fn program(&self) -> PathBuf {
        self.tool().get_program().into()
    }

    pub fn hook(&self, event: &Value) -> String {
        self.hook_with(&event.to_string(), &[])
    }

    fn hook_with(&self, event: &str, variables: &[(&str, &str)]) -> String {
        let mut command = self.with_tool_in_path(self.tool());
        command.arg("hook").envs(variables.iter().copied());
        answer(command, event)
    }

    /// Makes `folder` a project with this rule.
    fn rule(&self, folder: &str, rule: &str) {
        let folder = self.root.join(folder);
        fs::create_dir_all(folder.join(".git")).unwrap();
        fs::write(
            folder.join(".machine-lock.toml"),
            format!("[commands]\n{rule}\n"),
        )
        .unwrap();
    }
}

#[test]
fn each_program_gets_an_answer_that_it_understands() {
    let place = Place::new();
    place.rule("", "\"cargo test\" = \"--use cores=4\"");
    let heavy = "cd . && cargo test --all 2>&1 | tail -5";
    let call = "cd . && machine-lock run cargo test --all 2>&1";
    let reason = REASON.replace("machine-lock run cargo test --all", call);
    let of_claude = event(heavy, &place.root);
    let mut of_codex = event(heavy, &place.root);
    of_codex["turn_id"] = json!("2");
    of_codex["model"] = json!("some-model");
    let mut of_powershell = event("Write-Host \"a`n\"; cargo test --all", &place.root);
    of_powershell["tool_name"] = json!("PowerShell");
    let its_reason = REASON.replace(
        "`machine-lock run cargo test --all`",
        "`` Write-Host \"a`n\"; machine-lock run cargo test --all ``",
    );
    for (event, reason) in [
        (of_claude, reason.as_str()),
        (of_codex, &reason),
        (of_powershell, &its_reason),
    ] {
        assert_eq!(parse(&place.hook(&event)), denied(reason), "{event}");
    }
    assert_eq!(
        parse(&place.hook(&antigravity_event(heavy, &place.root))),
        json!({"decision": "deny", "reason": reason})
    );
    // On Windows Codex starts PowerShell, although it says Bash.
    let mut of_codex = event("Write-Host \"a`n\"; cargo test", &place.root);
    of_codex["turn_id"] = json!("2");
    assert_eq!(place.hook(&of_codex).is_empty(), !cfg!(windows));
    // No answer leaves the decision to the program. Only Antigravity wants one in any case.
    for light in [
        "cargo build",
        "git commit -m 'cargo test'",
        "machine-lock run cargo test",
    ] {
        assert_eq!(place.hook(&event(light, &place.root)), "", "{light}");
        assert_eq!(
            parse(&place.hook(&antigravity_event(light, &place.root))),
            json!({}),
            "{light}"
        );
    }
}

#[test]
fn an_event_that_is_not_understood_passes() {
    let place = Place::new();
    place.rule("", "\"cargo test\" = \"--exclusive\"");
    let mut patch = event("cargo test", &place.root);
    patch["tool_name"] = json!("apply_patch");
    let mut after = event("cargo test", &place.root);
    after["hook_event_name"] = json!("PostToolUse");
    let mut number = event("", &place.root);
    number["tool_input"]["command"] = json!(7);
    for event in [&patch, &after, &number] {
        assert_eq!(place.hook(event), "", "{event}");
    }
    for text in [
        "",
        "{",
        "null",
        "[]",
        "7",
        "{}",
        "cargo test",
        "{\"tool_input\":[]}",
    ] {
        assert_eq!(place.hook_with(text, &[]), "", "{text}");
    }
    for call in [json!({}), json!(1), json!({"args": {"Path": "/x"}})] {
        let answer = place.hook(&json!({"toolCall": call}));
        assert_eq!(parse(&answer), json!({}), "{call}");
    }
}

#[test]
fn rules_that_cannot_be_read_let_everything_pass() {
    let place = Place::new();
    let test = event("cargo test", &place.root);
    place.rule("", "\"cargo test\" = \"--use");
    assert_eq!(place.hook(&test), "");
    place.rule("", "\"cargo test\" = \"--exclusive\"");
    assert_ne!(place.hook(&test), "");
    fs::create_dir(&place.pool).unwrap();
    fs::write(place.pool.join("settings.toml"), "[commands").unwrap();
    assert_eq!(place.hook(&test), "");
}

#[test]
fn it_makes_no_pool() {
    let place = Place::new();
    place.rule("", "\"cargo test\" = \"--exclusive\"");
    for command in ["ls", "cargo test"] {
        place.hook(&event(command, &place.root));
        place.hook(&antigravity_event(command, &place.root));
    }
    assert!(!place.pool.exists());
}

#[test]
fn the_rules_count_of_the_folder_in_which_the_command_runs() {
    let place = Place::new();
    place.rule(
        "api",
        "\"make\" = \"--exclusive\"\n\"cargo test\" = \"--use none\"",
    );
    place.rule("web", "\"npm test\" = \"--use cores=1\"");
    let (api, web) = (place.root.join("api"), place.root.join("web"));
    let nowhere = Path::new("somewhere");
    let is_refused = |command: &str, folder: &Path| !place.hook(&event(command, folder)).is_empty();
    assert!(is_refused("make", &api));
    assert!(!is_refused("make", &web));
    assert!(!is_refused("make", nowhere));
    assert!(is_refused("cd ../api && make", &web));
    assert!(is_refused("cd -- ../api && make", &web));
    assert!(is_refused("cd -P ../api && make", &web));
    assert!(is_refused("cd -L -- ../api && make", &web));
    assert!(!is_refused("(cd ../api && ls) && make", &web));
    let absolute = format!("cd '{}' && npm test", web.display());
    assert!(is_refused(&absolute, &api));
    // The settings of the pool say it for all projects, and a project can say otherwise.
    place.set("commands.cargo test", "--use slots=1");
    assert!(is_refused("cargo test", &web));
    assert!(is_refused("cargo test", nowhere));
    assert!(!is_refused("cargo test", &api));
    // A project that says nothing about the need leaves that to the pool.
    place.rule("web", "\"cargo test\" = \"--label unit\"");
    assert!(is_refused("cargo test", &web));
    place.set("commands.cargo test", "--use none");
    assert!(!is_refused("cargo test", &web));
}

#[test]
fn what_only_starts_another_program_is_a_setting() {
    let place = Place::new();
    place.rule("", "\"make\" = \"--exclusive\"");
    let command = event("my-timer -v make", &place.root);
    assert_eq!(place.hook(&command), "");
    place.set("rules.wrappers", "[\"my-timer\"]");
    let answer = place.hook(&command);
    let call = "`machine-lock run my-timer -v make`";
    assert!(answer.contains(call), "{answer}");
}

#[test]
fn everything_passes_where_the_queue_is_switched_off() {
    let place = Place::new();
    place.rule("", "\"make\" = \"--exclusive\"");
    let make = event("make", &place.root).to_string();
    assert_ne!(place.hook_with(&make, &[]), "");
    assert_eq!(place.hook_with(&make, &[("MACHINE_LOCK", "off")]), "");
}

fn repository() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn manifest(name: &str) -> Value {
    parse(&fs::read_to_string(repository().join(name)).expect(name))
}

#[test]
fn the_plugin_has_the_version_of_the_program() {
    for name in [
        ".claude-plugin/plugin.json",
        ".antigravity-plugin/plugin.json",
    ] {
        let manifest = manifest(name);
        assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"), "{name}");
        assert_eq!(manifest["name"], "machine-lock", "{name}");
    }
    // One here would be a third that somebody can forget, and it would win or lose silently.
    let entry = &manifest(".claude-plugin/marketplace.json")["plugins"][0];
    assert_eq!(entry["name"], "machine-lock");
    assert_eq!(entry["version"], Value::Null);
}

/// A line of the plugin: what `file` has for `tool` in this field.
fn line(file: &str, group: &str, tool: &str, field: &str) -> String {
    let hooks = &manifest(file)[group]["PreToolUse"];
    let mut hooks = hooks.as_array().expect("hooks").iter();
    let hook = hooks.find(|hook| hook["matcher"] == tool).expect(tool);
    hook["hooks"][0][field].as_str().expect(field).to_owned()
}

/// A command that runs a line of the plugin in `folder`. Only with `has_tool` there is a `machine-lock` in
/// its `PATH`.
fn run_line(place: &Place, shell: &[&str], line: &str, folder: &Path, has_tool: bool) -> Command {
    let mut command = place.neutral(shell[0]);
    command.args(&shell[1..]).current_dir(folder);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(&mut command, line);
    #[cfg(unix)]
    command.arg(line);
    let home = place.root.join("a home");
    command.env("HOME", &home).env("LOCALAPPDATA", &home);
    command.env("CLAUDE_PLUGIN_ROOT", repository());
    command.env("MACHINE_LOCK_DIR", &place.pool);
    if has_tool {
        return place.with_tool_in_path(command);
    }
    #[cfg(unix)]
    command.env("PATH", "/usr/bin:/bin");
    // Cargo puts the folder of the program under test into the `PATH` of its tests there.
    #[cfg(windows)]
    command.env("PATH", system_folders());
    command
}

#[test]
fn the_plugin_delivers_subagent_guidance_and_fails_open_without_the_program() {
    let place = Place::new();
    let event = subagent_event(&place.root).to_string();
    let config = manifest("hooks/hooks.json");
    let entry = &config["hooks"]["SubagentStart"][0];
    assert_eq!(entry["matcher"], Value::Null, "applies to any agent type");
    let hook = &entry["hooks"][0];
    let (shell, line) = if cfg!(windows) {
        (
            ["cmd.exe", "/C"],
            format!("\"{}\"", hook["commandWindows"].as_str().unwrap()),
        )
    } else {
        (
            ["/bin/sh", "-c"],
            hook["command"].as_str().unwrap().to_owned(),
        )
    };
    let result = |has_tool| {
        let command = run_line(&place, &shell, &line, &place.root, has_tool);
        answer(command, &event)
    };
    assert_subagent_guidance(&result(true));
    assert_eq!(result(false), "");
}

#[cfg(windows)]
fn system_folders() -> String {
    let system = std::env::var("SystemRoot").unwrap() + "\\System32";
    format!("{system};{system}\\WindowsPowerShell\\v1.0")
}

#[cfg(unix)]
#[test]
fn the_plugin_asks_the_program_and_lets_everything_pass_without_it() {
    use std::os::unix::fs::PermissionsExt;

    let place = Place::new();
    place.rule("", "\"cargo test\" = \"--exclusive\"");
    let event = event("cargo test --all", &place.root).to_string();
    let its_event = antigravity_event("cargo test --all", &place.root).to_string();
    let line_of_both = line("hooks/hooks.json", "hooks", "Bash", "command");
    let its_line = line("hooks.json", "machine-lock", "run_command", "command");
    let sh = ["/bin/sh", "-c"];
    // A program that comes with a repository must not run because an agent works there.
    let planted = place.root.join("machine-lock");
    fs::write(&planted, "#!/bin/sh\necho planted\n").unwrap();
    fs::set_permissions(&planted, fs::Permissions::from_mode(0o755)).unwrap();
    let answer_to_both = |has_tool| {
        let command = run_line(&place, &sh, &line_of_both, &place.root, has_tool);
        answer(command, &event)
    };

    assert_eq!(parse(&answer_to_both(true)), denied(REASON));
    let command = run_line(&place, &sh, &its_line, repository(), true);
    assert_eq!(
        parse(&answer(command, &its_event)),
        json!({"decision": "deny", "reason": REASON})
    );
    assert_eq!(answer_to_both(false), "");

    // The `PATH` of a desktop app may lack the folder of the installer. Then the agent gets a call that
    // works all the same.
    let folder = place.root.join("a home/.local/bin");
    fs::create_dir_all(&folder).unwrap();
    fs::copy(place.program(), folder.join("machine-lock")).unwrap();
    let call = format!("`\"{}/machine-lock\" run", folder.display());
    let reason = REASON.replace("`machine-lock run", &call);
    assert_eq!(parse(&answer_to_both(false)), denied(&reason));
}

/// Its line says on stderr that there is no `machine-lock`, which Antigravity only writes to its log.
#[test]
fn antigravity_gets_an_answer_without_the_program_too() {
    let place = Place::new();
    let line = line("hooks.json", "machine-lock", "run_command", "command");
    let shell = match cfg!(windows) {
        true => ["cmd.exe", "/C"],
        false => ["/bin/sh", "-c"],
    };
    let mut command = run_line(&place, &shell, &line, repository(), false);
    let output = command.stdin(Stdio::null()).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let answer = String::from_utf8(output.stdout).unwrap();
    assert_eq!(parse(&answer), json!({}));
}

#[cfg(windows)]
#[test]
fn the_plugin_asks_the_program_and_lets_everything_pass_without_it() {
    let place = Place::new();
    place.rule("", "\"cargo test\" = \"--exclusive\"");
    let mut event = event("cargo test --all", &place.root);
    event["tool_name"] = json!("PowerShell");
    let event = event.to_string();
    let its_event = antigravity_event("cargo test --all", &place.root).to_string();
    let cmd = ["cmd.exe", "/D", "/C"];
    let powershell = [
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
    ];
    // Codex puts its line into quotes.
    let of_codex = line("hooks/hooks.json", "hooks", "Bash", "commandWindows");
    let of_codex = format!("\"{of_codex}\"");
    let of_claude = line("hooks/hooks.json", "hooks", "PowerShell", "command");
    let its_line = line("hooks.json", "machine-lock", "run_command", "command");
    // A program that comes with a repository must not run because an agent works there.
    fs::write(place.root.join("machine-lock.cmd"), "@echo planted\r\n").unwrap();
    let command = run_line(&place, &cmd, "machine-lock hook", &place.root, true);
    assert_eq!(answer(command, &event), "planted", "cmd looks there first");
    let lines = [(&cmd[..], &of_codex), (&powershell[..], &of_claude)];
    let answer_to = |(shell, line): (&[&str], &String), has_tool| {
        let command = run_line(&place, shell, line, &place.root, has_tool);
        answer(command, &event)
    };
    for line in lines {
        assert_eq!(parse(&answer_to(line, true)), denied(REASON), "{line:?}");
        assert_eq!(answer_to(line, false), "", "{line:?}");
    }
    let command = run_line(&place, &cmd, &its_line, &place.root, true);
    assert_eq!(
        parse(&answer(command, &its_event)),
        json!({"decision": "deny", "reason": REASON})
    );

    // Where the installer puts it, a desktop app may not find it in its `PATH`.
    let folder = place.root.join("a home\\Programs\\machine-lock");
    fs::create_dir_all(&folder).unwrap();
    fs::copy(place.program(), folder.join("machine-lock.exe")).unwrap();
    let program = folder.join("machine-lock.exe").display().to_string();
    let call = format!("`& \"{}\" run", program.replace('\\', "/"));
    let reason = REASON.replace("`machine-lock run", &call);
    for line in lines {
        assert_eq!(parse(&answer_to(line, false)), denied(&reason), "{line:?}");
    }
}
