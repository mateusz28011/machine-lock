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
/// The source of what nobody asked for.
const DEFAULT: &str = "the default";

/// A command, with everything decided that it asks for.
pub struct Request {
    pub need: Need,
    pub priority: i64,
    pub timeout: Option<Duration>,
    /// How long it may run if it is a job.
    pub run_limit: Option<Duration>,
    pub only_now: bool,
    label: Option<String>,
    /// Where the need, the priority, the timeout and the limit come from.
    pub sources: [String; 4],
    /// Whether anybody asked for this need, or it is only the default.
    pub own_need: bool,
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
        let of_all = found.as_ref().is_some_and(|found| found.need().is_some());
        let rule = match (&options.need, of_all) {
            (Some(_), _) => None,
            (None, true) => found.as_ref().and_then(|found| found.rule.clone()),
            (None, false) => new_rule(),
        };
        // A new rule is for exactly this call, and so is what the command line says.
        let is_whole = found
            .as_ref()
            .filter(|_| options.need.is_none() && of_all)
            .is_none_or(|found| found.is_whole);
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
        let is_rule = options.need.is_none() && of_all;
        let is_of_project = is_rule && found.as_ref().is_some_and(|found| found.is_of_project);
        let mut places = vec![("the command line".to_owned(), options.clone())];
        places.extend(found.into_iter().flat_map(|found| found.says));

        let default = || DEFAULT.to_owned();
        let need = first(&places, |options| options.need.clone());
        let own_need = need.is_some();
        let (need, need_from) = need.unwrap_or_else(|| (settings.need.clone(), default()));
        let (need, note) = match is_rule {
            true => schedule::fit(&need, is_of_project, &settings.policy),
            false => (need, None),
        };
        let note = note.map(|note| format!("{need_from} asks for {note}"));
        let priority = first(&places, |options| options.priority);
        let (priority, priority_from) = priority.unwrap_or_else(|| (0, default()));
        let timeout = first(&places, |options| options.timeout);
        let (timeout, timeout_from) = timeout.unwrap_or_else(|| (settings.timeout, default()));
        let run_limit = first(&places, |options| options.run_limit);
        let (run_limit, run_limit_from) =
            run_limit.unwrap_or_else(|| (settings.run_limit, default()));
        let label = first(&places, |options| options.label.clone());
        Ok(Request {
            need,
            priority,
            timeout,
            run_limit,
            only_now: places.iter().any(|(_, options)| options.only_now),
            label: label.map(|(label, _)| label.chars().take(LONGEST_LABEL).collect()),
            sources: [need_from, priority_from, timeout_from, run_limit_from],
            own_need,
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

    pub fn numbers_around(&self) -> Vec<u64> {
        self.around.iter().map(|record| record.id).collect()
    }

    /// Its record as it comes into the queue.
    pub fn record(&self, id: u64) -> Record {
        Record {
            id,
            state: State::Waiting,
            need: self.need.clone(),
            priority: self.priority,
            passed: 0,
            project: self.project.clone(),
            folder: self.folder.clone(),
            words: shorten(&self.words),
            label: self.label.clone(),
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
        let source = match self.sources[3] == DEFAULT {
            true => "defaults.run_limit",
            false => RUN_LIMIT,
        };
        self.run_limit.map(|limit| (limit, source))
    }

    /// Whether the command can run with what `outer` has.
    pub fn fits_in(&self, outer: &Need) -> bool {
        !self.own_need || outer.covers(&self.need)
    }
}

/// What the first place says that says anything, and that place.
fn first<T>(
    places: &[(String, Options)],
    what: impl Fn(&Options) -> Option<T>,
) -> Option<(T, String)> {
    let mut found = places
        .iter()
        .filter_map(|(place, options)| Some((what(options)?, place.clone())));
    found.next()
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
