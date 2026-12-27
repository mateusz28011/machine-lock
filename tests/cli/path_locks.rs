use serde_json::Value;

use crate::support::Place;

#[test]
fn any_matching_path_waits_while_unrelated_paths_can_run() {
    let place = Place::with("slots 3");
    let holder = place.hold(
        &[
            "--lock-path",
            "cache",
            "--lock-path=out",
            "--lock-path",
            "./out",
        ],
        "holder",
    );

    let status: Value = serde_json::from_str(&place.ask(&["status", "--json"])).unwrap();
    let paths = status["running"][0]["lock_paths"].as_array().unwrap();
    assert_eq!(paths.len(), 2, "{status}");
    for (path, name) in paths.iter().zip(["cache", "out"]) {
        let path = std::path::Path::new(path.as_str().unwrap());
        assert!(path.is_absolute() && path.ends_with(name), "{path:?}");
    }

    let errors = place.refused(&["--try", "--lock-path", "out", "not-started"], 4);
    assert!(errors.contains("no room now"), "{errors}");

    let (mut waiter, _) = place.queue_up(&["--lock-path", "./out"], "go", "waiter");
    place
        .start(&["--lock-path", "out/nested"], "go", "unrelated")
        .succeed();
    place.assert_waits("waiter");
    place.let_go("holder", holder);
    waiter.succeed();
    place.assert_order("holder", "waiter");
}

#[cfg(unix)]
#[test]
fn symlinks_to_parents_share_the_lock_for_a_path_that_does_not_exist() {
    let place = Place::with("slots 2");
    std::fs::create_dir(place.root.join("real")).unwrap();
    std::os::unix::fs::symlink("real", place.root.join("alias")).unwrap();
    let holder = place.hold(&["--lock-path", "real/new"], "holder");
    let (mut waiter, _) = place.queue_up(&["--lock-path", "alias/new"], "go", "waiter");
    place.let_go("holder", holder);
    waiter.succeed();
}

#[test]
fn a_rule_in_shell_text_locks_the_path_in_the_commands_folder() {
    let place = Place::with("slots 2\ncommands.work --lock-path out");
    std::fs::create_dir(place.root.join("sub")).unwrap();
    let holder = place.hold(&["--lock-path", "sub/out"], "holder");
    let explanation = place.ask(&["explain", "sh", "-c", "cd sub && work"]);
    assert!(explanation.contains("lock paths"), "{explanation}");
    let errors = place.refused(&["--try", "sh", "-c", "cd sub && work"], 4);
    assert!(errors.contains("no room now"), "{errors}");
    place.let_go("holder", holder);
}

#[test]
fn asking_for_a_path_is_incompatible_with_asking_for_nothing() {
    let place = Place::new();
    let errors = place.refused(&["--lock-path", "out", "--use", "none", "not-started"], 2);
    assert!(
        errors.contains("--lock-path") && errors.contains("--use none"),
        "{errors}"
    );
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn case_variants_share_a_lock_before_and_after_the_directory_is_created() {
    let place = Place::with("slots 2");
    std::fs::create_dir(place.root.join("Probe")).unwrap();
    if !place.root.join("probe").exists() {
        return;
    }
    let holder = place.hold(&["--lock-path", "Build"], "holder");
    std::fs::create_dir(place.root.join("build")).unwrap();
    place.refused(&["--try", "--lock-path", "bUiLd", "not-started"], 4);
    place.let_go("holder", holder);
}
