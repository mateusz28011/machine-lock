//! When repeated exclusive runs leave room for other work.

use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use serde::Serialize;

use super::advice::explains_load;
use super::record::{Record, State};
use crate::duration::show;
use crate::options::{CORES, Need};
use crate::settings::Settings;

/// One peer's measured wait overlapping the exclusive reservation.
pub(super) fn waited_during(job: &Record, other: &Record, at_least: Duration) -> bool {
    if job.id() == other.id() || !other.request.need.is_load() {
        return false;
    }
    let (Some(start), Some(end)) = (job.request.granted_at, job.ended_at) else {
        return false;
    };
    let until = match other.request.granted_at.or(other.ended_at) {
        Some(until) => until.min(end),
        None if other.state() == State::Waiting => end,
        None => return false,
    };
    let overlap = until.saturating_sub(start.max(other.request.queued_at));
    let waited = overlap.min(other.waited_ms.unwrap_or(u64::MAX));
    waited > 0 && Duration::from_millis(waited) >= at_least
}

#[derive(Serialize)]
pub(super) struct SerialMeasurement {
    job: u64,
    ran_ms: u64,
    cores_mean: f64,
    cores_peak: Option<f64>,
    waiting_jobs: usize,
    pub message: String,
}

/// A mostly idle reservation may be a serial measurement with bursts of compilation or setup.
/// The mean describes the long hold and is unsuitable for sizing the peak reservation.
pub(super) fn serial_measurement(
    job: &Record,
    records: &[Record],
    outer: &HashSet<u64>,
    at_least: Duration,
) -> Option<SerialMeasurement> {
    let ran_ms = job.ran_ms?;
    if Duration::from_millis(ran_ms) < at_least
        || !job.request.need.is_exclusive()
        || !matches!(job.state(), State::Passed | State::Cancelled)
        || job.is_left
        || job.request.without_place.is_some()
        || job.request.inside.is_some()
        || !job.request.around.is_empty()
        || outer.contains(&job.id())
        || !job.origin.as_ref().is_some_and(|origin| origin.is_whole)
    {
        return None;
    }
    let usage = job.usage?;
    let cores_mean = usage.cores_mean;
    let cores_peak = usage.cores_peak;
    let host = job.conditions?;
    if host.cores < 2
        || !(0.0..=host.cores as f64 / 4.0).contains(&cores_mean)
        || cores_peak.is_some_and(|peak| !peak.is_finite() || peak < cores_mean)
        // Without a reliable peak only credit the measured mean for a rise in system load.
        || !explains_load(
            cores_peak.unwrap_or(cores_mean),
            host.cores,
            host.load.unwrap_or_default(),
            job.load_before,
        )
    {
        return None;
    }
    let waiting_jobs = records
        .iter()
        .filter(|other| waited_during(job, other, at_least))
        .count();
    if waiting_jobs == 0 {
        return None;
    }
    let waited = if waiting_jobs == 1 {
        "1 job waited".into()
    } else {
        format!("{waiting_jobs} jobs waited")
    };
    let peak = match cores_peak {
        Some(peak) => format!(" and peaked at {peak:.2}"),
        None => " (CPU peak unavailable)".to_owned(),
    };
    Some(SerialMeasurement {
        job: job.id(),
        ran_ms,
        cores_mean,
        cores_peak,
        waiting_jobs,
        message: format!(
            "Job {} held the machine for {} while {waited}. It averaged {cores_mean:.2} of {} cores{peak}. \
             Check for serial measurements or external workers. \
             Split independent measurements into smaller batches and queue build and setup phases \
             separately with --use when they can share the machine.",
            job.id(),
            show(Duration::from_millis(ran_ms)),
            host.cores,
        ),
    })
}

