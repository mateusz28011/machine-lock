//! Who may start now. This is plain computing over records and settings: no files, clocks or
//! processes, so every rule can be tested as a table.
//!
//! The waiting commands are ranked and looked at from the first on. One starts if there is room for
//! it and if it does not get in front of an earlier one that it may not pass.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use serde::{Serialize, Serializer};

use crate::options::{Amount, CORES, Need, SLOTS, is_load};
use crate::record::{Record, State};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Arrival,
    /// First the project with the fewest commands running.
    Fair,
}

#[derive(Clone, Debug)]
pub struct Policy {
    /// A snapshot taken outside the scheduler, refreshed on every queue pass.
    pub memory_pressure: Option<String>,
    pub capacities: BTreeMap<String, u64>,
    pub order: Order,
    /// Whether a command that fits may pass an earlier one that does not fit yet.
    pub backfill: bool,
    /// How often a command is passed at most, whatever the reason.
    pub max_passed: Option<u32>,
    /// Prefer fitting jobs with an estimate at or below this duration.
    pub short_below: Option<Duration>,
}

/// So much of a resource, exactly, although a share of the cores need not be a whole number.
#[derive(Clone, Copy, Debug)]
pub struct Quantity {
    parts: u128,
    /// How many parts make up one of it.
    per_unit: u128,
}

impl Quantity {
    fn rounded_down(self) -> Self {
        let hundredths = self.parts.saturating_mul(100) / self.per_unit;
        Quantity {
            parts: hundredths,
            per_unit: 100,
        }
    }

    pub fn as_f64(self) -> f64 {
        self.parts as f64 / self.per_unit as f64
    }

    pub fn rounded_up(self) -> u64 {
        let units = self.parts.div_ceil(self.per_unit);
        units.try_into().unwrap_or(u64::MAX)
    }
}

/// With two digits at most, and never less than it is.
impl fmt::Display for Quantity {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let hundredths = self.parts.saturating_mul(100).div_ceil(self.per_unit);
        write!(f, "{}", hundredths / 100)?;
        match hundredths % 100 {
            0 => Ok(()),
            rest if rest % 10 == 0 => write!(f, ".{}", rest / 10),
            rest => write!(f, ".{rest:02}"),
        }
    }
}

impl Serialize for Quantity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match u64::try_from(self.parts / self.per_unit) {
            Ok(units) if self.parts.is_multiple_of(self.per_unit) => {
                serializer.serialize_u64(units)
            }
            _ => serializer.serialize_f64(self.as_f64()),
        }
    }
}

/// The cores of a command that names slots and no cores: as big a part of them as it has of the slots.
/// Nothing if the owner has set one of the two to 0.
pub fn share_of_cores(need: &Need, capacities: &BTreeMap<String, u64>) -> Option<Quantity> {
    let capacity = |name: &str| capacities.get(name).copied().filter(|units| *units > 0);
    let (cores, slots) = (capacity(CORES)?, capacity(SLOTS)?);
    let amount = |name: &str| need.parts().find(|(own, _)| *own == name);
    let asked = match amount(SLOTS)?.1 {
        _ if amount(CORES).is_some() => return None,
        Amount::Units(units) => *units,
        Amount::All => slots,
    };
    Some(Quantity {
        parts: u128::from(asked) * u128::from(cores),
        per_unit: slots.into(),
    })
}

/// What a command takes of one resource.
struct Take<'a> {
    name: &'a str,
    /// `None` is all of it.
    quantity: Option<Quantity>,
    /// It names slots, and these are the cores that go with them.
    is_share: bool,
}

impl Policy {
    pub fn short_preference(&self) -> Option<Duration> {
        if self.backfill && self.max_passed.is_some() {
            self.short_below
        } else {
            None
        }
    }

    /// Of a thing that only the rule of a project names there is one.
    fn capacity(&self, name: &str) -> u64 {
        self.capacities.get(name).copied().unwrap_or(1)
    }

    /// Cores are counted in parts that make the share of a slot a whole number.
    fn quantity(&self, name: &str, units: u64) -> Quantity {
        let per_unit = match name {
            CORES => self.capacity(SLOTS).max(1).into(),
            _ => 1,
        };
        Quantity {
            parts: u128::from(units) * per_unit,
            per_unit,
        }
    }

    fn takes<'a>(&self, need: &'a Need) -> impl Iterator<Item = Take<'a>> {
        let named = need.parts().map(|(name, amount)| Take {
            name,
            quantity: match amount {
                Amount::Units(units) => Some(self.quantity(name, *units)),
                Amount::All => None,
            },
            is_share: false,
        });
        let has_all_slots = need.has_all(SLOTS);
        let share = share_of_cores(need, &self.capacities).map(|share| Take {
            name: CORES,
            quantity: (!has_all_slots).then_some(share),
            is_share: true,
        });
        named.chain(share)
    }

    fn compete(&self, first: &Record, second: &Record) -> bool {
        let (a, b) = (&first.need, &second.need);
        let is_wanted = |name: &str| self.takes(b).any(|other| other.name == name);
        (a.is_exclusive() && b.is_load())
            || (b.is_exclusive() && a.is_load())
            || self.takes(a).any(|own| is_wanted(own.name))
            || first
                .lock_paths
                .iter()
                .any(|path| second.lock_paths.contains(path))
    }

    /// What a command inside of one with this need can ask for: also its share of the cores, as far as
    /// those are whole, and all of something if it has as much as there is.
    pub fn holds(&self, need: &Need) -> Need {
        let mut need = need.clone();
        let share = share_of_cores(&need, &self.capacities).map(|share| {
            let cores = share.parts / share.per_unit;
            match need.has_all(SLOTS) {
                true => Amount::All,
                false => Amount::Units(cores.try_into().unwrap_or(u64::MAX)),
            }
        });
        if let (Need::Use(amounts), Some(share)) = (&mut need, share)
            && share != Amount::Units(0)
        {
            amounts.insert(CORES.to_owned(), share);
        }
        if let Need::Use(amounts) = &mut need {
            for (name, amount) in amounts {
                let has_all = |units| (1..=units).contains(&self.capacity(name));
                if matches!(amount, Amount::Units(units) if has_all(*units)) {
                    *amount = Amount::All;
                }
            }
        }
        need
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub grants: Vec<u64>,
    /// The new counts of the waiting commands that these grants pass.
    pub passed: BTreeMap<u64, u32>,
    pub refused: BTreeMap<u64, String>,
}

/// A command that another one waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Blocker {
    pub id: u64,
    /// Since when it runs, unless it waits itself.
    pub since: Option<u64>,
}

/// Why a command waits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Waiting {
    /// How many of the waiting commands that want something of the same come first.
    pub ahead: usize,
    pub blocked_on: String,
    pub blocked_by: Vec<Blocker>,
}

