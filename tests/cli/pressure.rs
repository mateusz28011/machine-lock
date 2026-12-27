//! Low available memory pauses admission until there is room again.

use std::fs;
use std::time::UNIX_EPOCH;

use crate::support::Place;

#[test]
fn pressure_history_stays_disabled_until_the_queue_samples_an_enabled_threshold() {
    let place = Place::with("slots 1");
    let history = place.pool.join("pressure-history.json");
    assert!(!history.exists());
    place.set("pressure.min_free_memory", "999999GB");
    let text = fs::read_to_string(&history).unwrap();
    let samples: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    assert_eq!(samples.len(), 1);
    assert!(samples[0]["available"].is_u64());
    assert_eq!(samples[0]["minimum"], 999_999_000_000_000_u64);

    fs::File::options()
        .write(true)
        .open(&history)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    let before = fs::metadata(&history).unwrap().modified().unwrap();
    place.ask(&["status"]);
    let report: serde_json::Value =
        serde_json::from_str(&place.ask(&["insights", "--json"])).unwrap();
    assert_eq!(report["pressure"]["blocked_samples"], 1);
    assert_eq!(report["pressure"]["readings"][0], samples[0]);
    assert_eq!(
        report["pressure"]["min_available_bytes"],
        samples[0]["available"]
    );
    assert_eq!(fs::metadata(&history).unwrap().modified().unwrap(), before);
    place.set("pressure.min_free_memory", "0");
    assert_eq!(fs::metadata(&history).unwrap().modified().unwrap(), before);
}

#[test]
fn low_available_memory_refuses_an_immediate_job_and_queues_the_rest() {
    let place = Place::with("slots 2");
    let running = place.hold(&[], "already-running");
    place.set("pressure.min_free_memory", "999999GB");

    let mut refused = place.start(&["run", "--try"], "go", "refused");
    refused.exit_with(4);
    assert!(
        refused.messages.contains("available memory"),
        "{}",
        refused.messages
    );
    assert!(!place.has("refused", "started"));

    let (mut waiting, report) = place.queue_up(&[], "go", "waiting");
    assert!(report.contains("available memory"), "{report}");
    let report = place.ask(&["status"]);
    assert!(report.contains("pressure.min_free_memory"), "{report}");

    place.set("pressure.min_free_memory", "0");
    waiting.succeed();
    assert!(place.has("waiting", "started"));
    place.let_go("already-running", running);
    place.assert_empty();
}
