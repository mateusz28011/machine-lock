//! Options, exit statuses and the directory of the pool.

use std::fs;

use crate::support::{Job, Place};

#[test]
fn the_exit_status_passes_through_and_the_place_is_free_again() {
    let place = Place::new();
    Job::new(place.start_with("exit", "failed", "23")).exit_with(23);
    let mut after = place.start(&["--exclusive"], "go", "after");
    after.succeed();
    assert_eq!(after.messages, "");
    place.assert_empty();
}

#[test]
fn a_missing_program_is_127_and_a_file_that_is_no_program_is_126() {
    let place = Place::new();
    let file = place.root.join("notes.txt");
    fs::write(&file, "not a program").unwrap();
    place.refused(&["no-such-program-anywhere"], 127);
    place.refused(&[file.to_str().unwrap()], 126);
    place.assert_empty();
}

#[test]
fn wrong_usage_is_2() {
    let place = Place::new();
    let cases: [&[&str]; 14] = [
        &[],
        &["--"],
        &["--exclusive"],
        &["--timeout"],
        &["--timeout", "5m"],
        &["--timeout", "5", "program"],
        &["--no-such-option", "program"],
        &["--exclusive", "--use", "cores=1", "program"],
        &["explain"],
        &["status", "extra"],
        &["settings", "extra"],
        &["set", "slots"],
        &["priority", "1"],
        &["priority", "first", "1"],
    ];
    for args in cases {
        let errors = place.refused(args, 2);
        assert!(errors.contains("usage: "), "{args:?}: {errors}");
    }
    let errors = place.refused(&["--timeout", "5", "program"], 2);
    let hint = "machine-lock: --timeout: '5' needs a unit: 5s, 5m or 5h\n";
    assert!(errors.starts_with(hint), "{errors}");
}

