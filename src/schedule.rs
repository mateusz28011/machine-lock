//! Who may start now. This is plain computing over records and settings: no files, clocks or
//! processes, so every rule can be tested as a table.
//!
//! The waiting commands are ranked and looked at from the first on. One starts if there is room for
//! it and if it does not get in front of an earlier one that it may not pass.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::options::{Amount, Need, SLOTS, is_load};
use crate::record::{Record, State};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Arrival,
    /// First the project with the fewest commands running.
    Fair,
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub capacities: BTreeMap<String, u64>,
    pub order: Order,
    /// Whether a command that fits may pass an earlier one that does not fit yet.
    pub backfill: bool,
    /// How often a command is passed at most, whatever the reason.
    pub max_passed: Option<u32>,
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
pub fn in_use<'a>(records: &[Record], policy: &'a Policy) -> BTreeMap<&'a str, (u64, u64)> {
    let queue = Queue::new(records, policy);
    let used = |(name, capacity): (&'a String, &u64)| {
        let all =
            (queue.usage.exclusive && is_load(name)) || queue.usage.whole.contains(name.as_str());
        let used = if all {
            *capacity
        } else {
            queue.usage.used(name)
        };
        (name.as_str(), (used, *capacity))
    };
    policy.capacities.iter().map(used).collect()
}

