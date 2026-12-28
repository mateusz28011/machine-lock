//! The budget for a command that has reliable measurements but no resource rule.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path};
use std::time::Duration;

use super::advice::explains_load;
use super::record::{Jobs, Record, State};
use crate::options::{Amount, CORES, Need, SLOTS};
use crate::pool::Pool;
use crate::project::Project;
use crate::request::Request;
use crate::settings::{ADVISE_AFTER, Settings};

const HISTORY: usize = 500;
const LOOK_FOR: Duration = Duration::from_millis(500);
const MEMORY: &str = "memory";
const GIB: f64 = (1_u64 << 30) as f64;

pub(super) fn recent(pool: &Pool) -> Vec<Record> {
    Jobs::of_pool(pool).last(HISTORY.max(pool.settings.adaptive_min_samples), LOOK_FOR)
}

pub(super) fn common_root(checkout: &str) -> Option<String> {
    let checkout = Path::new(checkout);
    if !checkout.is_absolute() || !checkout.join(".git").exists() {
        return None;
    }
    let project = Project::of(checkout);
    Some(project.common_name(checkout).to_str()?.to_owned())
}

pub(super) fn group_key(folder: &str, words: &[String]) -> (String, Vec<String>) {
    let project = Project::of(Path::new(folder));
    let checkout = project.root.to_string_lossy();
    key(folder, words, &checkout, common_root(&checkout).as_deref())
}

// Older records give both the checkout-local rule path and its directory in the
// main worktree. Without a rule the scope is the main worktree's working directory.
fn previous_root(job: &Record) -> Option<String> {
    let origin = job.origin.as_ref()?;
    let directory = match &origin.rule {
        Some((_, file)) => Path::new(file).parent()?,
        None => Path::new(&job.request.folder),
    };
    let suffix = relative_to(&job.request.project, directory.to_str()?)?;
    let scope = Path::new(&origin.scope);
    if !scope.is_absolute() || !scope.ends_with(suffix) {
        return None;
    }
    let root = scope.ancestors().nth(suffix.components().count())?;
    root.join(".git")
        .exists()
        .then(|| root.to_string_lossy().into_owned())
}

pub(super) fn record_key(job: &Record) -> (String, Vec<String>) {
    let checkout = &job.request.project;
    let old = || previous_root(job).or_else(|| common_root(checkout));
    let common = job.history_root.clone().or_else(old);
    key(
        &job.request.folder,
        &job.request.words,
        checkout,
        common.as_deref(),
    )
}

fn key(
    folder: &str,
    words: &[String],
    checkout: &str,
    common: Option<&str>,
) -> (String, Vec<String>) {
    let Some((common, relative)) = common.zip(relative_to(checkout, folder)) else {
        return (folder.to_owned(), words.to_vec());
    };
    let folder = Path::new(common)
        .components()
        .chain(relative.components())
        .collect::<std::path::PathBuf>()
        .to_string_lossy()
        .into_owned();
    let words = words
        .iter()
        .map(|word| {
            // A real argument cannot contain NUL. Keep a local absolute path distinct from an
            // argument explicitly pointing into a different worktree.
            relative_to(checkout, word).map_or_else(
                || word.clone(),
                |relative| {
                    let mut word = String::from("\0");
                    for component in relative.components() {
                        if word.len() > 1 {
                            word.push('/');
                        }
                        word.push_str(&component.as_os_str().to_string_lossy());
                    }
                    word
                },
            )
        })
        .collect();
    (folder, words)
}

fn relative_to<'a>(checkout: &str, word: &'a str) -> Option<&'a Path> {
    let path = Path::new(word);
    let relative = path.strip_prefix(checkout).ok()?;
    (path.is_absolute()
        && !relative
            .components()
            .any(|part| part == Component::ParentDir))
    .then_some(relative)
}

#[derive(Default)]
pub(super) struct Samples {
    pub count: usize,
    cores: f64,
    memory: u64,
}

impl Samples {
    pub fn add(
        &mut self,
        job: &Record,
        outer: &HashSet<u64>,
        at_least: Duration,
    ) -> Result<(), &'static str> {
        if outer.contains(&job.id()) {
            return Err("parent job");
        }
        if let Some(reason) = rejection(job, at_least) {
            return Err(reason);
        }
        let usage = job.usage.ok_or("usage was not measured")?;
        self.count += 1;
        self.cores = self.cores.max(usage.cores_peak.unwrap_or_default());
        self.memory = self.memory.max(usage.memory_peak.unwrap_or_default());
        Ok(())
    }

    pub fn budget(&self, settings: &Settings) -> Option<Need> {
        budget(settings, self.count, self.cores, self.memory)
    }
}

