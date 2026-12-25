//! `machine-lock status`

use std::fs;

use crate::support::Place;

fn status(place: &Place) -> String {
    let output = place.tool().arg("status").output().expect("the tool runs");
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn a_free_lock_is_held_by_nobody_and_looking_creates_no_file() {
    let place = Place::new();
    let expected = format!(
        "lock: {}\nheld by nobody\nnobody waits\n",
        place.lock.display()
    );
    assert_eq!(status(&place), expected);
    assert_eq!(fs::read_dir(&place.root).unwrap().count(), 0);
    place.start(&[], "go", "one").succeed();
    assert_eq!(status(&place), expected);
}

#[test]
fn it_prints_the_holders_and_the_queue_in_order() {
    let place = Place::new();
    let a = place.hold(&["--shared"], "a");
    let b = place.hold(&["--shared"], "b");
    let (mut c, _) = place.queue_up(&[], "go", "c");
    let (mut d, _) = place.queue_up(&["--shared"], "go", "d");
    let text = status(&place);
    let lines: Vec<_> = text.lines().collect();
    let expect = |line: &str, start: &str, pid: u32, end: &str| {
        assert!(line.starts_with(start), "{text}");
        assert!(line.contains(&format!(" s  pid {pid} in ")), "{text}");
        assert!(line.ends_with(end), "{text}");
    };
    assert_eq!(lines.len(), 7, "{text}");
    assert_eq!(lines[1], "held by:");
    expect(lines[2], "  shared     for ", a.child.id(), " a");
    expect(lines[3], "  shared     for ", b.child.id(), " b");
    assert_eq!(lines[4], "waiting, first to last:");
    expect(lines[5], "  1. exclusive  for ", c.child.id(), " c");
    expect(lines[6], "  2. shared     for ", d.child.id(), " d");
    place.let_go("a", a);
    place.let_go("b", b);
    c.succeed();
    d.succeed();
}

#[test]
fn after_two_dashes_status_is_a_program() {
    let place = Place::new();
    // Any program will do, and this one is at hand on every system.
    let program = place.tool().get_program().to_owned();
    let status = place
        .root
        .join(format!("status{}", std::env::consts::EXE_SUFFIX));
    #[cfg(unix)]
    std::os::unix::fs::symlink(program, status).unwrap();
    #[cfg(windows)]
    fs::copy(program, status).unwrap();
    for options in [&["--"][..], &["--shared"]] {
        let mut command = place.tool();
        command.env("PATH", &place.root).args(options);
        let output = command.args(["status", "--version"]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(text.starts_with("machine-lock "), "{output:?}");
    }
}
