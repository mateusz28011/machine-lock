use crate::support::Place;
use std::fs;

#[test]
fn batch_parallelism_is_checked_without_running_the_script() {
    let place = Place::with("cores 16");
    fs::write(
        place.root.join("build.cmd"),
        "@echo off\r\ncmake --build Builds -j 12 || exit /b 1\r\n",
    )
    .unwrap();
    let result = place.ask(&[
        "explain",
        "--use",
        "cores=4",
        "cmd.exe",
        "/d",
        "/c",
        "vc.bat",
        "call",
        "build.cmd",
    ]);
    assert!(result.contains("hard-coded parallelism"), "{result}");
    let exclusive = place.ask(&[
        "explain",
        "--exclusive",
        "cmd.exe",
        "/d",
        "/c",
        "vc.bat",
        "call",
        "build.cmd",
    ]);
    assert!(
        exclusive.contains("hard-coded parallelism") && exclusive.contains("MACHINE_LOCK_JOBS"),
        "{exclusive}"
    );
    let other = place.ask(&["explain", "--use", "cores=4", "echo", "build.cmd"]);
    assert!(!other.contains("hard-coded parallelism"), "{other}");
}
