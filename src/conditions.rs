//! How loaded the machine is and how full the disk. A test that fails only because of that is easily
//! taken for one that is broken.

use std::fmt;
use std::path::Path;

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
    }
}
