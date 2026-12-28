use crate::support::Place;

#[test]
fn explain_reports_oversized_fixed_parallelism() {
    let place = Place::with("cores 8");
    for (command, warns) in [
        (
            &["cmake", "--build", "Builds", "--parallel", "12"][..],
            true,
        ),
        (&["sh", "-c", "cargo test --jobs=12"], true),
        (&["sh", "-c", "ninja -j \"$MACHINE_LOCK_JOBS\""], false),
        (&["ctest", "-j4"], false),
    ] {
        let arguments = [&["explain", "--use", "cores=4"][..], command].concat();
        let explanation = place.ask(&arguments);
        assert_eq!(
            explanation.contains("hard-coded parallelism"),
            warns,
            "{command:?} {explanation}"
        );
        assert!(explanation.contains("build jobs  4"), "{explanation}");
    }
}

#[test]
fn explain_keeps_exclusive_requests_and_suggests_reviewing_builds() {
    let place = Place::with("cores 8");
    let build = place.ask(&["explain", "--exclusive", "cargo", "build"]);
    assert!(build.starts_with("asks for    exclusive"), "{build}");
    assert!(build.contains("--lock-path"), "{build}");

    let benchmark = place.ask(&["explain", "--exclusive", "cargo", "bench"]);
    assert!(
        benchmark.starts_with("asks for    exclusive"),
        "{benchmark}"
    );
    assert!(!benchmark.contains("--lock-path"), "{benchmark}");
}
