//! What the pool knows about one command, as it is kept in `requests/ID.json`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::options::Need;
use crate::owner::Owner;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Waiting,
    /// It has its place, and that counts, also before the command itself has started.
    Running,
    /// It can never start any more, for `reason`.
    Refused,
}

/// The command in whose place another one runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outer {
    pub id: u64,
    /// What it has. When it ends first, whoever still runs inside keeps this until they have ended.
    pub need: Need,
}

/// Where it is said what a command needs, or can be said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    /// The folder of the rule, or that of the command if it has none, by its name in the main worktree of
    /// the repository. The file of the pool's settings if they have the rule.
    pub scope: String,
    /// The words of the rule and its file. Nothing if only the command line can say it.
    pub rule: Option<(String, String)>,
    /// Whether the command has no more words than the rule. With more it may do only a part of the work,
    /// as `npm test -- one.test.ts` does.
    #[serde(default)]
    pub is_whole: bool,
    /// Whether the call itself says what the command needs, and no rule.
    #[serde(default)]
    pub by_call: bool,
}

/// When commands inside of another one waited in the queue, without overlaps: two that wait at once do
/// not count twice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PartsWaited(Vec<(u64, u64)>);

impl PartsWaited {
    pub fn add(&mut self, from: u64, until: u64) {
        let mut wait = (from, until);
        self.0.retain(|other| {
            let is_apart = other.1 < wait.0 || wait.1 < other.0;
            if !is_apart {
                wait = (wait.0.min(other.0), wait.1.max(other.1));
            }
            is_apart
        });
        self.0.push(wait);
    }

    pub fn milliseconds(&self) -> u64 {
        self.0.iter().map(|(from, until)| until - from).sum()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    pub state: State,
    pub need: Need,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lock_paths: Vec<String>,
    pub priority: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_run_ms: Option<u64>,
    /// How often a command that came later, or ranks lower, got a place before this one.
    pub passed: u32,
    pub project: String,
    pub folder: String,
    pub words: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_reason: Option<String>,
    /// Whether `run` started it, so that its output and its end are kept.
    #[serde(default)]
    pub job: bool,
    /// The program that asked for it, such as an agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Owner>,
    /// The machine-lock that speaks for the command.
    pub pid: u32,
    /// Why it runs without a place of its own. Then it counts for nothing in the pool, but see
    /// `Outer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub without_place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<Outer>,
    /// The commands that it was started inside of, from the outermost, whether they have a place or
    /// not. A job ends with the first of them that ends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub around: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts_waited: Option<PartsWaited>,
    /// Times are in milliseconds since 1970 and only for people: nothing is decided by them.
    pub queued_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What a newer version wrote, kept when this one writes the record again.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_that_wait_at_once_count_once() {
        let mut waited = PartsWaited::default();
        let mut after = |from, until| {
            waited.add(from, until);
            waited.milliseconds()
        };
        assert_eq!(after(2_000, 3_000), 1_000);
        assert_eq!(after(6_000, 7_000), 2_000);
        // One that came first can start last.
        assert_eq!(after(1_000, 4_000), 4_000);
        assert_eq!(after(3_500, 6_500), 6_000);
        assert_eq!(after(1_500, 2_000), 6_000);
    }
}