/// Why a command with this need could never start, however long it waits.
pub fn impossible(need: &Need, policy: &Policy) -> Option<String> {
    need.parts().find_map(|(name, amount)| {
        let Some(&capacity) = policy.capacities.get(name) else {
            let known: Vec<_> = policy.capacities.keys().map(String::as_str).collect();
            return Some(format!(
                "there is no resource named {name}, only {}; \
                 `machine-lock set resources.{name} N` adds it",
                known.join(", ")
            ));
        };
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

fn compete(a: &Need, b: &Need) -> bool {
    let is_wanted = |name: &String| b.parts().any(|(other, _)| other == name);
    (a.is_exclusive() && b.is_load())
        || (b.is_exclusive() && a.is_load())
        || a.parts().any(|(name, _)| is_wanted(name))
}

/// What the running commands have.
#[derive(Default)]
struct Usage<'a> {
    /// Those that load the machine.
    loading: usize,
    exclusive: bool,
    units: BTreeMap<&'a str, u64>,
    whole: BTreeSet<&'a str>,
}

impl<'a> Usage<'a> {
    fn add(&mut self, need: &'a Need) {
        self.loading += usize::from(need.is_load());
        self.exclusive |= need.is_exclusive();
        for (name, amount) in need.parts() {
            match amount {
                Amount::All => {
                    self.whole.insert(name);
                }
                Amount::Units(units) => {
                    let used = self.units.entry(name).or_default();
                    *used = used.saturating_add(*units);
                }
            }
        }
    }

    fn used(&self, name: &str) -> u64 {
        self.units.get(name).copied().unwrap_or(0)
    }

    fn has_room_for(&self, need: &Need, policy: &Policy) -> bool {
        let has_space = match need.is_exclusive() {
            true => self.loading == 0,
            false => !(self.exclusive && need.is_load()),
        };
        let shortage = |(name, amount)| self.shortage(name, amount, policy);
        has_space && need.parts().all(|part| shortage(part).is_none())
    }

    /// Why this part of a request has to wait.
    fn shortage(&self, name: &String, amount: &Amount, policy: &Policy) -> Option<String> {
        let capacity = policy.capacities.get(name).copied().unwrap_or(0);
        let used = self.used(name);
        if self.whole.contains(name.as_str()) {
            return Some(format!("all of {name} is taken"));
        }
        match amount {
            Amount::All if used > 0 => Some(format!("needs all of {name}, {used} in use")),
            Amount::Units(units) if used.saturating_add(*units) > capacity => {
                let free = capacity.saturating_sub(used);
                Some(format!("needs {name}={units}, {free} of {capacity} free"))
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
}

impl<'a> Barrier<'a> {
    fn add(&mut self, need: &'a Need) {
        self.load |= need.is_load();
        self.exclusive |= need.is_exclusive();
        self.names
            .extend(need.parts().map(|(name, _)| name.as_str()));
    }

    /// The same question as `compete`, asked of all of them at once.
    fn stops(&self, need: &Need) -> bool {
        let mut names = need.parts().map(|(name, _)| name.as_str());
        (need.is_exclusive() && self.load)
            || (self.exclusive && need.is_load())
            || names.any(|name| self.names.contains(name))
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
        self.usage.add(need);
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
        self.waiting = waiting;
    }

    /// The place in the queue of the next command that may start.
    fn next(&self) -> Option<usize> {
        let mut barrier = Barrier::default();
        for (place, waiter) in self.waiting.iter().enumerate() {
            let need = &waiter.record.need;
            // It waits for a decision of the owner, so it holds nobody else back meanwhile.
            if paused(need, self.policy).is_some() {
                continue;
            }
            if !barrier.stops(need) && self.usage.has_room_for(need, self.policy) {
                return Some(place);
            }
            if self.stops_later_ones(waiter) {
                barrier.add(need);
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
                && compete(&waiter.record.need, &granted.need)
                && paused(&waiter.record.need, self.policy).is_none()
            {
                waiter.passed = waiter.passed.saturating_add(1);
            }
        }
        self.run(granted, &granted.need);
        self.sort();
        granted
    }

    fn explain(&self, place: usize) -> Waiting {
        let need = &self.waiting[place].record.need;
        let earlier: Vec<_> = self.waiting[..place]
            .iter()
            .filter(|other| {
                compete(need, &other.record.need)
                    && paused(&other.record.need, self.policy).is_none()
            })
            .collect();
        let (blocked_on, blocked_by) = self.reason(need, &earlier);
        Waiting {
            ahead: earlier.len(),
            blocked_on,
            blocked_by,
        }
    }

    fn reason(&self, need: &Need, earlier: &[&Waiter]) -> (String, Vec<Blocker>) {
        if let Some(name) = paused(need, self.policy) {
            let text = match name {
                SLOTS => "the queue is paused: slots is set to 0".to_owned(),
                _ => format!("{name} is set to 0"),
            };
            return (text, Vec::new());
        }
        let running_with = |wanted: &Need| -> Vec<Blocker> {
            let running = self.running.iter();
            let in_the_way = running.filter(|(_, need)| compete(wanted, need));
            let blockers = in_the_way.map(|(record, _)| Blocker {
                id: record.id,
                since: record.granted_at,
            });
            blockers.collect()
        };
        if self.usage.exclusive && need.is_load() {
            let text = "a command runs alone on the machine";
            return (text.to_owned(), running_with(&Need::Exclusive));
        }
        let mut texts = Vec::new();
        let mut by = BTreeSet::new();
        if need.is_exclusive() && self.usage.loading > 0 {
            texts.push("needs the machine alone".to_owned());
            by.extend(running_with(&Need::Exclusive));
        }
        for (name, amount) in need.parts() {
            if let Some(text) = self.usage.shortage(name, amount, self.policy) {
                texts.push(text);
                by.extend(running_with(&Need::Use([(name.clone(), *amount)].into())));
            }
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
            capacities: BTreeMap::new(),
            order: Order::Arrival,
            backfill: false,
            max_passed: Some(20),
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
                priority: 0,
                passed: 0,
                project: "one".into(),
                folder: "one".into(),
                words: Vec::new(),
                label: None,
                job: false,
                owner: None,
                pid: 1,
                without_place: None,
                inside: None,
                around: Vec::new(),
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
        ];
        for (what, resources, settings, commands, starts, passed) in cases {
            let expected = (starts.to_vec(), passed.to_string());
            assert_eq!(outcome(resources, settings, commands), expected, "{what}");
        }
    }

    #[test]
    fn what_can_never_start_is_refused_with_the_reason() {
        let commands = records(
            "1 runs cores=12\n 2 waits cores=9\n 3 waits cores=8\n 4 waits tape=1\n 5 waits gpu=9",
        );
        let plan = plan(&commands, &policy("cores=8,gpu=all", ""));
        assert!(plan.grants.is_empty());
        let ids: Vec<_> = plan.refused.keys().copied().collect();
        assert_eq!(ids, [2, 4], "a resource at 0 refuses nobody");
        assert_eq!(
            plan.refused[&2],
            "it asks for cores=9, and there are only 8"
        );
        let expected = "there is no resource named tape, only cores, gpu; \
                        `machine-lock set resources.tape N` adds it";
        assert_eq!(plan.refused[&4], expected);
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
        ];
        for round in 0..200 {
            let settings = ["", "fair", "backfill", "fair backfill"][round % 4];
            let policy = policy("cores=8,gpu=2,tape=1", &format!("{settings} max=3"));
            let mut commands: Vec<Record> = Vec::new();
            let mut arrived = 0;
            let mut ended = 0;
            while ended < 60 {
                // More come than there is room for, until all 60 are there.
                if arrived < 60 && random(3) > 0 {
                    arrived += 1;
                    let mut record = records(&format!("{arrived} waits exclusive")).remove(0);
                    let options = Options::parse(needs[random(7) as usize]).unwrap();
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
                assert!(
                    usage.used("cores") <= 8 && usage.used("gpu") <= 2 && usage.used("tape") <= 1
                );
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
}
