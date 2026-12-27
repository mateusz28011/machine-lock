//! Whether a command asks for far more or far less than it uses, and what it should ask for.
//!
//! A doubtful line does harm: agents do what they read. So nothing is said unless several jobs in a
//! row show the same, or one that somebody let run alone by hand. What is said goes by the most that a
//! command ever used, or by the least if it uses too much. After such a change the same jobs never lead
//! to the opposite.

use std::collections::BTreeMap;

use crate::options::{Amount, Need, SLOTS};

const CORES: &str = "cores";
const MEMORY: &str = "memory";
/// So many jobs in a row have to show the same.
const ENOUGH: usize = 3;
/// Who asks for this many times what it uses, asks for far too much.
const FAR_LESS: f64 = 2.0;
/// Who uses this many times what it was told to, uses far too much.
const FAR_MORE: f64 = 1.5;
/// With fewer cores than this a command only waits, maybe for work that others do for it.
const HARDLY_ANY: f64 = 0.5;
/// With this many runnable processes per core, a job may have needed more than it got.
const BUSY: f64 = 1.5;
/// If the load rises by this much beyond what the job used, other processes may be doing its work.
const UNEXPLAINED: f64 = 1.0;

/// A job that passed.
#[derive(Clone, Debug)]
pub struct Run {
    pub asked: Need,
    /// Whether the call asks for that, and not a rule, which somebody thought about.
    pub by_call: bool,
    /// How many build jobs it was told to start.
    pub told: u64,
    pub cores: f64,
    /// In GB.
    pub memory: Option<f64>,
    /// Whether what the command took is all that it could need. Not if the machine had too much to do, if
    /// something else seems to have worked for it, or if it may have done only a part of its work.
    pub shows_all: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Advice {
    /// What the command should ask for instead.
    pub need: Need,
    /// `at most 1.9 cores`
    pub used: String,
    /// How many jobs before this one were the same.
    pub earlier: usize,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    AsksForMore,
    AsksForLess,
    /// It asks for less, and started more than it was told to.
    StartsTooMuch,
    /// It had the machine alone, which may be right.
    Alone,
    /// It may only wait, or something else works for it.
    HardlyWorks,
}

/// Whether the machine was quiet enough and the job accounts for the change in load.
pub fn explains_load(used: f64, cores: u64, load: f64, before: Option<f64>) -> bool {
    let rise = before.map_or(0.0, |before| load - before);
    load <= BUSY * cores as f64 && rise <= used + UNEXPLAINED
}

/// A single answer only recommends giving up exclusive access if other jobs waited for it.
pub fn for_job(
    runs: &[Run],
    capacities: &BTreeMap<String, u64>,
    is_whole: bool,
    waited: usize,
) -> Option<Advice> {
    let advice = advise(runs, capacities)?;
    match advice.kind {
        Kind::Alone if waited == 0 => None,
        // The user would see this caveat on every run.
        Kind::HardlyWorks => None,
        // Earlier jobs may show that the full command needs less. This job did only part of it.
        Kind::AsksForMore | Kind::Alone if !is_whole => None,
        _ => Some(advice),
    }
}

/// The report can mention repeated exclusive use without waiting peers. It needs measurements
/// under the latest request, even if the latest run itself was too short to measure.
pub fn for_usage(
    runs: &[Run],
    capacities: &BTreeMap<String, u64>,
    asked: &Need,
    by_call: bool,
    waited: usize,
) -> Option<Advice> {
    let latest = runs.first()?;
    if latest.asked != *asked || latest.by_call != by_call {
        return None;
    }
    let advice = advise(runs, capacities)?;
    (advice.kind != Kind::Alone || waited > 0 || advice.earlier + 1 >= ENOUGH).then_some(advice)
}

/// Whole units with room for what was used. A little more than a whole number is that number.
fn room_for(used: f64) -> u64 {
    (used - 0.05).ceil().max(1.0) as u64
}

/// `need` with this much of a resource. Slots only stand for cores that nobody has counted.
fn with(need: &Need, resource: &str, units: u64) -> Need {
    let mut amounts: BTreeMap<_, _> = need.parts().map(|(name, n)| (name.clone(), *n)).collect();
    if resource == CORES
        && amounts
            .insert(CORES.to_owned(), Amount::Units(units))
            .is_none()
    {
        amounts.remove(SLOTS);
    }
    amounts.insert(resource.to_owned(), Amount::Units(units));
    Need::Use(amounts)
}

fn least(numbers: impl Iterator<Item = f64>) -> f64 {
    numbers.fold(f64::INFINITY, f64::min)
}

fn most(numbers: impl Iterator<Item = f64>) -> f64 {
    numbers.fold(0.0, f64::max)
}

/// `runs` are all that are known of one command, the last one first. `capacities` say how much there is
/// of each resource.
fn advise(runs: &[Run], capacities: &BTreeMap<String, u64>) -> Option<Advice> {
    let asked = &runs.first()?.asked;
    if asked.is_nothing() {
        return None;
    }
    let same: Vec<_> = runs.iter().filter(|run| run.asked == *asked).collect();
    // It stops the work of everybody, often for a command that nobody calls in the same way again.
    let enough = match asked.is_exclusive() && runs[0].by_call {
        true => 1,
        false => ENOUGH,
    };
    let shows_all = same.iter().filter(|run| run.shows_all).count() >= enough;
    if same.len() < enough {
        return None;
    }
    let capacity = |name: &str| capacities.get(name).copied().unwrap_or(0) as f64;
    // While the queue is paused nobody knows what a slot stands for.
    if capacity(SLOTS) == 0.0 || capacity(CORES) == 0.0 {
        return None;
    }
    let amount = |name: &str| {
        let found = asked.parts().find(|(own, _)| *own == name);
        found.map(|(_, amount)| match amount {
            Amount::Units(units) => *units as f64,
            Amount::All => capacity(name),
        })
    };
    let all_cores = capacity(CORES);
    // The cores that nobody else can have meanwhile.
    let of_slots = crate::schedule::share_of_cores(asked, capacities).map(|share| share.as_f64());
    let kept = match asked.is_exclusive() {
        true => all_cores,
        false => amount(CORES).or(of_slots).unwrap_or(0.0),
    };
    let used = most(runs.iter().map(|run| run.cores));
    let mut advice = Advice {
        need: asked.clone(),
        used: format!("at most {used:.1} cores"),
        earlier: same.len() - 1,
        kind: Kind::AsksForMore,
    };
    let is_far_less = |units: u64, asked: f64| shows_all && units as f64 * FAR_LESS <= asked;
    let is_less = is_far_less(room_for(used), kept);
    if asked.is_exclusive() {
        advice.need = with(asked, CORES, room_for(used));
        advice.kind = Kind::Alone;
        let memory = most(runs.iter().filter_map(|run| run.memory));
        // Then two of these would not fit side by side.
        if capacity(MEMORY) > 0.0 && memory > capacity(MEMORY) / 2.0 {
            let units = (memory.ceil() as u64).min(capacity(MEMORY) as u64);
            advice.need = with(&advice.need, MEMORY, units);
            advice.used += &format!(" and at most {memory:.1} GB of memory");
        }
        return (is_less && used >= HARDLY_ANY).then_some(advice);
    }
    if used < HARDLY_ANY && shows_all && kept >= 1.0 {
        // It can still hold memory or a GPU.
        let own = asked
            .parts()
            .filter(|(name, _)| *name != CORES && *name != SLOTS);
        advice.need = Need::Use(own.map(|(name, n)| (name.clone(), *n)).collect());
        advice.kind = Kind::HardlyWorks;
        return Some(advice);
    }

    let last = &same[..ENOUGH];
    let mut facts = Vec::new();
    // A build that starts as many jobs as it was told to does what it should, however many that are.
    let is_too_wide = |run: &&Run| {
        let told = if kept > 0.0 { run.told as f64 } else { 1.0 };
        run.cores >= (told * FAR_MORE).max(told + 1.0)
    };
    let used_by_all = least(last.iter().map(|run| run.cores));
    let wide = room_for(used_by_all).min(all_cores as u64);
    if is_less {
        facts.push(advice.used.clone());
        advice.need = with(&advice.need, CORES, room_for(used));
    } else if last.iter().all(is_too_wide) && wide as f64 > kept {
        facts.push(format!("at least {used_by_all:.1} cores"));
        advice.need = with(&advice.need, CORES, wide);
        advice.kind = match kept > 0.0 {
            true => Kind::StartsTooMuch,
            false => Kind::AsksForLess,
        };
    }

    let of_memory = |runs: &mut dyn Iterator<Item = &Run>| -> Option<Vec<f64>> {
        runs.map(|run| run.memory).collect()
    };
    let all_memory = capacity(MEMORY);
    if let Some(memory) = of_memory(&mut runs.iter())
        && let Some(last) = of_memory(&mut last.iter().copied())
        && all_memory > 0.0
    {
        let used = most(memory.into_iter());
        let used_by_all = least(last.into_iter());
        let wide = room_for(used_by_all).min(all_memory as u64);
        let is_too_much = match amount(MEMORY) {
            Some(asked) => used_by_all >= (asked * FAR_MORE).max(asked + 1.0),
            // Two of these would not fit side by side.
            None => used_by_all > all_memory / 2.0,
        };
        if amount(MEMORY).is_some_and(|asked| is_far_less(room_for(used), asked)) {
            facts.push(format!("at most {used:.1} GB of memory"));
            advice.need = with(&advice.need, MEMORY, room_for(used));
        } else if is_too_much && wide as f64 > amount(MEMORY).unwrap_or(0.0) {
            if facts.is_empty() {
                advice.kind = Kind::AsksForLess;
            }
            facts.push(format!("at least {used_by_all:.1} GB of memory"));
            advice.need = with(&advice.need, MEMORY, wide);
        }
    }
    advice.used = facts.join(" and ");
    (!facts.is_empty()).then_some(advice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::parse_need;

    fn capacities() -> BTreeMap<String, u64> {
        let all = [(SLOTS, 2), (CORES, 12), (MEMORY, 48), ("gpu", 1)];
        all.map(|(name, units)| (name.to_owned(), units)).into()
    }

    /// As the settings have it with two slots on twelve cores.
    fn told(asked: &Need) -> u64 {
        let units = asked.parts().find(|(name, _)| *name == CORES);
        match units {
            Some((_, Amount::Units(units))) => *units,
            _ => 12,
        }
    }

    fn run(asked: &str, cores: f64, memory: f64) -> Run {
        let asked = parse_need(asked).unwrap();
        Run {
            told: told(&asked),
            asked,
            by_call: false,
            cores,
            memory: Some(memory),
            shows_all: true,
        }
    }

    /// The new need, what was used and why, for jobs that all asked for the same.
    fn advice(asked: &str, cores: &[f64], memory: f64) -> Option<(String, String, Kind)> {
        let runs: Vec<_> = cores.iter().map(|n| run(asked, *n, memory)).collect();
        let advice = advise(&runs, &capacities())?;
        Some((advice.need.to_string(), advice.used, advice.kind))
    }

    #[test]
    fn who_asks_for_far_too_much_or_too_little_is_told() {
        use Kind::*;
        #[rustfmt::skip]
        let cases = [
            ("cores=6", [1.9, 1.2, 0.8], 1.0, "cores=2", "at most 1.9 cores", AsksForMore),
            ("cores=6", [1.0, 1.04, 1.0], 1.0, "cores=1", "at most 1.0 cores", AsksForMore),
            ("cores=6", [2.1, 2.5, 3.0], 1.0, "cores=3", "at most 3.0 cores", AsksForMore),
            ("cores=all", [2.1, 2.5, 3.0], 1.0, "cores=3", "at most 3.0 cores", AsksForMore),
            // A slot is half of the machine here.
            ("slots=1", [1.0, 1.0, 1.0], 1.0, "cores=1", "at most 1.0 cores", AsksForMore),
            ("slots=1,simulator=1", [2.0; 3], 1.0, "cores=2,simulator=1", "at most 2.0 cores", AsksForMore),
            ("cores=6,slots=1", [2.0; 3], 1.0, "cores=2,slots=1", "at most 2.0 cores", AsksForMore),
            ("cores=1", [8.0, 7.6, 9.1], 1.0, "cores=8", "at least 7.6 cores", StartsTooMuch),
            ("simulator=1", [4.0, 3.9, 5.0], 1.0, "cores=4,simulator=1", "at least 3.9 cores", AsksForLess),
            ("exclusive", [1.1, 1.0, 1.0], 1.0, "cores=2", "at most 1.1 cores", Alone),
            ("exclusive,port=1", [1.1, 1.0, 1.0], 1.0, "cores=2,port=1", "at most 1.1 cores", Alone),
            ("exclusive", [1.0; 3], 24.04, "cores=1,memory=25",
             "at most 1.0 cores and at most 24.0 GB of memory", Alone),
            ("cores=2", [0.1, 0.0, 0.1], 0.1, "none", "at most 0.1 cores", HardlyWorks),
            ("slots=1,port=1", [0.1, 0.0, 0.1], 0.1, "port=1", "at most 0.1 cores", HardlyWorks),
            // It may hold them all the same.
            ("cores=2,memory=16,gpu=1", [0.1; 3], 15.0, "gpu=1,memory=16", "at most 0.1 cores", HardlyWorks),
            ("cores=4,memory=16", [3.9; 3], 2.5, "cores=4,memory=3", "at most 2.5 GB of memory", AsksForMore),
            ("cores=4,memory=4", [3.9; 3], 9.5, "cores=4,memory=10", "at least 9.5 GB of memory", AsksForLess),
            ("cores=4", [3.9; 3], 30.0, "cores=4,memory=30", "at least 30.0 GB of memory", AsksForLess),
            ("cores=8,memory=8", [1.0; 3], 1.0, "cores=1,memory=1",
             "at most 1.0 cores and at most 1.0 GB of memory", AsksForMore),
        ];
        for (asked, cores, memory, need, used, kind) in cases {
            let expected = Some((need.to_owned(), used.to_owned(), kind));
            assert_eq!(advice(asked, &cores, memory), expected, "{asked} {cores:?}");
        }
    }

    #[test]
    fn nothing_is_said_where_all_is_well_or_nobody_can_tell() {
        #[rustfmt::skip]
        let cases = [
            ("two jobs can be chance", "cores=6", vec![1.0, 1.0]),
            ("it needs them sometimes", "cores=6", vec![1.0, 1.0, 1.0, 1.0, 1.0, 5.5]),
            ("not far apart", "cores=6", vec![3.5; 5]),
            ("a build uses what it asked for", "cores=6", vec![6.4; 5]),
            ("a build that was told to start twelve jobs", "slots=1", vec![11.8; 5]),
            ("a little more than it asked for", "cores=2", vec![2.9; 5]),
            ("one core and a bit", "cores=1", vec![1.7; 5]),
            ("too wide only now and then", "cores=2", vec![8.0, 8.0, 2.0, 8.0]),
            ("a benchmark that uses the machine", "exclusive", vec![11.0; 5]),
            ("a benchmark that waits", "exclusive", vec![0.1; 5]),
            ("a script whose parts queue", "none", vec![9.0; 5]),
            ("who only holds a thing", "simulator=1", vec![0.3; 5]),
        ];
        for (why, asked, cores) in cases {
            assert_eq!(advice(asked, &cores, 1.0), None, "{why}");
        }
    }

    #[test]
    fn one_job_that_ran_alone_by_hand_is_enough() {
        let by_hand = |cores| Run {
            by_call: true,
            ..run("exclusive", cores, 1.0)
        };
        let advice = advise(&[by_hand(4.6)], &capacities()).expect("advice");
        assert_eq!(
            (advice.need.to_string(), advice.earlier),
            ("cores=5".into(), 0)
        );
        for cores in [0.1, 6.5, 11.0] {
            assert_eq!(advise(&[by_hand(cores)], &capacities()), None, "{cores}");
        }
        assert_eq!(advise(&[by_hand(1.0), by_hand(9.0)], &capacities()), None);
        let mut others = [by_hand(1.0), by_hand(1.0)];
        others[0].shows_all = false;
        assert!(advise(&others, &capacities()).is_some());
        assert_eq!(advise(&others[..1], &capacities()), None);
        assert_eq!(advise(&[run("exclusive", 1.0, 1.0)], &capacities()), None);
    }

    #[test]
    fn what_may_not_be_all_is_no_reason_to_ask_for_less() {
        let part = |asked, cores| Run {
            shows_all: false,
            ..run(asked, cores, 1.0)
        };
        let mut runs = vec![part("cores=6", 1.0); 5];
        assert_eq!(advise(&runs, &capacities()), None);
        runs.extend(vec![run("cores=6", 1.0, 1.0); 3]);
        assert!(advise(&runs, &capacities()).is_some());
        // Whoever takes too much even then does so all the more.
        assert!(advise(&vec![part("cores=1", 6.0); 3], &capacities()).is_some());
    }

    #[test]
    fn a_part_of_the_work_does_not_lower_the_memory() {
        let mut runs = vec![run("cores=2,memory=8", 2.0, 1.0); 3];
        assert!(advise(&runs, &capacities()).is_some());
        runs[0].shows_all = false;
        assert_eq!(advise(&runs, &capacities()), None);
    }

    #[test]
    fn while_the_queue_is_paused_nothing_is_said() {
        let runs = vec![run("slots=1", 1.0, 1.0); 3];
        let mut paused = capacities();
        paused.insert(SLOTS.to_owned(), 0);
        assert_eq!(advise(&runs, &paused), None);
    }

    #[test]
    fn a_change_counts_only_after_some_jobs() {
        let mut runs = vec![run("cores=2", 8.0, 1.0); 2];
        runs.extend(vec![run("cores=8", 8.0, 1.0); 5]);
        assert_eq!(advise(&runs, &capacities()), None);
    }

    /// An agent does what it is told, time and again, with commands of every kind.
    #[test]
    fn who_follows_the_advice_never_gets_the_opposite() {
        type Command = (&'static str, fn(f64, usize) -> f64);
        let commands: [Command; 7] = [
            ("one core", |_, _| 1.02),
            ("as many as it is told", |told, _| told),
            ("as many as there are", |_, _| 11.7),
            ("up to four of those it is told", |told, _| told.min(4.0)),
            ("a third of those it is told", |told, _| told / 3.0),
            (
                "now one and now nine",
                |_, n| if n % 4 == 0 { 9.0 } else { 1.0 },
            ),
            ("between two and four", |_, n| {
                2.0 + (n * 7 % 5) as f64 / 2.0
            }),
        ];
        for (name, cores) in commands {
            for start in [
                "slots=1",
                "exclusive",
                "cores=1",
                "cores=4",
                "cores=12",
                "simulator=1",
            ] {
                let mut asked = parse_need(start).unwrap();
                let (mut runs, mut kinds) = (Vec::new(), Vec::new());
                for n in 0..60 {
                    let told = told(&asked);
                    let next = Run {
                        asked: asked.clone(),
                        by_call: true,
                        told,
                        cores: cores(told as f64, n),
                        memory: None,
                        shows_all: true,
                    };
                    runs.insert(0, next);
                    if let Some(advice) = advise(&runs, &capacities()) {
                        asked = advice.need;
                        kinds.push(matches!(
                            advice.kind,
                            Kind::AsksForLess | Kind::StartsTooMuch
                        ));
                    }
                }
                assert!(kinds.len() <= 2, "{name} from {start}: {kinds:?}");
                assert!(
                    kinds.windows(2).all(|two| two[0] == two[1]),
                    "{name} from {start}"
                );
            }
        }
    }
}
