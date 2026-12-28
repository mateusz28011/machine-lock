//! What a command may ask for. The words are the same on the command line, in a project's rules and
//! in the settings.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::duration;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(into = "Value", try_from = "Value")]
pub enum Amount {
    Units(u64),
    /// Whatever there is of it, also when the settings change.
    All,
}

impl From<Amount> for Value {
    fn from(amount: Amount) -> Value {
        match amount {
            Amount::Units(units) => units.into(),
            Amount::All => "all".into(),
        }
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Amount::Units(units) => write!(f, "{units}"),
            Amount::All => f.write_str("all"),
        }
    }
}

impl TryFrom<Value> for Amount {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, String> {
        match (value.as_u64(), value.as_str()) {
            (Some(units), _) if units > 0 => Ok(Amount::Units(units)),
            (_, Some("all")) => Ok(Amount::All),
            _ => Err(format!("{value} is no amount of a resource")),
        }
    }
}

/// With 0 of these the whole queue is paused.
pub const SLOTS: &str = "slots";
pub const CORES: &str = "cores";
/// The resources that say how much a command loads the machine. All others are things that few can use
/// at a time, such as a port or a device, and who only holds one of those disturbs no measurement. Who
/// asks for all of all four asks for the machine alone.
const LOAD: [&str; 4] = [SLOTS, CORES, "memory", "gpu"];
/// The word for a need without any resource.
const NOTHING: &str = "none";
const EXCLUSIVE: &str = "exclusive";

pub fn is_load(resource: &str) -> bool {
    LOAD.contains(&resource)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Need {
    /// The machine alone, and nothing else. With something else it is a `Use` with all of `LOAD`,
    /// which other versions of this program can read too.
    Exclusive,
    Use(BTreeMap<String, Amount>),
}

impl Need {
    fn amounts(&self) -> impl Iterator<Item = (&String, &Amount)> {
        let amounts = match self {
            Need::Exclusive => None,
            Need::Use(amounts) => Some(amounts),
        };
        amounts.into_iter().flatten()
    }

    /// Whether no other command that loads the machine may run beside it.
    pub fn is_exclusive(&self) -> bool {
        match self {
            Need::Exclusive => true,
            Need::Use(amounts) => {
                let has_all = |name: &&str| amounts.get(*name) == Some(&Amount::All);
                LOAD.iter().all(has_all)
            }
        }
    }

    /// What it asks for by name, besides the machine alone if it wants that.
    pub fn parts(&self) -> impl Iterator<Item = (&String, &Amount)> {
        let is_exclusive = self.is_exclusive();
        self.amounts()
            .filter(move |(name, _)| !(is_exclusive && is_load(name)))
    }

    pub fn amount(&self, resource: &str) -> Option<Amount> {
        let mut amounts = self.amounts();
        let found = amounts.find(|(name, _)| *name == resource);
        found.map(|(_, amount)| *amount)
    }

    pub fn has_all(&self, resource: &str) -> bool {
        self.amount(resource) == Some(Amount::All)
    }

    pub fn is_load(&self) -> bool {
        self.is_exclusive() || self.amounts().any(|(name, _)| is_load(name))
    }

    /// Whether who has this may start a command that needs `inner`.
    pub fn covers(&self, inner: &Need) -> bool {
        let is_exclusive = self.is_exclusive();
        let has = |(wanted_name, wanted): (&String, &Amount)| {
            let own = self.amounts().find(|(name, _)| *name == wanted_name);
            match (own.map(|(_, amount)| amount), wanted) {
                _ if is_exclusive && is_load(wanted_name) => true,
                (Some(Amount::All), _) => true,
                (Some(Amount::Units(has)), Amount::Units(wanted)) => has >= wanted,
                _ => false,
            }
        };
        (is_exclusive || !inner.is_exclusive()) && inner.parts().all(has)
    }

    /// The most of each resource that one of the two asks for.
    pub fn or_more(&self, other: &Need) -> Need {
        let is_exclusive = self.is_exclusive() || other.is_exclusive();
        let mut most = BTreeMap::new();
        for (name, amount) in self.parts().chain(other.parts()) {
            let is_more = match (most.get(name), amount) {
                (None, _) | (_, Amount::All) => true,
                (Some(Amount::All), _) => false,
                (Some(Amount::Units(has)), Amount::Units(wants)) => wants > has,
            };
            if is_more && !(is_exclusive && is_load(name)) {
                most.insert(name.clone(), *amount);
            }
        }
        match is_exclusive {
            true if most.is_empty() => Need::Exclusive,
            true => with_whole(most),
            false => Need::Use(most),
        }
    }

    /// Takes no room, so it never waits and nobody waits for it.
    pub fn is_nothing(&self) -> bool {
        matches!(self, Need::Use(amounts) if amounts.is_empty())
    }
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.is_nothing() {
            return f.write_str(NOTHING);
        }
        let mut comma = "";
        if self.is_exclusive() {
            f.write_str(EXCLUSIVE)?;
            comma = ",";
        }
        for (name, amount) in self.parts() {
            write!(f, "{comma}{name}={amount}")?;
            comma = ",";
        }
        Ok(())
    }
}

