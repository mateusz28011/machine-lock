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
        as_if_for_a_minute(place, last, *cores);
    }
    advice(place, last)
}

fn as_if_for_a_minute(place: &Place, id: u64, cores: f64) {
    change(place, id, |record| {
        record["usage"] = json!({ "cores_mean": 0.5, "cores_peak": cores, "memory_peak": 1 << 30 });
        record["ran_ms"] = 60_000.into();
        record["conditions"]["load"] = Value::Null;
    });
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
fn adaptive_budgets_need_enough_reliable_runs_for_the_same_command_and_folder() {
    let place = twelve_cores();
    let words = place.helper("go", "job");
    let explain = |folder: &std::path::Path, options: &[&str], extra: Option<&str>| {
        let output = place
            .tool()
            .current_dir(folder)
            .args(["explain", "run"])
            .args(options)
            .args(&words)
            .args(extra)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let asks = |text: &str, need: &str| {
        assert!(text.starts_with(&format!("asks for    {need}  ")), "{text}");
    };
    after(&place, &[], &[1.0, 1.1, 1.5, 1.6, 1.9]);
    asks(&explain(&place.root, &[], None), "slots=1");
    place.set("adaptive.enabled", "true");
    let whole = place.job_record(3);
    let edits: [fn(&mut Value); 4] = [
        |r: &mut Value| r["usage"]["memory_peak"] = Value::Null,
        |r: &mut Value| r["conditions"]["load"] = 1e6.into(),
        |r: &mut Value| r["request"]["around"] = json!([1]),
        |r: &mut Value| r["result"] = "failed".into(),
    ];
    for edit in edits {
        change(&place, 3, edit);
        asks(&explain(&place.root, &[], None), "slots=1");
        change(&place, 3, |r| *r = whole.clone());
    }

    let text = explain(&place.root, &[], None);
    asks(&text, "cores=3,memory=2,slots=1");
    assert!(text.contains("adaptive history, 5 measured jobs"), "{text}");
    let run = Watcher::new(place.run(&[], "go", "job")).finish();
    assert_eq!(run.status, Some(0), "{run:?}");
    assert_eq!(
        place.job_record(6)["request"]["need"],
        json!({ "use": { "cores": 3, "memory": 2, "slots": 1 } })
    );
    asks(&explain(&place.root, &[], Some("extra")), "slots=1");
    let other = place.root.join("other");
    fs::create_dir(&other).unwrap();
    asks(&explain(&other, &[], None), "slots=1");
    asks(
        &explain(&place.root, &["--use", "slots=1"], None),
        "slots=1",
    );
    place.set("adaptive.min_samples", "6");
    asks(&explain(&place.root, &[], None), "slots=1");
    place.set("adaptive.min_samples", "5");
    place.set("adaptive.headroom", "2");
    place.set("cores", "3");
    place.set("memory", "1");
    asks(&explain(&place.root, &[], None), "cores=3,memory=1,slots=1");
    place.set("slots", "0");
    asks(&explain(&place.root, &[], None), "slots=1");
    place.set("slots", "2");
    place.set("defaults.use", "slots=1");
    asks(&explain(&place.root, &[], None), "slots=1");
    place.ask(&["unset", "defaults.use"]);
    rule(&place, "--use slots=1");
    asks(&explain(&place.root, &[], None), "slots=1");
}

#[test]
fn short_job_preference_uses_three_matching_successes() {
    let place = Place::with("cores 8\nslots 1\nqueue.short_below 30s");
    after(&place, &[], &[1.0; 3]);
    for (id, ms) in [(1, 1_000), (2, 1_500), (3, 2_000)] {
        change(&place, id, |record| record["ran_ms"] = json!(ms));
    }

    let mut first = place.hold_job(&["--exclusive"], "holder");
    let mut long = place.queue_job(&[], "hold", "without_history");
    let mut short = place.queue_job(&[], "go", "job");
    let waiting = || parsed(&place.ask(&["status", "--json"]))["waiting"].clone();
    assert_eq!(waiting()[0]["id"], short.id());
    assert_eq!(waiting()[0]["estimated_run_ms"], 2_000);
    assert_eq!(waiting()[1]["id"], long.id());

    place.set("queue.short_below", "none");
    assert_eq!(waiting()[0]["id"], long.id());
    place.set("queue.short_below", "30s");
    assert_eq!(waiting()[0]["id"], short.id());

    place.release("holder");
    first.finish().expect(0, "passed");
    short.finish().expect(0, "passed");
    place.release("without_history");
    long.finish().expect(0, "passed");
}

#[test]
fn adaptive_history_follows_the_same_package_across_worktrees() {
    let place = twelve_cores();
    let app = place.root.join("app");
    let tree = place.root.join("tree");
    let separate = place.root.join("separate");
    let admin = app.join(".git/worktrees/tree");
    fs::create_dir_all(&admin).unwrap();
    fs::create_dir_all(separate.join(".git")).unwrap();
    fs::create_dir(&tree).unwrap();
    let link = format!("gitdir: {}\n", admin.display()).replace('\\', "/");
    fs::write(tree.join(".git"), link).unwrap();
    let go = place.helper("go", "job");
    let program = format!("work{}", std::env::consts::EXE_SUFFIX);
    for package in [
        app.join("web"),
        tree.join("web"),
        tree.join("api"),
        separate.join("web"),
    ] {
        fs::create_dir_all(&package).unwrap();
        fs::copy(&go[0], package.join(&program)).unwrap();
    }

    let command = |prefix: &[&str], folder: &std::path::Path, executable: &std::path::Path| {
        let mut command = place.tool();
        command
            .current_dir(folder)
            .args(prefix)
            .arg(executable)
            .arg("--list");
        command
    };
    for checkout in [&app, &tree] {
        let package = checkout.join("web");
        let mut job = Watcher::new(command(&["run"], &package, &package.join(&program)));
        assert_eq!(job.finish().status, Some(0));
        as_if_for_a_minute(&place, job.id(), 1.9);
    }
    place.set("adaptive.enabled", "true");
    place.set("adaptive.min_samples", "2");
    let asks = |package: &std::path::Path, executable: &std::path::Path, need: &str| {
        let output = command(&["explain", "run"], package, executable)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.starts_with(&format!("asks for    {need}  ")), "{text}");
    };
    let web = app.join("web");
    asks(&web, &web.join(&program), "cores=3,memory=2,slots=1");
    let linked = tree.join("web");
    asks(&linked, &linked.join(&program), "cores=3,memory=2,slots=1");
    fs::write(tree.join(".git"), "gitdir: ../app/.git/worktrees/tree\n").unwrap();
    asks(&linked, &linked.join(&program), "cores=3,memory=2,slots=1");
    asks(&linked, &web.join(&program), "slots=1");
    for package in [tree.join("api"), separate.join("web")] {
        asks(&package, &package.join(&program), "slots=1");
    }
    fs::remove_dir_all(&tree).unwrap();
    asks(&web, &web.join(&program), "cores=3,memory=2,slots=1");
    // Older versions only kept the directory of the rule in the main worktree.
    change(&place, 2, |job| {
        job.as_object_mut().unwrap().remove("history_root");
        job["origin"]["scope"] = json!(app);
        job["origin"]["rule"] = json!(["work", tree.join(".machine-lock.toml")]);
    });
    asks(&web, &web.join(&program), "cores=3,memory=2,slots=1");
    let report = parsed(&place.ask(&["insights", "--json"]));
    assert_eq!(report["commands"][0]["samples"], 2);
    change(&place, 2, |job| job["origin"]["scope"] = json!(separate));
    asks(&web, &web.join(&program), "slots=1");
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

#[cfg(unix)]
#[test]
fn what_the_command_left_behind_is_counted_with_it() {
    let place = Place::for_jobs();
    let mut job = Watcher::new(place.run(&[], "part", "job"));
    assert_eq!(job.finish().status, Some(0));
    let record = place.job_record(1);
    let ran = record["ran_ms"].as_f64().unwrap() / 1000.0;
    let spent = record["usage"]["cores_mean"].as_f64().unwrap() * ran;
    assert!((0.75..1.5).contains(&spent), "{spent} s: {record}");
}

/// One thread never takes more than all the time there is.
#[cfg(unix)]
#[test]
fn a_short_command_with_one_thread_keeps_no_more_than_one_core_busy() {
    let place = Place::for_jobs();
    for id in 1..=10 {
        let mut command = place.tool();
        command.args(["run", "sh", "-c", ":"]);
        Watcher::new(command).finish();
        let usage = &place.job_record(id)["usage"];
        assert!(usage["cores_mean"].as_f64() <= Some(1.0), "{usage}");
    }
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

/// It did what it was told, but nobody who counts cores knows of it.
#[test]
fn a_job_that_names_no_cores_is_told_only_what_to_write() {
    let place = twelve_cores();
    place.set("resources.simulator", "1");
    let program = rule(&place, "--use simulator=1");
    let expected = format!(
        "It asked for simulator=1 and used at least 3.9 cores, like the 2 before: write --use \
         cores=4,simulator=1 for \"{program}\" in .machine-lock.toml"
    );
    assert_eq!(after(&place, &[], &[4.0, 3.9, 4.0]), Some(expected));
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

/// Two packages of one repository can have the same command, and all worktrees have the same packages.
#[test]
fn each_file_with_rules_is_about_its_own_commands() {
    let place = twelve_cores();
    let app = place.root.join("app");
    let tree = place.root.join("tree");
    fs::create_dir_all(app.join(".git/worktrees/tree")).unwrap();
    let link = format!("gitdir: {}\n", app.join(".git/worktrees/tree").display());
    let words = place.helper("go", "job");
    let words: Vec<_> = words.iter().map(|word| word.to_string_lossy()).collect();
    let rule = format!("[commands]\n'{}' = \"--use cores=8\"\n", words.join(" "));
    for folder in [&app, &tree] {
        for package in ["web", "api"] {
            fs::create_dir_all(folder.join(package)).unwrap();
            fs::write(folder.join(package).join(".machine-lock.toml"), &rule).unwrap();
        }
    }
    fs::write(tree.join(".git"), link.replace('\\', "/")).unwrap();
    let run = |folder: std::path::PathBuf| {
        let mut command = place.run(&[], "go", "job");
        let mut job = Watcher::new({
            command.current_dir(folder);
            command
        });
        job.finish();
        let id = job.id();
        as_if_for_a_minute(&place, id, 1.0);
        advice(&place, id)
    };
    assert_eq!(run(app.join("web")), None);
    assert_eq!(run(tree.join("web")), None);
    assert_eq!(run(app.join("api")), None);
    let said = run(app.join("web")).expect("a line");
    assert!(said.contains(", like the 2 before: "), "{said}");
}

#[test]
fn what_was_measured_before_a_rule_changed_does_not_change_it_back() {
    let place = twelve_cores();
    rule(&place, "--use cores=8");
    assert!(after(&place, &[], &[2.0; 3]).is_some());
    assert!(place.ask(&["usage"]).contains("write"));
    rule(&place, "--use cores=1");
    let mut short = Watcher::new(place.run(&[], "go", "job"));
    short.finish();
    let list = place.ask(&["usage"]);
    assert!(
        list.contains(" cores=1 ") && !list.contains("write"),
        "{list}"
    );
}

#[test]
fn a_job_that_had_the_machine_alone_hears_of_it_only_if_others_waited() {
    let place = twelve_cores();
    assert_eq!(after(&place, &["--exclusive"], &[1.1; 3]), None);
    let list = place.ask(&["usage"]);
    assert!(list.contains("It had the machine alone"), "{list}");
    assert!(!list.contains("while 1 job waited"), "{list}");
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
        record["waited_ms"] = 59_000.into();
    });
    let expected = "It had the machine alone and used at most 1.1 cores, like the 2 before, while 1 job \
                    waited: if no result is a time, start it with --use cores=2, and if a few are, \
                    start those alone and the rest like that";
    assert_eq!(advice(&place, 3).as_deref(), Some(expected));
}

#[test]
fn serial_measurement_advice_uses_average_cpu_across_distinct_commands() {
    let place = twelve_cores();
    for (options, name) in [
        (&["--exclusive"][..], "before"),
        (&["--exclusive"][..], "after"),
        (&[][..], "peer"),
    ] {
        let output = Watcher::new(place.run(options, "go", name)).finish();
        assert_eq!(output.status, Some(0));
    }

    let start = 1_000_000;
    let run_ms = 360_000;
    for (id, mean) in [(1, 2.5), (2, 0.1)] {
        let begin = start + (id - 1) * run_ms;
        change(&place, id, |record| {
            record["request"]["granted_at"] = json!(begin);
            record["ended_at"] = json!(begin + run_ms);
            record["ran_ms"] = json!(run_ms);
            record["usage"] = json!({"cores_mean":mean,"cores_peak":10.0,"memory_peak":1 << 30});
            record["conditions"] = json!({"cores":12,"load":null,"disk_free":null});
            record["origin"]["is_whole"] = json!(true);
        });
    }
    change(&place, 2, |record| record["result"] = json!("cancelled"));
    change(&place, 3, |record| {
        record["request"]["queued_at"] = json!(start + 100);
        record["request"]["granted_at"] = json!(start + 2 * run_ms);
        record["waited_ms"] = json!(2 * run_ms - 100);
    });

    let reports = || parsed(&place.ask(&["insights", "--json"]))["serial_measurements"].clone();
    let found = reports();
    assert_eq!(found.as_array().unwrap().len(), 2, "{found}");
    for (row, id) in found.as_array().unwrap().iter().zip([2, 1]) {
        assert_eq!(row["job"], id);
        assert_eq!(row["waiting_jobs"], 1);
        assert_eq!(row["cores_peak"], 10.0);
        assert_eq!(row["ran_ms"], run_ms);
        let message = row["message"].as_str().unwrap();
        assert!(message.contains("smaller batches"), "{message}");
        assert!(message.contains("--use"), "{message}");
        assert!(place.ask(&["insights"]).contains(message));
        let waited = place
            .tool()
            .args(["wait", "--json", &id.to_string()])
            .output()
            .unwrap();
        let waited = parsed(&String::from_utf8(waited.stdout).unwrap());
        assert_eq!(waited["advice"], message, "{waited}");
    }

    // Busy jobs and named resources held by a peer are not evidence of serial blockage.
    change(&place, 1, |record| {
        record["usage"]["cores_mean"] = json!(8.0)
    });
    assert_eq!(reports().as_array().unwrap().len(), 1);
    let peer = place.job_record(3);
    change(&place, 3, |record| {
        record["request"]["need"] = json!({"use": {"simulator": 1}});
    });
    assert_eq!(reports(), json!([]));
    change(&place, 3, |record| *record = peer);
    assert_eq!(reports().as_array().unwrap().len(), 1);

    place.set("queue.warn_after", "10m");
    assert_eq!(reports(), json!([]));
    place.set("queue.warn_after", "none");
    assert_eq!(reports(), json!([]));
}

/// Nobody may ever call it with the same words again, so there is no waiting for the third time.
#[test]
fn one_job_is_enough_if_the_call_itself_asked_for_the_whole_machine() {
    let place = twelve_cores();
    let mut job = Watcher::new(place.run(&["--exclusive"], "go", "job"));
    job.finish();
    let mut other = Watcher::new(place.run(&[], "go", "other"));
    other.finish();
    as_if_for_a_minute(&place, 1, 4.6);
    // In seconds after the exclusive one started, which ran for a minute.
    let set = |id, queued: i64, granted: i64| {
        let at = |seconds: i64| 1_000_000_000 + seconds * 1000;
        change(&place, id, |record| {
            record["request"]["queued_at"] = at(queued).into();
            record["request"]["granted_at"] = at(granted).into();
            record["ended_at"] = at(granted + 60).into();
            record["waited_ms"] = ((granted - queued) * 1000).into();
        });
    };
    set(1, 0, 0);
    set(2, 15, 60);
    let expected = "It had the machine alone and used at most 4.6 cores, while 1 job waited: if no result \
                    is a time, start it with --use cores=5, and if a few are, start those alone and the \
                    rest like that";
    assert_eq!(advice(&place, 1).as_deref(), Some(expected));
    assert!(place.ask(&["usage"]).contains(expected));

    type Edit = fn(&mut Value);
    let cases: [(&str, u64, Edit); 4] = [
        ("whoever wrote a rule thought about it", 1, |record| {
            record["origin"]["by_call"] = false.into()
        }),
        ("the clock was set", 2, |record| {
            record["waited_ms"] = 5000.into()
        }),
        ("it waited for something else", 2, |record| {
            record["request"]["need"] = json!({ "use": { "simulator": 1 } })
        }),
        ("it was gone before it had a place", 2, |record| {
            record["request"]["granted_at"] = Value::Null;
            record["ended_at"] = Value::Null;
            record["result"] = Value::Null;
        }),
    ];
    for (why, id, edit) in cases {
        let whole = place.job_record(id);
        change(&place, id, edit);
        assert_eq!(advice(&place, 1), None, "{why}");
        assert!(!place.ask(&["usage"]).contains("machine alone"), "{why}");
        change(&place, id, |record| *record = whole);
    }
    // It waited for longer than that, but not for this one.
    for (queued, granted) in [(-100, 20), (40, 60), (55, 500), (-90, -10), (70, 200)] {
        set(2, queued, granted);
        assert_eq!(advice(&place, 1), None, "{queued} to {granted}");
    }
    // Since then a rule says it, and only a short job has shown how that goes.
    set(2, 15, 60);
    let mut short = Watcher::new(place.run(&["--exclusive"], "go", "job"));
    short.finish();
    assert!(place.ask(&["usage"]).contains(expected));
    change(&place, short.id(), |record| {
        record["origin"]["by_call"] = false.into()
    });
    assert!(!place.ask(&["usage"]).contains("machine alone"));

    set(2, 70, 200);
    place.set("answer.advise_after", "0s");
    assert_eq!(advice(&place, 1), None);
    set(2, 59, 60);
    assert!(advice(&place, 1).is_some());
}

#[cfg(unix)]
#[test]
fn a_rule_counts_as_one_in_a_command_of_several_parts_too() {
    let place = twelve_cores();
    let program = rule(&place, "--exclusive");
    let mut both = place.tool();
    both.args(["run", "sh", "-c", &format!("{program} && true")]);
    for command in [both, place.run(&[], "go", "job")] {
        let mut job = Watcher::new(command);
        job.finish();
        let record = place.job_record(job.id());
        assert_eq!(record["request"]["need"], "exclusive");
        assert_eq!(record["origin"]["by_call"], false, "{record}");
    }
}

#[test]
fn what_proves_nothing_is_left_out() {
    let place = twelve_cores();
    rule(&place, "--use cores=6");
    assert!(after(&place, &[], &[1.0; 3]).is_some());
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 5] = [
        ("failed", |record| record["result"] = "failed".into()),
        ("short", |record| record["ran_ms"] = 29_000.into()),
        ("busy", |record| record["conditions"]["load"] = 1e6.into()),
        ("another program works for it", |record| {
            record["load_before"] = 1.0.into();
            record["conditions"]["load"] = 4.0.into();
        }),
        ("not measured", |record| record["usage"] = Value::Null),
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
    let list = place.ask(&["usage"]);
    assert!(list.contains("write --use cores=1 for"), "{list}");
}

#[test]
fn a_job_without_a_place_of_its_own_says_nothing_about_its_command() {
    let place = twelve_cores();
    let tool = place.tool().get_program().to_owned();
    let mut commands = Vec::new();
    for _ in 0..3 {
        let mut inside = place.tool();
        inside.arg("run").args(place.helper("launch", "outer"));
        inside.arg(&tool).arg("run").args(place.helper("go", "job"));
        let mut off = place.run(&[], "go", "job");
        off.env("MACHINE_LOCK", "off");
        commands.extend([inside, off, place.run(&["--use", "none"], "go", "job")]);
    }
    for command in commands {
        assert_eq!(Watcher::new(command).finish().status, Some(0));
    }
    let is_ours = |id: &u64| {
        let words = place.job_record(*id)["request"]["words"].to_string();
        !words.contains("launch")
    };
    let ours: Vec<_> = place.jobs().into_iter().filter(is_ours).collect();
    assert_eq!(ours.len(), 9);
    for id in &ours {
        as_if_for_a_minute(&place, *id, 1.0);
        let record = place.job_record(*id);
        assert!(record["request"]["without_place"].is_string(), "{record}");
    }
    assert!(ours.iter().all(|id| advice(&place, *id).is_none()));
    assert_eq!(place.job_record(ours[0])["request"]["inside"]["id"], 1);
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
    after(&place, &["--label", "by day"], &[1.9, 1.2, 0.8]);
    for id in 1..=3 {
        change(&place, id, |record| {
            record["origin"]["is_whole"] = true.into()
        });
    }
    let options = ["--use", "cores=2", "--label", "the nightly"];
    assert_eq!(after(&place, &options, &[0.1; 3]), None);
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
    let folder = place.root.display();
    let labelled = lines.iter().filter(|line| line.contains("  the nightly: "));
    let labelled: Vec<_> = labelled.collect();
    assert_eq!(labelled.len(), 1, "{text}");
    assert!(labelled[0].ends_with(&format!("  ({folder})")), "{text}");
    assert!(lines[ruled].contains("  by day: "), "{text}");
    assert!(lines[ruled].ends_with(&format!("  ({folder})")), "{text}");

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
    assert_eq!(row["label"], "by day");
    let labels = rows.as_array().unwrap().iter().map(|row| &row["label"]);
    assert!(labels.into_iter().any(|label| label == "the nightly"));
}

#[test]
fn a_missing_cpu_peak_still_allows_serial_advice_but_never_a_budget() {
    let place =
        Place::with("cores 16\nslots 2\nmemory 24\nadaptive.enabled true\nadaptive.min_samples 1");
    for (options, name) in [(&["--exclusive"][..], "measure"), (&[][..], "peer")] {
        Watcher::new(place.run(options, "go", name))
            .finish()
            .expect(0, "passed");
    }
    let start = 1_000_000;
    let ran = 4_849_136;
    change(&place, 1, |r| {
        r["request"]["granted_at"] = json!(start);
        r["ended_at"] = json!(start + ran);
        r["ran_ms"] = json!(ran);
        r["usage"] = json!({"cores_mean":3.81,"cores_peak":null,"memory_peak":6_u64<<30});
        r["conditions"] = json!({"cores":16,"load":null,"disk_free":null});
        r["origin"]["is_whole"] = json!(true);
    });
    change(&place, 2, |r| {
        r["request"]["queued_at"] = json!(start + 100);
        r["request"]["granted_at"] = json!(start + ran);
        r["waited_ms"] = json!(ran - 100);
    });
    let report = || parsed(&place.ask(&["insights", "--json"]));
    let insights = report();
    let row = &insights["serial_measurements"][0];
    assert_eq!(row["job"], 1, "{insights}");
    assert_eq!(row["cores_mean"], 3.81);
    assert_eq!(row.get("cores_peak"), Some(&Value::Null));
    let message = row["message"].as_str().unwrap();
    assert!(message.contains("peak unavailable"), "{message}");
    assert!(place.ask(&["insights"]).contains(message));
    assert_eq!(
        parsed(&place.ask(&["wait", "1", "--json"]))["advice"],
        message
    );
    let group = insights["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["last_job"] == 1)
        .unwrap();
    assert_eq!(group["samples"], 0);
    assert!(group["budget"].is_null());
    assert_eq!(group["rejected"]["CPU peak is missing or zero"], 1);
    change(&place, 1, |r| {
        r["load_before"] = json!(1.0);
        r["conditions"]["load"] = json!(10.0);
    });
    assert_eq!(report()["serial_measurements"], json!([]));
    change(&place, 1, |r| r["conditions"]["load"] = Value::Null);
    for (mean, peak) in [(4.01, None), (3.81, Some(3.0)), (-1.0, None)] {
        change(&place, 1, |r| {
            r["usage"]["cores_mean"] = json!(mean);
            r["usage"]["cores_peak"] = json!(peak);
        });
        assert_eq!(report()["serial_measurements"], json!([]));
    }
}
