//! From the jobs that are kept to what an agent hears about the needs of its commands: one line in the
//! answer of a job, and the list of `machine-lock usage`.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use super::advice::{Advice, ENOUGH, Kind, Run, advise};
use super::answer::roughly;
use super::record::{Jobs, Record, State};
use crate::options::Need;
use crate::pool::Pool;
use crate::report::{command_line, folder};

/// The answer of one job looks at so many of the last ones, and for so long.
const LAST: usize = 500;
const LIMIT: Duration = Duration::from_millis(500);
/// How many commands the list shows. `--json` has all.
const SHOWN: usize = 20;
/// With so many processes for each core that want to run, nobody gets all that they could use.
const BUSY: f64 = 1.5;
/// If the load rises by so much more than the job explains, somebody else works too, maybe for the job.
const UNEXPLAINED: f64 = 1.0;
const GB: f64 = (1_u64 << 30) as f64;

/// What the jobs of one rule have in common, or those with the same words where there is no rule.
type Key = (String, String);

fn key(record: &Record) -> Option<Key> {
    let origin = record.origin.as_ref()?;
    let words = match &origin.rule {
        Some((words, _)) => words.clone(),
        None => record.request.words.join(" "),
    };
    Some((origin.scope.clone(), words))
}

/// Those that say something about their own command. A job inside another one has the place of that
/// one, whose work it does.
struct Kept {
    /// The last one first.
    records: Vec<Record>,
    /// The jobs with other jobs inside, which run apart from them and are not measured with them.
    outer: HashSet<u64>,
}

impl Kept {
    fn new(records: Vec<Record>) -> Self {
        let around = records.iter().flat_map(|record| &record.request.around);
        let outer = around.copied().collect();
        Kept { records, outer }
    }

    /// The jobs of each command that passed, the last one first.
    fn passed(&self) -> BTreeMap<Key, Vec<&Record>> {
        let mut commands = BTreeMap::<_, Vec<_>>::new();
        let is_own =
            |record: &&Record| record.state() == State::Passed && record.request.inside.is_none();
        for record in self.records.iter().filter(is_own) {
            if let Some(key) = key(record) {
                commands.entry(key).or_default().push(record);
            }
        }
        commands
    }

    /// Nothing if this job proves nothing about what its command needs.
    fn run(&self, record: &Record, at_least: Duration) -> Option<Run> {
        let request = &record.request;
        let is_long = Duration::from_millis(record.ran_ms?) >= at_least;
        if !is_long || request.without_place.is_some() || self.outer.contains(&record.id()) {
            return None;
        }
        let usage = record.usage?;
        let cores = usage.cores_peak?;
        let is_explained = record.conditions.is_none_or(|worst| {
            let load = worst.load.unwrap_or(0.0);
            // A build daemon or Docker does work that is not measured, but the machine feels it.
            let rise = record.load_before.map_or(0.0, |before| load - before);
            load <= BUSY * worst.cores as f64 && rise <= cores + UNEXPLAINED
        });
        Some(Run {
            asked: request.need.clone(),
            by_call: record.origin.as_ref()?.by_call,
            told: record.build_jobs?,
            cores,
            memory: usage.memory_peak.map(|bytes| bytes as f64 / GB),
            shows_all: is_explained && record.origin.as_ref()?.is_whole,
        })
    }

    /// How many jobs waited for so long because this one had the machine.
    fn waited_for(&self, record: &Record, at_least: Duration) -> usize {
        let (Some(start), Some(end)) = (record.request.granted_at, record.ended_at) else {
            return 0;
        };
        let waited = |other: &&Record| {
            let until = match other.request.granted_at.or(other.ended_at) {
                Some(until) => until,
                None if other.state() == State::Waiting => end,
                // Nobody knows when it was gone.
                None => return false,
            };
            let beside = until
                .min(end)
                .saturating_sub(other.request.queued_at.max(start));
            // The clock may have been set meanwhile.
            let waited = beside.min(other.waited_ms.unwrap_or(u64::MAX));
            waited > 0 && Duration::from_millis(waited) >= at_least
        };
        // Who loads nothing can run beside it, and waits for something else.
        let is_in_its_way =
            |other: &&Record| other.id() != record.id() && other.request.need.is_load();
        let others = self.records.iter().filter(is_in_its_way);
        others.filter(waited).count()
    }
}