/// The machine alone, and these things besides.
fn exclusive_with(amounts: BTreeMap<String, Amount>) -> Result<Need, String> {
    if let Some(name) = amounts.keys().find(|name| is_load(name)) {
        return Err(format!(
            "{EXCLUSIVE} means all of {name} already; leave that out"
        ));
    }
    Ok(with_whole(amounts))
}

fn with_whole(mut amounts: BTreeMap<String, Amount>) -> Need {
    amounts.extend(LOAD.map(|name| (name.to_owned(), Amount::All)));
    Need::Use(amounts)
}

pub fn is_resource_name(name: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    (1..=64).contains(&name.len())
        && name.bytes().all(allowed)
        && ![NOTHING, EXCLUSIVE].contains(&name)
}

/// `NAME[=N][,NAME[=N]...]`, where N can be `all`, or `none`.
fn parse_amounts(text: &str) -> Result<BTreeMap<String, Amount>, String> {
    let mut amounts = BTreeMap::new();
    if text == NOTHING {
        return Ok(amounts);
    }
    for part in text.split(',') {
        let (name, amount) = part.split_once('=').unwrap_or((part, "1"));
        if !is_resource_name(name) {
            return Err(format!(
                "'{part}' is no request; write it like cores=4 or cores=4,memory=8"
            ));
        }
        let amount = match amount.parse() {
            Ok(units) if units > 0 => Amount::Units(units),
            _ if amount == "all" => Amount::All,
            _ => {
                return Err(format!(
                    "'{part}' must ask for a whole number from 1 up, or all"
                ));
            }
        };
        if amounts.insert(name.to_owned(), amount).is_some() {
            return Err(format!("{name} is asked for twice"));
        }
    }
    Ok(amounts)
}

/// `exclusive`, amounts as after `--use`, or both with a comma between them.
pub fn parse_need(text: &str) -> Result<Need, String> {
    match text.split_once(',') {
        _ if text == EXCLUSIVE => Ok(Need::Exclusive),
        Some((EXCLUSIVE, rest)) => exclusive_with(parse_amounts(rest)?),
        _ => parse_amounts(text).map(Need::Use),
    }
}

/// An option as it was written: `--name`, `--name VALUE` or `--name=VALUE`.
pub struct Given<'a> {
    pub name: &'a str,
    value: Option<String>,
    next: &'a mut dyn FnMut() -> Option<String>,
}

impl<'a> Given<'a> {
    /// `next` gives the word that follows.
    pub fn new(word: &'a str, next: &'a mut dyn FnMut() -> Option<String>) -> Self {
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (word, None),
        };
        Given { name, value, next }
    }

    pub fn value(&mut self, what: &str) -> Result<String, String> {
        let value = self.value.take().or_else(&mut *self.next);
        value.ok_or(format!("{} needs {what}", self.name))
    }

    /// The value as a length of time, or as no limit.
    pub fn limit(&mut self) -> Result<Option<Duration>, String> {
        let text = self.value("a duration, such as 10m")?;
        duration::parse_limit(&text).map_err(|error| format!("{}: {error}", self.name))
    }

    /// Whoever took the option also has to have taken its value.
    pub fn done(self) -> Result<(), String> {
        match self.value {
            Some(_) => Err(format!("{} takes no value", self.name)),
            None => Ok(()),
        }
    }
}

/// Which words of a command line are options of this program.
#[derive(Clone, Copy, PartialEq)]
pub enum Until {
    /// The rest is a command, with options of its own.
    FirstWord,
    TheEnd,
}

/// Gives the options to `take`, which says whether it knows them, and returns the other words.
pub fn split_args(
    args: &[OsString],
    until: Until,
    mut take: impl FnMut(&mut Given) -> Result<bool, String>,
) -> Result<Vec<OsString>, String> {
    let mut words = Vec::new();
    let mut args = args.iter();
    // Keep reading options after the first error: a later --json decides how to report it.
    let mut error = None;
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        if text == "--" {
            break;
        }
        if !text.starts_with('-') {
            words.push(arg.clone());
            match until {
                Until::FirstWord => break,
                Until::TheEnd => continue,
            }
        }
        let mut next = || Some(args.next()?.to_string_lossy().into_owned());
        let mut given = Given::new(&text, &mut next);
        let result = match take(&mut given) {
            Ok(true) => given.done(),
            Ok(false) => Err(format!("unknown option {text}")),
            Err(reason) => Err(reason),
        };
        if let Err(reason) = result {
            error.get_or_insert(reason);
        }
    }
    if let Some(reason) = error {
        return Err(reason);
    }
    words.extend(args.cloned());
    Ok(words)
}

