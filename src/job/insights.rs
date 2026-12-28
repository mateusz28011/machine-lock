//! Explain the evidence behind the scheduler's estimates without changing the pool.
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

use serde::Serialize;
use serde_json::{Value, json};

use super::{adaptive, exclusive, record::Record};
use crate::pool::Pool;
use crate::report::{command_line, folder};
use crate::settings::ADVISE_AFTER;

#[derive(Serialize)]
struct Row {
    command: String,
    folder: String,
    jobs: usize,
    samples: usize,
    rejected: BTreeMap<&'static str, usize>,
    last_job: u64,
    last_request: String,
    budget: Option<String>,
    exclusive_advice: Option<String>,
}

fn reasons(counts: &BTreeMap<&str, usize>) -> String {
    counts
        .iter()
        .map(|(why, n)| format!("{why} ({n})"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn ram(history: &Value) -> String {
    let Some(low) = history["min_available_bytes"].as_u64() else {
        return "RAM in 24h: no samples".into();
    };
    format!(
        "RAM in 24h: {:.2} GB minimum available, {} of {} samples below threshold",
        low as f64 / 1e9,
        history["blocked_samples"],
        history["samples"]
    )
}

pub(super) fn report(pool: &Pool, as_json: bool) -> String {
    let settings = &pool.settings;
    let records = adaptive::recent(pool);
    let outer: HashSet<_> = records
        .iter()
        .flat_map(|job| &job.request.around)
        .copied()
        .collect();
    let mut groups = BTreeMap::<_, Vec<&Record>>::new();
    for job in &records {
        groups
            .entry(adaptive::record_key(job))
            .or_default()
            .push(job);
    }
    let at_least = settings.advise_after.unwrap_or(ADVISE_AFTER);
    let mut total = 0;
    let mut rejected = BTreeMap::new();
    let mut rows = Vec::new();
    for ((directory, _), jobs) in groups {
        let mut skipped = BTreeMap::new();
        let mut samples = adaptive::Samples::default();
        for job in &jobs {
            if let Err(reason) = samples.add(job, &outer, at_least) {
                *skipped.entry(reason).or_default() += 1;
                *rejected.entry(reason).or_default() += 1;
            }
        }
        total += samples.count;
        let last = &jobs[0].request;
        rows.push(Row {
            command: command_line(None, &last.words),
            folder: directory,
            jobs: jobs.len(),
            samples: samples.count,
            rejected: skipped,
            last_job: last.id,
            last_request: last.need.to_string(),
            budget: samples.budget(settings).map(|need| need.to_string()),
            exclusive_advice: exclusive::advice(&jobs, &records, settings),
        });
    }
    rows.sort_by_key(|r| Reverse((r.exclusive_advice.is_some(), r.samples, r.jobs)));
    let pressure = crate::pressure::history(pool);
    let enabled = settings.adaptive_enabled;
    let minimum = settings.adaptive_min_samples;
    let count = records.len();
    let exclusive = records
        .iter()
        .filter(|j| j.request.need.is_exclusive())
        .count();
    let serial: Vec<_> = settings.warn_after.map_or_else(Vec::new, |at_least| {
        records
            .iter()
            .filter_map(|job| exclusive::serial_measurement(job, &records, &outer, at_least))
            .collect()
    });
    if as_json {
        return json!({"jobs":count,"samples":total,"rejected":rejected,"exclusive_jobs":exclusive,
            "adaptive_enabled":enabled,"min_samples":minimum,"headroom":settings.adaptive_headroom,
            "min_free_memory":settings.min_free_memory,"pressure":pressure,"commands":rows,
            "serial_measurements":serial})
        .to_string();
    }
    let mode = if enabled { "on" } else { "off" };
    let mut text = format!(
        "adaptive {mode} · {total} usable samples from {count} jobs · {minimum} needed per command · {exclusive} exclusive"
    );
    if !rejected.is_empty() {
        let _ = write!(text, "\nrejected: {}", reasons(&rejected));
    }
    let _ = write!(text, "\n{}", ram(&pressure));
    for measurement in serial.iter().take(20) {
        let _ = write!(text, "\n{}", measurement.message);
    }
    if !rows.is_empty() {
        text.push_str("\nEstimates for default requests only. Check current rules with machine-lock explain <command>.");
    }
    for row in rows.iter().take(20) {
        let _ = write!(
            text,
            "\n{}  ({})\n  {} of {} usable · last {}",
            row.command,
            folder(&row.folder),
            row.samples,
            row.jobs,
            row.last_request
        );
        if let Some(budget) = &row.budget {
            let _ = write!(text, " · estimate {budget}");
        }
        if !row.rejected.is_empty() {
            let _ = write!(text, " · rejected: {}", reasons(&row.rejected));
        }
        if let Some(advice) = &row.exclusive_advice {
            let _ = write!(text, "\n  {advice}");
        }
    }
    if rows.len() > 20 || serial.len() > 20 {
        text.push_str("\nFor the full report: machine-lock insights --json");
    }
    text
}
