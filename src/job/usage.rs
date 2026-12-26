//! What a command really takes of the machine, while it runs.

use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A build is as wide as in its widest part of this length. A shorter one is over before it is in
/// anybody's way.
const WINDOW: Duration = Duration::from_secs(10);

/// What the processes of a command have taken so far.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spent {
    /// The processor time, also of those that have ended.
    pub time: Duration,
    /// The bytes of memory that they have now.
    pub memory: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// How many cores it kept busy, on average over its whole time.
    pub cores_mean: f64,
    /// The same over the busiest ten seconds. Nothing if nobody looked often enough.
    pub cores_peak: Option<f64>,
    /// The most bytes of memory that all of its processes had together.
    pub memory_peak: Option<u64>,
}

/// Makes a `Usage` of looks at what was spent.
#[derive(Debug, Default)]
pub struct Meter {
    /// The time since the start and the processor time of the last looks. The first one is as old as the
    /// window or older, as soon as there is such a one.
    looks: VecDeque<(Duration, Duration)>,
    peak: f64,
    memory: Option<u64>,
    has_gap: bool,
}

fn mean(from: (Duration, Duration), to: (Duration, Duration)) -> f64 {
    let time = to.0.saturating_sub(from.0).as_secs_f64();
    match time > 0.0 {
        true => (to.1 - from.1).as_secs_f64() / time,
        false => 0.0,
    }
}

impl Meter {
    /// `at` is the time since the command started.
    pub fn look(&mut self, at: Duration, spent: Spent) {
        let start = (Duration::ZERO, Duration::ZERO);
        let last = *self.looks.back().unwrap_or(&start);
        if self.looks.is_empty() {
            self.looks.push_back(start);
        }
        // What a process has spent can be out of sight for a moment, when it ends during the look.
        let now = (at, spent.time.max(last.1));
        self.has_gap |= at - last.0 > WINDOW;
        self.looks.push_back(now);
        while self.looks.get(1).is_some_and(|next| at - next.0 >= WINDOW) {
            self.looks.pop_front();
        }
        if at - self.looks[0].0 >= WINDOW {
            self.peak = self.peak.max(mean(self.looks[0], now));
        }
        self.memory = self.memory.max(spent.memory);
    }

    /// Of a command that ended this long after its start. Nothing if nobody has looked since then:
    /// much can have happened after the last look.
    pub fn usage(&self, end: Duration) -> Option<Usage> {
        let (time, spent) = *self.looks.back().filter(|(time, _)| *time >= end)?;
        let in_all = mean((Duration::ZERO, Duration::ZERO), (time, spent));
        let rounded = |cores: f64| (cores * 100.0).round() / 100.0;
        Some(Usage {
            cores_mean: rounded(in_all),
            cores_peak: (!self.has_gap).then(|| rounded(self.peak.max(in_all))),
            memory_peak: self.memory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a meter says that looks every second while this many cores are busy.
    fn measured(cores: impl Iterator<Item = f64>) -> Usage {
        let mut meter = Meter::default();
        let mut time = 0.0;
        for (second, cores) in cores.enumerate() {
            time += cores;
            let spent = Spent {
                time: Duration::from_secs_f64(time),
                memory: Some(second as u64 % 7),
            };
            meter.look(Duration::from_secs(second as u64 + 1), spent);
        }
        meter.usage(Duration::ZERO).unwrap()
    }

    #[test]
    fn the_widest_part_of_a_command_is_its_peak() {
        let phases = |phases: &[(usize, f64)]| {
            let seconds = phases.iter().flat_map(|(n, cores)| vec![*cores; *n]);
            let usage = measured(seconds.collect::<Vec<_>>().into_iter());
            (usage.cores_mean, usage.cores_peak.unwrap())
        };
        // It compiles on eight cores and links on one.
        assert_eq!(phases(&[(60, 8.0), (120, 1.0)]), (3.33, 8.0));
        assert_eq!(phases(&[(120, 1.0), (60, 8.0)]), (3.33, 8.0));
        // Half a window is half as wide.
        assert_eq!(phases(&[(30, 0.0), (5, 8.0), (30, 0.0)]).1, 4.0);
        // One that is shorter than the window has its mean.
        assert_eq!(phases(&[(1, 6.0), (2, 0.0)]), (2.0, 2.0));
        assert_eq!(measured([1.0; 9].into_iter()).memory_peak, Some(6));
    }

    #[test]
    fn what_is_out_of_sight_for_a_moment_makes_no_peak() {
        let mut meter = Meter::default();
        for second in 1..=30 {
            let time = Duration::from_secs(if second == 20 { 3 } else { second });
            meter.look(Duration::from_secs(second), Spent { time, memory: None });
        }
        // Only what was spent since the look before is counted later.
        assert_eq!(
            meter.usage(Duration::from_secs(30)).unwrap().cores_peak,
            Some(1.1)
        );
    }

    #[test]
    fn who_did_not_look_knows_no_peak() {
        assert_eq!(Meter::default().usage(Duration::ZERO), None);
        let mut meter = Meter::default();
        for second in [1, 2, 40] {
            let time = Duration::from_secs(second);
            meter.look(time, Spent { time, memory: None });
        }
        let usage = meter.usage(Duration::from_secs(30)).unwrap();
        assert_eq!((usage.cores_mean, usage.cores_peak), (1.0, None));
    }
}
