//! What a project and the settings say about a command, and `explain`.

use std::fs;
use std::path::Path;

use crate::support::{Job, Place};

fn write_rules(folder: &Path, rules: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(
        folder.join(".machine-lock.toml"),
        format!("[commands]\n{rules}\n"),
    )
    .unwrap();
}

fn explain_in(place: &Place, folder: &Path, args: &[&str]) -> String {
    let mut command = place.tool();
    command.current_dir(folder).arg("explain").args(args);
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn the_nearest_place_that_says_something_wins() {
    let place = Place::with("resources.cores 8\ncommands.make --use cores=1 --priority 1");
    let repository = place.root.join("repository");
    let package = repository.join("package");
    fs::create_dir_all(repository.join(".git")).unwrap();
    write_rules(&place.root, "'make all' = '--use cores=2'"); // above the repository
    write_rules(
        &repository,
        "make = '--use cores=3'\n'make test' = '--use cores=4'",
    );
    write_rules(
        &package,
        "'make test' = '--timeout 5m'\n'cargo bench' = '--exclusive'",
    );
    let file = |folder: &Path| folder.join(".machine-lock.toml").display().to_string();

    let settings = place.pool.join("settings.toml").display().to_string();
    let default = "the default".to_owned();
    #[rustfmt::skip]
    let cases = [
        (&package, &["cargo", "bench", "--all"][..], "exclusive", format!("\"cargo bench\" in {}", file(&package))),
        (&package, &["cargo", "test"], "slots=1", default),
        (&package, &["make", "all"], "cores=3", format!("\"make\" in {}", file(&repository))),
        // The rule of the package is the nearest one, and says nothing about what it needs.
        (&package, &["make", "test"], "cores=1", format!("\"make\" in {settings}")),
        (&repository, &["make", "test"], "cores=4", format!("\"make test\" in {}", file(&repository))),
        (&place.root, &["make", "all"], "cores=2", format!("\"make all\" in {}", file(&place.root))),
        (&place.root, &["make"], "cores=1", format!("\"make\" in {settings}")),
        (&package, &["--use", "gpu", "make", "all"], "gpu=1", "the command line".to_owned()),
    ];
    for (folder, command, need, source) in cases {
        let text = explain_in(&place, folder, command);
        let first = text.lines().next().unwrap();
        assert_eq!(
            first,
            format!("asks for    {need}  ({source})"),
            "{command:?}"
        );
    }
    let text = explain_in(&place, &package, &["make", "test"]);
    let timeout = format!("timeout     5m  (\"make test\" in {})", file(&package));
    assert!(text.contains(&timeout), "{text}");
    let priority = format!("priority    1  (\"make\" in {settings})");
    assert!(text.contains(&priority), "{text}");
    assert!(
        text.ends_with("now         it would start at once\n"),
        "{text}"
    );
}

#[test]
fn a_rule_decides_how_a_command_runs() {
    let place = Place::with("slots 2");
    let program = place.helper("go", "ruled").remove(0);
    let rule = format!("'{}' = '--exclusive --label timing'", program.display());
    write_rules(&place.root, &rule);
    let ruled = place.hold(&[], "ruled");
    let record = place.record("ruled").unwrap();
    assert_eq!(record["need"], "exclusive");
    assert_eq!(record["label"], "timing");
    // The command line comes before it.
    let (mut other, _) = place.queue_up(&["--use", "slots=1"], "go", "other");
    assert_eq!(place.record("other").unwrap()["need"]["use"]["slots"], 1);
    place.let_go("ruled", ruled);
    other.succeed();
}

#[test]
fn a_wrong_rule_is_refused_with_its_file() {
    let place = Place::new();
    write_rules(&place.root, "make = '--quick'");
    let errors = place.refused(&["some-program"], 2);
    let file = place.root.join(".machine-lock.toml");
    let expected = format!(
        "machine-lock: cannot use {}: \"make\" is wrong: unknown option --quick\n",
        file.display()
    );
    assert_eq!(errors, expected);
}

#[test]
fn explain_says_what_a_command_would_wait_for_and_runs_nothing() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut second, _) = place.queue_up(&[], "go", "second");
    let mut command = place.tool();
    command.args(["explain", "--priority", "3"]);
    command.args(place.helper("go", "never"));
    let output = command.output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let expected =
        "now         it would wait · 0 ahead · needs slots=1, 0 of 1 free · in the way: 1\n";
    assert!(text.ends_with(expected), "{text}");
    assert_eq!(place.records().len(), 2);
    let text = place.ask(&["explain", "--try", "x"]);
    let expected = "now         it would end at once with status 4 · 1 ahead · ";
    assert!(text.contains(expected), "{text}");
    let refused = place.refused(&["explain", "--use", "slots=2", "x"], 2);
    assert!(refused.contains("it asks for slots=2"), "{refused}");

    let mut inside = place.tool();
    inside.env(
        "MACHINE_LOCK_INSIDE",
        place.told("first", "MACHINE_LOCK_INSIDE"),
    );
    let output = inside.args(["explain", "x"]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.ends_with("it would run at once, inside command 1\n"),
        "{text}"
    );
    place.let_go("first", first);
    second.succeed();
    assert!(!place.has("never", "started"));
}

#[test]
fn a_command_in_a_folder_that_is_gone_still_runs() {
    if cfg!(windows) {
        return; // A folder cannot be removed there while a program is in it.
    }
    let place = Place::new();
    let folder = place.root.join("gone");
    fs::create_dir(&folder).unwrap();
    let mut command = place.neutral("sh");
    command
        .current_dir(&folder)
        .env("MACHINE_LOCK_DIR", &place.pool);
    command.args(["-c", "rmdir \"$PWD\" && exec \"$@\"", "sh"]);
    command.arg(place.tool().get_program());
    command.args(place.helper("go", "homeless"));
    Job::new(command).succeed();
    assert!(place.has("homeless", "done"));
}
