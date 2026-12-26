//! `setup` and `update`, with stand-ins for the programs of the agents and for a release.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::support::Place;

/// Stands in for the program `name` of an agent: writes down its calls in `calls`, prints `list` when it is
/// asked for its plugins, and fails when a call has the word `fails_at`.
fn agent(place: &Place, name: &str, list: &str, fails_at: &str) {
    let calls = place.root.join("calls");
    let calls = calls.display();
    fs::create_dir_all(place.root.join("agents")).unwrap();
    let list_file = place.root.join(format!("{name}.json"));
    fs::write(&list_file, list).unwrap();
    let list_file = list_file.display();
    if cfg!(windows) {
        let text = format!(
            "@echo off\r\n>>\"{calls}\" echo {name} %*\r\nif \"%2\"==\"list\" type \"{list_file}\"\r\n\
             if \"%2\"==\"{fails_at}\" (echo no network 1>&2& exit /b 1)\r\nexit /b 0\r\n"
        );
        fs::write(place.root.join("agents").join(format!("{name}.cmd")), text).unwrap();
    } else {
        let text = format!(
            "#!/bin/sh\necho \"{name} $*\" >> '{calls}'\n[ \"$2\" != list ] || cat '{list_file}'\n\
             [ \"$2\" != '{fails_at}' ] || {{ echo no network >&2; exit 1; }}\n"
        );
        program(&place.root.join("agents").join(name), &text);
    }
}

