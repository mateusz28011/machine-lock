//! What jobs used, and what is said about it.

use std::fs;

use serde_json::{Value, json};

use super::support::Watcher;
use crate::support::Place;

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).expect("one object")
}

/// Runs a job for each of these numbers of cores and writes them into its record, as if it had run for
/// a minute. Returns the last line but one of the last answer if it is about that.
fn after(place: &Place, options: &[&str], cores: &[f64]) -> Option<String> {
    let mut last = 0;
    for cores in cores {
        let mut job = Watcher::new(place.run(options, "go", "job"));
        assert_eq!(job.finish().status, Some(0));
        last = job.id();
        change(place, last, |record| {
            record["usage"] =
                json!({ "cores_mean": 0.5, "cores_peak": cores, "memory_peak": 1 << 30 });
            record["ran_ms"] = 60_000.into();
            record["conditions"]["load"] = Value::Null;
        });
    }
    advice(place, last)
}

fn change(place: &Place, id: u64, edit: impl FnOnce(&mut Value)) {
    let mut record = place.job_record(id);
    edit(&mut record);
    let path = place.pool.join(format!("jobs/{id}/record.json"));
    fs::write(path, record.to_string()).unwrap();
}

fn advice(place: &Place, id: u64) -> Option<String> {
    let text = place.ask(&["wait", &id.to_string()]);
    let line = text.lines().find(|line| line.starts_with("It "));
    let json = parsed(&place.ask(&["wait", &id.to_string(), "--json"]));
    assert_eq!(json["advice"].as_str(), line, "{json}");
    line.map(str::to_owned)
}

fn twelve_cores() -> Place {
    Place::with("cores 12\nslots 2\nmemory 48")
}

/// A rule for the helper as `after` calls it.
fn rule(place: &Place, options: &str) -> String {
    let words = place.helper("go", "job");
    let words: Vec<_> = words.iter().map(|word| word.to_string_lossy()).collect();
    write_rule(place, &words.join(" "), options)
}

fn write_rule(place: &Place, words: &str, options: &str) -> String {
    let text = format!("[commands]\n'{words}' = \"{options}\"\n");
    fs::write(place.root.join(".machine-lock.toml"), text).unwrap();
    words.to_owned()
}

#[test]
fn what_a_job_used_is_measured_with_the_children_that_ended() {
    let place = Place::for_jobs();
    let mut job = Watcher::new(place.run(&["--json"], "work", "job"));
    let json = parsed(&job.finish().text);
    let usage = &json["usage"];
    // Two threads were busy, in a child that had ended, if the machine let them.
    let cores = usage["cores_peak"].as_f64().expect("a number");
    assert!((0.2..2.6).contains(&cores), "{json}");
    assert!(usage["cores_mean"].as_f64() <= Some(cores), "{json}");
    // The child had 100 MB while it worked.
    let memory = usage["memory_peak"].as_u64().expect("a number");
    assert!((100_000_000..400_000_000).contains(&memory), "{json}");
    assert_eq!(json["advice"], Value::Null);
    assert_eq!(place.job_record(1)["usage"], *usage);

    let mut idle = place.hold_job(&[], "idle");
    place.release("idle");
    idle.finish();
    let usage = &place.job_record(2)["usage"];
    assert!(usage["cores_peak"].as_f64() < Some(cores), "{usage}");
}

#[test]
fn a_job_that_asks_for_far_too_much_is_told_what_to_write_and_where() {
    let place = twelve_cores();
    let program = rule(&place, "--use cores=6,port=1");
    place.set("resources.port", "1");
    assert_eq!(after(&place, &[], &[1.9, 1.2]), None);
    let expected = format!(
        "It asked for cores=6,port=1 and used at most 1.9 cores, like the 2 before: write --use \
         cores=2,port=1 for \"{program}\" in .machine-lock.toml"
    );
    assert_eq!(after(&place, &[], &[1.0]), Some(expected));
    // Who does it hears nothing more, and never the opposite.
    rule(&place, "--use cores=2,port=1");
    assert_eq!(after(&place, &[], &[1.9, 1.2, 1.0, 1.9]), None);
}

