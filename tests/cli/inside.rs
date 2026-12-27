//! What a command is told, and a machine-lock inside another one.

use std::fs;

use crate::support::{Job, Place};

#[test]
fn a_command_is_told_its_number_and_its_share_of_the_jobs() {
    let place = Place::with("resources.cores 8\nslots 4\nresources.memory 64");
    // The machine under test may have little memory, which limits the share.
    let most: u64 = place.explain_jobs(&["--exclusive"]);
    let variables = [
        "MACHINE_LOCK_JOBS",
        "CMAKE_BUILD_PARALLEL_LEVEL",
        "CARGO_BUILD_JOBS",
        "PYTEST_XDIST_AUTO_NUM_WORKERS",
    ];
    for (number, (options, jobs)) in [
        (&[][..], 4.min(most)), // twice a quarter of the cores
        (&["--use", "slots=1,cores=3"], 3),
        (&["--exclusive"], most),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("told{number}");
        let mut command = place.tool();
        command.env("MACHINE_LOCK_REQUESTER", std::process::id().to_string());
        command.args(options).args(place.helper("go", &name));
        Job::new(command).succeed();
        let held = format!("{}:{}", number + 1, place.pool.display());
        assert_eq!(place.told(&name, "MACHINE_LOCK_INSIDE"), held);
        for variable in variables {
            assert_eq!(place.told(&name, variable), jobs.to_string(), "{variable}");
        }
        assert_eq!(
            place.told(&name, "MACHINE_LOCK_REQUESTER"),
            "",
            "not passed on"
        );
    }
}

#[test]
fn the_variables_are_a_setting_and_never_replace_what_the_caller_set() {
    let place = Place::with("jobs.variables OWN_JOBS,CARGO_BUILD_JOBS");
    let mut command = place.tool();
    command
        .env("CARGO_BUILD_JOBS", "77")
        .args(["--use", "cores=1"]);
    command.args(place.helper("go", "told"));
    Job::new(command).succeed();
    for (variable, value) in [
        ("MACHINE_LOCK_JOBS", "1"),
        ("OWN_JOBS", "1"),
        ("CARGO_BUILD_JOBS", "77"),
        ("CMAKE_BUILD_PARALLEL_LEVEL", ""),
    ] {
        assert_eq!(place.told("told", variable), value, "{variable}");
    }
}

/// `machine-lock OUTER machine-lock INNER helper go NAME`
fn nested(place: &Place, outer: &[&str], inner: &[&str], name: &str) -> Job {
    let mut command = place.tool();
    command.args(outer).arg(place.tool().get_program());
    command.args(inner).args(place.helper("go", name));
    Job::new(command)
}

#[test]
fn an_inner_call_runs_at_once_if_the_outer_one_has_enough() {
    let place = Place::with("resources.cores 8\nslots 1");
    let cases: [(&[&str], &[&str], i32); 8] = [
        (&[], &[], 0),
        (&["--use", "cores=1"], &[], 0),
        (&["--exclusive"], &["--use", "cores=8,gpu=1"], 0),
        (&["--use", "cores=6"], &["--use", "cores=6"], 0),
        (&["--use", "cores=6"], &["--use", "cores=7"], 2),
        (&["--use", "cores=6"], &["--use", "gpu"], 2),
        (&["--all", "cores"], &["--exclusive"], 2),
        (&[], &["--exclusive"], 2),
    ];
    for (number, (outer, inner, expected)) in cases.into_iter().enumerate() {
        let name = format!("inner{number}");
        let mut job = nested(&place, outer, inner, &name);
        job.exit_with(expected);
        assert_eq!(place.has(&name, "started"), expected == 0);
        assert!(!job.messages.contains("waiting"), "{}", job.messages);
        let refused = format!("inside command {}, which has only", number + 1);
        assert_eq!(
            job.messages.contains(&refused),
            expected == 2,
            "{}",
            job.messages
        );
    }
}

