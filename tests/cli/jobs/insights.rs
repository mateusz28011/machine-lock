use super::support::Watcher;
use crate::support::Place;
use serde_json::{Value, json};
use std::fs;

#[test]
fn empty_insights_are_read_only_and_reject_unknown_flags() {
    let place = Place::new();
    let report: Value = serde_json::from_str(&place.ask(&["insights", "--json"])).unwrap();
    assert_eq!(report["jobs"], 0);
    assert_eq!(report["commands"], json!([]));
    assert_eq!(report["pressure"]["samples"], 0);
    assert!(!place.pool.join("version").exists());
    place.refused(&["insights", "--bad"], 2);
    assert_eq!(place.ask(&["insights", "--help"]), place.ask(&["--help"]));
}

#[test]
fn insights_account_for_every_sample_and_show_the_same_budget_as_explain() {
    let place = Place::with("cores 8\nmemory 16\nadaptive.enabled true\nadaptive.min_samples 2");
    for id in 1..=4 {
        let mut job = Watcher::new(place.run(&[], "go", "example"));
        assert_eq!(job.finish().status, Some(0));
        let mut row = place.job_record(id);
        row["ran_ms"] = json!(if id == 1 { 100 } else { 60000 });
        row["usage"] = json!({"cores_mean":1.0,"cores_peak":1.8,"memory_peak":1073741824});
        row["conditions"]["load"] = Value::Null;
        if id == 2 {
            row["result"] = json!("failed");
        }
        fs::write(
            place.pool.join(format!("jobs/{id}/record.json")),
            row.to_string(),
        )
        .unwrap();
    }
    let report: Value = serde_json::from_str(&place.ask(&["insights", "--json"])).unwrap();
    assert_eq!(report["jobs"], 4);
    assert_eq!(report["samples"], 2);
    assert_eq!(report["commands"].as_array().unwrap().len(), 1);
    let row = &report["commands"][0];
    assert_eq!(row["budget"], "cores=3,memory=2,slots=1");
    assert_eq!(row["rejected"].as_object().unwrap().len(), 2);
    let explain = place
        .tool()
        .arg("explain")
        .args(place.helper("go", "example"))
        .output()
        .unwrap();
    assert!(
        String::from_utf8(explain.stdout)
            .unwrap()
            .contains(row["budget"].as_str().unwrap())
    );
    let text = place.ask(&["insights"]);
    assert!(
        text.contains("cores=3,memory=2,slots=1") && text.contains("rejected"),
        "{text}"
    );
    place.set("adaptive.enabled", "false");
    assert!(place.ask(&["insights"]).contains("adaptive off"));
}

#[test]
fn exclusive_advice_requires_competing_work_and_spares_benchmarks() {
    let place = Place::with("cores 8\nmemory 16");
    for id in 1..=4 {
        let options: &[&str] = if id < 4 { &["--exclusive"] } else { &[] };
        let name = if id < 4 { "compile" } else { "other" };
        let mut job = Watcher::new(place.run(options, "go", name));
        assert_eq!(job.finish().status, Some(0));
        let mut row = place.job_record(id);
        row["ran_ms"] = json!(60000);
        row["usage"] = json!({"cores_mean":1.0,"cores_peak":1.8,"memory_peak":1073741824});
        row["conditions"]["load"] = Value::Null;
        let start = 100000 * id;
        row["request"]["queued_at"] = json!(start);
        row["request"]["granted_at"] = json!(start);
        row["ended_at"] = json!(start + 60000);
        fs::write(
            place.pool.join(format!("jobs/{id}/record.json")),
            row.to_string(),
        )
        .unwrap();
    }
    let report = || serde_json::from_str::<Value>(&place.ask(&["insights", "--json"])).unwrap();
    assert_eq!(report()["exclusive_jobs"], 3);
    assert!(report()["commands"][0]["exclusive_advice"].is_null());
    let mut other = place.job_record(4);
    other["request"]["queued_at"] = json!(300000);
    other["waited_ms"] = json!(100000);
    fs::write(place.pool.join("jobs/4/record.json"), other.to_string()).unwrap();
    let advice = report()["commands"][0]["exclusive_advice"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        advice.contains("--use cores=3,memory=2") && advice.contains("--lock-path"),
        "{advice}"
    );
    for id in 1..=3 {
        let mut row = place.job_record(id);
        row["request"]["words"] = json!(["cargo", "bench"]);
        fs::write(
            place.pool.join(format!("jobs/{id}/record.json")),
            row.to_string(),
        )
        .unwrap();
    }
    assert!(report()["commands"][0]["exclusive_advice"].is_null());
}
