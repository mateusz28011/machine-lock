//! Options, exit statuses and the lock file itself.

use std::fs;
use std::process::Output;

use crate::support::{Job, Place};

fn output(place: &Place, args: &[&str]) -> Output {
    place.tool().args(args).output().expect("the tool runs")
}

#[test]
fn the_exit_status_passes_through_and_the_lock_is_free_again() {
    let place = Place::new();
    Job::new(place.start_with("exit", "failed", "23")).exit_with(23);
    let mut after = place.start(&[], "go", "after");
    after.succeed();
    assert_eq!(after.messages, "");
}

#[test]
fn a_missing_program_is_127_and_a_file_that_is_no_program_is_126() {
    let place = Place::new();
    let file = place.root.join("notes.txt");
    fs::write(&file, "not a program").unwrap();
    let missing = output(&place, &["no-such-program-anywhere"]);
    assert_eq!(missing.status.code(), Some(127));
    let refused = output(&place, &[file.to_str().unwrap()]);
    assert_eq!(refused.status.code(), Some(126));
    place.start(&[], "go", "after").succeed();
}

#[test]
fn wrong_usage_is_2() {
    let place = Place::new();
    let cases: [&[&str]; 8] = [
        &[],
        &["--"],
        &["--shared"],
        &["--exclusive"],
        &["--timeout"],
        &["--timeout", "5"],
        &["--no-such-option", "program"],
        &["status", "extra"],
    ];
    for args in cases {
        let output = output(&place, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.contains("usage: "), "{args:?}: {errors}");
    }
}

#[test]
fn help_and_version_are_printed() {
    let place = Place::new();
    let help = output(&place, &["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("MACHINE_LOCK_FILE"));
    let version = output(&place, &["--version"]);
    let expected = concat!("machine-lock ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(String::from_utf8_lossy(&version.stdout), expected);
}

#[test]
fn off_runs_the_command_without_the_lock() {
    let place = Place::new();
    let first = place.hold(&[], "first");
    let mut command = place.start_with("exit", "off", "3");
    command.env("MACHINE_LOCK", "off");
    let mut off = Job::new(command);
    off.exit_with(3);
    assert_eq!(off.messages, "");
    let told = place.wait_for("off", "started").variables;
    assert_ne!(
        told[2], "",
        "the number of jobs is given without the lock too"
    );
    place.let_go("first", first);
}

#[test]
fn unusable_settings_are_refused() {
    let place = Place::new();
    for (name, value) in [
        ("MACHINE_LOCK", "/some/file"),
        ("MACHINE_LOCK_FILE", "relative.lock"),
        ("MACHINE_LOCK_REQUESTER", "nobody"),
        ("MACHINE_LOCK_SHARED_LIMIT", "0"),
        ("MACHINE_LOCK_SHARED_LIMIT", "many"),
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
fn a_directory_is_no_lock_file() {
    let place = Place::new();
    fs::create_dir(&place.lock).unwrap();
    place.start(&[], "go", "never").exit_with(2);
    assert!(!place.has("never", "started"));
}

#[test]
fn the_default_lock_is_in_a_private_directory_of_the_user() {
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
        command.env_remove("MACHINE_LOCK_FILE");
        command.env_remove("XDG_STATE_HOME");
        command.env("HOME", &place.root);
        command.env("LOCALAPPDATA", &place.root);
        command.args(place.helper("go", name));
        Job::new(command).succeed();
        assert!(directory.join("machine.lock").is_file());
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
fn a_new_lock_file_is_open_to_all_users_and_an_old_one_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    place.start(&["--shared"], "go", "new").succeed();
    assert_eq!(mode(&place.lock), 0o666);
    assert_eq!(mode(&place.queue_directory()), 0o777);
    fs::set_permissions(&place.lock, fs::Permissions::from_mode(0o600)).unwrap();
    place.start(&["--shared"], "go", "old").succeed();
    assert_eq!(mode(&place.lock), 0o600);
}

#[cfg(unix)]
#[test]
fn a_link_to_another_file_is_no_lock_file() {
    let place = Place::new();
    let target = place.root.join("target");
    fs::write(&target, "precious").unwrap();
    std::os::unix::fs::symlink(&target, &place.lock).unwrap();
    place.start(&[], "go", "never").exit_with(2);
    assert!(!place.has("never", "started"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "precious");
}

#[test]
fn a_file_with_a_second_name_is_no_lock_file() {
    let place = Place::new();
    let target = place.root.join("target");
    fs::write(&target, "precious").unwrap();
    fs::hard_link(&target, &place.lock).unwrap();
    place.start(&[], "go", "never").exit_with(2);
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
    command.env_remove("MACHINE_LOCK_FILE");
    command.env_remove("XDG_STATE_HOME");
    command.env("HOME", &place.root);
    command.args(place.helper("go", "linked"));
    Job::new(command).succeed();
    assert!(shared.join("machine.lock").is_file());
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
    fs::create_dir(place.queue_directory()).unwrap();
    // New tickets can be written, but nobody can see who came first.
    let set_mode = |mode| {
        let permissions = fs::Permissions::from_mode(mode);
        fs::set_permissions(place.queue_directory(), permissions).unwrap();
    };
    set_mode(0o300);
    let mut never = place.start(&[], "go", "never");
    let run = never.finish();
    let status = output(&place, &["status"]).status;
    set_mode(0o700); // or the directory cannot be removed
    assert_eq!((run.code(), status.code()), (Some(2), Some(2)));
    assert!(!place.has("never", "started"));
}
