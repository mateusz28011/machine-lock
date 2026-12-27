//! Low available memory pauses admission until there is room again.

use crate::support::Place;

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