/// Everything that may start now, and what follows from it.
pub fn plan(records: &[Record], policy: &Policy) -> Plan {
    let mut queue = Queue::new(records, policy);
    let mut plan = Plan::default();
    queue.waiting.retain(|waiter| {
        let reason = impossible(&waiter.record.need, policy);
        let possible = reason.is_none();
        plan.refused
            .extend(reason.map(|reason| (waiter.record.id, reason)));
        possible
    });
    while let Some(place) = queue.next() {
        let granted = queue.grant(place);
        plan.passed.remove(&granted.id);
        plan.grants.push(granted.id);
        for waiter in &queue.waiting {
            if waiter.passed != waiter.record.passed {
                plan.passed.insert(waiter.record.id, waiter.passed);
            }
        }
    }
    plan
}

/// The waiting commands, first to last, with the reason why each one waits.
pub fn waiting<'a>(records: &'a [Record], policy: &'a Policy) -> Vec<(&'a Record, Waiting)> {
    let queue = Queue::new(records, policy);
    let explain = |(place, waiter): (usize, &Waiter<'a>)| (waiter.record, queue.explain(place));
    queue.waiting.iter().enumerate().map(explain).collect()
}

/// How much of each resource the running commands have, and how much there is.
pub fn in_use<'a>(records: &[Record], policy: &'a Policy) -> BTreeMap<&'a str, (Quantity, u64)> {
    let queue = Queue::new(records, policy);
    let used = |(name, capacity): (&'a String, &u64)| {
        let all =
            (queue.usage.exclusive && is_load(name)) || queue.usage.whole.contains(name.as_str());
        let mut used = policy.quantity(name, *capacity);
        if !all {
            used.parts = queue.usage.used(name);
        }
        (name.as_str(), (used, *capacity))
    };
    policy.capacities.iter().map(used).collect()
}

/// Why nobody can ask for this: it names something that the settings do not.
pub fn unknown(need: &Need, policy: &Policy) -> Option<String> {
    let known: Vec<_> = policy.capacities.keys().map(String::as_str).collect();
    let mut names = need.parts().map(|(name, _)| name);
    let name = names.find(|name| !policy.capacities.contains_key(*name))?;
    Some(format!(
        "there is no resource named {name}, only {}; `machine-lock set resources.{name} N` adds it",
        known.join(", ")
    ))
}

/// What a rule asks for on this machine, which may be smaller than the one for which it was written:
/// all there is, if that is less. Also what there is to say about it. A rule `of_project` can name things
/// that nobody has set up here.
pub fn fit(need: &Need, of_project: bool, policy: &Policy) -> (Need, Option<String>) {
    let mut fitting = need.clone();
    let mut notes = Vec::new();
    for (name, amount) in need.parts() {
        let known = policy.capacities.get(name);
        if known.is_none() && of_project {
            notes.push(format!(
                "{name}, and nobody has said how much of it there is here, so that counts as 1; \
                 machine-lock set resources.{name} N changes that"
            ));
        }
        let capacity = match known {
            None if !of_project => continue,
            // It waits until there is something of it again.
            Some(0) => continue,
            _ => policy.capacity(name),
        };
        if let (Amount::Units(units), Need::Use(amounts)) = (amount, &mut fitting)
            && *units > capacity
        {
            amounts.insert(name.clone(), Amount::All);
            if known.is_some() {
                notes.push(format!(
                    "{name}={units}, and takes all {capacity} there are"
                ));
            }
        }
    }
    let notes = (!notes.is_empty()).then(|| notes.join("; "));
    (fitting, notes)
}

/// Why a command with this need could never start, however long it waits.
pub fn impossible(need: &Need, policy: &Policy) -> Option<String> {
    need.parts().find_map(|(name, amount)| {
        let capacity = policy.capacity(name);
        match amount {
            Amount::Units(units) if *units > capacity && capacity > 0 => Some(format!(
                "it asks for {name}={units}, and there are only {capacity}"
            )),
            _ => None,
        }
    })
}

/// The resource that its owner has set to 0, for which this need waits.
fn paused<'a>(need: &'a Need, policy: &Policy) -> Option<&'a str> {
    let is_zero = |name: &str| policy.capacities.get(name) == Some(&0);
    if is_zero(SLOTS) {
        return Some(SLOTS);
    }
    let mut names = need.parts().map(|(name, _)| name.as_str());
    names.find(|name| is_zero(name))
}

fn pause_reason(need: &Need, policy: &Policy) -> Option<String> {
    match paused(need, policy) {
        Some(SLOTS) => Some("the queue is paused: slots is set to 0".into()),
        Some(name) => Some(format!("{name} is set to 0")),
        None if need.is_load() => policy.memory_pressure.clone(),
        None => None,
    }
}

/// What the running commands have.
#[derive(Default)]
struct Usage<'a> {
    /// Those that load the machine.
    loading: usize,
    exclusive: bool,
    /// In parts, see `Policy::quantity`.
    units: BTreeMap<&'a str, u128>,
    whole: BTreeSet<&'a str>,
    paths: BTreeSet<&'a str>,
}

impl<'a> Usage<'a> {
    fn add(&mut self, need: &'a Need, policy: &Policy) {
        self.loading += usize::from(need.is_load());
        self.exclusive |= need.is_exclusive();
        for take in policy.takes(need) {
            match take.quantity {
                None => {
                    self.whole.insert(take.name);
                }
                Some(quantity) => {
                    let used = self.units.entry(take.name).or_default();
                    *used = used.saturating_add(quantity.parts);
                }
            }
        }
    }

    fn used(&self, name: &str) -> u128 {
        self.units.get(name).copied().unwrap_or(0)
    }

    fn has_room_for(&self, need: &Need, policy: &Policy) -> bool {
        let has_space = match need.is_exclusive() {
            true => self.loading == 0,
            false => !(self.exclusive && need.is_load()),
        };
        has_space && self.shortages(need, policy).is_empty()
    }

    /// The resources for which a request has to wait, and why.
    fn shortages<'n>(&self, need: &'n Need, policy: &Policy) -> Vec<(&'n str, String)> {
        let mut found: Vec<(&str, String)> = Vec::new();
        for take in policy.takes(need) {
            // Without a slot, it is no news that the cores of the slot are missing too.
            if take.is_share && found.iter().any(|(name, _)| *name == SLOTS) {
                continue;
            }
            let reason = self.shortage(&take, policy);
            found.extend(reason.map(|mut text| {
                if take.is_share
                    && let Some(slots) = need.amount(SLOTS)
                {
                    text = text.replacen(',', &format!(" for {SLOTS}={slots},"), 1);
                }
                (take.name, text)
            }));
        }
        found
    }

    fn shortage(&self, take: &Take, policy: &Policy) -> Option<String> {
        let name = take.name;
        if self.whole.contains(name) {
            return Some(format!("all of {name} is taken"));
        }
        let all = policy.quantity(name, policy.capacity(name));
        let used = Quantity {
            parts: self.used(name),
            ..all
        };
        match take.quantity {
            None if used.parts > 0 => Some(format!("needs all of {name}, {used} in use")),
            Some(wanted) if used.parts.saturating_add(wanted.parts) > all.parts => {
                let free = Quantity {
                    parts: all.parts.saturating_sub(used.parts),
                    ..all
                };
                let free = free.rounded_down();
                Some(format!("needs {name}={wanted}, {free} of {all} free"))
            }
            _ => None,
        }
    }
}