pub fn apply(pool: &Pool, request: &mut Request) {
    // A non-Unicode argument or folder may have been stored with replacement characters.
    if !request.around.is_empty()
        || request.folder().contains('\u{fffd}')
        || request.words.iter().any(|word| word.contains('\u{fffd}'))
    {
        return;
    }
    let settings = &pool.settings;
    let adaptive = settings.adaptive_enabled
        && !settings.has_custom_need()
        && !request.need.is_explicit()
        && matches!(&request.need.value, Need::Use(parts)
            if parts.len() == 1 && parts.get(SLOTS) == Some(&Amount::Units(1)));
    let short = settings.policy.short_preference().is_some()
        && request.need.value.is_load()
        && !request.need.value.is_exclusive()
        && request.lock_paths.is_empty();
    let records = match (adaptive, short) {
        (true, _) => recent(pool),
        (false, true) => Jobs::of_pool(pool).last(100, Duration::from_millis(50)),
        (false, false) => return,
    };
    let outer: HashSet<_> = records
        .iter()
        .flat_map(|job| &job.request.around)
        .copied()
        .collect();
    let identity = group_key(request.folder(), &request.words);
    let matching: Vec<_> = records
        .iter()
        .filter(|job| job.request.words.len() == request.words.len() && record_key(job) == identity)
        .collect();
    if adaptive {
        let at_least = settings.advise_after.unwrap_or(ADVISE_AFTER);
        let mut samples = Samples::default();
        for job in &matching {
            let _ = samples.add(job, &outer, at_least);
        }
        if let Some(need) = samples.budget(settings) {
            request.apply_budget(
                need,
                format!("adaptive history, {} measured jobs", samples.count),
            );
        }
    }
    if short {
        let mut count = 0;
        let mut longest = 0;
        for job in matching {
            if job.request.need == request.need.value
                && !outer.contains(&job.id())
                && incomplete(job).is_none()
                && let Some(ms) = job.ran_ms
            {
                count += 1;
                longest = longest.max(ms);
            }
        }
        request.estimated_run_ms = (count >= 3).then_some(longest);
    }
}

fn budget(settings: &Settings, samples: usize, cores: f64, memory: u64) -> Option<Need> {
    if samples == 0 || samples < settings.adaptive_min_samples {
        return None;
    }
    let capacity = |name| settings.policy.capacities.get(name).copied().unwrap_or(0);
    if [SLOTS, CORES, MEMORY]
        .into_iter()
        .any(|name| capacity(name) == 0)
    {
        return None;
    }
    let reserve = |peak: f64, name| {
        let units = (peak * settings.adaptive_headroom).ceil() as u64;
        Amount::Units(units.clamp(1, capacity(name)))
    };
    Some(Need::Use(BTreeMap::from([
        (CORES.to_owned(), reserve(cores, CORES)),
        (MEMORY.to_owned(), reserve(memory as f64 / GIB, MEMORY)),
        (SLOTS.to_owned(), Amount::Units(1)),
    ])))
}

fn incomplete(job: &Record) -> Option<&'static str> {
    if job.state() != State::Passed {
        return Some("job did not pass");
    }
    if job.is_left {
        return Some("processes remained after the job");
    }
    if job.request.without_place.is_some()
        || job.request.inside.is_some()
        || !job.request.around.is_empty()
    {
        return Some("job ran without its own place or inside another command");
    }
    if !job.origin.as_ref().is_some_and(|origin| origin.is_whole) {
        return Some("whole command was not measured");
    }
    None
}

fn rejection(job: &Record, at_least: Duration) -> Option<&'static str> {
    if let Some(reason) = incomplete(job) {
        return Some(reason);
    }
    if job
        .ran_ms
        .is_none_or(|ms| Duration::from_millis(ms) < at_least)
    {
        return Some("run was too short or duration is unknown");
    }
    let Some(usage) = job.usage else {
        return Some("usage was not measured");
    };
    let Some(cores) = usage
        .cores_peak
        .filter(|peak| peak.is_finite() && *peak > 0.0)
    else {
        return Some("CPU peak is missing or zero");
    };
    if usage.memory_peak.is_none_or(|bytes| bytes == 0) {
        return Some("memory peak is missing or zero");
    }
    let Some(conditions) = job.conditions else {
        return Some("machine conditions are unknown");
    };
    (!explains_load(
        cores,
        conditions.cores,
        conditions.load.unwrap_or(0.0),
        job.load_before,
    ))
    .then_some("machine load was high or unexplained")
}
