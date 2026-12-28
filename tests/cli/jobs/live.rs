#[test]
fn run_and_wait_warn_about_an_underused_blocker_while_it_is_running() {
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc::{Receiver, channel};
    use std::thread;

    use serde_json::{Value, json};

    use super::support::Watcher;
    use crate::support::{HANG, Place, now, wait_until};

    fn errors(watch: &mut Watcher) -> Receiver<String> {
        let pipe = watch.child.stderr.take().expect("stderr is piped");
        let (send, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = send.send(line);
            }
        });
        lines
    }

    let place = Place::with("resources.cores 8\nqueue.warn_after 0s");
    let mut launch = place.run(&["--json", "--use", "cores=8"], "hold", "blocker");
    launch.stderr(Stdio::piped());
    let mut run = Watcher::new(launch);
    let run_errors = errors(&mut run);
    place.wait_for("blocker", "started");
    let mut waiting = place.queue_job(&["--use", "cores=1"], "go", "waiting");
    let mut observe = place.tool();
    observe.args(["wait", "1", "--json"]).stderr(Stdio::piped());
    let mut wait = Watcher::new(observe);
    let wait_errors = errors(&mut wait);

    // Seed a fresh CPU sample so the test observes the live warning without waiting for a sampler.
    let sample = place.pool.join("jobs/1/test-sample");
    let record_path = place.pool.join("jobs/1/record.json");
    let mut record = place.job_record(1);
    record["running_mean"] = json!([(now() / 1_000_000) as u64, 1.0]);
    fs::write(&sample, record.to_string()).unwrap();
    wait_until("the sample to be published", || {
        fs::rename(&sample, &record_path).ok()
    });

    let warning = "job 1 averaged 1 cores with 8 reserved and is blocking overdue job 2";
    for lines in [&run_errors, &wait_errors] {
        loop {
            let line = lines.recv_timeout(HANG).expect("live warning on stderr");
            if line.contains(warning) {
                break;
            }
        }
    }
    assert!(!place.has("waiting", "started"));
    place.release("blocker");
    for watcher in [&mut run, &mut wait] {
        let answer = watcher.finish();
        assert_eq!(answer.status, Some(0), "{answer:?}");
        let answer: Value = serde_json::from_str(&answer.text).expect("only JSON on stdout");
        assert_eq!(answer["state"], "passed");
    }
    waiting.finish().expect(0, "passed");
    for lines in [run_errors, wait_errors] {
        assert!(!lines.try_iter().any(|line| line.contains(warning)));
    }
}