pub(super) fn advice(jobs: &[&Record], all: &[Record], settings: &Settings) -> Option<String> {
    let at_least = settings.advise_after?;
    let capacities = &settings.policy.capacities;
    let latest = jobs.first()?;
    if latest.request.need != Need::Exclusive
        || latest.request.words.iter().any(|word| {
            let word = word.to_ascii_lowercase();
            word.contains("bench")
                || matches!(crate::shell::name(&word), "time" | "hyperfine" | "perf")
        })
    {
        return None;
    }
    let mut peaks = (0.0_f64, 0_u64);
    let mut samples = 0;
    let mut waiters = BTreeSet::new();
    for job in jobs {
        if job.request.need != Need::Exclusive {
            break;
        }
        if job.state() != State::Passed
            || job.is_left
            || job.request.without_place.is_some()
            || job.request.inside.is_some()
            || !job.request.around.is_empty()
            || job.origin.as_ref().is_some_and(|origin| !origin.is_whole)
            || all
                .iter()
                .any(|other| other.request.around.contains(&job.id()))
        {
            continue;
        }
        let usage = job.usage?;
        let cpu = usage.cores_peak?;
        let memory = usage.memory_peak?;
        let host = job.conditions?;
        if cpu < 0.5
            || !cpu.is_finite()
            || memory == 0
            || !explains_load(
                cpu,
                host.cores,
                host.load.unwrap_or_default(),
                job.load_before,
            )
        {
            return None;
        }
        peaks.0 = peaks.0.max(cpu);
        peaks.1 = peaks.1.max(memory);
        if Duration::from_millis(job.ran_ms?) < at_least {
            continue;
        }
        samples += 1;
        waiters.extend(
            all.iter()
                .filter(|other| waited_during(job, other, at_least))
                .map(Record::id),
        );
    }
    let cores = (peaks.0 * settings.adaptive_headroom).ceil() as u64;
    let memory = (peaks.1 as f64 * settings.adaptive_headroom / (1_u64 << 30) as f64).ceil() as u64;
    if samples < 3 || cores > capacities.get(CORES)? / 2 || memory > capacities.get("memory")? / 2 {
        return None;
    }
    let waiting = match waiters.len() {
        0 => return None,
        1 => ", while 1 job waited".to_owned(),
        n => format!(", while {n} jobs waited"),
    };
    let path = if latest.request.lock_paths.is_empty() {
        " If only a shared output needs protection, use --lock-path PATH for it on every writer."
    } else {
        " Keep the existing --lock-path reservations."
    };
    Some(format!(
        "{samples} measured runs held the machine alone{waiting}. If timing and isolation do not matter, replace --exclusive with --use cores={cores},memory={memory}.{path}"
    ))
}

#[cfg(test)]
mod tests {
    use super::super::record::tests::record;
    use super::super::usage::Usage;
    use super::*;
    use crate::conditions::Conditions;

    fn run(id: u64) -> Record {
        let mut job = record(id, State::Passed);
        job.request.need = Need::Exclusive;
        job.request.granted_at = Some(1_000_000);
        job.ended_at = Some(1_060_000);
        job.ran_ms = Some(60_000);
        job.usage = Some(Usage {
            cores_mean: 1.0,
            cores_peak: Some(2.0),
            memory_peak: Some(1 << 30),
        });
        job.conditions = Some(Conditions {
            cores: 8,
            load: None,
            disk_free: None,
        });
        job
    }

    #[test]
    fn exclusive_runs_need_reliable_peaks_and_room_for_two() {
        let mut settings = crate::ledger::built_in_settings();
        settings.policy.capacities.insert("cores".into(), 8);
        settings.policy.capacities.insert("memory".into(), 16);
        let mut runs = [run(3), run(2), run(1)];
        let waiting = record(4, State::Waiting);
        let check = |jobs: &[Record]| {
            advice(
                &jobs.iter().collect::<Vec<_>>(),
                std::slice::from_ref(&waiting),
                &settings,
            )
        };
        let text = check(&runs).unwrap();
        assert!(text.contains("--use cores=3,memory=2"));
        assert!(text.contains("1 job waited"));
        assert!(text.contains("--lock-path"));
        assert!(check(&runs[..2]).is_none());
        runs[0].request.words.push("bench".into());
        assert!(check(&runs).is_none());
        runs[0].request.words.pop();
        runs[0].request.words.push("/usr/bin/time.exe".into());
        assert!(check(&runs).is_none());
        runs[0].request.words.pop();
        runs[1].usage.as_mut().unwrap().cores_peak = Some(7.0);
        assert!(check(&runs).is_none());
        runs[1].usage = None;
        assert!(check(&runs).is_none());
    }
}
