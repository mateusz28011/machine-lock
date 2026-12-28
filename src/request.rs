//! From the words of a command to what it asks for.

use std::path::Path;
use std::time::Duration;

use crate::ledger::now;
use crate::options::{Need, Options, RUN_LIMIT};
use crate::owner::Owner;
use crate::project::{self, Project};
use crate::record::{Origin, Record, State};
use crate::rules::{Search, words_for_a_rule};
use crate::schedule;
use crate::settings::Settings;

/// A pass reads the records of everybody, so a very long command line is cut in them.
const LONGEST_COMMAND: usize = 1000;
const LONGEST_LABEL: usize = 200;

/// A missing source means the default, even when an explicit value would be identical.
pub struct Sourced<T> {
    pub value: T,
    source: Option<String>,
}

impl<T> Sourced<T> {
    pub fn source(&self) -> &str {
        self.source.as_deref().unwrap_or("the default")
    }

    pub fn is_explicit(&self) -> bool {
        self.source.is_some()
    }
}

/// A command, with everything decided that it asks for.
pub struct Request {
    pub need: Sourced<Need>,
    pub priority: Sourced<i64>,
    pub timeout: Sourced<Option<Duration>>,
    /// How long it may run if it is a job.
    pub run_limit: Sourced<Option<Duration>>,
    pub only_now: bool,
    pub lock_paths: Vec<String>,
    pub estimated_run_ms: Option<u64>,
    label: Option<String>,
    pub exclusive_reason: Option<String>,
    /// Whether the rule of a project asks for it, which can name things that nobody has set up here.
    pub is_of_project: bool,
    /// What the rule asks for that is not on this machine, and what becomes of that.
    pub note: Option<String>,
    /// Who said what it needs, or could say it.
    pub origin: Origin,
    project: String,
    folder: String,
    /// All of them.
    pub words: Vec<String>,
    pub job: bool,
    pub owner: Option<Owner>,
    /// The commands that it comes from the inside of, from the outermost.
    pub around: Vec<Record>,
}