#[test]
fn a_job_that_takes_far_more_than_it_asks_for_is_told() {
    let place = twelve_cores();
    let program = rule(&place, "--use cores=1");
    let said = after(&place, &[], &[8.0, 7.6, 9.0]).expect("a line");
    let expected = format!(
        "It asked for cores=1 and used at least 7.6 cores, like the 2 before: let it start no more than \
         $MACHINE_LOCK_JOBS processes, or write --use cores=8 for \"{program}\" in .machine-lock.toml"
    );
    assert_eq!(said, expected);
    rule(&place, "--use cores=8");
    assert_eq!(after(&place, &[], &[8.0, 7.6, 9.0, 7.6]), None);
}

#[test]
fn without_a_rule_the_call_itself_can_ask() {
    let place = twelve_cores();
    let said = after(&place, &[], &[1.0; 3]).expect("a line");
    assert!(
        said.starts_with("It asked for slots=1 and used at most 1.0 cores, "),
        "{said}"
    );
    // The call has too many words for a rule.
    assert!(said.ends_with(": start it with --use cores=1"), "{said}");
    // The command line goes before every rule.
    let said = after(&place, &["--use", "cores=6"], &[1.0; 3]).expect("a line");
    assert!(said.ends_with(": start it with --use cores=1"), "{said}");
}

/// Whoever writes what it was told to has a rule that counts.
#[test]
fn the_rule_that_is_asked_for_counts() {
    let place = twelve_cores();
    fs::create_dir(place.root.join(".git")).unwrap();
    let folder = place.root.join("web");
    fs::create_dir(&folder).unwrap();
    let copy = format!("work{}", std::env::consts::EXE_SUFFIX);
    fs::copy(&place.helper("go", "job")[0], folder.join(&copy)).unwrap();
    let mut command = place.tool();
    command.current_dir(&folder).args(["run", "env", "A=1"]);
    // `env` is no program of Windows.
    if cfg!(windows) {
        command = place.tool();
        command.current_dir(&folder).arg("run");
    }
    // Without its words the helper is a run of all tests, so it only lists them.
    command.args([format!("./{copy}"), "--list".to_owned()]);
    let answer = Watcher::new(command).finish();
    assert_eq!(answer.status, Some(0), "{answer:?}");
    let record = place.job_record(1);
    let [words, file] = &record["origin"]["rule"].as_array().expect("a rule")[..] else {
        panic!("{record}");
    };
    assert_eq!(*words, format!("web/{copy} --list"));
    let text = format!(
        "[commands]\n\"{}\" = \"--use cores=1\"\n",
        words.as_str().unwrap()
    );
    fs::write(file.as_str().unwrap(), text).unwrap();
    let mut explain = place.tool();
    explain
        .current_dir(&folder)
        .args(["explain", &format!("./{copy}"), "--list"]);
    let output = String::from_utf8(explain.output().unwrap().stdout).unwrap();
    assert!(output.starts_with("asks for    cores=1  "), "{output}");
}

/// One test file says nothing about the whole suite, unless it already takes too much.
#[test]
fn a_part_of_the_work_does_not_lower_the_rule_for_all_of_it() {
    let place = twelve_cores();
    let program = place.helper("go", "job")[0].to_string_lossy().into_owned();
    write_rule(&place, &program, "--use cores=8");
    assert_eq!(after(&place, &[], &[1.0; 5]), None);
    assert!(!place.ask(&["usage"]).contains("write"));
    for id in 1..=3 {
        change(&place, id, |record| {
            record["origin"]["is_whole"] = true.into()
        });
    }
    assert!(place.ask(&["usage"]).contains("write --use cores=1 for "));
    // This one shows nothing itself.
    assert_eq!(advice(&place, 5), None);
    write_rule(&place, &program, "--use cores=1");
    assert!(after(&place, &[], &[8.0; 3]).is_some());
}