#[test]
fn a_rule_of_the_project_is_a_request_of_an_inner_call_and_the_default_is_none() {
    let place = Place::with("defaults.use exclusive");
    nested(&place, &["--use", "cores=1"], &[], "default").succeed();
    let program = place.helper("go", "ruled").remove(0);
    // A quoted key in one kind of quotes that leaves the backslashes of Windows alone.
    let rule = format!("[commands]\n'{}' = '--exclusive'\n", program.display());
    fs::write(place.root.join(".machine-lock.toml"), rule).unwrap();
    let mut ruled = nested(&place, &["--use", "cores=1"], &[], "ruled");
    ruled.exit_with(2);
    assert!(
        ruled
            .messages
            .contains(".machine-lock.toml), but it runs inside command 2"),
        "{}",
        ruled.messages
    );
    assert!(!place.has("ruled", "started"));
}

#[test]
fn a_slot_has_its_share_of_the_cores_also_for_what_runs_inside() {
    let place = Place::with("resources.cores 12\nslots 2");
    nested(&place, &[], &["--use", "cores=6"], "fits").succeed();
    let mut inner = nested(&place, &[], &["--use", "cores=7"], "never");
    inner.exit_with(2);
    let expected = "inside command 2, which has only slots=1, and with that cores=6;";
    assert!(inner.messages.contains(expected), "{}", inner.messages);
    assert!(!place.has("never", "started"));
}

#[test]
fn more_than_there_is_is_refused_inside_too() {
    let place = Place::with("resources.cores 8");
    let mut inner = nested(
        &place,
        &["--use", "cores=8"],
        &["--use", "cores=100"],
        "never",
    );
    inner.exit_with(2);
    let expected = "it asks for cores=100, and there are only 8";
    assert!(inner.messages.contains(expected), "{}", inner.messages);
    assert!(!place.has("never", "started"));
}

#[test]
fn a_slot_and_cores_are_the_same_machine() {
    let place = Place::with("resources.cores 12\nslots 2");
    let ordinary = place.hold(&[], "ordinary");
    let big = place.hold(&["--use", "cores=4"], "big");
    let (mut second, report) = place.queue_up(&[], "go", "second");
    let why = "needs cores=6 for slots=1, 2 of 12 free · in the way: 1, 2\n";
    assert!(report.contains(why), "{report}");
    place.let_go("big", big);
    second.succeed();
    place.let_go("ordinary", ordinary);
}

#[test]
fn the_number_of_another_pool_or_of_a_command_that_is_gone_does_not_count() {
    let place = Place::with("slots 1");
    place.start(&[], "go", "gone").succeed();
    let first = place.hold(&[], "first");
    let real = place.told("first", "MACHINE_LOCK_INSIDE");
    let start = |held: &str, name: &str| {
        let mut command = place.tool();
        command.env("MACHINE_LOCK_INSIDE", held);
        command.args(place.helper("go", name));
        Job::new(command)
    };
    let mut inner = start(&real, "inner");
    inner.succeed();
    assert_eq!(inner.messages, "", "the real number counts");
    // Also beside one of a command that is gone, and that is no longer said to be around it.
    let mut inner = start(&real.replacen("2:", "2,1:", 1), "beside");
    inner.succeed();
    assert_eq!(inner.messages, "");

    let mut waiter = start(&place.told("gone", "MACHINE_LOCK_INSIDE"), "waiter0");
    waiter.waits();
    let waiting = format!("{}:{}", place.id("waiter0"), place.pool.display());
    let mut waiters = vec![waiter];
    let others = [
        format!("{real}.other"),
        format!(":{}", place.pool.display()),
        "2".to_owned(),
        // One that waits itself has nothing to give.
        waiting,
    ];
    for (number, held) in others.iter().enumerate() {
        let mut waiter = start(held, &format!("waiter{}", number + 1));
        waiter.waits();
        waiters.push(waiter);
    }
    place.let_go("first", first);
    waiters.iter_mut().for_each(Job::succeed);
    place.assert_order("first", "waiter0");
}

