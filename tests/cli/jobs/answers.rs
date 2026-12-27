//! What `run`, `wait`, `log` and `status` say, and their exit statuses.

use std::fs;
use std::path::Path;

use serde_json::Value;

use super::support::{Answer, Watcher};
use crate::support::Place;

/// Runs a job that says these lines and ends with this code.
fn say(place: &Place, options: &[&str], code: &str, lines: &[&str]) -> Answer {
    let mut command = place.run(options, "say", "job");
    command.arg(code).args(lines);
    Watcher::new(command).finish()
}

/// The text without its durations.
fn without_times(text: &str) -> String {
    let word = |word: &str| {
        let number = word.trim_end_matches(['s', 'm']);
        let is_time = number.len() < word.len() && number.parse::<u32>().is_ok();
        if is_time { "T" } else { word }.to_owned()
    };
    let line = |line: &str| line.split(' ').map(word).collect::<Vec<_>>().join(" ");
    text.lines().map(line).collect::<Vec<_>>().join("\n")
}

#[test]
fn a_job_that_passed_is_answered_with_its_last_line() {
    let place = Place::for_jobs();
    let answer = say(&place, &[], "0", &["one", "test result: ok", ""]);
    let expected = "job 1 running · if this call is cut off: machine-lock wait 1\n\
                    job 1 passed · waited T · ran T\n\
                    test result: ok\n\
                    Log: machine-lock log 1";
    assert_eq!(answer.status, Some(0));
    assert_eq!(without_times(&answer.text), expected);
    // Whoever asks later hears the same.
    let later = place.wait(1);
    assert_eq!(later.status, Some(0));
    let expected = expected.split_once('\n').unwrap().1;
    assert_eq!(without_times(&later.text), expected);
}

#[test]
fn a_job_that_failed_is_answered_with_its_errors_and_its_end() {
    let place = Place::for_jobs();
    let mut lines = vec![
        "\u{1b}[31merror\u{1b}[0m: mismatched types",
        "  --> a.rs:3:17",
    ];
    lines.extend(["fine"; 50]);
    lines.push("the end");
    let answer = say(&place, &[], "101", &lines);
    assert_eq!(answer.status, Some(1));
    let text = without_times(&answer.text);
    let lines: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(lines[0], "job 1 failed · exit 101 · waited T · ran T");
    // The test program that says them has a few words of its own in front.
    let errors = ["...", "error: mismatched types", "  --> a.rs:3:17", "..."];
    assert_eq!(lines[1..5], errors);
    assert_eq!(lines[5..20], ["fine"; 15]);
    assert_eq!((lines[20], lines.len()), ("the end", 23));
    assert!(lines[21].starts_with("While it ran: "), "{text}");
    assert!(lines[21].ends_with(" GB of disk free"), "{text}");
    assert_eq!(lines[22], "Log: machine-lock log 1");
}

#[test]
fn a_command_that_exits_with_75_has_failed_and_does_not_go_on() {
    let place = Place::for_jobs();
    say(&place, &[], "75", &[]).expect(1, "failed · exit 75 · ");
    place.wait(1).expect(1, "failed · exit 75 · ");
}

#[test]
fn a_program_that_is_not_there_fails_as_in_a_shell() {
    let place = Place::for_jobs();
    let answer = place.answer(&["run", "no-such-program-anywhere"]);
    answer.expect(1, "failed · exit 127 · ");
    let reason = "machine-lock: cannot run no-such-program-anywhere: ";
    assert!(answer.text.contains(reason), "{answer:?}");
}

