//! Warnings derived from the same queue snapshot as the rest of status.

use std::{collections::BTreeMap, time::Duration};

use serde::Serialize;

use crate::duration::show;
use crate::ledger::now;
use crate::options::{CORES, SLOTS};
use crate::pool::Snapshot;
use crate::schedule::Quantity;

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
        let Some((at, mean)) = jobs.look(job.id).and_then(|record| record.running_mean) else {
            continue;
        };
        let resource = crate::schedule::in_use(std::slice::from_ref(job), &settings.policy);
        let Some((used, _)) = resource.get(CORES) else {
            continue;
        };
        let reserved = used.as_f64();
        if underused(observed, at, mean, reserved) {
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

fn underused(now: u64, at: u64, mean: f64, reserved: f64) -> bool {
    now.checked_sub(at).is_some_and(|age| age <= 60_000) && mean >= 0.0 && mean * 2.0 < reserved
}

#[test]
fn low_usage_needs_a_fresh_sample_below_half_the_reservation() {
    assert!(underused(100_000, 80_000, 1.9, 4.0));
    assert!(!underused(100_000, 80_000, 2.0, 4.0));
    assert!(!underused(100_000, 10_000, 0.0, 4.0));
    assert!(!underused(100_000, 110_000, 0.0, 4.0));
}