#[test]
fn a_job_that_had_the_machine_alone_hears_of_it_only_if_others_waited() {
    let place = twelve_cores();
    assert_eq!(after(&place, &["--exclusive"], &[1.1; 3]), None);
    let start = place.job_record(3)["request"]["granted_at"]
        .as_u64()
        .unwrap();
    change(&place, 3, |record| {
        record["ended_at"] = (start + 60_000).into()
    });
    let mut other = Watcher::new(place.run(&[], "go", "other"));
    other.finish();
    change(&place, 4, |record| {
        record["request"]["queued_at"] = (start + 1000).into();
        record["request"]["granted_at"] = (start + 60_000).into();
    });
    let expected = "It had the machine alone and used at most 1.1 cores, like the 2 before, while 1 job \
                    waited: if no result is a time, start it with --use cores=2";
    assert_eq!(advice(&place, 3).as_deref(), Some(expected));
}

#[test]
fn what_proves_nothing_is_left_out() {
    let place = twelve_cores();
    rule(&place, "--use cores=6");
    assert!(after(&place, &[], &[1.0; 3]).is_some());
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 6] = [
        ("failed", |record| record["result"] = "failed".into()),
        ("short", |record| record["ran_ms"] = 29_000.into()),
        ("busy", |record| record["conditions"]["load"] = 1e6.into()),
        ("another program works for it", |record| {
            record["load_before"] = 1.0.into();
            record["conditions"]["load"] = 4.0.into();
        }),
        ("not measured", |record| record["usage"] = Value::Null),
        ("a part of another job", |record| {
            record["request"]["without_place"] = "inside 9".into();
        }),
    ];
    for (why, edit) in cases {
        let whole = place.job_record(2);
        change(&place, 2, edit);
        assert_eq!(advice(&place, 3), None, "{why}");
        change(&place, 2, |record| *record = whole);
    }
    // What other jobs inside of it do is not measured with it.
    let mut other = Watcher::new(place.run(&[], "go", "other"));
    other.finish();
    change(&place, 4, |record| record["request"]["around"] = json!([2]));
    assert_eq!(advice(&place, 3), None);
    change(&place, 4, |record| record["request"]["around"] = json!([]));
    assert!(advice(&place, 3).is_some());
    place.set("answer.advise_after", "none");
    assert_eq!(advice(&place, 3), None);
}

#[test]
fn the_list_has_a_line_for_each_command() {
    let place = twelve_cores();
    assert_eq!(
        place.ask(&["usage"]).trim(),
        "no job that passed was measured yet"
    );
    let program = place.helper("go", "job")[0].to_string_lossy().into_owned();
    write_rule(&place, &program, "--use cores=6");
    after(&place, &[], &[1.9, 1.2, 0.8]);
    for id in 1..=3 {
        change(&place, id, |record| {
            record["origin"]["is_whole"] = true.into()
        });
    }
    after(&place, &["--use", "cores=2"], &[0.1; 3]);
    let text = place.ask(&["usage"]);
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 5, "{text}");
    let words = |line: &str| {
        line.split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(words(lines[0])[..3], ["jobs", "ran", "waited"]);
    let ruled = lines
        .iter()
        .position(|line| line.contains(" cores=6 "))
        .expect("a line");
    let expected = ["3", "1m", "0s", "cores=6", "1.9", "cores,", "1.0", "GB"];
    assert_eq!(words(lines[ruled])[..8], expected, "{text}");
    // Whoever reads this may be in another folder.
    let file = place.root.join(".machine-lock.toml");
    let end = format!(
        "write --use cores=2 for \"{program}\" in {}",
        file.display()
    );
    assert!(lines[ruled + 1].ends_with(&end), "{text}");
    let waits = "if nothing else works for it, such as Docker or a compiler server, start it with --use none";
    assert!(text.contains(waits), "{text}");

    let rows = parsed(&place.ask(&["usage", "--json"]));
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["command"] == program.as_str());
    let row = row.expect("the rule");
    assert_eq!((&row["jobs"], &row["ran_ms"]), (&3.into(), &60_000.into()));
    assert_eq!(
        (&row["cores_peak"], &row["memory_peak"]),
        (&1.9.into(), &(1 << 30).into())
    );
    assert_eq!(row["need"], json!({ "use": { "cores": 6 } }));
    assert!(row["advice"].is_string());
}