#[test]
fn json_is_one_object_with_fields_that_stay() {
    let place = Place::for_jobs();
    let answer = say(&place, &["--json"], "3", &["words"]);
    assert_eq!(answer.status, Some(1));
    let mut json: Value = serde_json::from_str(&answer.text).expect("one object");
    let object = json.as_object_mut().unwrap();
    for time in ["waited_ms", "ran_ms"] {
        assert!(object.remove(time).unwrap().is_u64());
    }
    let conditions = object.remove("conditions").unwrap();
    assert!(conditions["cores"].as_u64() > Some(0), "{conditions}");
    assert!(conditions["disk_free"].as_u64() > Some(0), "{conditions}");
    assert_eq!(conditions["load"].is_f64(), cfg!(unix), "{conditions}");
    let usage = object.remove("usage").unwrap();
    assert!(usage["cores_mean"].is_f64(), "{usage}");
    let log = place.pool.join("jobs").join("1").join("log");
    let expected = serde_json::json!({
        "id": 1, "state": "failed", "exit_code": 3, "signal": null, "parts_waited_ms": 0, "reason": null, "log": log, "advice": null,
    });
    assert_eq!(json, expected);
    let later: Value = serde_json::from_str(&place.answer(&["wait", "1", "--json"]).text).unwrap();
    assert_eq!(later["state"], "failed");
    std::fs::remove_file(log).unwrap();
    let later: Value = serde_json::from_str(&place.answer(&["wait", "1", "--json"]).text).unwrap();
    assert_eq!(later["log"], Value::Null);
    let unknown = place.answer(&["wait", "--json", "8"]);
    let unknown: Value = serde_json::from_str(&unknown.text).unwrap();
    assert_eq!(
        (&unknown["id"], &unknown["state"]),
        (&8.into(), &"unknown".into())
    );
    let mut command = place.tool();
    command.args(["wait", "--json", "8"]);
    command.env("MACHINE_LOCK_ANSWER_IN", "soon");
    let refused = Watcher::new(command).finish();
    assert_eq!(refused.status, Some(2));
    let refused: Value = serde_json::from_str(&refused.text).unwrap();
    assert_eq!(
        (&refused["id"], &refused["state"]),
        (&8.into(), &"unknown".into())
    );
}