/// The needs of the commands that must not be passed.
#[derive(Default)]
struct Barrier<'a> {
    exclusive: bool,
    load: bool,
    names: BTreeSet<&'a str>,
    paths: BTreeSet<&'a str>,
}

impl<'a> Barrier<'a> {
    fn add(&mut self, record: &'a Record, policy: &Policy) {
        let need = &record.need;
        self.paths
            .extend(record.lock_paths.iter().map(String::as_str));
        self.load |= need.is_load();
        self.exclusive |= need.is_exclusive();
        self.names.extend(policy.takes(need).map(|take| take.name));
    }

    /// The same question as `Policy::compete`, asked of all of them at once.
    fn stops(&self, record: &Record, policy: &Policy) -> bool {
        let need = &record.need;
        let mut names = policy.takes(need).map(|take| take.name);
        (need.is_exclusive() && self.load)
            || (self.exclusive && need.is_load())
            || names.any(|name| self.names.contains(name))
            || record
                .lock_paths
                .iter()
                .any(|path| self.paths.contains(path.as_str()))
    }
}

struct Waiter<'a> {
    record: &'a Record,
    passed: u32,
}

/// A command that was passed often enough comes first, then the higher priority, then `order`.
type Rank = (bool, Reverse<i64>, usize, u64);

struct Queue<'a> {
    policy: &'a Policy,
    /// What each of them keeps others from having.
    running: Vec<(&'a Record, &'a Need)>,
    usage: Usage<'a>,
    /// Running commands of each project.
    load: BTreeMap<&'a str, usize>,
    /// From the first to the last.
    waiting: Vec<Waiter<'a>>,
}

impl<'a> Queue<'a> {
    fn new(records: &'a [Record], policy: &'a Policy) -> Self {
        let mut queue = Queue {
            policy,
            running: Vec::new(),
            usage: Usage::default(),
            load: BTreeMap::new(),
            waiting: Vec::new(),
        };
        for record in records
            .iter()
            .filter(|record| record.without_place.is_none())
        {
            match record.state {
                State::Running => queue.run(record, &record.need),
                State::Waiting => queue.waiting.push(Waiter {
                    record,
                    passed: record.passed,
                }),
                State::Refused => {}
            }
        }
        queue.keep_places_of_the_ended(records);
        queue.sort();
        queue
    }

    fn run(&mut self, record: &'a Record, need: &'a Need) {
        self.running.push((record, need));
        self.usage.add(need, self.policy);
        self.usage
            .paths
            .extend(record.lock_paths.iter().map(String::as_str));
        *self.load.entry(&record.project).or_default() += 1;
    }

    /// What ran inside a command can go on for a while after its end. The place is taken until then,
    /// once for all of them.
    fn keep_places_of_the_ended(&mut self, records: &'a [Record]) {
        let live: BTreeSet<u64> = self.running.iter().map(|(record, _)| record.id).collect();
        let mut kept = BTreeSet::new();
        for record in records {
            match &record.inside {
                Some(outer) if live.contains(&outer.id) => {}
                Some(outer) if kept.insert(outer.id) => self.run(record, &outer.need),
                Some(outer) => self.running.push((record, &outer.need)),
                None => {}
            }
        }
    }

    fn may_be_passed(&self, waiter: &Waiter) -> bool {
        self.policy.max_passed.is_none_or(|max| waiter.passed < max)
    }

    fn rank(&self, waiter: &Waiter) -> Rank {
        let Record {
            id,
            priority,
            project,
            ..
        } = waiter.record;
        if !self.may_be_passed(waiter) {
            return (false, Reverse(0), 0, *id);
        }
        let load = match self.policy.order {
            Order::Arrival => 0,
            Order::Fair => self.load.get(project.as_str()).copied().unwrap_or(0),
        };
        (true, Reverse(*priority), load, *id)
    }

