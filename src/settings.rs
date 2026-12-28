//! `settings.toml`: what its owner decides for everybody in the pool.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value as Json, json};
use toml_edit::{DocumentMut, Value, value};

use crate::duration::{parse_limit, show_limit};
use crate::options::{Amount, CORES, Need, SLOTS, is_resource_name, parse_need};
use crate::project::Rule;
use crate::schedule::{Order, Policy};

/// The format that this program reads and writes, here and in the rest of the pool.
pub const VERSION: i64 = 1;

pub const ADVISE_AFTER: Duration = Duration::from_secs(30);

const MEMORY: &str = "memory";

/// The settings with a fixed name. Resources and commands have the names that people give them.
const KNOWN: [(&str, &str); 25] = [
    ("pressure", "min_free_memory"),
    ("adaptive", "enabled"),
    ("adaptive", "min_samples"),
    ("adaptive", "headroom"),
    ("queue", "order"),
    ("queue", "backfill"),
    ("queue", "max_passed"),
    ("queue", "short_below"),
    ("queue", "warn_after"),
    ("queue", "reason_after"),
    ("defaults", "use"),
    ("defaults", "timeout"),
    ("defaults", "answer_in"),
    ("defaults", "run_limit"),
    ("jobs", "overcommit"),
    ("jobs", "memory"),
    ("jobs", "variables"),
    ("jobs", "stop_after"),
    ("jobs", "keep_awake"),
    ("answer", "lines"),
    ("answer", "keep_days"),
    ("answer", "keep_mb"),
    ("answer", "advise_after"),
    ("rules", "wrappers"),
    ("rules", "interpreters"),
];

/// What the machine has, for the values that are `auto`.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub cores: u64,
    pub memory: u64,
}