#[test]
fn json_survives_usage_errors_but_belongs_only_to_the_caller() {
    let place = Place::for_jobs();
    for (args, state) in [
        (&["run", "--json"][..], "refused"),
        (&["run", "--timeout", "5", "--json", "program"], "refused"),
        (&["run", "--json", "--bad"], "refused"),
        (&["wait", "bad", "--json"], "unknown"),
        (&["wait", "--answer-in=bad", "--json", "1"], "unknown"),
        (&["wait", "--json"], "unknown"),
    ] {
        let answer = place.answer(args);
        assert_eq!(answer.status, Some(2), "{args:?}");
        let object: Value = serde_json::from_str(&answer.text).expect("one object");
        assert_eq!(object["state"], state);
        assert_eq!(object.get("id"), Some(&Value::Null));
        assert!(object["reason"].as_str().unwrap().contains("usage:"));
    }
    for args in [
        &["run", "--label", "--json"][..],
        &["run", "--bad", "program", "--json"],
        &["wait", "--", "--json"],
    ] {
        let output = place.tool().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn wait_reports_an_unreadable_lease_in_json() {
    let place = Place::for_jobs();
    fs::create_dir_all(place.requests().join("8.lease")).unwrap();
    let answer = place.answer(&["wait", "8", "--json"]);
    assert_eq!(answer.status, Some(2));
    let object: Value = serde_json::from_str(&answer.text).expect("one object");
    assert_eq!(object["id"], 8);
    assert_eq!(object["state"], "unknown");
    assert!(object["reason"].as_str().unwrap().contains("8.lease"));
}

#[test]
fn with_json_a_refusal_is_an_object_too() {
    let place = Place::with("slots 1");
    let first = place.hold(&[], "first");
    let cases = [
        (&["--try"][..], 4, "no room now · 0 ahead · needs slots=1, "),
        (&["--use", "slots=2"], 2, "it asks for slots=2, and there "),
    ];
    for (options, status, reason) in cases {
        let answer = place.answer(&[&["run", "--json"], options, &["program"]].concat());
        assert_eq!(answer.status, Some(status), "{answer:?}");
        let json: Value = serde_json::from_str(&answer.text).expect("one object");
        assert_eq!(
            (&json["id"], &json["state"]),
            (&Value::Null, &"refused".into())
        );
        let text = json["reason"].as_str().unwrap();
        assert!(text.starts_with(reason), "{text}");
    }
    place.let_go("first", first);
}

#[test]
fn a_broken_settings_file_takes_nobody_the_control_over_a_job() {
    let place = Place::for_jobs();
    let mut job = place.hold_job(&[], "job");
    std::fs::write(place.pool.join("settings.toml"), "slots = many").unwrap();
    let ask = |words: &[&str]| {
        let output = place.output(words);
        let errors = String::from_utf8(output.stderr).unwrap();
        let expected = "goes by the built-in settings\n";
        assert!(
            errors.contains("settings.toml: ") && errors.ends_with(expected),
            "{words:?}: {errors}"
        );
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.code(), text)
    };
    let (status, text) = ask(&["wait", "1", "--answer-in", "0s"]);
    assert_eq!(status, Some(75));
    assert!(text.starts_with("job 1 running"), "{text}");
    assert_eq!(ask(&["log", "1"]).0, Some(0));
    let (status, text) = ask(&["status"]);
    assert_eq!(status, Some(0));
    assert!(text.contains("\nproblem: ") && text.contains("\n  1  slots=1  "));
    assert_eq!(place.output(&["run", "program"]).status.code(), Some(2));
    let (status, text) = ask(&["cancel", "1"]);
    assert_eq!(status, Some(0));
    assert!(text.starts_with("job 1 cancelled"), "{text}");
    job.finish().expect(130, "cancelled");
}

#[test]
fn an_unknown_job_is_3() {
    let place = Place::for_jobs();
    let expected = "job 12 unknown · see machine-lock status --recent\n";
    let answer = place.wait(12);
    assert_eq!((answer.status, &*answer.text), (Some(3), expected));
    assert_eq!(place.answer(&["log", "12"]).status, Some(3));
    place.answer(&["cancel", "12"]).expect(3, "job 12 unknown");
}

#[test]
fn wrong_usage_is_2_and_starts_nothing() {
    let place = Place::for_jobs();
    let cases: [&[&str]; 14] = [
        &["run"],
        &["run", "--"],
        &["run", "--no-such-option", "program"],
        &["run", "--timeout", "5", "program"],
        &["run", "--answer-in", "program"],
        &["wait"],
        &["wait", "x"],
        &["wait", "1", "2"],
        &["wait", "1", "--answer-in"],
        &["log"],
        &["log", "1", "--tail"],
        &["log", "1", "--tail", "x"],
        &["cancel"],
        &["cancel", "1", "x"],
    ];
    for words in cases {
        let output = place.tool().args(words).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{words:?}");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.contains("usage: "), "{words:?}: {errors}");
    }
    assert!(place.jobs().is_empty());
}

#[test]
fn a_job_that_cannot_be_recorded_is_refused_with_the_reason() {
    let place = Place::for_jobs();
    place.start(&[], "go", "before").succeed();
    std::fs::write(place.pool.join("jobs"), "in the way").unwrap();
    let mut command = place.run(&[], "go", "job");
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(errors.contains("cannot record the job in "), "{errors}");
    assert!(!place.has("job", "started"));

    // Nobody was told about it, and it keeps no place.
    place
        .start(&["--exclusive", "--try"], "go", "after")
        .succeed();
}

#[test]
fn the_log_is_whole_or_its_last_lines_without_colours() {
    let place = Place::for_jobs();
    say(
        &place,
        &[],
        "0",
        &["one", "\u{1b}[1mtwo\u{1b}[0m", "", "four"],
    );
    let whole = "one\n\u{1b}[1mtwo\u{1b}[0m\n\nfour\n";
    // The test program that says them has a few words of its own in front.
    assert!(place.answer(&["log", "1"]).text.ends_with(whole));
    assert_eq!(
        place.answer(&["log", "1", "--tail", "3"]).text,
        "two\n\nfour\n"
    );
    let text = place.answer(&["log", "--tail", "99", "1"]).text;
    assert!(text.ends_with("one\ntwo\n\nfour\n"), "{text}");
    std::fs::remove_file(place.pool.join("jobs/1/log")).unwrap();
    assert_eq!(place.answer(&["log", "1"]).status, Some(2));
    let answer = place.wait(1);
    assert_eq!(
        answer.expect(0, "passed").last_line(),
        "Log: removed to make room (answer.keep_mb)"
    );
}

#[test]
fn a_command_gets_the_callers_folder_and_environment_and_no_input() {
    let place = Place::for_jobs();
    let mut command = place.run(&[], "look", "job");
    command.env("WORD_OF_THE_CALLER", "a secret");
    Watcher::new(command).finish().expect(0, "passed");
    let log = place.answer(&["log", "1"]).text;
    let folder = format!("folder: {}", place.root.display());
    for line in [
        "input: 0 bytes",
        &folder,
        "word: a secret",
        "has a number of jobs: true",
    ] {
        assert!(log.contains(line), "no '{line}' in {log}");
    }
    let record = place.job_record(1).to_string();
    assert!(!record.contains("a secret"), "{record}");
}

#[test]
fn status_lists_live_jobs_and_recent_ones_on_request() {
    let place = Place::for_jobs();
    say(&place, &["--label", "first try"], "4", &["no"]);
    let mut held = place.hold_job(&[], "held");
    let text = place.answer(&["status"]).text;
    let me = format!(" {}", std::process::id());
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[3], "running:");
    assert!(lines[4].starts_with("  2  slots=1  "), "{text}");
    let folder = place.root.display();
    assert!(
        lines[4].contains(&format!("  ({folder}, job of ")),
        "{text}"
    );
    assert!(lines[4].ends_with(&format!("{me})")), "{text}");
    assert_eq!(lines[5..], ["nothing waits"], "{text}");

    let text = place.answer(&["status", "--recent"]).text;
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[6], "ended, last first:");
    let start = "  1  failed · exit 4  waited 0s · ran 0s  first try: ";
    assert!(lines[7].starts_with(start), "{text}");
    assert!(lines[7].ends_with(&format!("{me}, 0s ago)")), "{text}");

    let json = place.answer(&["status", "--json", "--recent"]).text;
    let json: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["running"][0]["job"], true);
    assert_eq!(json["running"][0]["owner"]["pid"], std::process::id());
    let ended = &json["ended"][0];
    assert_eq!(
        (&ended["id"], &ended["state"]),
        (&1.into(), &"failed".into())
    );
    assert_eq!(
        (&ended["exit_code"], &ended["label"]),
        (&4.into(), &"first try".into())
    );
    assert!(ended["ended_at"].is_u64() && ended["log"].is_string());
    place.release("held");
    held.finish().expect(0, "passed");
}

