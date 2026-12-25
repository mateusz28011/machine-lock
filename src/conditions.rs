//! How loaded the machine is and how full the disk. A test that fails only because of that is easily
//! taken for one that is broken.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::system;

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

/// Looks at the machine again and again, in a thread of its own: a disk whose server is gone may never
/// answer, and nothing else has to wait for that.
pub struct Watcher {
    worst: Arc<Mutex<Option<Conditions>>>,
    /// Closed when the time is over.
    stop: Sender<()>,
    /// Closed after the last look.
    is_done: Receiver<()>,
}

impl Watcher {
    pub fn start(folder: PathBuf) -> Self {
        let (stop, is_stopped) = channel();
        let (done, is_done) = channel::<()>();
        let worst = Arc::new(Mutex::new(None));
        let watcher = Watcher {
            worst: worst.clone(),
            stop,
            is_done,
        };
        let watch = move || {
            let _done = done;
            let mut is_last = false;
            loop {
                let now = Conditions::now(&folder);
                let mut worst = worst.lock().expect("nobody fails with it");
                *worst = Some(worst.map_or(now, |worst: Conditions| worst.or_worse(now)));
                drop(worst);
                if is_last {
                    return;
                }
                let each = Duration::from_secs(1);
                is_last = is_stopped.recv_timeout(each) != Err(RecvTimeoutError::Timeout);
            }
        };
        // Without a thread to spare nobody learns what the machine was like, and the command goes on.
        let _ = thread::Builder::new().spawn(watch);
        watcher
    }

    /// The worst since the start, with a last look unless that takes too long.
    pub fn stop(self) -> Option<Conditions> {
        drop(self.stop);
        let _ = self.is_done.recv_timeout(Duration::from_secs(1));
        *self.worst.lock().expect("nobody fails with it")
    }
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

    #[test]
    fn this_machine_tells() {
        let now = Conditions::now(&std::env::temp_dir());
        assert_eq!(now.load.is_some(), cfg!(unix));
        assert!(now.disk_free.is_some_and(|bytes| bytes > 0), "{now:?}");
        let worst = Watcher::start(std::env::temp_dir()).stop().expect("a look");
        assert_eq!(worst.cores, now.cores);
        assert!(worst.disk_free.is_some(), "{worst:?}");
    }
}