#[test]
fn help_and_version_are_printed() {
    let place = Place::new();
    let help = place.ask(&["--help"]);
    assert!(help.contains("MACHINE_LOCK_DIR"));
    // An agent reads it whole, before its first command.
    assert!(help.lines().count() <= 45, "{help}");
    for words in [&["help"][..], &["run", "--help"], &["explain", "-h"]] {
        assert_eq!(place.ask(words), help);
    }
    let of_settings = place.ask(&["help", "settings"]);
    assert_eq!(place.ask(&["set", "--help"]), of_settings);
    let settings = place.ask(&["settings"]);
    for line in settings.lines().skip(1) {
        let name = line.split(' ').next().unwrap();
        let is_there = name.starts_with("resources.") || of_settings.contains(name);
        assert!(is_there, "no {name} in: {of_settings}");
    }
    let expected = concat!("machine-lock ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(place.ask(&["--version"]), expected);
}

#[test]
fn off_runs_the_command_without_a_place() {
    let place = Place::new();
    let first = place.hold(&["--exclusive"], "first");
    let mut command = place.start_with("exit", "off", "3");
    command.env("MACHINE_LOCK", "off");
    let mut off = Job::new(command);
    off.exit_with(3);
    assert_eq!(off.messages, "");
    assert_ne!(place.told("off", "MACHINE_LOCK_JOBS"), "");
    place.let_go("first", first);
}

#[test]
fn unusable_variables_are_refused() {
    let place = Place::new();
    for (name, value) in [
        ("MACHINE_LOCK", "/some/file"),
        ("MACHINE_LOCK_DIR", "relative"),
        ("MACHINE_LOCK_REQUESTER", "nobody"),
    ] {
        let mut command = place.tool();
        command.env(name, value).args(place.helper("go", "never"));
        let mut job = Job::new(command);
        job.exit_with(2);
        assert!(job.messages.contains(name), "{}", job.messages);
    }
    assert!(!place.has("never", "started"));
}

#[test]
fn a_file_is_no_pool() {
    let place = Place::new();
    fs::write(&place.pool, "").unwrap();
    place.start(&[], "go", "never").exit_with(2);
    assert!(!place.has("never", "started"));
}

#[test]
fn the_default_pool_is_in_a_private_directory_of_the_user() {
    let place = Place::new();
    let directory = if cfg!(target_os = "macos") {
        "Library/Application Support/machine-lock"
    } else if cfg!(windows) {
        "machine-lock"
    } else {
        ".local/state/machine-lock"
    };
    let directory = place.root.join(directory);
    // The second time the directory exists and is open to others.
    for name in ["new", "existing"] {
        let mut command = place.tool();
        command.env_remove("MACHINE_LOCK_DIR");
        command.env_remove("XDG_STATE_HOME");
        command.env("HOME", &place.root);
        command.env("LOCALAPPDATA", &place.root);
        command.args(place.helper("go", name));
        Job::new(command).succeed();
        assert!(directory.join("requests").is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(mode(&directory), 0o700, "{name}");
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn a_new_pool_is_private_and_one_in_an_open_directory_is_open() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    place.start(&[], "go", "new").succeed();
    assert_eq!(mode(&place.pool), 0o700);

    fs::remove_dir_all(&place.pool).unwrap();
    fs::create_dir(&place.pool).unwrap();
    fs::set_permissions(&place.pool, fs::Permissions::from_mode(0o770)).unwrap();
    let first = place.hold(&[], "first");
    assert_eq!(mode(&place.pool), 0o770);
    assert_eq!(mode(&place.requests()), 0o770);
    for name in [
        "mutex",
        "next-id",
        "last-pass",
        "version",
        "requests/1.lease",
        "requests/1.json",
    ] {
        assert_eq!(mode(&place.pool.join(name)), 0o660, "{name}");
    }
    place.let_go("first", first);
}

/// Somebody could have put another file of this user in the place of one of the pool's.
#[test]
fn a_link_to_another_file_is_no_file_of_a_pool() {
    let place = Place::new();
    place.start(&[], "go", "first").succeed();
    let target = place.root.join("target");
    fs::write(&target, "precious").unwrap();
    let hard = |name: &str| fs::hard_link(&target, place.pool.join(name));
    #[cfg(unix)]
    let soft = |name: &str| std::os::unix::fs::symlink(&target, place.pool.join(name));
    #[cfg(windows)]
    let soft = hard; // Links of the other kind need a special right there.
    for name in ["mutex", "last-pass"] {
        for link in [&hard as &dyn Fn(&str) -> _, &soft] {
            fs::remove_file(place.pool.join(name)).unwrap();
            link(name).unwrap();
            if name == "mutex" {
                place.start(&[], "go", "never").exit_with(2);
            } else {
                // Nobody can start, because nobody can say when the last pass was.
                place.start(&["--try"], "go", "never").exit_with(4);
            }
        }
        fs::remove_file(place.pool.join(name)).unwrap();
        place.start(&[], "go", &format!("after-{name}")).succeed();
    }
    assert!(!place.has("never", "started"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "precious");
}

/// The user who put a link there chose the other directory and its mode.
#[cfg(unix)]
#[test]
fn a_default_directory_behind_a_link_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    let shared = place.root.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    for parent in ["Library/Application Support", ".local/state"] {
        let parent = place.root.join(parent);
        fs::create_dir_all(&parent).unwrap();
        std::os::unix::fs::symlink(&shared, parent.join("machine-lock")).unwrap();
    }
    let mut command = place.tool();
    command.env_remove("MACHINE_LOCK_DIR");
    command.env_remove("XDG_STATE_HOME");
    command.env("HOME", &place.root);
    command.args(place.helper("go", "linked"));
    Job::new(command).succeed();
    assert!(shared.join("requests").is_dir());
    assert_eq!(mode(&shared), 0o755);
}

#[cfg(unix)]
#[test]
fn a_queue_that_cannot_be_read_is_an_error() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        println!("skipped: root can read everything");
        return;
    }
    let place = Place::new();
    fs::create_dir_all(place.requests()).unwrap();
    // New commands can be written down, but nobody can see who else is there.
    let set_mode = |mode| {
        let permissions = fs::Permissions::from_mode(mode);
        fs::set_permissions(place.requests(), permissions).unwrap();
    };
    set_mode(0o300);
    let mut never = place.start(&[], "go", "never");
    let run = never.finish();
    let status = place.output(&["status"]).status;
    set_mode(0o700); // or the directory cannot be removed
    assert_eq!((run.code(), status.code()), (Some(2), Some(2)));
    assert!(!place.has("never", "started"));
}
