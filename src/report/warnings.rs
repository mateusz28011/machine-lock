//! Warnings derived from the same queue snapshot as the rest of status.

use std::{collections::BTreeMap, time::Duration};

use serde::Serialize;

use crate::duration::show;
use crate::ledger::now;
use crate::options::{CORES, SLOTS};
use crate::pool::{Pool, Snapshot};
use crate::record::Record;
use crate::schedule::{self, Policy, Quantity};

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Warning {
    LongWait {
        message: String,
        job: u64,
        waited_ms: u64,
        waiting_jobs: usize,
    },
    UnreservedCapacity {
        message: String,
        unreserved: BTreeMap<&'static str, f64>,
    },
    LowCpuUse {
        message: String,
        job: u64,
        cores_mean: f64,
        reserved: f64,
    },
    ExclusiveBlocker {
        message: String,
        job: u64,
    },
}

impl Warning {
    pub fn message(&self) -> &str {
        match self {
            Self::LongWait { message, .. }
            | Self::UnreservedCapacity { message, .. }
            | Self::LowCpuUse { message, .. }
            | Self::ExclusiveBlocker { message, .. } => message,
        }
    }
}

pub(super) fn for_snapshot(
    snapshot: &Snapshot,
    settings: &crate::settings::Settings,
    in_use: &BTreeMap<&str, (Quantity, u64)>,
    jobs: &crate::job::record::Jobs,
) -> Vec<Warning> {
    let Some(warn_after) = settings.warn_after else {
        return Vec::new();
    };
    let observed = now();
    let overdue: Vec<_> = snapshot
        .waiting
        .iter()
        .filter_map(|(job, reason)| {
            let time = observed.saturating_sub(job.queued_at);
            (Duration::from_millis(time) >= warn_after).then_some((job.id, time, reason))
        })
        .collect();
    let Some(&(job, waited_ms, _)) = overdue
        .iter()
        .max_by_key(|(id, time, _)| (*time, std::cmp::Reverse(*id)))
    else {
        return Vec::new();
    };
    let waiting_jobs = overdue.len();
    let waited = show(Duration::from_millis(waited_ms));
    let message = if waiting_jobs == 1 {
        format!("job {job} has waited {waited}")
    } else {
        format!(
            "{waiting_jobs} jobs have waited at least {}, oldest job {job} for {waited}",
            show(warn_after)
        )
    };
    let mut warnings = vec![Warning::LongWait {
        message,
        job,
        waited_ms,
        waiting_jobs,
    }];
    if snapshot.problem.is_some() {
        return warnings;
    }

    for job in &snapshot.running {
        if !job.job || job.without_place.is_some() {
            continue;
        }
        let sample = jobs.look(job.id).and_then(|record| record.running_mean);
        let Some(mean) = recent_mean(sample, observed) else {
            continue;
        };
        if let Some(reserved) = underused(job, &settings.policy, mean) {
            warnings.push(Warning::LowCpuUse {
                message: format!("job {} averaged {mean} cores with {reserved} reserved. Check for external workers before reducing its budget", job.id),
                job:job.id,cores_mean:mean,reserved,
            });
        }
    }

    let exclusive = snapshot.running.iter().find(|job| {
        job.without_place.is_none()
            && job.need.is_exclusive()
            && overdue
                .iter()
                .any(|(_, _, reason)| reason.blocked_by.iter().any(|blocker| blocker.id == job.id))
    });
    if let Some(job) = exclusive {
        warnings.push(Warning::ExclusiveBlocker {
            message: format!(
                "job {} reserved the machine exclusively and is holding up the queue. Review past use with machine-lock insights",
                job.id
            ),
            job: job.id,
        });
        return warnings;
    }

    let unreserved: BTreeMap<_, _> = [CORES, SLOTS, "memory"]
        .into_iter()
        .filter_map(|name| {
            let (used, capacity) = in_use.get(name)?;
            let remainder = ((*capacity as f64 - used.as_f64()) * 100.0).floor() / 100.0;
            (remainder > 0.0).then_some((name, remainder))
        })
        .collect();
    if !unreserved.is_empty() {
        let amounts = unreserved
            .iter()
            .map(|(name, amount)| format!("{name}={amount}"));
        let amounts: Vec<_> = amounts.collect();
        warnings.push(Warning::UnreservedCapacity {
            message: format!(
                "jobs are waiting with {} unreserved in the pool. Check why each job is waiting",
                amounts.join(", ")
            ),
            unreserved,
        });
    }
    warnings
}

/// A live warning goes to the caller of the underused job when placement also shows it as a blocker.
pub(crate) fn blocked_waiter_warning(
    pool: &Pool,
    job: &crate::job::record::Record,
    warn_after: Duration,
) -> Option<String> {
    let observed = now();
    let mean = recent_mean(job.running_mean, observed)?;
    let reserved = underused(&job.request, &pool.settings.policy, mean)?;
    let snapshot = pool.snapshot().ok()?;
    let id = job.id();
    if snapshot.problem.is_some() || !snapshot.running.iter().any(|record| record.id == id) {
        return None;
    }
    let (waiting, _) = snapshot
        .waiting
        .iter()
        .filter(|(record, reason)| {
            Duration::from_millis(observed.saturating_sub(record.queued_at)) >= warn_after
                && reason.blocked_by.iter().any(|blocker| blocker.id == id)
        })
        .min_by_key(|(record, _)| (record.queued_at, record.id))?;
    Some(format!(
        "job {id} averaged {mean} cores with {reserved} reserved and is blocking overdue job {}. Check for external workers before reducing its budget",
        waiting.id
    ))
}

fn recent_mean(sample: Option<(u64, f64)>, now: u64) -> Option<f64> {
    let (at, mean) = sample?;
    (now.checked_sub(at)? <= 60_000 && mean.is_finite() && mean >= 0.0).then_some(mean)
}

fn underused(job: &Record, policy: &Policy, mean: f64) -> Option<f64> {
    let resource = schedule::in_use(std::slice::from_ref(job), policy);
    let reserved = resource.get(CORES)?.0.as_f64();
    (mean * 2.0 < reserved).then_some(reserved)
}

#[test]
fn low_usage_needs_a_fresh_and_valid_sample() {
    assert_eq!(recent_mean(Some((80_000, 1.9)), 100_000), Some(1.9));
    for (at, mean) in [
        (10_000, 0.0),
        (110_000, 0.0),
        (80_000, -1.0),
        (80_000, f64::NAN),
    ] {
        assert_eq!(recent_mean(Some((at, mean)), 100_000), None);
    }
}

#[test]
fn low_usage_means_less_than_half_the_reservation() {
    use crate::job::record::{State, tests::record};

    let mut job = record(1, State::Running).request;
    job.need = crate::options::parse_need("cores=4").unwrap();
    let settings = crate::ledger::built_in_settings();
    assert_eq!(underused(&job, &settings.policy, 1.99), Some(4.0));
    assert_eq!(underused(&job, &settings.policy, 2.0), None);
}