pub const RUN_LIMIT: &str = "--run-limit";

/// What one place, such as the command line or a rule, says. The rest is for the next place.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    pub need: Option<Need>,
    pub lock_paths: Vec<String>,
    pub priority: Option<i64>,
    /// `Some(None)` is an explicit "no limit".
    pub timeout: Option<Option<Duration>>,
    /// The same for the time that a job may run. Without `run` it says nothing.
    pub run_limit: Option<Option<Duration>>,
    pub only_now: bool,
    pub label: Option<String>,
    pub exclusive_reason: Option<String>,
}

impl Options {
    /// Takes the option if it is one of these. False if it is not.
    pub fn take(&mut self, given: &mut Given) -> Result<bool, String> {
        let name = given.name;
        let wrong = |error: String| format!("{name}: {error}");
        match name {
            "--exclusive" => self.add(Need::Exclusive)?,
            "--reason" => {
                let text = given.value("why the command needs the machine alone")?;
                let text = text.trim();
                if text.is_empty() || text.starts_with("--") || text.chars().any(char::is_control) {
                    return Err("--reason needs a nonempty single line explaining isolation".into());
                }
                self.exclusive_reason = Some(text.to_owned());
            }
            "--lock-path" => {
                let path = given.value("a path")?;
                if path.is_empty() {
                    return Err("--lock-path needs a nonempty path".to_owned());
                }
                self.lock_paths.push(path);
            }
            "--use" => {
                let amounts = parse_amounts(&given.value("a resource, such as cores=4")?);
                self.add(Need::Use(amounts.map_err(wrong)?))?;
            }
            "--all" => {
                let resource = given.value("the name of a resource")?;
                if !is_resource_name(&resource) {
                    return Err(format!("--all: '{resource}' is no name of a resource"));
                }
                self.add(Need::Use([(resource, Amount::All)].into()))?;
            }
            "--priority" => {
                let number = given.value("a number")?;
                self.priority = Some(parse_priority(&number).map_err(wrong)?);
            }
            "--timeout" => self.timeout = Some(given.limit()?),
            RUN_LIMIT => self.run_limit = Some(given.limit()?),
            "--try" => self.only_now = true,
            "--label" => self.label = Some(given.value("a text")?),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn add(&mut self, need: Need) -> Result<(), String> {
        match (&mut self.need, need) {
            (None, need) => self.need = Some(need),
            (Some(Need::Exclusive), Need::Exclusive) => {}
            (Some(old), new) if old.is_nothing() != new.is_nothing() => {
                return Err(format!(
                    "--use {NOTHING} asks for nothing; leave out the others"
                ));
            }
            (Some(Need::Exclusive), Need::Use(more)) => {
                self.need = Some(exclusive_with(more)?);
            }
            (Some(Need::Use(all)), Need::Exclusive) => {
                self.need = Some(exclusive_with(std::mem::take(all))?);
            }
            (Some(Need::Use(all)), Need::Use(more)) => {
                for (name, amount) in more {
                    if all.insert(name.clone(), amount).is_some() {
                        return Err(format!("{name} is asked for twice"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The options of a rule, without a command.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut options = Options::default();
        let words: Vec<OsString> = split(text)?.into_iter().map(OsString::from).collect();
        let others = split_args(&words, Until::TheEnd, |given| options.take(given))?;
        match others.first() {
            Some(word) => Err(format!("unknown option {}", word.display())),
            None => Ok(options),
        }
    }
}

/// The words of a rule. Spaces between quotes of either kind are a part of the word.
fn split(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(end) if c == end => quote = None,
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    match quote {
        Some(quote) => Err(format!("a quote is not closed: {quote}")),
        None => Ok(words),
    }
}

pub fn parse_priority(text: &str) -> Result<i64, String> {
    text.parse()
        .map_err(|_| format!("'{text}' is no whole number"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_read_and_shown() {
        for (text, shown) in [
            ("--exclusive", "exclusive"),
            ("--exclusive --use tape", "exclusive,tape=1"),
            // Never the machine alone, because then nobody would see that there are not two.
            (
                "--use slots=all,cores=all,memory=all,gpu=2",
                "cores=all,gpu=2,memory=all,slots=all",
            ),
            ("--all tape --exclusive", "exclusive,tape=all"),
            ("--use gpu", "gpu=1"),
            ("--use=gpu", "gpu=1"),
            ("--use cores=6,memory=8", "cores=6,memory=8"),
            ("--use cores=6 --use memory=8", "cores=6,memory=8"),
            ("--all gpu --use cores=2", "cores=2,gpu=all"),
            ("--use port-5432", "port-5432=1"),
            ("--use none", "none"),
            ("--use none --use none", "none"),
        ] {
            let need = Options::parse(text).unwrap().need.unwrap();
            assert_eq!(need.to_string(), shown, "{text}");
            assert_eq!(parse_need(shown), Ok(need.clone()));
            assert_eq!(need.is_nothing(), shown == "none");
            let json = serde_json::to_string(&need).unwrap();
            assert_eq!(serde_json::from_str::<Need>(&json).unwrap(), need, "{json}");
        }
    }

    #[test]
    fn the_other_options_are_read() {
        let text = "--priority -3 --timeout=90s --label nightly --try --run-limit 1h";
        let expected = Options {
            need: None,
            lock_paths: Vec::new(),
            priority: Some(-3),
            timeout: Some(Some(Duration::from_secs(90))),
            run_limit: Some(Some(Duration::from_secs(3600))),
            only_now: true,
            label: Some("nightly".to_owned()),
            exclusive_reason: None,
        };
        assert_eq!(Options::parse(text), Ok(expected));
        let none = Options::parse("--timeout none").unwrap();
        assert_eq!((none.timeout, none.run_limit), (Some(None), None));
    }

    #[test]
    fn a_value_with_spaces_is_in_quotes() {
        for (text, label) in [
            (r#"--exclusive --label "timing suite""#, "timing suite"),
            ("--exclusive --label 'timing suite'", "timing suite"),
            (r#"--label="a  b" --exclusive"#, "a  b"),
            (r#"--exclusive --label 'say "go"'"#, r#"say "go""#),
            (r#"--exclusive --label """#, ""),
        ] {
            let options = Options::parse(text).unwrap();
            assert_eq!(options.label.as_deref(), Some(label), "{text}");
            assert_eq!(options.need, Some(Need::Exclusive), "{text}");
        }
    }

    #[test]
    fn wrong_options_are_refused_with_the_reason() {
        for (text, reason) in [
            ("--use", "--use needs a resource"),
            ("--use cores=0", "a whole number from 1 up"),
            ("--use cores=-1", "a whole number from 1 up"),
            ("--use cores=two", "a whole number from 1 up"),
            ("--use cores=1,", "'' is no request"),
            ("--use cores=1,cores=2", "cores is asked for twice"),
            ("--use cores=1 --all cores", "cores is asked for twice"),
            ("--use a/b", "'a/b' is no request"),
            (
                "--exclusive --use cores=1",
                "exclusive means all of cores already",
            ),
            (
                "--all gpu --exclusive",
                "exclusive means all of gpu already",
            ),
            ("--use none --use cores=1", "--use none asks for nothing"),
            ("--exclusive --use none", "--use none asks for nothing"),
            ("--exclusive --use tape --use gpu=2", "gpu"),
            ("--use exclusive=1", "'exclusive=1' is no request"),
            ("--use none,cores=1", "'none' is no request"),
            ("--all none", "'none' is no name of a resource"),
            ("--run-limit 5", "--run-limit: '5' needs a unit"),
            ("--exclusive=yes", "--exclusive takes no value"),
            ("--timeout 5", "--timeout: '5' needs a unit: 5s, 5m or 5h"),
            ("--priority high", "--priority: 'high' is no whole number"),
            ("--shared", "unknown option --shared"),
            ("cargo", "unknown option cargo"),
            ("--label 'timing suite", "a quote is not closed"),
        ] {
            let error = Options::parse(text).unwrap_err();
            assert!(error.contains(reason), "{text}: {error}");
        }
    }

    #[test]
    fn what_an_outer_command_has_is_enough_or_not() {
        for (outer, inner, enough) in [
            ("exclusive", "exclusive", true),
            ("exclusive", "cores=64,gpu=all", true),
            ("exclusive", "cores=1,tape=1", false),
            ("exclusive,tape=2", "exclusive", true),
            ("exclusive,tape=2", "exclusive,tape=1", true),
            ("exclusive,tape=2", "gpu=1,tape=3", false),
            ("exclusive", "exclusive,tape=1", false),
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
            assert_eq!(has.covers(&wants), enough, "{inner} in {outer}");
        }
    }
}