#[test]
fn an_inner_call_finds_the_pool_under_another_name() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let link = place.root.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&place.pool, &link).unwrap();
    // A link to a directory needs a special right on Windows.
    let names = [place.pool.join("."), link];
    let names = &names[..if cfg!(unix) { 2 } else { 1 }];
    for (number, name) in names.iter().enumerate() {
        let mut command = place.tool();
        command.env(
            "MACHINE_LOCK_INSIDE",
            place.told("first", "MACHINE_LOCK_INSIDE"),
        );
        command.env("MACHINE_LOCK_DIR", name).arg("--try");
        command.args(place.helper("go", &format!("inner{number}")));
        Job::new(command).succeed();
    }
    place.let_go("first", first);
}

#[test]
fn an_inner_call_is_refused_if_nobody_knows_what_the_outer_one_has() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let record = place.requests().join("1.json");
    fs::write(&record, "half a rec").unwrap();
    let mut command = place.tool();
    command.env(
        "MACHINE_LOCK_INSIDE",
        place.told("first", "MACHINE_LOCK_INSIDE"),
    );
    command.arg("--try").args(place.helper("go", "inner"));
    let mut inner = Job::new(command);
    inner.exit_with(2);
    let expected = format!(
        "command 1 has not ended, but {} cannot be read",
        record.display()
    );
    assert!(inner.messages.contains(&expected), "{}", inner.messages);
    let errors = place.refused(&["priority", "1", "5"], 2);
    assert!(errors.contains(&expected), "{errors}");
    place.let_go("first", first);
    assert!(!place.has("inner", "started"));
    place.assert_empty();
}

#[test]
fn to_have_all_of_something_is_to_have_as_much_as_there_is() {
    let place = Place::with("resources.gpu 1");
    let reason = "it asks for gpu=3, and there are only 1";
    for outer in [&["--all", "gpu"][..], &["--exclusive"]] {
        let mut inner = nested(&place, outer, &["--use", "gpu=3"], "never");
        inner.exit_with(2);
        assert!(inner.messages.contains(reason), "{}", inner.messages);
        nested(&place, outer, &["--use", "gpu=1"], "fits").succeed();
    }
    assert!(!place.has("never", "started"));

    // Who got a number of something keeps it, also inside, when there is less by now.
    let options = ["--use", "gpu=1,cores=2"];
    place.set("resources.cores", "2");
    let first = place.hold(&options, "first");
    place.set("resources.cores", "1");
    let mut command = place.tool();
    command.env(
        "MACHINE_LOCK_INSIDE",
        place.told("first", "MACHINE_LOCK_INSIDE"),
    );
    command.args(options).args(place.helper("go", "inner"));
    Job::new(command).succeed();
    place.let_go("first", first);
}

#[test]
fn a_number_of_jobs_that_the_caller_set_stays() {
    let place = Place::new();
    for (name, switch) in [("in-a-place", ""), ("off", "off")] {
        let mut command = place.tool();
        command
            .env("MACHINE_LOCK", switch)
            .env("MACHINE_LOCK_JOBS", "77");
        command
            .args(["--use", "cores=1"])
            .args(place.helper("go", name));
        Job::new(command).succeed();
        assert_eq!(place.told(name, "MACHINE_LOCK_JOBS"), "77", "{name}");
    }
    // The other variables say the same, and never something else.
    assert_eq!(place.told("in-a-place", "CARGO_BUILD_JOBS"), "77");
    // An inner command keeps what the outer one gave it.
    place.set("resources.cores", "8");
    nested(
        &place,
        &["--use", "cores=3"],
        &["--use", "cores=1"],
        "inner",
    )
    .succeed();
    assert_eq!(place.told("inner", "MACHINE_LOCK_JOBS"), "3");
}

#[test]
fn an_inner_call_may_only_reuse_paths_reserved_by_the_outer_call() {
    let place = Place::new();
    let outer = &["--lock-path", "out"];
    nested(&place, outer, &["--lock-path", "./out"], "same").succeed();
    let mut extra = nested(&place, outer, &["--lock-path", "other"], "extra");
    extra.exit_with(2);
    assert!(
        extra.messages.contains("add --lock-path"),
        "{}",
        extra.messages
    );
}
