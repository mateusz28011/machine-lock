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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    pub state: State,
    pub need: Need,
    pub priority: i64,
    /// How often a command that came later, or ranks lower, got a place before this one.
    pub passed: u32,
    pub project: String,
    pub folder: String,
    pub words: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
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