impl Request {
    /// The command's own options come before a rule of its project, that before a rule of the pool,
    /// and that before the defaults.
    pub fn resolve(
        settings: &Settings,
        settings_file: &Path,
        options: &Options,
        words: &[String],
        folder: &Path,
    ) -> Result<Self, String> {
        let mut search = Search::new(settings, settings_file.to_owned(), Some(folder.to_owned()));
        let found = search.command(words)?;
        let project = Project::of(folder);
        let new_rule = || {
            let words = words_for_a_rule(words, settings, folder, &project.root)?;
            Some((words, project.root.join(project::FILE)))
        };
        let places = || {
            let rules = found.iter().flat_map(|found| &found.says);
            std::iter::once(("the command line", options))
                .chain(rules.map(|(name, options)| (name.as_str(), options)))
        };
        let mut need = resolve(
            places(),
            |options| options.need.clone(),
            || settings.need.clone(),
        );
        let is_rule = options.need.is_none() && need.is_explicit();
        let rule = match (options.need.is_some(), is_rule) {
            (true, _) => None,
            (false, true) => found.as_ref().and_then(|found| found.rule.clone()),
            (false, false) => new_rule(),
        };
        // A new rule is for exactly this call, and so is what the command line says.
        let is_whole = !is_rule || found.as_ref().is_none_or(|found| found.is_whole);
        let is_of_pool = rule.as_ref().is_some_and(|(_, file)| file == settings_file);
        let scope = match is_of_pool {
            true => settings_file.to_owned(),
            false => {
                let of_rule = rule.as_ref().and_then(|(_, file)| file.parent());
                project.common_name(of_rule.unwrap_or(folder))
            }
        };
        let origin = Origin {
            scope: scope.to_string_lossy().into_owned(),
            rule: rule.map(|(words, file)| (words, file.to_string_lossy().into_owned())),
            is_whole,
            by_call: options.need.is_some(),
        };
        let is_of_project = is_rule && found.as_ref().is_some_and(|found| found.is_of_project);
        let note = if is_rule {
            let (fitted, note) = schedule::fit(&need.value, is_of_project, &settings.policy);
            need.value = fitted;
            note.map(|note| format!("{} asks for {note}", need.source()))
        } else {
            None
        };
        // A more specific rule may add another output directory without dropping a shared lock.
        let paths: Vec<_> = places()
            .flat_map(|(_, options)| options.lock_paths.iter().cloned())
            .collect();
        if !paths.is_empty() && need.value.is_nothing() {
            return Err("--lock-path needs a place in the queue; leave out --use none".into());
        }
        let lock_paths = crate::path_lock::resolve(folder, &paths)?;
        let priority = resolve(places(), |options| options.priority, || 0);
        let timeout = resolve(places(), |options| options.timeout, || settings.timeout);
        let run_limit = resolve(places(), |options| options.run_limit, || settings.run_limit);
        let label = places().find_map(|(_, options)| options.label.as_ref());
        let exclusive_reason = if need.value.is_exclusive() {
            places()
                .find_map(|(_, options)| options.exclusive_reason.as_ref())
                .map(|text| text.chars().take(LONGEST_LABEL).collect())
        } else {
            None
        };
        Ok(Request {
            need,
            priority,
            timeout,
            run_limit,
            lock_paths,
            estimated_run_ms: None,
            only_now: places().any(|(_, options)| options.only_now),
            label: label.map(|label| label.chars().take(LONGEST_LABEL).collect()),
            exclusive_reason,
            is_of_project,
            note,
            origin,
            project: project.root.to_string_lossy().into_owned(),
            folder: folder.to_string_lossy().into_owned(),
            words: words.to_vec(),
            job: false,
            owner: None,
            around: Vec::new(),
        })
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    pub fn apply_budget(&mut self, need: Need, source: String) {
        if !self.need.is_explicit() {
            self.need = Sourced {
                value: need,
                source: Some(source),
            };
        }
    }

    /// Only supervised jobs have an enforceable runtime limit.
    pub fn check_isolation(&self, settings: &Settings, job: bool) -> Result<(), String> {
        if self.need.value.is_exclusive()
            && self.exclusive_reason.is_none()
            && let Some(threshold) = settings.reason_after
            && !(job && self.run_limit.value.is_some_and(|limit| limit < threshold))
        {
            return Err(format!(
                "queue.reason_after requires --reason TEXT for exclusive work without a run limit below {}. Explain why isolation is needed or share the machine with --use",
                crate::duration::show(threshold)
            ));
        }
        Ok(())
    }

    pub fn numbers_around(&self) -> Vec<u64> {
        self.around.iter().map(|record| record.id).collect()
    }

    /// Its record as it comes into the queue.
    pub fn record(&self, id: u64) -> Record {
        Record {
            id,
            state: State::Waiting,
            need: self.need.value.clone(),
            priority: self.priority.value,
            estimated_run_ms: self.estimated_run_ms,
            lock_paths: self.lock_paths.clone(),
            passed: 0,
            project: self.project.clone(),
            folder: self.folder.clone(),
            words: shorten(&self.words),
            label: self.label.clone(),
            exclusive_reason: self.exclusive_reason.clone(),
            job: self.job,
            owner: self.owner.clone(),
            pid: std::process::id(),
            without_place: None,
            inside: None,
            around: self.numbers_around(),
            parts_waited: None,
            queued_at: now(),
            granted_at: None,
            reason: None,
            other: Default::default(),
        }
    }

    /// The time that the command may run as a job, and who says so.
    pub fn limit_of_the_run(&self) -> Option<(Duration, &'static str)> {
        let source = if self.run_limit.is_explicit() {
            RUN_LIMIT
        } else {
            "defaults.run_limit"
        };
        self.run_limit.value.map(|limit| (limit, source))
    }

    /// Whether the command can run with what `outer` has.
    pub fn fits_in(&self, outer: &Need) -> bool {
        !self.need.is_explicit() || outer.covers(&self.need.value)
    }
}

/// What the first place says that says anything, and that place.
fn resolve<'a, T>(
    places: impl Iterator<Item = (&'a str, &'a Options)>,
    what: impl Fn(&Options) -> Option<T>,
    default: impl FnOnce() -> T,
) -> Sourced<T> {
    for (place, options) in places {
        if let Some(value) = what(options) {
            return Sourced {
                value,
                source: Some(place.to_owned()),
            };
        }
    }
    Sourced {
        value: default(),
        source: None,
    }
}

fn shorten(words: &[String]) -> Vec<String> {
    let mut left = LONGEST_COMMAND;
    let mut short = Vec::new();
    for word in words {
        if left == 0 {
            short.push("...".to_owned());
            break;
        }
        let kept: String = word.chars().take(left).collect();
        left = left.saturating_sub(kept.chars().count() + 1);
        short.push(kept);
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_command_is_cut_in_its_record() {
        let words = |count| vec!["\u{1f980}".repeat(300); count];
        assert_eq!(shorten(&words(3)), words(3));
        let short = shorten(&words(50));
        assert_eq!(short.len(), 5);
        assert_eq!(short[4], "...");
        assert!(short.concat().chars().count() < 1010);
    }
}