impl Machine {
    fn amount(&self, resource: &str) -> Option<u64> {
        match resource {
            SLOTS => Some((self.cores / 6).max(2)),
            CORES => Some(self.cores),
            // In GB as they are sold: a 64 GB machine shows a little less to its programs.
            MEMORY => Some((self.memory + (1 << 29)) >> 30),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    machine: Machine,
    pub policy: Policy,
    pub warn_after: Option<Duration>,
    pub reason_after: Option<Duration>,
    pub min_free_memory: u64,
    pub adaptive_enabled: bool,
    pub adaptive_min_samples: usize,
    pub adaptive_headroom: f64,
    pub need: Need,
    pub timeout: Option<Duration>,
    /// How long a call of `run` or `wait` lasts before it answers that the job goes on.
    pub answer_in: Option<Duration>,
    /// How long a job may run.
    pub run_limit: Option<Duration>,
    overcommit: f64,
    /// In GB, what one build job is thought to need.
    memory_of_a_job: f64,
    /// Told to the command, besides `MACHINE_LOCK_JOBS`.
    pub variables: Vec<String>,
    /// How long a cancelled job has to end by itself.
    pub stop_after: Duration,
    /// Whether the machine must not fall asleep while a command runs.
    pub keep_awake: bool,
    /// Lines of output in the answer about a job that failed.
    pub lines: usize,
    pub keep_days: u64,
    pub keep_mb: u64,
    /// How long a job has to run to show what its command needs.
    pub advise_after: Option<Duration>,
    /// The programs that only start another one, so that a rule counts for that one too.
    pub wrappers: Vec<String>,
    /// The programs that run a script. A rule for the script counts for them too.
    pub interpreters: Vec<String>,
    pub commands: Vec<Rule>,
    /// The resources whose capacity is the machine's.
    auto: BTreeSet<String>,
    /// The settings that the file gives, by their full names.
    given: BTreeSet<String>,
    /// Names in the file that say nothing to this version.
    pub unknown: Vec<String>,
}

/// One line of `machine-lock settings`.
pub struct Row {
    pub name: String,
    pub value: Json,
    pub source: String,
}

impl Settings {
    pub fn built_in(machine: Machine) -> Self {
        let auto = [SLOTS, CORES, MEMORY];
        let capacity = |name: &str| (name.to_owned(), machine.amount(name).unwrap_or(1));
        Settings {
            machine,
            min_free_memory: 0,
            adaptive_enabled: false,
            adaptive_min_samples: 5,
            adaptive_headroom: 1.25,
            warn_after: Some(Duration::from_secs(300)),
            reason_after: None,
            policy: Policy {
                short_below: Some(Duration::from_secs(30)),
                memory_pressure: None,
                capacities: auto.iter().chain(&["gpu"]).map(|n| capacity(n)).collect(),
                order: Order::Arrival,
                backfill: true,
                max_passed: Some(5),
            },
            need: Need::Use([(SLOTS.to_owned(), Amount::Units(1))].into()),
            timeout: None,
            answer_in: None,
            run_limit: None,
            overcommit: 2.0,
            memory_of_a_job: 2.0,
            // Each is a plain number, and an option on the tool's command line goes before it.
            variables: [
                "CMAKE_BUILD_PARALLEL_LEVEL",
                "CARGO_BUILD_JOBS",
                "PYTEST_XDIST_AUTO_NUM_WORKERS",
            ]
            .map(str::to_owned)
            .to_vec(),
            stop_after: Duration::from_secs(10),
            keep_awake: true,
            lines: 20,
            keep_days: 7,
            keep_mb: 500,
            advise_after: Some(ADVISE_AFTER),
            wrappers: [
                "env",
                "time",
                "timeout",
                "gtimeout",
                "nohup",
                "nice",
                "ionice",
                "stdbuf",
                "setsid",
                "caffeinate",
                "exec",
                "command",
                "sudo",
                "doas",
                "xargs",
                "rtk",
                "rtk proxy",
                "npx",
                "bunx",
                "pnpm exec",
                "yarn exec",
                "npm exec",
                "uv run",
                "poetry run",
                "pipenv run",
                "bundle exec",
            ]
            .map(str::to_owned)
            .to_vec(),
            interpreters: [
                "sh", "bash", "zsh", "dash", "ksh", "fish", "python", "python3",
            ]
            .map(str::to_owned)
            .to_vec(),
            commands: Vec::new(),
            auto: auto.map(str::to_owned).into(),
            given: BTreeSet::new(),
            unknown: Vec::new(),
        }
    }

    /// Reads the text of a settings file. An empty one leaves everything as it is built in.
    pub fn parse(text: &str, machine: Machine) -> Result<Self, String> {
        let mut settings = Settings::built_in(machine);
        let document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
        check_version(document.get("version").map(|item| item.as_integer()))?;
        for (section, item) in document.iter().filter(|(name, _)| *name != "version") {
            let Some(table) = item.as_table_like() else {
                settings.unknown.push(section.to_owned());
                continue;
            };
            for (key, item) in table.iter() {
                let name = format!("{section}.{key}");
                let known = match item.as_value() {
                    Some(value) => settings
                        .apply(section, key, value)
                        .map_err(|error| format!("{name} {error}"))?,
                    None => false,
                };
                if known {
                    settings.given.insert(name);
                } else {
                    settings.unknown.push(name);
                }
            }
        }
        Ok(settings)
    }

    /// Takes one setting. False if there is none of that name.
    fn apply(&mut self, section: &str, key: &str, value: &Value) -> Result<bool, String> {
        match (section, key) {
            ("resources", _) => self.set_resource(key, value)?,
            ("commands", _) => {
                let rule = value.as_str().ok_or("must be options in quotes")?;
                self.commands.push(Rule::parse(key, rule)?);
            }
            ("pressure", "min_free_memory") => self.min_free_memory = bytes(value)?,
            ("adaptive", "enabled") => {
                self.adaptive_enabled = value.as_bool().ok_or("must be true or false")?;
            }
            ("adaptive", "min_samples") => {
                self.adaptive_min_samples = usize::try_from(whole(value)?)
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("must be at least 1")?;
            }
            ("adaptive", "headroom") => {
                self.adaptive_headroom = above_zero(value)?;
                if self.adaptive_headroom < 1.0 {
                    return Err("must be at least 1".into());
                }
            }
            ("queue", "order") => {
                self.policy.order = match value.as_str() {
                    Some("arrival") => Order::Arrival,
                    Some("fair") => Order::Fair,
                    _ => return Err("must be \"arrival\" or \"fair\"".to_owned()),
                }
            }
            ("queue", "backfill") => {
                self.policy.backfill = value.as_bool().ok_or("must be true or false")?;
            }
            ("queue", "short_below") => self.policy.short_below = limit(value)?,
            ("queue", "warn_after") => self.warn_after = limit(value)?,
            ("queue", "reason_after") => self.reason_after = limit(value)?,
            ("queue", "max_passed") => {
                self.policy.max_passed = match value.as_str() {
                    Some("none") => None,
                    _ => {
                        let number = value.as_integer().and_then(|n| u32::try_from(n).ok());
                        Some(number.ok_or("must be a whole number from 0 up, or \"none\"")?)
                    }
                }
            }
            ("defaults", "use") => {
                let text = value
                    .as_str()
                    .ok_or("must be a text like \"slots=1\" or \"exclusive\"")?;
                self.need = parse_need(text).map_err(|error| format!("is wrong: {error}"))?;
            }
            ("defaults", "timeout") => self.timeout = limit(value)?,
            ("defaults", "answer_in") => self.answer_in = limit(value)?,
            ("defaults", "run_limit") => self.run_limit = limit(value)?,
            ("jobs", "overcommit") => self.overcommit = above_zero(value)?,
            ("jobs", "memory") => self.memory_of_a_job = above_zero(value)?,
            ("jobs", "variables") => {
                let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_';
                self.variables =
                    names(value, allowed).ok_or("must be a list of names of variables")?;
                if let Some(name) = self.variables.iter().find(|name| is_own_variable(name)) {
                    return Err(format!("cannot have {name}: machine-lock uses it itself"));
                }
            }
            ("jobs", "stop_after") => {
                self.stop_after = limit(value)?.ok_or("must be a duration, not \"none\"")?;
            }
            ("jobs", "keep_awake") => {
                self.keep_awake = value.as_bool().ok_or("must be true or false")?;
            }
            ("answer", "lines") => self.lines = whole(value)? as usize,
            ("answer", "keep_days") => self.keep_days = whole(value)?,
            ("answer", "keep_mb") => self.keep_mb = whole(value)?,
            ("answer", "advise_after") => self.advise_after = limit(value)?,
            ("rules", "wrappers") => self.wrappers = calls(value)?,
            ("rules", "interpreters") => self.interpreters = programs(value)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn set_resource(&mut self, name: &str, value: &Value) -> Result<(), String> {
        if !is_resource_name(name) {
            return Err("is no name for a resource; use letters, digits, - and _".to_owned());
        }
        let own = self.machine.amount(name);
        let capacity = match (value.as_str(), own) {
            (Some("auto"), Some(own)) => {
                self.auto.insert(name.to_owned());
                own
            }
            (Some("auto"), None) => {
                return Err(format!(
                    "must be a number; only {SLOTS}, {CORES} and {MEMORY} can be \"auto\""
                ));
            }
            _ => {
                self.auto.remove(name);
                whole(value)?
            }
        };
        self.policy.capacities.insert(name.to_owned(), capacity);
        Ok(())
    }

    /// Changes one setting in the text of a settings file and leaves the rest of it as it is.
    /// Returns the new text and the full name of the setting.
    pub fn change(&self, text: &str, name: &str, new: &str) -> Result<(String, String), String> {
        let (section, key) = self.find(name)?;
        let mut document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
        let table = document
            .entry(section)
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or(format!("{section} is no section"))?;
        // What is no number, true, false or list is a text.
        let mut new = match new.parse::<Value>() {
            Ok(value) if !value.is_datetime() && !value.is_inline_table() => value,
            _ => new.into(),
        };
        if let Some(old) = table.get_mut(key).and_then(|item| item.as_value_mut()) {
            // A comment behind the value stays, and because this is no `insert`, one above it too.
            *new.decor_mut() = old.decor().clone();
            *old = new;
        } else {
            table.insert(key, value(new));
        }
        let text = document.to_string();
        let full_name = format!("{section}.{key}");
        let changed = Settings::parse(&text, self.machine)?;
        if !changed.given.contains(&full_name) {
            return Err(no_setting(name));
        }
        Ok((text, full_name))
    }

    /// Takes one setting out of the text of a settings file and leaves the rest of it as it is. It
    /// is no error if the file does not have it. Returns the new text and the full name.
    pub fn remove(&self, text: &str, name: &str) -> Result<(String, String), String> {
        let (section, key) = self.find(name)?;
        let mut document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
        let table = document.get_mut(section);
        let removed = table.and_then(|table| table.as_table_like_mut()?.remove(key));
        let full_name = format!("{section}.{key}");
        if removed.is_none() && !self.rows().iter().any(|row| row.name == full_name) {
            return Err(no_setting(name));
        }
        let text = document.to_string();
        Settings::parse(&text, self.machine)?;
        Ok((text, full_name))
    }

    /// The section and the key of a setting. The section can be left out where that is clear, and of
    /// two with the same name the resource is meant.
    fn find<'a>(&self, name: &'a str) -> Result<(&'a str, &'a str), String> {
        if let Some((section, key)) = name.split_once('.')
            && !key.is_empty()
        {
            return Ok((section, key));
        }
        if self.policy.capacities.contains_key(name) {
            return Ok(("resources", name));
        }
        if let Some((section, key)) = KNOWN.iter().find(|(_, key)| *key == name) {
            return Ok((section, key));
        }
        Err(no_setting(name))
    }

    /// How many jobs a build with this need should start.
    pub fn jobs(&self, need: &Need) -> u64 {
        let capacity = |name: &str| self.policy.capacities.get(name).copied().unwrap_or(0);
        // The owner may have left some cores out, or paused them.
        let cores = match capacity(CORES) {
            0 => self.machine.cores,
            cores => cores,
        };
        let asked = |name: &str| match need {
            Need::Use(amounts) => amounts.get(name).copied(),
            Need::Exclusive => Some(Amount::All),
        };
        let share = match (asked(CORES), asked(SLOTS)) {
            (Some(Amount::Units(units)), _) => return units,
            (Some(Amount::All), _) | (_, Some(Amount::All)) => cores,
            (None, slots) => {
                let slots = match slots {
                    Some(Amount::Units(units)) => units,
                    _ => 1,
                };
                let share = cores as f64 * slots as f64 / capacity(SLOTS).max(1) as f64;
                (self.overcommit * share) as u64
            }
        };
        let by_memory = (self.machine.memory as f64 / (self.memory_of_a_job * 1e9)) as u64;
        share.min(cores).min(by_memory).max(1)
    }

    pub fn has_custom_need(&self) -> bool {
        self.given.contains("defaults.use")
    }

    /// Every setting in use.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (name, capacity) in &self.policy.capacities {
            rows.push(self.row("resources", name, json!(capacity)));
        }
        let max_passed = match self.policy.max_passed {
            Some(number) => json!(number),
            None => json!("none"),
        };
        let order = match self.policy.order {
            Order::Arrival => "arrival",
            Order::Fair => "fair",
        };
        let values = [
            json!(self.min_free_memory),
            json!(self.adaptive_enabled),
            json!(self.adaptive_min_samples),
            json!(self.adaptive_headroom),
            json!(order),
            json!(self.policy.backfill),
            max_passed,
            json!(show_limit(self.policy.short_below)),
            json!(show_limit(self.warn_after)),
            json!(show_limit(self.reason_after)),
            json!(self.need.to_string()),
            json!(show_limit(self.timeout)),
            json!(show_limit(self.answer_in)),
            json!(show_limit(self.run_limit)),
            json!(self.overcommit),
            json!(self.memory_of_a_job),
            json!(self.variables),
            json!(show_limit(Some(self.stop_after))),
            json!(self.keep_awake),
            json!(self.lines),
            json!(self.keep_days),
            json!(self.keep_mb),
            json!(show_limit(self.advise_after)),
            json!(self.wrappers),
            json!(self.interpreters),
        ];
        for ((section, key), value) in KNOWN.into_iter().zip(values) {
            rows.push(self.row(section, key, value));
        }
        for rule in &self.commands {
            rows.push(self.row("commands", &rule.key, json!(rule.text)));
        }
        rows
    }

    fn row(&self, section: &str, key: &str, value: Json) -> Row {
        let name = format!("{section}.{key}");
        let mut source = match self.given.contains(&name) {
            true => "settings.toml",
            false => "built in",
        }
        .to_owned();
        if section == "resources" && self.auto.contains(key) {
            source += match key {
                SLOTS => ", auto: one per 6 cores, at least 2",
                _ => ", auto: what the machine has",
            };
        }
        Row {
            name,
            value,
            source,
        }
    }
}

fn no_setting(name: &str) -> String {
    format!(
        "there is no setting named {name}; `machine-lock settings` lists them, and \
         `machine-lock set resources.NAME N` adds a resource"
    )
}

/// `version` is `Some(None)` when it is there and no number.
fn check_version(version: Option<Option<i64>>) -> Result<(), String> {
    match version {
        None => Ok(()),
        Some(Some(version)) if (1..=VERSION).contains(&version) => Ok(()),
        Some(Some(version)) if version > VERSION => Err(too_new(version)),
        Some(_) => Err(format!("version must be {VERSION}")),
    }
}

pub fn too_new(version: i64) -> String {
    format!("it is of version {version}, and this machine-lock knows {VERSION}; update it")
}

fn limit(value: &Value) -> Result<Option<Duration>, String> {
    let text = value
        .as_str()
        .ok_or("must be a duration in quotes, like \"10m\", or \"none\"")?;
    parse_limit(text).map_err(|error| format!("is wrong: {error}"))
}

/// Whole bytes or an explicitly sized amount. Report in bytes for stable JSON.
fn bytes(value: &Value) -> Result<u64, String> {
    if value.is_integer() {
        return whole(value);
    }
    let text = value.as_str().unwrap_or_default();
    for (suffix, scale) in [
        ("MiB", 1 << 20),
        ("GiB", 1 << 30),
        ("MB", 1_000_000),
        ("GB", 1_000_000_000),
    ] {
        if let Some(number) = text.strip_suffix(suffix) {
            return number
                .parse::<u64>()
                .ok()
                .and_then(|n| n.checked_mul(scale))
                .ok_or_else(|| "must fit in a whole number of bytes, e.g. 4GB".into());
        }
    }
    Err("must be bytes or a whole amount with MB, GB, MiB or GiB".into())
}

fn above_zero(value: &Value) -> Result<f64, String> {
    let whole = value.as_integer().map(|number| number as f64);
    let number = value.as_float().or(whole);
    number
        .filter(|number| number.is_finite() && *number > 0.0)
        .ok_or("must be a number above 0".to_owned())
}

fn whole(value: &Value) -> Result<u64, String> {
    let number = value.as_integer().and_then(|n| u64::try_from(n).ok());
    number.ok_or("must be a whole number from 0 up".to_owned())
}

fn programs(value: &Value) -> Result<Vec<String>, String> {
    let allowed = |c: char| !(c.is_whitespace() || c == '/' || c == '\\');
    names(value, allowed).ok_or("must be a list of names of programs".to_owned())
}

/// The same, where more words may follow the name, as in `rtk proxy`.
fn calls(value: &Value) -> Result<Vec<String>, String> {
    let is_call = |text: &String| !text.trim().is_empty() && !text.contains(['/', '\\']);
    let calls = list(value).filter(|calls| calls.iter().all(is_call));
    calls.ok_or("must be a list of names of programs, which can have more words".to_owned())
}

/// A list, or a text with commas, which is easier to give to `set`.
fn list(value: &Value) -> Option<Vec<String>> {
    match (value.as_array(), value.as_str()) {
        (Some(array), _) => {
            let texts = array.iter().map(|text| text.as_str().map(str::to_owned));
            texts.collect()
        }
        (_, Some("")) => Some(Vec::new()),
        (_, Some(text)) => Some(text.split(',').map(|part| part.trim().to_owned()).collect()),
        _ => None,
    }
}

/// The same, of names with nothing but these characters.
fn names(value: &Value, allowed: impl Fn(char) -> bool) -> Option<Vec<String>> {
    let names = list(value)?;
    let is_name = |name: &String| !name.is_empty() && name.chars().all(&allowed);
    names.iter().all(is_name).then_some(names)
}

/// Upper and lower case are the same in names of variables on Windows.
fn is_own_variable(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name == "MACHINE_LOCK" || name.starts_with("MACHINE_LOCK_")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Machine = Machine {
        cores: 12,
        memory: 64 << 30,
    };

    fn row(settings: &Settings, name: &str) -> (String, String) {
        let rows = settings.rows();
        let row = rows.iter().find(|row| row.name == name).expect(name);
        (row.value.to_string(), row.source.clone())
    }

    #[test]
    fn optional_budgets_are_validated_before_the_settings_are_saved() {
        let settings = Settings::built_in(LAPTOP);
        for (name, value) in [
            ("pressure.min_free_memory", "4GB"),
            ("pressure.min_free_memory", "512MiB"),
            ("pressure.min_free_memory", "0"),
            ("adaptive.enabled", "true"),
            ("adaptive.min_samples", "1"),
            ("adaptive.headroom", "1.25"),
        ] {
            let (text, _) = settings.change("", name, value).unwrap();
            let changed = Settings::parse(&text, LAPTOP).unwrap();
            assert!(changed.given.contains(name));
        }
        for (name, value) in [
            ("pressure.min_free_memory", "4XB"),
            ("pressure.min_free_memory", "18446744073709551615GB"),
            ("adaptive.enabled", "yes"),
            ("adaptive.min_samples", "0"),
            ("adaptive.headroom", "0.5"),
            ("adaptive.headroom", "nan"),
        ] {
            assert!(settings.change("", name, value).is_err(), "{name} {value}");
        }
    }

    #[test]
    fn an_empty_file_leaves_the_defaults() {
        let settings = Settings::parse("", LAPTOP).unwrap();
        for (name, value) in [
            ("resources.slots", "2"),
            ("resources.cores", "12"),
            ("resources.memory", "64"),
            ("resources.gpu", "1"),
            ("queue.order", "\"arrival\""),
            ("pressure.min_free_memory", "0"),
            ("adaptive.enabled", "false"),
            ("adaptive.headroom", "1.25"),
            ("adaptive.min_samples", "5"),
            ("queue.backfill", "true"),
            ("queue.max_passed", "5"),
            ("queue.short_below", "\"30s\""),
            ("queue.warn_after", "\"5m\""),
            ("queue.reason_after", "\"none\""),
            ("defaults.use", "\"slots=1\""),
            ("defaults.timeout", "\"none\""),
            ("defaults.answer_in", "\"none\""),
            ("defaults.run_limit", "\"none\""),
            ("jobs.overcommit", "2.0"),
            ("jobs.memory", "2.0"),
            ("jobs.stop_after", "\"10s\""),
            ("answer.lines", "20"),
            ("answer.keep_days", "7"),
            ("answer.keep_mb", "500"),
            ("answer.advise_after", "\"30s\""),
        ] {
            let (is, source) = row(&settings, name);
            assert_eq!(is, value, "{name}");
            assert!(source.starts_with("built in"), "{name}: {source}");
        }
        let server = Machine {
            cores: 128,
            memory: 1,
        };
        let settings = Settings::parse("", server).unwrap();
        assert_eq!(settings.policy.capacities[SLOTS], 21);
    }

    #[test]
    fn a_file_changes_what_it_names() {
        let text = r#"
            version = 1
            [resources]
            slots = 500
            cores = "auto"
            licenses = 3
            [queue]
            order = "fair"
            max_passed = "none"
            [defaults]
            use = "exclusive"
            timeout = "10m"
            [jobs]
            overcommit = 1
            variables = ["MAKE_JOBS"]
            [rules]
            wrappers = ["env", "my-timer on"]
            interpreters = ["bash", "python3.12"]
            [commands]
            "cargo bench" = "--exclusive"
            [later]
            thing = 1
            [answer]
            colour = "red"
        "#;
        let settings = Settings::parse(text, LAPTOP).unwrap();
        for (name, value, source) in [
            ("resources.slots", "500", "settings.toml"),
            (
                "resources.cores",
                "12",
                "settings.toml, auto: what the machine has",
            ),
            ("resources.licenses", "3", "settings.toml"),
            ("queue.order", "\"fair\"", "settings.toml"),
            ("queue.backfill", "true", "built in"),
            ("queue.max_passed", "\"none\"", "settings.toml"),
            ("defaults.use", "\"exclusive\"", "settings.toml"),
            ("defaults.timeout", "\"10m\"", "settings.toml"),
            ("jobs.overcommit", "1.0", "settings.toml"),
            ("jobs.variables", "[\"MAKE_JOBS\"]", "settings.toml"),
            (
                "rules.wrappers",
                "[\"env\",\"my-timer on\"]",
                "settings.toml",
            ),
            (
                "rules.interpreters",
                "[\"bash\",\"python3.12\"]",
                "settings.toml",
            ),
            ("commands.cargo bench", "\"--exclusive\"", "settings.toml"),
        ] {
            let expected = (value.to_owned(), source.to_owned());
            assert_eq!(row(&settings, name), expected, "{name}");
        }
        assert_eq!(settings.unknown, ["later.thing", "answer.colour"]);
        // As `set` writes it, which people give a list with commas.
        let settings = Settings::parse("rules.wrappers = \"env, my-timer on\"", LAPTOP).unwrap();
        assert_eq!(settings.wrappers, ["env", "my-timer on"]);
    }

    #[test]
    fn a_wrong_file_is_refused_with_the_place() {
        for (text, reason) in [
            ("resources.slots = -1", "resources.slots must be a whole"),
            ("resources.slots = 1.5", "resources.slots must be a whole"),
            ("resources.gpu = \"auto\"", "resources.gpu must be a number"),
            ("resources.\"a b\" = 1", "resources.a b is no name"),
            ("queue.order = \"random\"", "queue.order must be"),
            ("queue.backfill = \"yes\"", "queue.backfill must be"),
            ("queue.short_below = -1", "queue.short_below must be"),
            ("queue.warn_after = 5", "queue.warn_after must be"),
            ("queue.reason_after = 5", "queue.reason_after must be"),
            ("queue.max_passed = -1", "queue.max_passed must be"),
            ("defaults.use = 1", "defaults.use must be a text"),
            (
                "defaults.use = \"slots\\n\"",
                "defaults.use is wrong: 'slots",
            ),
            ("defaults.timeout = 5", "defaults.timeout must be"),
            ("defaults.timeout = \"5\"", "'5' needs a unit"),
            ("jobs.overcommit = 0", "jobs.overcommit must be"),
            ("jobs.memory = \"much\"", "jobs.memory must be a number"),
            ("jobs.variables = [\"A=B\"]", "jobs.variables must be"),
            ("rules.wrappers = [\" \"]", "rules.wrappers must be"),
            ("rules.interpreters = 1", "rules.interpreters must be"),
            (
                "rules.wrappers = \"/usr/bin/env\"",
                "rules.wrappers must be",
            ),
            ("jobs.stop_after = \"none\"", "jobs.stop_after must be"),
            (
                "jobs.variables = \"A,MACHINE_LOCK_INSIDE\"",
                "jobs.variables cannot have MACHINE_LOCK_INSIDE",
            ),
            (
                "jobs.variables = [\"Machine_Lock\"]",
                "jobs.variables cannot have Machine_Lock",
            ),
            (
                "commands.make = \"--fast\"",
                "commands.make is wrong: unknown option",
            ),
            ("commands.make = 5", "commands.make must be options"),
            ("version = 2", "it is of version 2"),
            ("version = \"x\"", "version must be 1"),
            ("[queue", "line 1"),
        ] {
            let error = Settings::parse(text, LAPTOP).unwrap_err();
            assert!(error.contains(reason), "{text}: {error}");
        }
    }

    #[test]
    fn one_setting_is_changed_and_the_rest_of_the_file_stays() {
        let text = "# mine\n[resources]\nslots = 4 # two for me\n";
        let settings = Settings::parse(text, LAPTOP).unwrap();
        for (name, value, expected) in [
            (
                "slots",
                "20",
                "# mine\n[resources]\nslots = 20 # two for me\n",
            ),
            (
                "resources.slots",
                "auto",
                "# mine\n[resources]\nslots = \"auto\" # two for me\n",
            ),
            (
                "resources.tape",
                "3",
                "# mine\n[resources]\nslots = 4 # two for me\ntape = 3\n",
            ),
            (
                "backfill",
                "true",
                "# mine\n[resources]\nslots = 4 # two for me\n\n[queue]\nbackfill = true\n",
            ),
            (
                "commands.cargo bench",
                "--exclusive",
                "# mine\n[resources]\nslots = 4 # two for me\n\n[commands]\n\
                 \"cargo bench\" = \"--exclusive\"\n",
            ),
        ] {
            let (new, _) = settings.change(text, name, value).unwrap();
            assert_eq!(new, expected, "{name}");
        }
        for (name, value, reason) in [
            ("slot", "1", "there is no setting named slot;"),
            ("queue.slots", "1", "there is no setting named queue.slots;"),
            ("slots", "many", "resources.slots must be a whole number"),
            ("timeout", "10", "defaults.timeout must be a duration"),
            ("order", "first", "queue.order must be"),
            ("version", "1", "there is no setting named version;"),
        ] {
            let error = settings.change(text, name, value).unwrap_err();
            assert!(error.contains(reason), "{name}: {error}");
        }
    }

    #[test]
    fn one_setting_is_taken_out_and_the_rest_of_the_file_stays() {
        let text = "# mine\n[resources]\n# the big one\nslots = 4 # two for me\n# one drive\ntape = 1\n\
                    \n[commands] # rules\n\"cargo bench\" = \"--exclusive\"\nmake = \"--use tape\"\n\
                    \n[later]\nthing = 1\n";
        let settings = Settings::parse(text, LAPTOP).unwrap();
        for (name, full_name, gone) in [
            (
                "slots",
                "resources.slots",
                "# the big one\nslots = 4 # two for me\n",
            ),
            ("tape", "resources.tape", "# one drive\ntape = 1\n"),
            (
                "commands.cargo bench",
                "commands.cargo bench",
                "\"cargo bench\" = \"--exclusive\"\n",
            ),
            ("later.thing", "later.thing", "thing = 1\n"),
            // It has its own value already.
            ("backfill", "queue.backfill", ""),
            ("queue.order", "queue.order", ""),
        ] {
            let expected = (text.replace(gone, ""), full_name.to_owned());
            assert_eq!(settings.remove(text, name), Ok(expected), "{name}");
        }
        for name in [
            "slot",
            "resources.disk",
            "commands.cargo",
            "queue",
            "later.b",
        ] {
            let error = settings.remove(text, name).unwrap_err();
            let expected = format!("there is no setting named {name};");
            assert!(error.starts_with(&expected), "{error}");
        }
        let text = "resources.slots = 3\nresources = { tape = 1 }\n";
        assert!(settings.remove(text, "slots").is_err(), "no TOML");
        let text = "resources = { slots = 3, tape = 1 }\n";
        let (text, _) = settings.remove(text, "slots").unwrap();
        assert_eq!(text, "resources = { tape = 1 }\n");
        let (text, _) = settings
            .remove(
                "resources.slots = 3\n# a\nqueue.order = \"fair\"\n",
                "slots",
            )
            .unwrap();
        assert_eq!(text, "# a\nqueue.order = \"fair\"\n");
    }

    #[test]
    fn a_resource_goes_before_another_setting_with_its_name() {
        let settings = Settings::parse("", LAPTOP).unwrap();
        let (_, name) = settings.change("", "memory", "64").unwrap();
        assert_eq!(name, "resources.memory");
        let (_, name) = settings.change("", "jobs.memory", "0.5").unwrap();
        assert_eq!(name, "jobs.memory");
    }

    #[test]
    fn a_comment_above_a_changed_setting_stays() {
        let text = "[resources]\n# the big one needs two\nslots = 4\n";
        let settings = Settings::parse(text, LAPTOP).unwrap();
        let (new, _) = settings.change(text, "slots", "20").unwrap();
        assert_eq!(new, text.replace("slots = 4", "slots = 20"));
    }

    #[test]
    fn a_build_gets_its_share_of_the_jobs() {
        let server = Machine {
            cores: 128,
            memory: 512 << 30,
        };
        let small = Machine {
            cores: 12,
            memory: 8 << 30,
        };
        for (machine, settings, need, jobs) in [
            // Two at once: twice half of the cores is all of them.
            (LAPTOP, "", "slots=1", 12),
            (LAPTOP, "resources.slots = 6", "slots=1", 4),
            (LAPTOP, "resources.slots = 6", "slots=3", 12),
            (LAPTOP, "resources.slots = 6", "slots=all", 12),
            (LAPTOP, "resources.slots = 6", "gpu=1", 4),
            (LAPTOP, "resources.slots = 6", "exclusive", 12),
            (LAPTOP, "resources.slots = 6", "slots=1,cores=5", 5),
            (LAPTOP, "resources.slots = 6", "cores=all", 12),
            (LAPTOP, "resources.slots = 500", "slots=1", 1),
            (LAPTOP, "resources.slots = 0", "exclusive", 12),
            (LAPTOP, "resources.cores = 10", "exclusive", 10),
            (LAPTOP, "jobs.overcommit = 1", "slots=1", 6),
            (server, "", "slots=1", 12),
            (server, "", "exclusive", 128),
            (small, "", "exclusive", 4),
            (small, "", "cores=8", 8),
            (small, "jobs.memory = 0.5", "exclusive", 12),
            (small, "jobs.memory = 4", "exclusive", 2),
            (small, "jobs.memory = 100", "exclusive", 1),
        ] {
            let settings = Settings::parse(settings, machine).unwrap();
            let need = parse_need(need).unwrap();
            assert_eq!(settings.jobs(&need), jobs, "{need}");
        }
    }
}
