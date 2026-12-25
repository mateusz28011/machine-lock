//! `machine-lock status`

use std::fs;

use serde_json::Value;

use crate::support::{Place, without_times};

#[test]
fn looking_at_a_new_pool_creates_no_file() {
    let place = Place::new();
    let text = place.ask(&["status"]);
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[0], format!("pool: {}", place.pool.display()));
    assert!(lines[1].starts_with("in use: cores 0 of "), "{text}");
    assert!(lines[2].starts_with("machine: "), "{text}");
    assert!(lines[2].ends_with(" GB of disk free"), "{text}");
    assert_eq!(lines[3..], ["nothing runs", "nothing waits"]);
    assert_eq!(fs::read_dir(&place.root).unwrap().count(), 0);
}

#[test]
fn it_prints_who_runs_who_waits_and_why() {
    let place = Place::with("slots 2\nresources.cores 5");
    let a = place.hold(&["--use", "slots=1,cores=1"], "a");
    let b = place.hold(&[], "b");
    let options = ["--exclusive", "--label", "nightly\nrun", "--priority", "2"];
    let (mut c, _) = place.queue_up(&options, "go", "c");
    let (mut d, _) = place.queue_up(&[], "go", "d");
    let text = place.ask(&["status"]);
    let lines: Vec<_> = text.lines().collect();
    let expect = |line: &str, start: &str, end: &str| {
        assert!(line.starts_with(start), "{text}");
        assert!(
            line.contains(&format!("  ({}, ", place.root.display())),
            "{text}"
        );
        // These commands belong to this test.
        let end = format!(" {}{end})", std::process::id());
        assert!(line.ends_with(&end), "{text}");
    };
    // One about the machine comes in between, and it is always another one.
    let lines: Vec<_> = lines
        .iter()
        .filter(|line| !line.starts_with("machine: "))
        .collect();
    assert_eq!(lines.len(), 10, "{text}");
    // One by name, and half of them with one of the two slots.
    assert!(lines[1].contains("cores 3.5 of 5 "), "{text}");
    assert!(lines[1].ends_with("slots 2 of 2"), "{text}");
    assert_eq!(*lines[2], "running:");
    expect(lines[3], "  1  cores=1,slots=1  ", "");
    expect(lines[4], "  2  slots=1          ", "");
    assert_eq!(*lines[5], "waiting, first to last:");
    let line = without_times(lines[6]);
    let start = "  3  exclusive        0s  nightly...: ";
    expect(&line, start, ", priority 2");
    let why = "     0 ahead · needs the machine alone · in the way: 1, 2";
    assert_eq!(*lines[7], why);
    expect(lines[8], "  4  slots=1          ", "");

    let json: Value = serde_json::from_str(&place.ask(&["status", "--json"])).unwrap();
    assert_eq!(json["resources"]["cores"]["in_use"], 3.5);
    assert_eq!(json["resources"]["slots"]["in_use"], 2);
    assert_eq!(json["resources"]["slots"]["capacity"], 2);
    let ids = |list: &str| -> Vec<_> {
        let list = json[list].as_array().unwrap();
        list.iter()
            .map(|entry| entry["id"].as_u64().unwrap())
            .collect()
    };
    assert_eq!((ids("running"), ids("waiting")), (vec![1, 2], vec![3, 4]));
    assert_eq!(json["running"][0]["need"]["use"]["cores"], 1);
    assert_eq!(json["running"][0]["pid"], a.child.id());
    assert_eq!(json["running"][0]["job"], false);
    assert_eq!(json["ended"], Value::Null);
    assert_eq!(json["waiting"][0]["blocked_by"], serde_json::json!([1, 2]));
    assert_eq!(json["waiting"][1]["ahead"], 1);
    assert_eq!(json["problem"], Value::Null);

    place.let_go("a", a);
    place.let_go("b", b);
    c.succeed();
    d.succeed();
}

#[test]
fn after_two_dashes_status_is_a_program() {
    let place = Place::new();
    // Any program will do, and this one is at hand on every system.
    let program = place.tool().get_program().to_owned();
    let status = place
        .root
        .join(format!("status{}", std::env::consts::EXE_SUFFIX));
    #[cfg(unix)]
    std::os::unix::fs::symlink(program, status).unwrap();
    #[cfg(windows)]
    fs::copy(program, status).unwrap();
    for options in [&["--"][..], &["--exclusive"]] {
        let mut command = place.tool();
        command.env("PATH", &place.root).args(options);
        let output = command.args(["status", "--version"]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(text.starts_with("machine-lock "), "{output:?}");
    }
}
