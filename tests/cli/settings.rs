//! `machine-lock settings` and `machine-lock set`

use std::fs;

use serde_json::Value;

use crate::support::{Job, Place};

#[test]
fn settings_lists_every_value_and_where_it_comes_from() {
    let place = Place::with("slots 7\ncommands.make --exclusive");
    fs::write(
        place.pool.join("settings.toml"),
        fs::read_to_string(place.pool.join("settings.toml")).unwrap() + "[later]\nthing = 1\n",
    )
    .unwrap();
    let text = place.ask(&["settings"]);
    let line = |name: &str| {
        let found = text.lines().find(|line| line.starts_with(name));
        let words: Vec<_> = found.expect(name).split_whitespace().collect();
        words.join(" ")
    };
    let file = place.pool.join("settings.toml");
    assert_eq!(text.lines().next(), file.to_str());
    assert_eq!(line("resources.slots"), "resources.slots 7 (settings.toml)");
    assert!(line("resources.cores").ends_with("(built in, auto: what the machine has)"));
    assert_eq!(line("queue.max_passed"), "queue.max_passed 20 (built in)");
    assert_eq!(
        line("commands.make"),
        "commands.make --exclusive (settings.toml)"
    );
    assert_eq!(
        line("later.thing"),
        "later.thing is ignored: this version does not know it"
    );

    let json: Value = serde_json::from_str(&place.ask(&["settings", "--json"])).unwrap();
    let rows = json["settings"].as_array().unwrap();
    let slots = rows.iter().find(|row| row["name"] == "resources.slots");
    assert_eq!(slots.unwrap()["value"], 7);
    assert_eq!(json["ignored"][0], "later.thing");
}

#[test]
fn set_says_what_it_did_and_refuses_what_it_does_not_know() {
    let place = Place::new();
    assert_eq!(place.ask(&["set", "slots", "20"]), "resources.slots = 20\n");
    assert_eq!(
        place.ask(&["set", "queue.order", "fair"]),
        "queue.order = \"fair\"\n"
    );
    let file = place.pool.join("settings.toml");
    let before = fs::read_to_string(&file).unwrap();
    for (name, value, reason) in [
        ("slot", "3", "there is no setting named slot"),
        ("slots", "some", "resources.slots must be a whole number"),
        (
            "commands.make",
            "--quick",
            "commands.make is wrong: unknown option",
        ),
    ] {
        let errors = place.refused(&["set", name, value], 2);
        assert!(errors.contains(reason), "{errors}");
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
}

#[test]
fn a_file_changed_by_hand_counts_too() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut next, _) = place.queue_up(&[], "go", "next");
    fs::write(place.pool.join("settings.toml"), "resources.slots = 2").unwrap();
    // The waiting command finds out by itself, while the first one still runs.
    next.succeed();
    assert!(!place.has("first", "done"));
    place.let_go("first", first);
}

#[test]
fn with_a_broken_file_nothing_starts_and_off_still_works() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let (mut next, _) = place.queue_up(&[], "go", "next");
    let file = place.pool.join("settings.toml");
    fs::write(&file, "[resources]\nslots = many\n").unwrap();
    let errors = place.refused(&["some-program"], 2);
    assert!(errors.contains("settings.toml: "), "{errors}");
    assert!(errors.contains("line 2"), "{errors}");
    place.let_go("first", first);
    let mut command = place.start_with("exit", "off", "3");
    Job::new({
        command.env("MACHINE_LOCK", "off");
        command
    })
    .exit_with(3);
    assert_ne!(place.told("off", "MACHINE_LOCK_JOBS"), "");
    // The one that waited goes on waiting until the file is right again.
    assert!(!place.has("next", "started"));
    fs::write(&file, "").unwrap();
    next.succeed();
}

#[cfg(unix)]
#[test]
fn a_linked_file_is_read_and_not_replaced() {
    let place = Place::new();
    fs::create_dir(&place.pool).unwrap();
    let own = place.root.join("my-settings.toml");
    fs::write(&own, "resources.slots = 9").unwrap();
    std::os::unix::fs::symlink(&own, place.pool.join("settings.toml")).unwrap();
    assert!(place.ask(&["settings"]).contains("  9  (settings.toml)"));
    let errors = place.refused(&["set", "slots", "3"], 2);
    assert!(errors.contains("is a link"), "{errors}");
    assert_eq!(fs::read_to_string(&own).unwrap(), "resources.slots = 9");
}

#[test]
fn a_file_that_is_too_large_is_refused_and_not_cut() {
    let place = Place::with("slots 2");
    let long = "#".repeat(1 << 20) + "\n[commands]\nmake = '--exclusive'\n";
    let file = place.pool.join("settings.toml");
    let text = "resources.slots = 2\n".to_owned() + &long;
    fs::write(&file, &text).unwrap();
    for args in [&["set", "slots", "3"][..], &["some-program"]] {
        let errors = place.refused(args, 2);
        assert!(
            errors.contains("settings.toml: it is larger than 1 MB"),
            "{errors}"
        );
    }
    assert!(
        fs::read_to_string(&file).unwrap() == text,
        "the file was changed"
    );

    fs::write(&file, "").unwrap();
    fs::write(place.root.join(".machine-lock.toml"), &long).unwrap();
    let errors = place.refused(&["some-program"], 2);
    assert!(
        errors.contains(".machine-lock.toml: it is larger than 1 MB"),
        "{errors}"
    );
}
