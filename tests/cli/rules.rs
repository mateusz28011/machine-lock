//! What a project and the settings say about a command, and `explain`.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::hook::event;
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
fn an_explicit_none_keeps_its_source_even_when_the_default_is_also_none() {
    let place = Place::with("defaults.run_limit none\ncommands.make --priority 3");
    let show = |args: &[&str]| explain_in(&place, &place.root, args);
    let default = show(&["run", "make"]);
    assert!(
        default.contains("run limit   none  (the default)"),
        "{default}"
    );
    write_rules(&place.root, "make = '--run-limit none'");
    let project = show(&["run", "make"]);
    assert!(
        project.contains("run limit   none  (\"make\" in "),
        "{project}"
    );
    assert!(
        project.contains("priority    3  (\"make\" in "),
        "{project}"
    );
    let explicit = show(&["run", "--run-limit", "none", "make"]);
    assert!(
        explicit.contains("run limit   none  (the command line)"),
        "{explicit}"
    );
}

#[test]
fn a_command_has_the_same_rule_however_it_is_started() {
    let place = Place::with("resources.cores 8");
    let repository = place.root.join("repository");
    let package = repository.join("package");
    fs::create_dir_all(repository.join(".git")).unwrap();
    fs::create_dir_all(&package).unwrap();
    write_rules(
        &repository,
        "'yarn test' = '--use cores=2'\n'scripts/test.sh' = '--use cores=3'",
    );
    let script = repository.join("scripts").join("test.sh");
    let script = script.to_str().unwrap();
    let file = repository.join(".machine-lock.toml");
    let (test, own_script) = ("yarn test", "scripts/test.sh");
    #[rustfmt::skip]
    let cases: &[(&Path, &[&str], &str)] = &[
        (&repository, &["yarn", "test", "--all"], test),
        (&repository, &["CI=true", "yarn", "test"], test),
        (&repository, &["env", "CI=true", "yarn", "test"], test),
        (&repository, &["timeout", "900", "yarn", "test"], test),
        (&repository, &["caffeinate", "-i", "yarn", "test"], test),
        (&repository, &["nice", "-n", "5", "yarn", "test"], test),
        (&repository, &["sh", "-c", "cd package && yarn test"], test),
        (&repository, &["scripts/test.sh"], own_script),
        (&repository, &["./scripts/test.sh", "--all"], own_script),
        (&repository, &[script], own_script),
        (&repository, &["bash", "scripts/test.sh"], own_script),
        (&repository, &["bash", "-x", script], own_script),
        (&repository, &["python3", "./scripts/test.sh"], own_script),
        (&repository, &["env", "CI=true", "bash", "scripts/test.sh"], own_script),
        (&package, &["../scripts/test.sh"], own_script),
        (&package, &["sh", "-c", "cd .. && time ./scripts/test.sh"], own_script),
        // These are other files.
        (&package, &["./scripts/test.sh"], ""),
        (&package, &["scripts/test.sh"], ""),
        (&package, &["bash", "scripts/test.sh"], ""),
        (&repository, &["bash", "-n", "scripts/test.sh"], ""),
        (&repository, &["cat", "scripts/test.sh"], ""),
        (&repository, &["yarn", "build"], ""),
    ];
    for (folder, words, key) in cases {
        let need = match *key {
            "" => "slots=1  (the default)".to_owned(),
            key => {
                let cores = if key == test { 2 } else { 3 };
                format!("cores={cores}  (\"{key}\" in {})", file.display())
            }
        };
        let explained = explain_in(&place, folder, words);
        let first = explained.lines().next().unwrap();
        assert_eq!(first, format!("asks for    {need}"), "{words:?}");
        // The hook hears the same as a text.
        let quoted = words.iter().map(|word| match word.contains(' ') {
            true => format!("'{word}'"),
            false => (*word).to_owned(),
        });
        let text = quoted.collect::<Vec<_>>().join(" ");
        let answer = place.hook(&event(&text, folder));
        match *key {
            "" => assert_eq!(answer, "", "{text}"),
            key => assert!(
                answer.contains(&format!("`{key}` goes")),
                "{text}: {answer}"
            ),
        }
    }
}

#[test]
fn a_file_in_the_settings_counts_as_it_is_typed_in_every_folder() {
    let place = Place::with("resources.cores 8\ncommands../build.sh --use cores=3");
    let package = place.root.join("package");
    fs::create_dir_all(&package).unwrap();
    fs::create_dir(place.root.join(".git")).unwrap();
    write_rules(&place.root, "'./build.sh' = '--use none'");
    for (folder, need) in [(&place.root, "none"), (&package, "cores=3")] {
        let text = explain_in(&place, folder, &["./build.sh"]);
        assert!(
            text.starts_with(&format!("asks for    {need}  (")),
            "{text}"
        );
    }
}