    fn sort(&mut self) {
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.sort_by_cached_key(|waiter| self.rank(waiter));
        if let Some(limit) = self.policy.short_preference() {
            let permits_preference = |waiter: &Waiter<'_>| {
                self.may_be_passed(waiter)
                    && !waiter.record.need.is_exclusive()
                    && waiter.record.lock_paths.is_empty()
            };
            // Move short jobs only within a tie in priority and project load. An exclusive
            // request or a path reservation keeps its original place in that order.
            for tied in waiting.chunk_by_mut(|first, second| {
                let (_, priority, load, _) = self.rank(first);
                let (_, other_priority, other_load, _) = self.rank(second);
                priority == other_priority
                    && load == other_load
                    && permits_preference(first)
                    && permits_preference(second)
            }) {
                tied.sort_by_key(|waiter| {
                    waiter
                        .record
                        .estimated_run_ms
                        .is_none_or(|ms| Duration::from_millis(ms) > limit)
                });
            }
        }
        self.waiting = waiting;
    }

    /// The place in the queue of the next command that may start.
    fn next(&self) -> Option<usize> {
        let mut barrier = Barrier::default();
        for (place, waiter) in self.waiting.iter().enumerate() {
            let need = &waiter.record.need;
            // It waits for a decision of the owner, so it holds nobody else back meanwhile.
            if pause_reason(need, self.policy).is_some() {
                continue;
            }
            if !barrier.stops(waiter.record, self.policy)
                && !waiter
                    .record
                    .lock_paths
                    .iter()
                    .any(|path| self.usage.paths.contains(path.as_str()))
                && self.usage.has_room_for(need, self.policy)
            {
                return Some(place);
            }
            if self.stops_later_ones(waiter) {
                barrier.add(waiter.record, self.policy);
            }
        }
        None
    }

    fn stops_later_ones(&self, waiter: &Waiter) -> bool {
        !self.policy.backfill || !self.may_be_passed(waiter)
    }

    /// Gives the command at `place` what it asks for, and counts whom that passes.
    fn grant(&mut self, place: usize) -> &'a Record {
        let granted = self.waiting.remove(place).record;
        for (index, waiter) in self.waiting.iter_mut().enumerate() {
            let came_first = waiter.record.id < granted.id || index < place;
            if came_first
                && self.policy.compete(waiter.record, granted)
                && pause_reason(&waiter.record.need, self.policy).is_none()
            {
                waiter.passed = waiter.passed.saturating_add(1);
            }
        }
        self.run(granted, &granted.need);
        self.sort();
        granted
    }

    fn explain(&self, place: usize) -> Waiting {
        let record = self.waiting[place].record;
        let earlier: Vec<_> = self.waiting[..place]
            .iter()
            .filter(|other| {
                self.policy.compete(record, other.record)
                    && pause_reason(&other.record.need, self.policy).is_none()
            })
            .collect();
        let (blocked_on, blocked_by) = self.reason(record, &earlier);
        Waiting {
            ahead: earlier.len(),
            blocked_on,
            blocked_by,
        }
    }

    fn reason(&self, record: &Record, earlier: &[&Waiter]) -> (String, Vec<Blocker>) {
        let need = &record.need;
        if let Some(reason) = pause_reason(need, self.policy) {
            return (reason, Vec::new());
        }
        let running_with = |is_in_the_way: &dyn Fn(&Need) -> bool| -> Vec<Blocker> {
            let running = self.running.iter();
            let in_the_way = running.filter(|(_, need)| is_in_the_way(need));
            let blockers = in_the_way.map(|(record, _)| Blocker {
                id: record.id,
                since: record.granted_at,
            });
            blockers.collect()
        };
        if self.usage.exclusive && need.is_load() {
            let text = "a command runs alone on the machine";
            return (text.to_owned(), running_with(&Need::is_load));
        }
        let mut texts = Vec::new();
        let mut by = BTreeSet::new();
        for path in &record.lock_paths {
            if self.usage.paths.contains(path.as_str()) {
                texts.push(format!("locked path {path}"));
                by.extend(
                    self.running
                        .iter()
                        .filter(|(other, _)| other.lock_paths.contains(path))
                        .map(|(other, _)| Blocker {
                            id: other.id,
                            since: other.granted_at,
                        }),
                );
            }
        }
        if need.is_exclusive() && self.usage.loading > 0 {
            texts.push("needs the machine alone".to_owned());
            by.extend(running_with(&Need::is_load));
        }
        for (name, text) in self.usage.shortages(need, self.policy) {
            texts.push(text);
            by.extend(running_with(&|need| {
                self.policy.takes(need).any(|take| take.name == name)
            }));
        }
        if !texts.is_empty() {
            return (texts.join("; "), by.into_iter().collect());
        }
        match earlier.iter().find(|other| self.stops_later_ones(other)) {
            Some(first) => {
                let first = Blocker {
                    id: first.record.id,
                    since: None,
                };
                ("others come first".to_owned(), vec![first])
            }
            // Between the end of one command and the pass that follows it.
            None => ("starts in a moment".to_owned(), Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{Options, parse_need};
    use crate::record::Outer;

    fn policy(resources: &str, settings: &str) -> Policy {
        let Need::Use(amounts) = parse_need(resources).unwrap() else {
            panic!("resources, not {resources}");
        };
        let mut policy = Policy {
            memory_pressure: None,
            capacities: BTreeMap::new(),
            order: Order::Arrival,
            backfill: false,
            max_passed: Some(20),
            short_below: None,
        };
        for (name, amount) in amounts {
            // `all` stands for 0, which is no amount that can be asked for.
            let units = match amount {
                Amount::Units(units) => units,
                Amount::All => 0,
            };
            policy.capacities.insert(name, units);
        }
        for setting in settings.split_whitespace() {
            match setting {
                "fair" => policy.order = Order::Fair,
                "backfill" => policy.backfill = true,
                "max=none" => policy.max_passed = None,
                _ => {
                    policy.max_passed = Some(setting.strip_prefix("max=").unwrap().parse().unwrap())
                }
            }
        }
        policy
    }

    /// One command per line: `ID STATE NEED [prio=N] [passed=N] [in=PROJECT] [inside=ID:NEED]`.
    fn records(text: &str) -> Vec<Record> {
        let record = |line: &str| {
            let mut words = line.split_whitespace();
            let mut word = || words.next().unwrap();
            let (id, state, need) = (word(), word(), word());
            let mut record = Record {
                id: id.parse().unwrap(),
                state: match state {
                    "runs" => State::Running,
                    "waits" => State::Waiting,
                    "refused" => State::Refused,
                    _ => panic!("no state {state}"),
                },
                need: parse_need(need).unwrap(),
                lock_paths: Vec::new(),
                priority: 0,
                estimated_run_ms: None,
                passed: 0,
                project: "one".into(),
                folder: "one".into(),
                words: Vec::new(),
                label: None,
                exclusive_reason: None,
                job: false,
                owner: None,
                pid: 1,
                without_place: None,
                inside: None,
                around: Vec::new(),
                parts_waited: None,
                queued_at: 0,
                granted_at: None,
                reason: None,
                other: Default::default(),
            };
            for word in words {
                match word.split_once('=').unwrap() {
                    ("prio", number) => record.priority = number.parse().unwrap(),
                    ("passed", number) => record.passed = number.parse().unwrap(),
                    ("in", project) => record.project = project.into(),
                    ("inside", outer) => {
                        let (id, need) = outer.split_once(':').unwrap();
                        let (id, need) = (id.parse().unwrap(), parse_need(need).unwrap());
                        record.without_place = Some(format!("inside {id}"));
                        record.inside = Some(Outer { id, need });
                    }
                    _ => panic!("no word {word}"),
                }
            }
            record
        };
        let lines = text.lines().map(str::trim);
        lines.filter(|line| !line.is_empty()).map(record).collect()
    }

    /// What starts, and the new counts of those that are passed, as `ID:COUNT`.
    fn outcome(resources: &str, settings: &str, commands: &str) -> (Vec<u64>, String) {
        let plan = plan(&records(commands), &policy(resources, settings));
        assert_eq!(plan.refused, BTreeMap::new());
        let passed: Vec<_> = plan
            .passed
            .iter()
            .map(|(id, count)| format!("{id}:{count}"))
            .collect();
        (plan.grants, passed.join(" "))
    }

    /// What it shows, resources, settings, commands, what starts, who was passed.
    type Start<'a> = (&'a str, &'a str, &'a str, &'a str, &'a [u64], &'a str);

    #[test]
    fn short_jobs_are_preferred_only_within_the_same_rank() {
        let mut policy = policy("cores=8", "backfill max=1");
        policy.short_below = Some(Duration::from_secs(30));
        let mut jobs = records("1 waits cores=8\n2 waits cores=2");
        jobs[1].estimated_run_ms = Some(30_000);
        let first = plan(&jobs, &policy);
        assert_eq!(first.grants, [2]);
        assert_eq!(first.passed, BTreeMap::from([(1, 1)]));

        jobs[0].passed = 1;
        assert_eq!(plan(&jobs, &policy).grants, [1]);
        jobs[0].passed = 0;
        jobs[0].priority = 1;
        assert_eq!(plan(&jobs, &policy).grants, [1]);
        jobs[0].priority = 0;
        jobs[1].estimated_run_ms = Some(30_001);
        assert_eq!(plan(&jobs, &policy).grants, [1]);
        jobs[1].estimated_run_ms = Some(1_000);
        policy.short_below = None;
        assert_eq!(plan(&jobs, &policy).grants, [1]);
        policy.short_below = Some(Duration::from_secs(30));
        policy.backfill = false;
        assert_eq!(plan(&jobs, &policy).grants, [1]);
        policy.backfill = true;
        policy.max_passed = None;
        assert_eq!(plan(&jobs, &policy).grants, [1]);
    }

    #[test]
    fn short_jobs_respect_fair_order_exclusive_jobs_and_paths() {
        let mut policy = policy("cores=8", "backfill fair");
        policy.short_below = Some(Duration::from_secs(30));
        let mut jobs = records("1 runs cores=1 in=two\n2 waits cores=7\n3 waits cores=2 in=two");
        jobs[2].estimated_run_ms = Some(1_000);
        assert_eq!(plan(&jobs, &policy).grants, [2]);

        let mut jobs = records("1 waits cores=8\n2 waits exclusive\n3 waits cores=2");
        jobs[2].estimated_run_ms = Some(1_000);
        assert_eq!(plan(&jobs, &policy).grants, [1]);

        jobs.remove(1);
        jobs[0].lock_paths.push("/out".into());
        jobs[1].lock_paths.push("/out".into());
        assert_eq!(plan(&jobs, &policy).grants, [1]);
    }

    #[test]
    fn paths_are_acquired_together_and_share_the_queue_order() {
        let mut policy = policy("slots=2,cores=4,port=1", "");
        let mut jobs = records("1 runs cores=1\n2 waits slots=1\n3 waits port=1");
        jobs[0].lock_paths = vec!["a".into()];
        jobs[1].lock_paths = vec!["a".into(), "b".into()];
        jobs[2].lock_paths = vec!["b".into()];
        assert!(plan(&jobs, &policy).grants.is_empty());
        let why = waiting(&jobs, &policy);
        assert_eq!(why[0].1.blocked_on, "locked path a");
        assert_eq!(why[0].1.blocked_by[0].id, 1);
        assert_eq!(why[1].1.ahead, 1);
        policy.backfill = true;
        let result = plan(&jobs, &policy);
        assert_eq!(result.grants, [3]);
        assert_eq!(result.passed[&2], 1);
        assert_eq!(plan(&jobs[1..], &policy).grants, [2]);
    }

    #[test]
    fn an_orphaned_child_keeps_the_path_until_its_lease_ends() {
        let mut jobs = records("2 runs slots=1 inside=1:slots=1\n3 waits slots=1");
        for job in &mut jobs {
            job.lock_paths = vec!["build".into()];
        }
        let policy = policy("slots=2", "");
        assert!(plan(&jobs, &policy).grants.is_empty());
        assert_eq!(plan(&jobs[1..], &policy).grants, [3]);
    }

    #[test]
    fn memory_pressure_only_holds_back_load_and_clears_on_the_next_pass() {
        let mut policy = policy("slots=2,port=1", "");
        let jobs = records("1 waits exclusive\n2 waits slots=1\n3 waits port=1");
        policy.memory_pressure = Some("low memory".into());
        assert_eq!(plan(&jobs, &policy).grants, [3]);
        assert_eq!(waiting(&jobs, &policy)[0].1.blocked_on, "low memory");
        policy.memory_pressure = None;
        assert_eq!(plan(&jobs, &policy).grants, [1, 3]);
    }

    #[test]
    fn what_starts() {
        #[rustfmt::skip]
        let cases: &[Start] = &[
            ("nothing to do", "slots=2", "", "", &[], ""),
            ("as many as there is room for, in order", "slots=2", "",
                "3 waits slots=1\n 1 waits slots=1\n 2 waits slots=1", &[1, 2], ""),
            ("everything that fits, not one at a time", "slots=500", "",
                "1 waits slots=400\n 2 waits slots=60\n 3 waits slots=40\n 4 waits slots=1", &[1, 2, 3], ""),
            ("a command takes all it asks for, or waits", "cores=8,memory=8", "",
                "1 runs cores=4,memory=1\n 2 waits cores=2,memory=8\n 3 waits memory=7", &[], ""),
            ("a grant counts, whether the command has started or not", "slots=1", "",
                "1 runs slots=1\n 2 waits slots=1", &[], ""),
            ("a refused command neither runs nor waits", "slots=1", "",
                "1 refused slots=1\n 2 waits slots=1", &[2], ""),

            // Exclusive, and all of one resource.
            ("exclusive waits for everybody", "slots=2,gpu=1", "",
                "1 runs gpu=1\n 2 waits exclusive\n 3 waits slots=1", &[], ""),
            ("exclusive starts alone", "slots=2", "",
                "1 waits exclusive\n 2 waits exclusive\n 3 waits slots=1", &[1], ""),
            ("nobody who loads the machine starts beside it", "slots=2,gpu=1,port=1", "",
                "1 runs exclusive\n 2 waits slots=1\n 3 waits gpu=1\n 4 waits port=1,slots=1\n 5 waits port=1",
                &[], ""),
            ("but who only takes something of another kind does", "slots=2,port=1", "",
                "1 runs exclusive\n 2 waits slots=1\n 3 waits port=1", &[3], ""),
            ("and exclusive does not wait for that", "slots=2,port=1", "",
                "1 runs port=1\n 2 waits exclusive\n 3 waits slots=1", &[2], ""),
            ("unless it needs that too", "slots=2,port=1", "",
                "1 runs port=1\n 2 waits exclusive,port=1\n 3 waits slots=1", &[], ""),
            ("and then it has both", "slots=2,gpu=1,port=1,db=1", "",
                "1 runs exclusive,port=1\n 2 waits gpu=1\n 3 waits port=1\n 4 waits db=1", &[4], ""),
            ("all of one resource leaves the others alone", "slots=2,gpu=4", "",
                "1 runs gpu=all\n 2 waits gpu=1\n 3 waits slots=1", &[3], ""),
            ("all waits until nobody has any of it", "gpu=4", "",
                "1 runs gpu=1\n 2 waits gpu=all", &[], ""),
            ("all does not go together with all", "gpu=4", "",
                "1 waits gpu=all\n 2 waits gpu=all", &[1], ""),

            // Who is blocked by whom.
            ("no command passes an earlier one that competes with it", "cores=8", "",
                "1 runs cores=6\n 2 waits cores=4\n 3 waits cores=1", &[], ""),
            ("a command that competes for nothing goes on", "cores=8,gpu=1", "",
                "1 runs cores=6\n 2 waits cores=4\n 3 waits gpu=1", &[3], ""),
            ("also behind one that itself only waits for its turn", "cores=8,gpu=1,memory=8", "",
                "1 runs cores=6\n 2 waits cores=4\n 3 waits cores=1,gpu=1\n 4 waits gpu=1\n 5 waits memory=1",
                &[5], ""),

            // Backfill.
            ("with backfill what fits starts, and that is counted", "cores=8", "backfill",
                "1 runs cores=6\n 2 waits cores=4\n 3 waits cores=1\n 4 waits cores=1\n 5 waits cores=1",
                &[3, 4], "2:2"),
            ("only those that compete are counted", "cores=8,gpu=1", "backfill",
                "1 runs cores=6\n 2 waits cores=4\n 3 waits gpu=1", &[3], ""),
            ("passed often enough, it is passed no more", "cores=8", "backfill max=1",
                "1 runs cores=5\n 2 waits cores=4\n 3 waits cores=1\n 4 waits cores=1", &[3], "2:1"),
            ("but only those that compete with it stop", "cores=8,gpu=1", "backfill max=1",
                "1 runs cores=5\n 2 waits cores=4 passed=1\n 3 waits cores=1\n 4 waits gpu=1", &[4], ""),
            ("without a limit it can be passed for ever", "cores=8", "backfill max=none",
                "1 runs cores=5\n 2 waits cores=4 passed=4000000\n 3 waits cores=1", &[3], "2:4000001"),
            ("an exclusive command is passed too", "slots=3", "backfill max=2",
                "1 runs slots=1\n 2 waits exclusive passed=1\n 3 waits slots=1\n 4 waits slots=1", &[3], "2:2"),
            ("and then nobody starts until it did", "slots=3", "backfill max=2",
                "1 runs slots=1\n 2 waits exclusive passed=2\n 3 waits slots=1", &[], ""),
            ("and it starts", "slots=3", "backfill max=2",
                "2 waits exclusive passed=2\n 3 waits slots=1", &[2], ""),

            // Priority.
            ("the higher priority starts first, and that is counted", "slots=1", "",
                "1 waits slots=1\n 2 waits slots=1 prio=5\n 3 waits slots=1 prio=-5", &[2], "1:1"),
            ("among equals the earlier one", "slots=1", "",
                "1 waits slots=1 prio=5\n 2 waits slots=1 prio=5", &[1], ""),
            ("a blocked one of a higher priority holds back an earlier one", "cores=8", "",
                "1 runs cores=6\n 2 waits cores=1\n 3 waits cores=4 prio=1", &[], ""),
            ("with backfill the earlier one passes it, which counts", "cores=8", "backfill",
                "1 runs cores=6\n 2 waits cores=1\n 3 waits cores=4 prio=1", &[2], "3:1"),
            ("passed often enough, a command goes before every priority", "slots=1", "max=3",
                "1 waits slots=1 passed=3\n 2 waits slots=1 prio=100", &[1], ""),
            ("among those the oldest is first", "slots=1", "max=3",
                "1 waits slots=1 passed=3\n 2 waits slots=1 passed=9 prio=1", &[1], ""),
            ("an exclusive one with a priority goes first", "slots=2", "",
                "1 waits slots=1\n 2 waits exclusive prio=1\n 3 waits slots=1", &[2], "1:1"),
            ("all in one: the protected exclusive one stops priority and backfill", "slots=4", "backfill max=2",
                "1 runs slots=1\n 2 waits exclusive passed=2\n 3 waits slots=1 prio=9\n 4 waits slots=1", &[], ""),
            ("max 0 means strictly in order of arrival", "slots=1", "backfill max=0",
                "1 waits slots=1\n 2 waits slots=1 prio=9", &[1], ""),

            // Fair order.
            ("fair: the project with the fewest running", "slots=4", "fair",
                "1 runs slots=1 in=a\n 2 runs slots=1 in=a\n 3 waits slots=1 in=a\n 4 waits slots=1 in=b",
                &[4, 3], ""),
            ("fair: grants of the same pass count", "slots=4", "fair",
                "1 waits slots=1 in=a\n 2 waits slots=1 in=a\n 3 waits slots=1 in=a\n \
                 4 waits slots=1 in=b\n 5 waits slots=1 in=b\n 6 waits slots=1 in=c",
                &[1, 4, 6, 2], "3:2 5:1"),
            ("fair: priority still comes first", "slots=2", "fair",
                "1 runs slots=1 in=a\n 2 waits slots=1 in=a prio=1\n 3 waits slots=1 in=b", &[2], ""),
            ("fair: a big project is not passed for ever", "slots=2", "fair max=2",
                "1 runs slots=1 in=a\n 2 waits slots=1 in=a passed=2\n 3 waits slots=1 in=b", &[2], ""),
            ("arrival does not look at projects", "slots=2", "",
                "1 runs slots=1 in=a\n 2 waits slots=1 in=a\n 3 waits slots=1 in=b", &[2], ""),

            // One inside the other.
            ("what runs inside another command takes nothing more", "slots=2", "",
                "1 runs slots=1\n 2 runs slots=1 inside=1:slots=1\n 3 waits slots=1", &[3], ""),
            ("once that has ended it keeps the whole place", "slots=2,gpu=1", "",
                "2 runs slots=1 inside=1:exclusive\n 3 waits gpu=1", &[], ""),
            ("but only once, however many there are", "slots=3", "",
                "2 runs slots=1 inside=1:slots=2\n 3 runs slots=1 inside=1:slots=2\n 4 waits slots=1\n \
                 5 waits slots=1", &[4], ""),
            ("an exclusive command waits for the last one", "slots=2", "",
                "3 runs slots=1 inside=1:slots=1\n 4 waits exclusive", &[], ""),

            // Settings that changed meanwhile.
            ("less than what is in use: nothing starts", "slots=2", "",
                "1 runs slots=1\n 2 runs slots=1\n 3 runs slots=1\n 4 waits slots=1", &[], ""),
            ("slots at 0 pause everything", "slots=all,gpu=1", "",
                "1 waits slots=1\n 2 waits gpu=1\n 3 waits exclusive", &[], ""),
            ("another resource at 0 pauses only those that ask for it", "slots=2,gpu=all", "",
                "1 waits gpu=1,slots=1\n 2 waits slots=1\n 3 waits gpu=all\n 4 waits slots=1", &[2, 4], ""),
            ("a running command keeps a resource that is gone", "slots=2", "",
                "1 runs gpu=1\n 2 waits slots=1\n 3 waits exclusive", &[2], ""),

            // Slots without cores take their share of the cores.
            ("two slots of two are all the cores", "cores=12,slots=2", "",
                "1 waits slots=1\n 2 waits slots=1\n 3 waits cores=1", &[1, 2], ""),
            ("one of two leaves the other half", "cores=12,slots=2", "",
                "1 runs slots=1\n 2 waits cores=4\n 3 waits cores=2\n 4 waits cores=1", &[2, 3], ""),
            ("the same the other way round", "cores=12,slots=2", "",
                "1 runs cores=7\n 2 waits slots=1\n 3 waits cores=1", &[], ""),
            ("exactly the rest is enough", "cores=12,slots=2", "",
                "1 runs cores=6\n 2 waits slots=1", &[2], ""),
            ("who names both means what it says", "cores=12,slots=2", "",
                "1 runs cores=11\n 2 waits cores=1,slots=1\n 3 waits slots=1", &[2], ""),
            ("a share need not be a whole number: 0.6 twenty times", "cores=12,slots=20", "",
                "1 runs slots=17\n 2 waits slots=1\n 3 waits slots=1\n 4 waits slots=1\n 5 waits slots=1",
                &[2, 3, 4], ""),
            ("1.6 five times", "cores=8,slots=5", "",
                "1 runs slots=1\n 2 runs slots=1\n 3 runs slots=1\n 4 runs slots=1\n 5 waits slots=1", &[5], ""),
            ("4.8 and 3 are less than 8, and 4.8 and 4 are more", "cores=8,slots=5", "backfill",
                "1 runs slots=3\n 2 waits cores=4\n 3 waits cores=3", &[3], "2:1"),
            ("a third three times is one", "cores=1,slots=3", "",
                "1 runs slots=1\n 2 runs slots=1\n 3 waits slots=1\n 4 waits cores=1", &[3], ""),
            ("numbers that are too big for the product", "cores=18446744073709551615,slots=18446744073709551615", "",
                "1 runs slots=18446744073709551614\n 2 waits cores=1\n 3 waits slots=1", &[2], ""),
            ("all slots have all cores", "cores=12,slots=2,gpu=1", "",
                "1 runs slots=all\n 2 waits gpu=1\n 3 waits cores=1", &[2], ""),
            ("and wait for all of them", "cores=12,slots=2", "",
                "1 runs cores=1\n 2 waits slots=all", &[], ""),
            ("all cores leave no share", "cores=12,slots=2", "",
                "1 runs cores=all\n 2 waits slots=1", &[], ""),
            ("exclusive takes no share besides", "cores=12,slots=2,port=1", "",
                "1 runs exclusive\n 2 waits port=1\n 3 waits slots=1", &[2], ""),
            ("a thing of its own name has none", "cores=12,slots=2,port=1", "",
                "1 runs slots=2\n 2 waits port=1", &[2], ""),
            ("cores at 0 pause only who names them", "cores=all,slots=2", "",
                "1 waits cores=1\n 2 waits slots=1\n 3 waits slots=1\n 4 waits cores=1,slots=1", &[2, 3], ""),
            ("fewer slots than run: the share is more than there is", "cores=12,slots=2", "",
                "1 runs slots=3\n 2 waits cores=1", &[], ""),
            ("of what nobody has set up there is one", "slots=4", "",
                "1 waits port=1,slots=1\n 2 waits port=1,slots=1\n 3 waits slots=1", &[1], ""),
        ];
        for (what, resources, settings, commands, starts, passed) in cases {
            let expected = (starts.to_vec(), passed.to_string());
            assert_eq!(outcome(resources, settings, commands), expected, "{what}");
        }
    }

    #[test]
    fn what_can_never_start_is_refused_with_the_reason() {
        let commands = records(
            "1 runs cores=12\n 2 waits cores=9\n 3 waits cores=8\n 4 waits tape=2\n 5 waits gpu=9",
        );
        let plan = plan(&commands, &policy("cores=8,gpu=all", ""));
        assert!(plan.grants.is_empty());
        let ids: Vec<_> = plan.refused.keys().copied().collect();
        assert_eq!(ids, [2, 4], "a resource at 0 refuses nobody");
        assert_eq!(
            plan.refused[&2],
            "it asks for cores=9, and there are only 8"
        );
        // Nobody has said how many there are.
        assert_eq!(plan.refused[&4], "it asks for tape=2, and there are only 1");
    }

    #[test]
    fn a_rule_takes_what_there_is() {
        let policy = policy("cores=8,gpu=all,memory=16,slots=2", "");
        for (asked, of_project, expected, note) in [
            ("cores=8,memory=4", true, "cores=8,memory=4", None),
            ("exclusive", true, "exclusive", None),
            (
                "cores=12",
                true,
                "cores=all",
                Some("cores=12, and takes all 8 there are"),
            ),
            (
                "cores=12",
                false,
                "cores=all",
                Some("cores=12, and takes all 8 there are"),
            ),
            (
                "cores=12,memory=32",
                true,
                "cores=all,memory=all",
                Some("cores=12, and takes all 8 there are; memory=32, and takes all 16 there are"),
            ),
            ("gpu=4", true, "gpu=4", None),
            ("port=1", false, "port=1", None),
        ] {
            let (need, found) = fit(&parse_need(asked).unwrap(), of_project, &policy);
            assert_eq!(
                (need.to_string().as_str(), found.as_deref()),
                (expected, note),
                "{asked}"
            );
        }
        for (asked, expected) in [("port=1", "port=1"), ("port=3", "port=all")] {
            let (need, note) = fit(&parse_need(asked).unwrap(), true, &policy);
            assert_eq!(need.to_string(), expected);
            let hint = "so that counts as 1; machine-lock set resources.port N changes that";
            assert!(note.unwrap().ends_with(hint));
        }
    }

    #[test]
    fn a_refused_command_holds_back_nobody() {
        let commands = records("1 waits cores=9\n 2 waits cores=8");
        assert_eq!(plan(&commands, &policy("cores=8", "")).grants, [2]);
    }

    /// Resources, settings, commands of which the last one asks, how many are ahead, why, by whom.
    type Wait<'a> = (&'a str, &'a str, &'a str, usize, &'a str, &'a [u64]);

    #[test]
    fn why_a_command_waits() {
        #[rustfmt::skip]
        let cases: &[Wait] = &[
            ("cores=8", "", "1 runs cores=6\n 2 waits cores=4",
                0, "needs cores=4, 2 of 8 free", &[1]),
            ("cores=8,gpu=1", "", "1 runs cores=6\n 2 runs gpu=1\n 3 waits gpu=1,cores=4",
                0, "needs cores=4, 2 of 8 free; needs gpu=1, 0 of 1 free", &[1, 2]),
            ("cores=4", "", "1 runs cores=6\n 2 waits cores=4",
                0, "needs cores=4, 0 of 4 free", &[1]),
            ("cores=8,gpu=1", "", "1 runs cores=6\n 2 runs gpu=1\n 3 waits exclusive",
                0, "needs the machine alone", &[1, 2]),
            ("cores=8,port=1", "", "1 runs cores=6\n 2 runs port=1\n 3 waits exclusive",
                0, "needs the machine alone", &[1]),
            ("cores=8,port=1", "", "1 runs cores=6\n 2 runs port=1\n 3 waits exclusive,port=1",
                0, "needs the machine alone; needs port=1, 0 of 1 free", &[1, 2]),
            ("cores=8", "", "1 runs exclusive\n 2 waits cores=1",
                0, "a command runs alone on the machine", &[1]),
            ("gpu=4", "", "1 runs gpu=all\n 2 waits gpu=1", 0, "all of gpu is taken", &[1]),
            ("gpu=4", "", "1 runs gpu=2\n 2 waits gpu=all", 0, "needs all of gpu, 2 in use", &[1]),
            ("cores=8,gpu=1", "", "1 runs cores=6\n 2 waits cores=4\n 3 waits gpu=1,cores=1\n 4 waits gpu=1",
                1, "others come first", &[3]),
            ("cores=8", "backfill max=1", "1 runs cores=6\n 2 waits cores=5\n 3 waits cores=4 passed=1\n 4 waits cores=1",
                2, "others come first", &[3]),
            ("slots=2", "", "2 runs slots=1 inside=1:exclusive\n 3 runs slots=1 inside=1:exclusive\n 4 waits slots=1",
                0, "a command runs alone on the machine", &[2, 3]),
            ("slots=all", "", "1 waits slots=1\n 2 waits exclusive",
                0, "the queue is paused: slots is set to 0", &[]),
            ("slots=2,gpu=all", "", "1 waits gpu=1", 0, "gpu is set to 0", &[]),
            ("slots=2", "", "1 waits slots=1", 0, "starts in a moment", &[]),
            ("cores=12,slots=2", "", "1 runs cores=8\n 2 runs slots=1,cores=1\n 3 waits slots=1",
                0, "needs cores=6 for slots=1, 3 of 12 free", &[1, 2]),
            ("cores=8,slots=5", "", "1 runs slots=1\n 2 runs cores=6\n 3 waits slots=2",
                0, "needs cores=3.2 for slots=2, 0.4 of 8 free", &[1, 2]),
            ("cores=8,slots=3", "", "1 runs slots=1\n 2 waits cores=6",
                0, "needs cores=6, 5.33 of 8 free", &[1]),
            ("cores=12,slots=2", "", "1 runs slots=2\n 2 runs cores=1\n 3 waits slots=1",
                0, "needs slots=1, 0 of 2 free", &[1]),
            ("cores=12,slots=2", "", "1 runs cores=1\n 2 waits slots=all",
                0, "needs all of cores for slots=all, 1 in use", &[1]),
            ("cores=12,slots=2", "backfill", "1 runs cores=1\n 2 waits cores=all\n 3 waits cores=12\n 4 waits slots=1,cores=12",
                2, "needs cores=12, 11 of 12 free", &[1]),
        ];
        for (resources, settings, commands, ahead, why, by) in cases {
            let (records, policy) = (records(commands), policy(resources, settings));
            let last = records.last().unwrap().id;
            let states = waiting(&records, &policy);
            let (_, state) = states.iter().find(|(record, _)| record.id == last).unwrap();
            let expected = Waiting {
                ahead: *ahead,
                blocked_on: why.to_string(),
                blocked_by: by
                    .iter()
                    .map(|id| Blocker {
                        id: *id,
                        since: None,
                    })
                    .collect(),
            };
            assert_eq!(state, &expected, "{commands}");
        }
    }

    /// Runs made-up days to their end. Whatever the settings: what runs never exceeds what there is,
    /// nobody is passed more often than allowed, and in the end everybody has run.
    #[test]
    fn every_command_gets_its_turn() {
        let mut seed: u64 = 1;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let needs = [
            "--exclusive",
            "--exclusive --use tape",
            "--all gpu",
            "--use cores=8",
            "--use cores=1",
            "--use cores=3,gpu=1",
            "--use tape",
            "--use slots=1",
            "--use slots=2",
            "--use slots=1,cores=2",
        ];
        for round in 0..200 {
            let settings = ["", "fair", "backfill", "fair backfill"][round % 4];
            let policy = policy("cores=8,gpu=2,slots=5,tape=1", &format!("{settings} max=3"));
            let mut commands: Vec<Record> = Vec::new();
            let mut arrived = 0;
            let mut ended = 0;
            while ended < 60 {
                // More come than there is room for, until all 60 are there.
                if arrived < 60 && random(3) > 0 {
                    arrived += 1;
                    let mut record = records(&format!("{arrived} waits exclusive")).remove(0);
                    let options =
                        Options::parse(needs[random(needs.len() as u64) as usize]).unwrap();
                    record.need = options.need.unwrap();
                    record.priority = random(3) as i64;
                    record.project = ["a", "b", "c"][random(3) as usize].into();
                    commands.push(record);
                } else {
                    let running = |record: &Record| record.state == State::Running;
                    let count = commands.iter().filter(|record| running(record)).count();
                    if count > 0 {
                        let chosen = random(count as u64) as usize;
                        let ids = commands.iter().filter(|record| running(record));
                        let id = ids.map(|record| record.id).nth(chosen).unwrap();
                        commands.retain(|record| record.id != id);
                        ended += 1;
                    }
                }
                let plan = plan(&commands, &policy);
                for record in &mut commands {
                    if plan.grants.contains(&record.id) {
                        record.state = State::Running;
                    }
                    if let Some(count) = plan.passed.get(&record.id) {
                        record.passed = *count;
                    }
                    assert!(record.passed <= 3, "passed too often");
                }
                let queue = Queue::new(&commands, &policy);
                let usage = &queue.usage;
                for name in policy.capacities.keys() {
                    let all = policy.quantity(name, policy.capacity(name));
                    assert!(usage.used(name) <= all.parts, "too much of {name}");
                }
                assert!(!usage.exclusive || usage.loading == 1);
                assert!(!usage.whole.contains("gpu") || usage.used("gpu") == 0);
                assert!(
                    queue.next().is_none(),
                    "a pass left something that may start"
                );
                assert!(
                    commands.is_empty() || !queue.running.is_empty(),
                    "nothing runs although commands wait"
                );
            }
        }
    }

    #[test]
    fn what_is_in_use_counts_the_shares() {
        for (resources, commands, expected) in [
            (
                "cores=12,slots=2",
                "1 runs slots=1\n 2 runs cores=1",
                "7 of 12, 1 of 2",
            ),
            ("cores=8,slots=5", "1 runs slots=1", "1.6 of 8, 1 of 5"),
            ("cores=8,slots=3", "1 runs slots=1", "2.67 of 8, 1 of 3"),
            (
                "cores=8,slots=3",
                "1 runs slots=1\n 2 runs slots=2",
                "8 of 8, 3 of 3",
            ),
            ("cores=8,slots=3", "1 runs slots=all", "8 of 8, 3 of 3"),
            ("cores=all,slots=3", "1 runs slots=1", "0 of 0, 1 of 3"),
        ] {
            let policy = policy(resources, "");
            let records = records(commands);
            let used = in_use(&records, &policy).into_values();
            let used: Vec<_> = used.map(|(used, all)| format!("{used} of {all}")).collect();
            assert_eq!(used.join(", "), expected, "{resources}: {commands}");
        }
    }

    #[test]
    fn a_place_has_its_share_too() {
        for (resources, outer, inner, enough) in [
            ("cores=12,slots=2", "slots=1", "cores=6", true),
            ("cores=12,slots=2", "slots=1", "cores=7", false),
            ("cores=12,slots=5", "slots=1", "cores=2", true),
            ("cores=12,slots=5", "slots=1", "cores=3", false),
            ("cores=12,slots=20", "slots=1", "cores=1", false),
            ("cores=12,slots=2", "slots=1", "cores=2,slots=1", true),
            ("cores=12,slots=2", "slots=1", "cores=2,gpu=1", false),
            ("cores=12,slots=2", "slots=1", "exclusive", false),
            ("cores=12,slots=2", "slots=all", "cores=all", true),
            ("cores=12,slots=2", "cores=2,slots=1", "cores=3", false),
            ("cores=12,slots=2", "cores=2,slots=1", "slots=1", true),
            ("cores=12,slots=2", "cores=6", "slots=1", false),
            ("cores=all,slots=2", "slots=1", "cores=1", false),
            ("cores=8,slots=2", "cores=8", "cores=all", true),
            ("cores=8,slots=2", "cores=7", "cores=all", false),
        ] {
            let (has, wants) = (parse_need(outer).unwrap(), parse_need(inner).unwrap());
            let has = policy(resources, "").holds(&has);
            assert_eq!(
                has.covers(&wants),
                enough,
                "{inner} in {outer} of {resources}"
            );
        }
    }
}