fn program(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// The stand-ins and what belongs to the system, but no real agents.
fn path(place: &Place) -> std::ffi::OsString {
    let mut folders = vec![place.root.join("agents")];
    if cfg!(windows) {
        let system =
            PathBuf::from(env::var_os("SystemRoot").expect("Windows has one")).join("System32");
        folders.push(system.join("WindowsPowerShell").join("v1.0"));
        folders.push(system);
    } else {
        folders.extend(["/usr/bin", "/bin"].map(PathBuf::from));
    }
    env::join_paths(folders).unwrap()
}

fn run(place: &Place, mut command: Command) -> Output {
    // Not what belongs to the user who runs the tests.
    command.env("CODEX_HOME", place.root.join("codex"));
    command.env("PATH", path(place)).output().expect("it runs")
}

fn calls(place: &Place) -> Vec<String> {
    let text = fs::read_to_string(place.root.join("calls")).unwrap_or_default();
    let lines = text.lines().map(|line| line.trim_end().to_owned());
    lines.filter(|line| !line.contains(" list ")).collect()
}

fn setup(place: &Place, names: &[&str]) -> (Option<i32>, String) {
    let mut command = place.tool();
    command.arg("setup").args(names);
    let output = run(place, command);
    let text = [output.stdout, output.stderr].concat();
    (output.status.code(), String::from_utf8(text).unwrap())
}

#[test]
fn setup_gives_the_plugin_to_every_agent_that_is_here() {
    let place = Place::new();
    agent(&place, "claude", "[]", "nothing");
    agent(&place, "agy", "[]", "nothing");
    let (status, text) = setup(&place, &[]);
    assert_eq!(status, Some(0), "{text}");
    assert!(
        text.contains("Claude Code has the plugin") && text.contains("Antigravity has"),
        "{text}"
    );
    assert!(!text.contains("Codex"), "{text}");
    let expected = [
        "claude plugin marketplace add mateusz28011/machine-lock",
        "claude plugin marketplace update machine-lock",
        "claude plugin install machine-lock@machine-lock",
        "claude plugin update machine-lock@machine-lock",
        "agy plugin install https://github.com/mateusz28011/machine-lock",
    ];
    assert_eq!(calls(&place), expected);
    // It says nothing about the pool, so it makes none.
    assert!(!place.pool.exists());
}

#[test]
fn setup_can_be_for_one_agent() {
    let place = Place::new();
    for name in ["claude", "codex"] {
        agent(&place, name, "[]", "nothing");
    }
    assert_eq!(setup(&place, &["codex"]).0, Some(0));
    let calls = calls(&place);
    assert!(
        calls.len() == 3 && calls.iter().all(|call| call.starts_with("codex ")),
        "{calls:?}"
    );
}

#[test]
fn setup_says_what_the_sandbox_of_codex_needs_and_does_not_do_it() {
    let place = Place::new();
    agent(&place, "codex", "[]", "nothing");
    let config = place.root.join("codex").join("config.toml");
    let (status, text) = setup(&place, &[]);
    assert_eq!(status, Some(0), "{text}");
    assert!(text.contains(&*config.to_string_lossy()), "{text}");
    assert!(!config.exists() && !place.pool.exists());
    // The lines can be used as they are.
    let lines = text
        .lines()
        .skip_while(|line| line.trim() != "[sandbox_workspace_write]");
    let lines: Vec<_> = lines.collect();
    assert_eq!(lines.len(), 2, "{text}");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    for (more, is_told) in [
        ("sandbox_mode = \"workspace-write\"\n".to_owned(), true),
        (
            "[sandbox_workspace_write]\nwritable_roots = []\n".to_owned(),
            true,
        ),
        ("sandbox_mode = \"danger-full-access\"\n".to_owned(), false),
        (lines.join("\n"), false),
    ] {
        fs::write(&config, &more).unwrap();
        let (_, text) = setup(&place, &["codex"]);
        assert_eq!(text.contains("writable_roots"), is_told, "{more}: {text}");
        assert_eq!(fs::read_to_string(&config).unwrap(), more);
    }
}

#[test]
fn setup_can_be_for_those_that_have_the_plugin() {
    let place = Place::new();
    let has_it = r#"[{"id": "machine-lock@machine-lock"}]"#;
    agent(&place, "claude", has_it, "nothing");
    let others = r#"{"installed": [], "available": [{"pluginId": "machine-lock@machine-lock"}]}"#;
    agent(&place, "codex", others, "nothing");
    let (status, text) = setup(&place, &["--installed"]);
    assert_eq!(status, Some(0), "{text}");
    let calls = calls(&place);
    assert!(calls.contains(&"claude plugin update machine-lock@machine-lock".to_owned()));
    assert!(
        calls.iter().all(|call| call.starts_with("claude ")),
        "{calls:?}"
    );
}

#[test]
fn setup_says_what_failed_and_goes_on_with_the_others() {
    let place = Place::new();
    agent(&place, "claude", "[]", "install");
    agent(&place, "agy", "[]", "nothing");
    let (status, text) = setup(&place, &[]);
    assert_eq!(status, Some(1), "{text}");
    let why = "`claude plugin install machine-lock@machine-lock` failed: no network";
    assert!(
        text.contains(why) && text.contains("Antigravity has the plugin"),
        "{text}"
    );
}

#[test]
fn setup_needs_an_agent() {
    let place = Place::new();
    let (status, text) = setup(&place, &[]);
    assert!(
        status == Some(1) && text.contains("none of claude, codex, agy"),
        "{text}"
    );
    let (status, text) = setup(&place, &["codex"]);
    assert!(
        status == Some(1) && text.contains("Codex is not here"),
        "{text}"
    );
    let (status, text) = setup(&place, &["emacs"]);
    assert!(status == Some(2) && text.contains("not emacs"), "{text}");
}

/// The package of this system in a release, with `program` in it.
fn release(place: &Place, program: &Path) -> PathBuf {
    let release = place.root.join("release");
    let (system, architecture) = (env::consts::OS, env::consts::ARCH);
    let target = match system {
        "macos" => format!("{architecture}-apple-darwin"),
        "windows" => "x86_64-pc-windows-msvc".to_owned(),
        _ => format!("{architecture}-unknown-linux-musl"),
    };
    let name = format!("machine-lock-{target}");
    let folder = release.join(&name);
    fs::create_dir_all(&folder).unwrap();
    fs::copy(program, folder.join(program.file_name().unwrap())).unwrap();
    let script = match system {
        // The same way as the installer: cmdlets for this may be missing here as well.
        "windows" => format!(
            "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.IO.Compression.FileSystem; \
             $zip = \"$PWD\\{name}.zip\"; \
             [IO.Compression.ZipFile]::CreateFromDirectory(\"$PWD\\{name}\", $zip, 'Optimal', $true); \
             $bytes = [Security.Cryptography.SHA256]::Create().ComputeHash([IO.File]::ReadAllBytes($zip)); \
             $sum = ([BitConverter]::ToString($bytes) -replace '-').ToLower(); \
             \"$sum  {name}.zip\" | Out-File -Encoding ascii SHA256SUMS"
        ),
        _ => format!(
            "tar -czf {name}.tar.gz {name} && {{ sha256sum *.gz || shasum -a 256 *.gz; }} > SHA256SUMS 2>/dev/null"
        ),
    };
    let (shell, option) = if cfg!(windows) {
        ("powershell.exe", "-Command")
    } else {
        ("sh", "-c")
    };
    let mut command = place.neutral(shell);
    command.args([option, &script]).current_dir(&release);
    let output = run(place, command);
    assert!(output.status.success(), "{output:?}");
    release
}

/// This program in a folder where it was installed.
fn installed(place: &Place) -> PathBuf {
    let folder = place.root.join("bin");
    fs::create_dir(&folder).unwrap();
    let from = PathBuf::from(place.tool().get_program());
    let program = folder.join(from.file_name().unwrap());
    fs::copy(from, &program).unwrap();
    program
}

fn update(place: &Place, program: &Path, release: &Path) -> (Option<i32>, String) {
    let mut command = place.neutral(program);
    command.arg("update").env("MACHINE_LOCK_RELEASE", release);
    // Whatever an installer may want to change for good, it finds here.
    command.env("HOME", &place.root);
    let output = run(place, command);
    let text = [output.stdout, output.stderr].concat();
    (
        output.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

#[cfg(unix)]
#[test]
fn update_replaces_the_program_and_refreshes_the_plugins_that_there_are() {
    let place = Place::new();
    let program_file = installed(&place);
    let newer = place.root.join("machine-lock");
    let calls_file = place.root.join("calls");
    let text = format!(
        "#!/bin/sh\n[ \"$1\" != --version ] || {{ echo machine-lock 99.0.0; exit; }}\n\
         echo \"new $*\" >> '{}'\n",
        calls_file.display()
    );
    program(&newer, &text);
    let (status, text) = update(&place, &program_file, &release(&place, &newer));
    assert_eq!(status, Some(0), "{text}");
    let replaced = format!("machine-lock 99.0.0 replaces {}", env!("CARGO_PKG_VERSION"));
    assert!(text.contains(&replaced), "{text}");
    assert_eq!(fs::read(&program_file).unwrap(), fs::read(&newer).unwrap());
    // The new program does it, because it knows better how.
    assert_eq!(calls(&place), ["new setup --installed"]);
}

#[test]
fn update_says_when_an_agent_does_not_tell_its_plugins() {
    let place = Place::new();
    agent(&place, "claude", "not today", "nothing");
    agent(&place, "codex", r#"{"installed": []}"#, "list");
    let program = installed(&place);
    let (status, text) = update(&place, &program, &release(&place, &program));
    assert_eq!(status, Some(1), "{text}");
    assert!(text.contains("is the newest"), "{text}");
    for call in [
        "claude plugin list --json",
        "codex plugin list --marketplace machine-lock --json",
    ] {
        assert!(text.contains(&format!("`{call}` failed: ")), "{text}");
    }
}

#[test]
fn update_leaves_everything_as_it_is_when_the_new_program_does_not_run() {
    let place = Place::new();
    let program = installed(&place);
    let before = fs::read(&program).unwrap();
    let broken = place.root.join(program.file_name().unwrap());
    fs::write(&broken, "no program").unwrap();
    let (status, text) = update(&place, &program, &release(&place, &broken));
    assert_eq!(status, Some(1), "{text}");
    assert_eq!(fs::read(&program).unwrap(), before);
    // Nothing of the attempt is left beside it.
    let folder = fs::read_dir(program.parent().unwrap()).unwrap();
    assert_eq!(folder.count(), 1);
}

#[test]
fn update_says_when_there_is_nothing_newer() {
    let place = Place::new();
    let program = installed(&place);
    release(&place, &program);
    // A folder can be named from where the call is made.
    let (status, text) = update(&place, &program, Path::new("release"));
    assert_eq!(status, Some(0), "{text}");
    assert!(text.contains("is the newest"), "{text}");
}

#[test]
fn update_leaves_everything_as_it_is_when_the_package_is_damaged() {
    let place = Place::new();
    let program = installed(&place);
    let release = release(&place, &program);
    let before = fs::read(&program).unwrap();
    let sums = fs::read_to_string(release.join("SHA256SUMS")).unwrap();
    let (first, rest) = sums.split_at(1);
    let other = if first == "0" { "1" } else { "0" };
    fs::write(release.join("SHA256SUMS"), format!("{other}{rest}")).unwrap();
    let (status, text) = update(&place, &program, &release);
    assert_eq!(status, Some(1), "{text}");
    assert!(text.contains("nothing was installed"), "{text}");
    assert_eq!(fs::read(&program).unwrap(), before);
}