#[test]
fn variables_in_front_are_for_the_command() {
    let place = Place::with("slots 2");
    let program = place.helper("go", "x").remove(0);
    let rule = format!("'{}' = '--use slots=2'", program.display());
    write_rules(&place.root, &rule);
    for (name, options) in [
        ("wrapped", &["--label", "a"][..]),
        ("job", &["run", "--label", "a"]),
    ] {
        let mut command = place.tool();
        command.args(options).args(["OTHER=", "OWN_JOBS=a=b c"]);
        command.args(place.helper("go", name));
        Job::new(command).succeed();
        assert_eq!(place.told(name, "OWN_JOBS"), "a=b c", "{name}");
    }
    let jobs: Value = serde_json::from_str(&place.ask(&["status", "--recent", "--json"])).unwrap();
    let job = &jobs["ended"][0];
    assert_eq!(job["need"]["use"]["slots"], 2, "{jobs}");

    // `--` in front keeps a program with such a name.
    let errors = place.refused(&["--", "OWN_JOBS=1", "x"], 127);
    assert!(errors.contains("OWN_JOBS=1"), "{errors}");
    let errors = place.refused(&["run", "OWN_JOBS=1"], 2);
    assert!(errors.contains("no command given"), "{errors}");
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

#[test]
fn a_rule_that_asks_for_more_than_this_machine_has_takes_all_of_it() {
    // The number of jobs must not depend on the memory of the machine that runs this.
    let place = Place::with("resources.cores 8\nresources.memory 64\njobs.memory 0.01");
    let program = place.helper("go", "ruled").remove(0);
    let rule = |need: &str| {
        let rule = format!("[commands]\n'{}' = '--use {need}'\n", program.display());
        fs::write(place.root.join(".machine-lock.toml"), rule).unwrap();
    };
    rule("cores=12");
    let mut wrapped = place.start(&[], "hold", "ruled");
    place.wait_for("ruled", "started");
    // It has all of them, and is told that number.
    assert_eq!(place.told("ruled", "MACHINE_LOCK_JOBS"), "8");
    let (mut other, report) = place.queue_up(&["--use", "cores=1"], "go", "other");
    assert!(report.contains("all of cores is taken"), "{report}");
    place.release("ruled");
    wrapped.succeed();
    other.succeed();
    let note = "asks for cores=12, and takes all 8 there are\n";
    assert!(wrapped.messages.contains(note), "{}", wrapped.messages);
    let answer = place.run(&[], "go", "job").output().unwrap();
    let answer = String::from_utf8_lossy(&answer.stdout).into_owned();
    assert!(
        answer.contains(note) && answer.contains("passed"),
        "{answer}"
    );
    // On the command line it is a mistake.
    let mut never = place.start(&["--use", "cores=12"], "go", "never");
    never.exit_with(2);

    // What nobody has set up is there once, for those with a rule.
    rule("simulator=1");
    let first = place.hold(&[], "first");
    let (mut second, report) = place.queue_up(&[], "go", "second");
    assert!(
        report.contains("needs simulator=1, 0 of 1 free"),
        "{report}"
    );
    place.assert_waits("second");
    place.let_go("first", first);
    second.succeed();
    let hint = "so that counts as 1; machine-lock set resources.simulator N";
    assert!(second.messages.contains(hint), "{}", second.messages);
    let mut never = place.start(&["--use", "simulator=1"], "go", "never");
    never.exit_with(2);
    let reason = "there is no resource named simulator";
    assert!(never.messages.contains(reason), "{}", never.messages);
    assert!(!place.has("never", "started"));
}

#[test]
fn the_program_of_a_virtual_environment_has_the_rule_of_its_name() {
    let place = Place::new();
    let rules = "pytest = \"--use cores=3\"\nvitest = \"--use cores=2\"\n";
    write_rules(&place.root, rules);
    let of = |program: &str| {
        let answer = place.ask(&["explain", program, "tests"]);
        answer.lines().next().unwrap().to_owned()
    };
    let bin = format!(
        "env{}bin{}",
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR
    );
    fs::create_dir_all(place.root.join(&bin)).unwrap();
    let program = format!("{bin}pytest");
    assert!(of(&program).ends_with("(the default)"), "{}", of(&program));
    fs::write(place.root.join("env/pyvenv.cfg"), "").unwrap();
    assert!(of(&program).contains("cores=3"), "{}", of(&program));
    let example = program.replace("bin", "examples");
    assert!(of(&example).ends_with("(the default)"), "{}", of(&example));
    let program = "node_modules/.bin/vitest".replace('/', std::path::MAIN_SEPARATOR_STR);
    assert!(of(&program).contains("cores=2"), "{}", of(&program));
}

#[test]
fn a_rule_without_a_need_keeps_the_default_beside_a_command_that_asks_for_nothing() {
    let place = Place::with("slots 0\ncommands.prepare --use none\ncommands.check --priority 5");
    let text = place.refused(&["run", "--try", "sh", "-c", "prepare && check"], 4);
    assert!(text.contains("the queue is paused"), "{text}");

    let text = place.ask(&["explain", "sh", "-c", "prepare && check"]);
    assert!(
        text.starts_with("asks for    slots=1  (the default)"),
        "{text}"
    );
    assert!(text.contains("priority    5 "), "{text}");
}

#[test]
fn commands_of_one_text_keep_the_cores_that_go_with_a_slot() {
    let place = Place::with("resources.cores 12\nslots 2");
    let rules =
        "[commands]\nmake = '--use slots=1'\nlint = '--use cores=1'\nbig = '--use cores=9'\n";
    fs::write(place.root.join(".machine-lock.toml"), rules).unwrap();
    for (text, expected) in [
        ("make && lint", "cores=6,slots=1 "),
        ("lint; make", "cores=6,slots=1 "),
        ("make && big", "cores=9,slots=1 "),
        ("make && make", " slots=1 "),
        ("lint && big", " cores=9 "),
    ] {
        let answer = place.ask(&["explain", "sh", "-c", text]);
        let need = answer.lines().next().unwrap();
        assert!(need.contains(expected), "{text}: {need}");
    }
}