/// The options to write, and where. A file below `folder` goes by its short name.
fn what_to_write(need: &Need, record: &Record, folder: &str) -> String {
    let rule = record
        .origin
        .as_ref()
        .and_then(|origin| origin.rule.as_ref());
    let Some((words, file)) = rule else {
        return format!("start it with --use {need}");
    };
    let near = Path::new(file).strip_prefix(folder);
    let file = near.map_or(file.clone(), |near| near.display().to_string());
    format!("write --use {need} for \"{words}\" in {file}")
}

/// `waited` is the number of jobs that waited for this one.
fn line(advice: &Advice, record: &Record, folder: &str, waited: usize) -> String {
    let asked = &record.request.need;
    let Advice {
        need,
        used,
        earlier,
        kind,
    } = advice;
    let write = what_to_write(need, record, folder);
    let used = match earlier {
        0 => format!("used {used}"),
        1 => format!("used {used}, like the one before"),
        _ => format!("used {used}, like the {earlier} before"),
    };
    match kind {
        Kind::AsksForMore | Kind::AsksForLess => {
            format!("It asked for {asked} and {used}: {write}")
        }
        Kind::StartsTooMuch => format!(
            "It asked for {asked} and {used}: let it start no more than $MACHINE_LOCK_JOBS processes, \
             or {write}"
        ),
        Kind::Alone => {
            let waited = match waited {
                0 => String::new(),
                1 => ", while 1 job waited".to_owned(),
                _ => format!(", while {waited} jobs waited"),
            };
            format!(
                "It had the machine alone and {used}{waited}: if no result is a time, {write}, and if \
                 a few are, start those alone and the rest like that"
            )
        }
        Kind::HardlyWorks => format!(
            "It asked for {asked} and {used}: if nothing else works for it, such as Docker or a \
             compiler server, {write}"
        ),
    }
}

/// What the answer of a job adds, if that changes what somebody should do.
pub fn advice(pool: &Pool, jobs: &Jobs, record: &Record) -> Option<String> {
    let at_least = pool.settings.advise_after?;
    let own_key = key(record)?;
    let is_long = |ran| Duration::from_millis(ran) >= at_least;
    if record.state() != State::Passed || !record.ran_ms.is_some_and(is_long) {
        return None;
    }
    let kept = Kept::new(jobs.last(LAST, LIMIT));
    kept.run(record, at_least)?;
    let passed = kept.passed().remove(&own_key)?;
    let until_now = passed.into_iter().filter(|other| other.id() <= record.id());
    let runs: Vec<_> = until_now
        .filter_map(|other| kept.run(other, at_least))
        .collect();
    let advice = advise(&runs, &pool.settings.policy.capacities)?;
    let waited = kept.waited_for(record, at_least);
    match advice.kind {
        // Nothing was lost, and a benchmark is right to do it.
        Kind::Alone if waited == 0 => None,
        // Those who know that it does not only wait would hear it every time.
        Kind::HardlyWorks => None,
        // The jobs before it show it, and not this one.
        Kind::AsksForMore | Kind::Alone if !record.origin.as_ref()?.is_whole => None,
        _ => Some(line(&advice, record, &record.request.folder, waited)),
    }
}

/// A command in the list of `machine-lock usage`. These fields do not change their names or meanings.
#[derive(Serialize)]
pub struct Row {
    command: String,
    /// The one that all of these jobs have.
    label: Option<String>,
    /// The command as `machine-lock status` shows it.
    #[serde(skip)]
    shown: String,
    /// The folder that the command is about, or the file of the settings if they have the rule.
    scope: String,
    jobs: usize,
    ran_ms: u64,
    waited_ms: u64,
    /// By the last job.
    need: Need,
    cores_peak: Option<f64>,
    memory_peak: Option<u64>,
    advice: Option<String>,
}

fn mean(numbers: impl Iterator<Item = Option<u64>>) -> u64 {
    let known: Vec<_> = numbers.flatten().collect();
    known.iter().sum::<u64>() / known.len().max(1) as u64
}

