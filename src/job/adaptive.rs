//! The budget for a command that has reliable measurements but no resource rule.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use super::advice::explains_load;
use super::record::{Jobs, Record, State};
use crate::options::{Amount, CORES, Need, SLOTS};
use crate::pool::Pool;
use crate::request::Request;
use crate::settings::ADVISE_AFTER;

const HISTORY: usize = 500;
const LOOK_FOR: Duration = Duration::from_millis(500);
const MEMORY: &str = "memory";
const GIB: f64 = (1_u64 << 30) as f64;

pub fn apply(pool: &Pool, request: &mut Request) {
    let settings = &pool.settings;
    if !settings.adaptive_enabled
        || settings.has_custom_need()
        || request.need.is_explicit()
        || !request.around.is_empty()
        || !matches!(&request.need.value, Need::Use(parts)
            if parts.len() == 1 && parts.get(SLOTS) == Some(&Amount::Units(1)))
        // A non-Unicode argument or folder may have been stored with replacement characters.
        || request.folder().contains('\u{fffd}')
        || request.words.iter().any(|word| word.contains('\u{fffd}'))
    {
        return;
    }

    let capacity = |name| settings.policy.capacities.get(name).copied().unwrap_or(0);
    if [SLOTS, CORES, MEMORY]
        .into_iter()
        .any(|name| capacity(name) == 0)
    {
        return;
    }
    let records = Jobs::of_pool(pool).last(HISTORY.max(settings.adaptive_min_samples), LOOK_FOR);
    let outer: HashSet<_> = records
        .iter()
        .flat_map(|job| &job.request.around)
        .copied()
        .collect();
    let at_least = settings.advise_after.unwrap_or(ADVISE_AFTER);
    let mut samples = 0;
    let mut cores = 0.0_f64;
    let mut memory = 0_u64;
    for job in &records {
        if outer.contains(&job.id()) {
            continue;
        }
        if let Some((cpu, bytes)) = measured(job, request, at_least) {
            samples += 1;
            cores = cores.max(cpu);
            memory = memory.max(bytes);
        }
    }
    if samples == 0 || samples < settings.adaptive_min_samples {
        return;
    }
    let reserve = |peak: f64, name| {
        let units = (peak * settings.adaptive_headroom).ceil() as u64;
        Amount::Units(units.clamp(1, capacity(name)))
    };
    let need = Need::Use(BTreeMap::from([
        (CORES.to_owned(), reserve(cores, CORES)),
        (MEMORY.to_owned(), reserve(memory as f64 / GIB, MEMORY)),
        (SLOTS.to_owned(), Amount::Units(1)),
    ]));
    request.apply_budget(need, format!("adaptive history, {samples} measured jobs"));
}

fn measured(job: &Record, request: &Request, at_least: Duration) -> Option<(f64, u64)> {
    let origin = job.origin.as_ref()?;
    if job.state() != State::Passed
        || job.is_left
        || job.request.without_place.is_some()
        || job.request.inside.is_some()
        || !job.request.around.is_empty()
        || !origin.is_whole
        || job.request.folder != request.folder()
        || job.request.words != request.words
        || Duration::from_millis(job.ran_ms?) < at_least
    {
        return None;
    }
    let usage = job.usage?;
    let cores = usage
        .cores_peak
        .filter(|peak| peak.is_finite() && *peak > 0.0)?;
    let memory = usage.memory_peak.filter(|bytes| *bytes > 0)?;
    let conditions = job.conditions?;
    explains_load(
        cores,
        conditions.cores,
        conditions.load.unwrap_or(0.0),
        job.load_before,
    )
    .then_some((cores, memory))
}
