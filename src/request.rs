//! From the words of a command to what it asks for.

use std::path::Path;
use std::time::Duration;

use crate::ledger::now;
use crate::options::{Amount, Need, Options, RUN_LIMIT};
use crate::owner::Owner;
use crate::project::{Project, best};
use crate::record::{Record, State};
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
        let project = Project::of(folder);
        let mut places = vec![("the command line".to_owned(), options.clone())];
        let place = |key: &str, file: &Path| format!("\"{key}\" in {}", file.display());
        if let Some((rule, file)) = project.rule(words)? {
            places.push((place(&rule.key, file), rule.options));
        }
        if let Some(rule) = best(&settings.commands, words) {
            places.push((place(&rule.key, settings_file), rule.options.clone()));
        }

        let default = || DEFAULT.to_owned();
        let need = first(&places, |options| options.need.clone());
        let own_need = need.is_some();
        let (need, need_from) = need.unwrap_or_else(|| (settings.need.clone(), default()));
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
        !self.own_need || covers(outer, &self.need)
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

fn covers(outer: &Need, inner: &Need) -> bool {
    let (outer, inner) = match (outer, inner) {
        (Need::Exclusive, _) => return true,
        (_, Need::Exclusive) => return false,
        (Need::Use(outer), Need::Use(inner)) => (outer, inner),
    };
    let covers_part = |(name, wanted): (&String, &Amount)| match (outer.get(name), wanted) {
        (Some(Amount::All), _) => true,
        (Some(Amount::Units(has)), Amount::Units(wanted)) => has >= wanted,
        _ => false,
    };
    inner.iter().all(covers_part)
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
    use crate::options::parse_need;

    #[test]
    fn what_an_outer_command_has_is_enough_or_not() {
        for (outer, inner, enough) in [
            ("exclusive", "exclusive", true),
            ("exclusive", "cores=64,tape=all", true),
            ("cores=all", "exclusive", false),
            ("cores=8,memory=16", "cores=8", true),
            ("cores=8", "none", true),
            ("cores=8,memory=16", "cores=2,memory=16", true),
            ("cores=8", "cores=9", false),
            ("cores=8", "cores=2,gpu=1", false),
            ("gpu=all", "gpu=3", true),
            ("gpu=all", "gpu=all", true),
            ("gpu=4", "gpu=all", false),
        ] {
            let [has, wants] = [outer, inner].map(|text| parse_need(text).unwrap());
            assert_eq!(covers(&has, &wants), enough, "{inner} in {outer}");
        }
    }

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