/// The commands that took the most time in all come first.
pub fn rows(pool: &Pool, jobs: &Jobs) -> Vec<Row> {
    let kept = Kept::new(jobs.last(usize::MAX, Duration::MAX));
    let at_least = pool
        .settings
        .advise_after
        .unwrap_or(crate::settings::ADVISE_AFTER);
    let row = |((scope, command), records): (Key, Vec<&Record>)| {
        let last = records[0];
        let runs = records
            .iter()
            .filter_map(|record| Some((*record, kept.run(record, at_least)?)));
        let (measured, runs): (Vec<&Record>, Vec<_>) = runs.unzip();
        let by_call = last.origin.as_ref().is_some_and(|own| own.by_call);
        // If it asks for something else by now, or a rule does, nobody knows yet how that goes.
        let is_as_now = runs
            .first()
            .is_some_and(|run| run.asked == last.request.need && run.by_call == by_call);
        let advice = is_as_now.then(|| advise(&runs, &pool.settings.policy.capacities));
        let waited = measured
            .first()
            .map_or(0, |record| kept.waited_for(record, at_least));
        // One job alone is only worth a word if it was in somebody's way.
        let advice = advice.flatten().filter(|advice| {
            advice.kind != Kind::Alone || waited > 0 || advice.earlier + 1 >= ENOUGH
        });
        let own = records
            .iter()
            .filter(|record| !kept.outer.contains(&record.id()));
        let usages: Vec<_> = own.filter_map(|record| record.usage).collect();
        let cores = usages.iter().filter_map(|usage| usage.cores_peak);
        let label = last.request.label.clone();
        let label = label.filter(|label| {
            let mut others = records.iter().map(|record| record.request.label.as_ref());
            others.all(|other| other == Some(label))
        });
        let has_rule = last.origin.as_ref().is_some_and(|own| own.rule.is_some());
        let of_rule: Vec<_> = command.split_whitespace().map(str::to_owned).collect();
        let words = match has_rule {
            true => &of_rule,
            false => &last.request.words,
        };
        let shown = command_line(label.as_deref(), words);
        Row {
            command,
            label,
            shown,
            scope,
            jobs: records.len(),
            ran_ms: mean(records.iter().map(|record| record.ran_ms)),
            waited_ms: mean(records.iter().map(|record| {
                let of_parts = record.parts_waited_ms.unwrap_or(0);
                record.waited_ms.map(|waited| waited + of_parts)
            })),
            need: last.request.need.clone(),
            cores_peak: cores.max_by(f64::total_cmp),
            memory_peak: usages.iter().filter_map(|usage| usage.memory_peak).max(),
            advice: advice.map(|advice| line(&advice, last, "", waited)),
        }
    };
    let mut rows: Vec<_> = kept.passed().into_iter().map(row).collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.ran_ms * row.jobs as u64));
    rows
}

/// `1.9 cores, 1.2 GB`
fn used(row: &Row) -> String {
    let cores = row.cores_peak.map(|cores| format!("{cores:.1} cores"));
    let memory = row
        .memory_peak
        .map(|bytes| format!("{:.1} GB", bytes as f64 / GB));
    let known: Vec<_> = [cores, memory].into_iter().flatten().collect();
    match known.is_empty() {
        true => "unknown".to_owned(),
        false => known.join(", "),
    }
}

pub fn text(rows: &[Row]) -> String {
    if rows.is_empty() {
        return "no job that passed was measured yet".to_owned();
    }
    let titles = [
        "jobs",
        "ran",
        "waited",
        "asks for",
        "used at most",
        "command",
    ];
    let mut lines = vec![(titles.map(str::to_owned), None)];
    for row in &rows[..rows.len().min(SHOWN)] {
        let command = format!("{}  ({})", row.shown, folder(&row.scope));
        let cells = [
            row.jobs.to_string(),
            roughly(row.ran_ms),
            roughly(row.waited_ms),
            row.need.to_string(),
            used(row),
            command,
        ];
        lines.push((cells, row.advice.as_ref()));
    }
    let width = |column: usize| lines.iter().map(|(cells, _)| cells[column].len()).max();
    let widths = [0, 1, 2, 3, 4].map(|column| width(column).unwrap_or(0));
    let mut text = String::new();
    for ([jobs, ran, waited, need, used, command], advice) in &lines {
        let [a, b, c, d, e] = widths;
        text +=
            &format!("{jobs:>a$}  {ran:>b$}  {waited:>c$}  {need:<d$}  {used:<e$}  {command}\n");
        if let Some(advice) = advice {
            text += &format!("{:a$}  {advice}\n", "");
        }
    }
    if rows.len() > SHOWN {
        let left = rows.len() - SHOWN;
        text += &format!("and {left} more, which took less time: --json has all\n");
    }
    text.trim_end().to_owned()
}
