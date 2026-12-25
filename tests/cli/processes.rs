//! What a command leaves behind.

use crate::support::Place;

#[test]
fn a_process_left_behind_lives_on_and_does_not_keep_the_place() {
    let place = Place::new();
    for (name, options) in [("alone", &["--exclusive"][..]), ("beside", &[])] {
        place.start(options, "leave", name).succeed();
        let mut next = place.start(&["--exclusive"], "go", &format!("after-{name}"));
        next.succeed();
        assert_eq!(next.messages, "", "the place was not free");
        let left = format!("{name}-left");
        assert!(!place.has(&left, "done"));
        place.release(&left);
        place.wait_for(&left, "done");
    }
}