#[test]
fn the_job_that_ended_last_is_the_first_of_the_recent_ones() {
    let place = Place::for_jobs();
    let mut long = place.hold_job(&[], "long");
    // One in a repository, one in another worktree of it, and then others elsewhere.
    let [app, tree, other] = ["app", "tree", "other"].map(|name| place.root.join(name));
    let link = format!("gitdir: {}/.git/worktrees/tree\n", app.display());
    fs::create_dir_all(app.join(".git")).unwrap();
    for folder in [&tree, &other] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(tree.join(".git"), link).unwrap();
    for (folder, name) in [(&app, "app"), (&tree, "tree")] {
        let mut command = place.run(&[], "go", name);
        command.current_dir(folder);
        Watcher::new(command).finish().expect(0, "passed");
    }
    let short: Vec<_> = (0..20)
        .map(|number| {
            let mut command = place.run(&["--use", "gpu"], "go", &format!("short{number}"));
            command.current_dir(&other);
            (number, Watcher::new(command))
        })
        .collect();
    for (_, mut watcher) in short {
        watcher.finish().expect(0, "passed");
    }
    place.release("long");
    long.finish().expect(0, "passed");
    let ids_in = |folder: &Path| -> Vec<u64> {
        let mut command = place.tool();
        command
            .current_dir(folder)
            .args(["status", "--recent", "--json"]);
        let json: Value = serde_json::from_slice(&command.output().unwrap().stdout).unwrap();
        let ended = json["ended"].as_array().unwrap().iter();
        ended.map(|job| job["id"].as_u64().unwrap()).collect()
    };
    let of_nobody = place.root.join("nobody");
    fs::create_dir_all(&of_nobody).unwrap();
    let ids = ids_in(&of_nobody);
    assert_eq!((ids[0], ids.len()), (1, 20), "{ids:?}");
    // The own ones are there however much the others do.
    for folder in [&app, &tree] {
        let ids = ids_in(folder);
        assert_eq!((ids.len(), &ids[20..]), (22, &[3, 2][..]), "{ids:?}");
    }
    let mut command = place.tool();
    command.current_dir(&app).args(["status", "--recent"]);
    let text = String::from_utf8(command.output().unwrap().stdout).unwrap();
    assert_eq!(text.matches(" passed ").count(), 22, "{text}");
}

