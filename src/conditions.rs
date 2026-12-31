//! How loaded the machine is and how full the disk. A test that fails only because of that is easily
//! taken for one that is broken.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::job::usage::{Meter, Spent, Usage};
use crate::system;

const EACH: Duration = Duration::from_secs(1);

/// Now, or the worst of a whole time.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conditions {
    /// How many processes ran or wanted to, on average over a minute. Windows does not say.
    pub load: Option<f64>,
    pub cores: u64,
    /// Bytes that this user can still write where the command runs.
    pub disk_free: Option<u64>,
}

impl Conditions {
    pub fn now(folder: &Path) -> Self {
        let load = system::load();
        Conditions {
            load: load.map(|load| (load * 100.0).round() / 100.0),
            cores: system::cores(),
            disk_free: system::disk_free(folder),
        }
    }

    pub fn or_worse(self, other: Self) -> Self {
        let either = [self.disk_free, other.disk_free].into_iter().flatten();
        Conditions {
            load: match (self.load, other.load) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            },
            disk_free: either.min(),
            ..self
        }
    }
}

/// Looks at the machine and at one command again and again, in a thread of its own: a disk whose server
/// is gone may never answer, and nothing else has to wait for that.
pub struct Watcher {
    /// With how long the last look at the command took.
    seen: Arc<Mutex<(Option<Conditions>, Meter, Duration)>>,
    started: Instant,
    /// Closed when the time is over.
    stop: Sender<()>,
    /// Closed after the last look.
    is_done: Receiver<()>,
}

impl Watcher {
    /// `spent` says what the command has taken since `started`, if it can.
    pub fn start(
        folder: PathBuf,
        started: Instant,
        spent: impl Fn() -> Option<Spent> + Send + 'static,
    ) -> Self {
        let (stop, is_stopped) = channel();
        let (done, is_done) = channel::<()>();
        let seen = Arc::new(Mutex::new((None, Meter::default(), Duration::ZERO)));
        let watcher = Watcher {
            seen: seen.clone(),
            started,
            stop,
            is_done,
        };
        let watch = move || {
            let _done = done;
            let mut is_last = false;
            let mut pause = EACH;
            loop {
                let look = Instant::now();
                if let Some(spent) = spent() {
                    let mut seen = seen.lock().expect("nobody fails with it");
                    seen.1.look(started.elapsed(), spent);
                    seen.2 = look.elapsed();
                }
                // With very many processes it looks less often, so that it never costs anybody much.
                let next_pause = (look.elapsed() * 500).clamp(EACH, 5 * EACH);
                let now = Conditions::now(&folder);
                let mut seen = seen.lock().expect("nobody fails with it");
                let worst = seen.0;
                seen.0 = Some(worst.map_or(now, |worst| worst.or_worse(now)));
                drop(seen);
                if is_last {
                    return;
                }
                is_last = is_stopped.recv_timeout(pause) != Err(RecvTimeoutError::Timeout);
                // Not after the first look, which costs more than all others.
                pause = next_pause;
            }
        };
        // Without a thread to spare nobody learns what the machine was like, and the command goes on.
        let _ = thread::Builder::new().spawn(watch);
        watcher
    }

    /// Only publish a mean when the most recent measurement is still fresh.
    pub fn running_mean(&self) -> Option<f64> {
        let seen = self.seen.try_lock().ok()?;
        recent_mean(&seen.1, seen.2, self.started.elapsed())
    }

    /// The worst since the start and what the command took, with a last look unless that takes too long.
    pub fn stop(self) -> (Option<Conditions>, Option<Usage>) {
        let end = self.started.elapsed();
        drop(self.stop);
        let _ = self.is_done.recv_timeout(Duration::from_secs(1));
        let seen = self.seen.lock().expect("nobody fails with it");
        (seen.0, seen.1.usage(end))
    }
}

// CPU time is cumulative even when a gap invalidates the busiest ten seconds. In a look that took long
// it was read at an unknown moment, and what was spent since then would be missing.
fn recent_mean(meter: &Meter, look: Duration, elapsed: Duration) -> Option<f64> {
    if look > EACH {
        return None;
    }
    let since = elapsed.saturating_sub(5 * EACH);
    Some(meter.usage(since)?.cores_mean)
}

/// `load 31 on 12 cores · 0.2 GB of disk free`, or nothing when the system says nothing.
impl fmt::Display for Conditions {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let load = self
            .load
            .map(|load| format!("load {load:.0} on {} cores", self.cores));
        let disk = self.disk_free.map(|bytes| match bytes as f64 / 1e9 {
            free if free < 10.0 => format!("{free:.1} GB of disk free"),
            free => format!("{free:.0} GB of disk free"),
        });
        let known: Vec<_> = [load, disk].into_iter().flatten().collect();
        f.write_str(&known.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worst_of_two_moments_is_kept_and_told() {
        let conditions = |load, disk_free| Conditions {
            load,
            cores: 12,
            disk_free,
        };
        let (calm, busy) = (
            conditions(Some(3.4), Some(180_000_000)),
            conditions(Some(30.6), Some(41_000_000_000)),
        );
        let worst = calm.or_worse(busy);
        assert_eq!(worst, busy.or_worse(calm));
        assert_eq!(
            worst.to_string(),
            "load 31 on 12 cores · 0.2 GB of disk free"
        );
        assert_eq!(busy.to_string(), "load 31 on 12 cores · 41 GB of disk free");
        let unknown = conditions(None, None);
        assert_eq!(unknown.or_worse(calm), calm);
        assert_eq!(calm.or_worse(unknown), calm);
        assert_eq!(unknown.to_string(), "");
    }

    /// A disk whose server is gone can keep the watcher from every look but the first.
    #[test]
    fn what_a_command_took_is_unknown_if_nobody_looked_at_its_end() {
        let (first, is_first) = channel();
        let (_never, never) = channel::<()>();
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let spent = move || {
            if looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                let _ = never.recv();
            }
            let _ = first.send(());
            Some(Spent {
                time: Duration::from_millis(1),
                memory: Some(1),
            })
        };
        let watcher = Watcher::start(std::env::temp_dir(), Instant::now(), spent);
        is_first.recv().unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(watcher.stop().1, None);
    }

    #[test]
    fn a_fresh_cumulative_cpu_reading_recovers_after_a_sampling_gap() {
        let mut meter = Meter::default();
        for second in [1, 12, 13] {
            let time = Duration::from_secs(second);
            meter.look(time, Spent { time, memory: None });
        }
        let end = Duration::from_secs(13);
        assert_eq!(meter.usage(end).unwrap().cores_peak, None);
        assert_eq!(recent_mean(&meter, EACH, end), Some(1.0));
        assert_eq!(recent_mean(&meter, EACH, end + 6 * EACH), None);
        assert_eq!(recent_mean(&meter, 2 * EACH, end), None);
    }

    #[test]
    fn this_machine_tells() {
        let now = Conditions::now(&std::env::temp_dir());
        assert_eq!(now.load.is_some(), cfg!(unix));
        assert!(now.disk_free.is_some_and(|bytes| bytes > 0), "{now:?}");
        let watcher = Watcher::start(std::env::temp_dir(), Instant::now(), || None);
        let (worst, usage) = watcher.stop();
        let worst = worst.expect("a look");
        assert_eq!(usage, None);
        assert_eq!(worst.cores, now.cores);
        assert!(worst.disk_free.is_some(), "{worst:?}");
    }
}