#[test]
fn a_script_takes_one_line_in_status_and_is_recorded_whole() {
    let place = Place::for_jobs();
    let script = "one\ntwo\n".repeat(100);
    place.answer(&["run", "no-such-program", &script]);
    let text = place.answer(&["status", "--recent"]).text;
    let (_, list) = text.split_once("\nended, last first:\n").expect("a list");
    assert!(list.contains("  no-such-program one...  ("), "{text}");
    assert_eq!(list.lines().count(), 1, "{text}");
    let words = serde_json::json!(["no-such-program", script]);
    assert_eq!(place.job_record(1)["request"]["words"], words);
}

/// A log of any size is answered with a few lines, by a process that never has it in memory.
#[cfg(unix)]
#[test]
fn a_command_that_prints_200_mb_is_answered_like_any_other() {
    let place = Place::for_jobs();
    let answer = Watcher::new(place.run(&["--answer-in", "20s"], "flood", "job")).finish();
    answer.expect(0, "passed");
    assert!(answer.text.contains("\nthe last line\n"), "{}", answer.text);
    let log = place.pool.join("jobs/1/log");
    assert!(std::fs::metadata(log).unwrap().len() > 200_000_000);

    // As if it had failed, so that the answer needs a look for errors.
    let path = place.pool.join("jobs/1/record.json");
    let mut record = place.job_record(1);
    record["result"] = "failed".into();
    record["exit_code"] = 1.into();
    std::fs::write(path, record.to_string()).unwrap();
    let mut command = place.tool();
    command
        .args(["wait", "1"])
        .stdout(std::process::Stdio::piped());
    #[expect(clippy::zombie_processes, reason = "wait4 below")]
    let mut child = command.spawn().unwrap();
    let text = std::io::read_to_string(child.stdout.take().unwrap()).unwrap();
    let mut used: libc::rusage = unsafe { std::mem::zeroed() };
    let pid = child.id() as i32;
    assert_eq!(unsafe { libc::wait4(pid, &mut 0, 0, &mut used) }, pid);
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let memory = used.ru_maxrss * unit;
    assert!(memory < 32_000_000, "{memory} bytes of memory");
    assert!(text.contains("\n...\nerror: the needle\n...\n"), "{text}");
    let end = " GB of disk free\nLog: machine-lock log 1 --tail 200 (whole: 200 MB)\n";
    assert!(text.contains("\nthe last line\nWhile it ran: "), "{text}");
    assert!(text.ends_with(end), "{text}");
    assert!(text.len() <= 4096, "{} bytes", text.len());
}
