//! What a project says about its commands, in `.machine-lock.toml`.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};

use toml_edit::DocumentMut;

use crate::files;
use crate::options::Options;
use crate::shell;

pub const FILE: &str = ".machine-lock.toml";

/// The commands that start with these words are run with these options.
#[derive(Clone, Debug)]
pub struct Rule {
    /// The words as they are written in the file.
    pub key: String,
    pub text: String,
    pub options: Options,
}

impl Rule {
    pub fn parse(key: &str, text: &str) -> Result<Self, String> {
        if key.trim().is_empty() {
            return Err("names no command".to_owned());
        }
        let options = Options::parse(text).map_err(|error| format!("is wrong: {error}"))?;
        Ok(Rule {
            key: key.to_owned(),
            text: text.to_owned(),
            options,
        })
    }

    /// How many words of the command the rule names that say something, how many as they were typed one
    /// after the other, and whether the first one is as it was typed. Nothing if it is about others. See
    /// `best`.
    fn matches(
        &self,
        command: &Candidate,
        folder: &Path,
        is_of_folder: bool,
    ) -> Option<(usize, usize, bool)> {
        let key: Vec<_> = self.key.split_whitespace().collect();
        let first = *key.first()?;
        let is_typed = first == command.words[0];
        let is_same_file = || command.file.is_some() && command.file == shell::path(folder, first);
        let is_other_file = || is_of_folder && command.file.is_some() && !is_same_file();
        if !(is_typed && !is_other_file() || is_same_file()) {
            return None;
        }
        let begin_with = |words: &[&String], key: &[&str]| {
            key.len() <= words.len() && key.iter().zip(words).skip(1).all(|(a, b)| a == b)
        };
        let all: Vec<_> = command.words.iter().collect();
        if begin_with(&all, &key) {
            let idle = command.idle[..key.len()].iter();
            let count = idle.filter(|is_idle| !**is_idle).count();
            return Some((count, key.len(), is_typed));
        }
        let telling = command.words.iter().zip(&command.idle);
        let telling = telling.filter(|(_, is_idle)| !**is_idle);
        let telling: Vec<_> = telling.map(|(word, _)| word).collect();
        let key = telling_words(&key);
        begin_with(&telling, &key).then_some((key.len(), 0, is_typed))
    }

    /// Whether the command, which it matches, says no more than this.
    pub fn is_whole(&self, command: &Candidate) -> bool {
        let key: Vec<_> = self.key.split_whitespace().collect();
        let is_typed = key.len() <= command.words.len()
            && key.iter().zip(command.words).skip(1).all(|(a, b)| a == b);
        if is_typed {
            return command.idle[key.len()..].iter().all(|is_idle| *is_idle);
        }
        let telling = command.idle.iter().filter(|is_idle| !**is_idle).count();
        telling_words(&key).len() == telling
    }
}

/// The words of a rule without those that say nothing. One that names a toolchain is for that one.
fn telling_words<'a>(key: &[&'a str]) -> Vec<&'a str> {
    if key.get(1).is_some_and(|word| word.starts_with('+')) {
        return key.to_vec();
    }
    let words = key.iter().zip(idle_words(key));
    let telling = words.filter(|(_, is_idle)| !is_idle);
    telling.map(|(word, _)| *word).collect()
}

/// A command as the rules are compared with it.
pub struct Candidate<'a> {
    pub words: &'a [String],
    /// Which of the words say nothing about what runs.
    pub idle: Vec<bool>,
    /// The first word, if it is a path. Then it can be written in many ways.
    pub file: Option<PathBuf>,
}

/// With these names `pnpm NAME` is no script, and a script of that name needs `pnpm run NAME`.
#[rustfmt::skip]
const NO_SCRIPTS: [&str; 42] = [
    "add", "audit", "bin", "cache", "ci", "config", "create", "dedupe", "deploy", "dlx", "doctor", "env",
    "exec", "fetch", "help", "i", "import", "info", "init", "install", "link", "list", "login", "outdated",
    "pack", "patch", "prune", "publish", "rebuild", "remove", "root", "run", "search", "set", "setup",
    "store", "unlink", "up", "update", "version", "view", "why",
];

/// Which words do not change what runs: `pnpm run test` and `pnpm -s test` are `pnpm test`, and `cargo
/// +nightly test` is `cargo test`. Others can change what or how much it is, such as `-r`.
pub fn idle_words(words: &[impl AsRef<str>]) -> Vec<bool> {
    let mut idle = vec![false; words.len()];
    let word = |at: usize| words.get(at).map(AsRef::as_ref);
    let program = word(0).map_or("", shell::name);
    if program == "cargo" && word(1).is_some_and(|word| word.starts_with('+')) {
        idle[1] = true;
    }
    if !matches!(program, "npm" | "pnpm" | "yarn") {
        return idle;
    }
    let is_silent = |at: &usize| matches!(word(*at), Some("-s" | "--silent"));
    let silent = |from: usize| (from..words.len()).take_while(is_silent).count();
    let run = 1 + silent(1);
    idle[1..run].fill(true);
    let is_run = word(run) == Some("run") || word(run) == Some("run-script") && program != "yarn";
    let script = run + 1 + silent(run + 1);
    if is_run && word(script).is_some_and(|name| !NO_SCRIPTS.contains(&name)) {
        idle[run..script].fill(true);
    }
    idle
}

/// The rule that names the most words of the command. The files that rules name are in `folder`. If the
/// rules are only of that folder, a file elsewhere is another one, even if it is typed the same.
pub fn best<'a>(
    rules: &'a [Rule],
    command: &Candidate,
    folder: &Path,
    is_of_folder: bool,
) -> Option<&'a Rule> {
    let matches = |rule: &Rule| rule.matches(command, folder, is_of_folder);
    let matching = rules.iter().filter(|rule| matches(rule).is_some());
    matching.max_by_key(|rule| matches(rule))
}

pub struct Project {
    /// The root of the repository, or the folder itself where there is none.
    pub root: PathBuf,
    /// The files with rules, the nearest first.
    files: Vec<RuleFile>,
}

struct RuleFile {
    path: PathBuf,
    /// Read when it is needed.
    rules: OnceCell<Result<Vec<Rule>, String>>,
}

impl Project {
    /// Looks from `folder` upwards to the root of its repository. Without a repository the rules may
    /// be in any folder above.
    pub fn of(folder: &Path) -> Self {
        let mut files = Vec::new();
        for directory in folder.ancestors() {
            let file = directory.join(FILE);
            if file.is_file() {
                files.push(RuleFile {
                    path: file,
                    rules: OnceCell::new(),
                });
            }
            // In a second worktree and in a submodule this is a file.
            if directory.join(".git").exists() {
                let root = directory.to_owned();
                return Project { root, files };
            }
        }
        let root = folder.to_owned();
        Project { root, files }
    }

    /// The name that a folder of the repository has in all of its worktrees: that in the main one.
    pub fn common_name(&self, folder: &Path) -> PathBuf {
        let Ok(near) = folder.strip_prefix(&self.root) else {
            return folder.to_owned();
        };
        // In another worktree `.git` is a file: `gitdir: /work/app/.git/worktrees/NAME`.
        let link = files::read(&self.root.join(".git")).unwrap_or_default();
        let link = link.trim().strip_prefix("gitdir: ");
        let main = link.and_then(|link| link.rsplit_once("/.git/worktrees/"));
        let main = main.map_or(self.root.as_path(), |(main, _)| Path::new(main));
        main.components().chain(near.components()).collect()
    }

    /// The rule for the command from the nearest file that has one, and that file.
    pub fn rule(&self, command: &Candidate) -> Result<Option<(&Rule, &Path)>, String> {
        for RuleFile { path, rules } in &self.files {
            let rules = rules.get_or_init(|| read(path)).as_ref();
            let folder = path.parent().unwrap_or(path);
            if let Some(rule) = best(rules.map_err(String::clone)?, command, folder, true) {
                return Ok(Some((rule, path)));
            }
        }
        Ok(None)
    }
}

fn read(file: &Path) -> Result<Vec<Rule>, String> {
    files::read_settings(file)
        .map_err(|error| error.to_string())
        .and_then(|text| parse(&text))
        .map_err(|error| format!("cannot use {}: {error}", file.display()))
}

fn parse(text: &str) -> Result<Vec<Rule>, String> {
    let document: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    let mut rules = Vec::new();
    for (section, item) in document.iter() {
        let table = item.as_table_like().filter(|_| section == "commands");
        // Everything else belongs to the pool, whose owner decides it, or is misspelt.
        let table = table.ok_or(format!(
            "it can only have a section [commands], not {section}"
        ))?;
        for (key, item) in table.iter() {
            let text = item
                .as_str()
                .ok_or(format!("\"{key}\" must be options in quotes"))?;
            rules.push(Rule::parse(key, text).map_err(|error| format!("\"{key}\" {error}"))?);
        }
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_with_the_most_whole_words_wins() {
        let text = r#"
            [commands]
            "cargo" = "--use cores=1"
            "cargo bench" = "--exclusive"
            "pytest tests/timing" = "--exclusive"
            "./gradlew" = "--use cores=6,memory=8 --run-limit 1h"
        "#;
        let rules = parse(text).unwrap();
        for (command, expected) in [
            ("cargo", Some("cargo")),
            ("cargo build", Some("cargo")),
            ("cargo bench", Some("cargo bench")),
            ("cargo bench --all", Some("cargo bench")),
            ("cargo benchmark", Some("cargo")),
            ("cargo-bench", None),
            ("pytest", None),
            ("pytest tests/timing/a.py", None),
            ("pytest tests/timing -x", Some("pytest tests/timing")),
            ("./gradlew assemble", Some("./gradlew")),
            ("gradlew assemble", None),
            ("sh -c cargo bench", None),
        ] {
            let words: Vec<_> = command.split(' ').map(str::to_owned).collect();
            let command = Candidate {
                words: &words,
                idle: idle_words(&words),
                file: None,
            };
            let rule = best(&rules, &command, Path::new(""), true).map(|rule| rule.key.as_str());
            assert_eq!(rule, expected, "{words:?}");
        }
    }

    #[test]
    fn a_script_is_the_same_however_it_is_started() {
        let rules = r#"
            [commands]
            "pnpm run" = "--use cores=2"
            "pnpm" = "--use cores=1"
            "pnpm test" = "--use cores=3"
            "pnpm run test:e2e" = "--use cores=4"
            "pnpm run ci" = "--use cores=5"
            "pnpm -r test" = "--use cores=6"
            "yarn test" = "--use cores=1"
            "yarn" = "--use cores=1"
            "cargo test" = "--use cores=7"
            "cargo +nightly bench" = "--use cores=8"
            "cargo" = "--use cores=1"
        "#;
        let rules = parse(rules).unwrap();
        for (command, expected) in [
            ("pnpm test", ("pnpm test", true)),
            ("pnpm run test", ("pnpm test", true)),
            ("pnpm run-script test", ("pnpm test", true)),
            ("pnpm -s run test --watch", ("pnpm test", false)),
            ("pnpm run --silent test", ("pnpm test", true)),
            ("pnpm test:e2e", ("pnpm run test:e2e", true)),
            ("pnpm run test:e2e", ("pnpm run test:e2e", true)),
            ("pnpm run lint", ("pnpm run", false)),
            ("pnpm lint", ("pnpm", false)),
            ("pnpm run", ("pnpm run", true)),
            ("pnpm run -s", ("pnpm run", false)),
            ("pnpm run run", ("pnpm run", false)),
            // One installs, the other is a script.
            ("pnpm ci", ("pnpm", false)),
            ("pnpm run ci", ("pnpm run ci", true)),
            // Another amount, and maybe another folder.
            ("pnpm -r test", ("pnpm -r test", true)),
            ("pnpm --filter web test", ("pnpm", false)),
            ("pnpm -C web test", ("pnpm", false)),
            ("yarn run test", ("yarn test", true)),
            ("yarn run-script test", ("yarn", false)),
            ("cargo +nightly test", ("cargo test", true)),
            ("cargo +nightly test -q", ("cargo test", false)),
            ("cargo +nightly bench", ("cargo +nightly bench", true)),
            ("cargo +stable bench", ("cargo", false)),
            ("cargo bench", ("cargo", false)),
            ("cargo +nightly", ("cargo", true)),
        ] {
            let words: Vec<_> = command.split(' ').map(str::to_owned).collect();
            let candidate = Candidate {
                words: &words,
                idle: idle_words(&words),
                file: None,
            };
            let rule = best(&rules, &candidate, Path::new(""), true).expect("a rule");
            let found = (rule.key.as_str(), rule.is_whole(&candidate));
            assert_eq!(found, expected, "{command}");
        }
    }

    #[test]
    fn a_file_is_the_same_however_it_is_written() {
        let rules = r#"
            [commands]
            "scripts/test.sh" = "--use cores=1"
            "scripts/test.sh --all" = "--use cores=2"
            "./scripts/test.sh" = "--use cores=3"
            "./gradlew" = "--use cores=4"
            "test.sh" = "--use cores=5"
        "#;
        let rules = parse(rules).unwrap();
        let root = std::env::temp_dir();
        for (path, more, expected) in [
            ("scripts/test.sh", "", "scripts/test.sh"),
            ("./scripts/test.sh", "", "./scripts/test.sh"),
            // The most words come before those that are typed.
            ("./scripts/test.sh", "--all", "scripts/test.sh --all"),
            ("gradlew", "build", "./gradlew"),
            ("api/../gradlew", "", "./gradlew"),
            ("./test.sh", "", "test.sh"),
            ("api/scripts/test.sh", "", ""),
        ] {
            let mut words = vec![path.to_owned()];
            words.extend(more.split_whitespace().map(str::to_owned));
            let command = Candidate {
                words: &words,
                idle: vec![false; words.len()],
                file: shell::path(&root, path),
            };
            let rule = best(&rules, &command, &root, true).map_or("", |rule| &rule.key);
            assert_eq!(rule, expected, "{path} {more}");
        }
        // The same words in another folder are another file, unless the rules are for all folders.
        let words = ["./gradlew".to_owned()];
        let command = Candidate {
            words: &words,
            idle: vec![false],
            file: shell::path(&root.join("api"), &words[0]),
        };
        assert!(best(&rules, &command, &root, true).is_none());
        assert!(best(&rules, &command, &root, false).is_some());
    }

    #[test]
    fn a_wrong_file_is_refused_with_the_place() {
        for (text, reason) in [
            ("[command]\nmake = \"--exclusive\"", "not command"),
            (
                "[resources]\nslots = 100",
                "only have a section [commands], not resources",
            ),
            (
                "[commands]\nmake = \"--quick\"",
                "\"make\" is wrong: unknown option --quick",
            ),
            ("[commands]\nmake = 5", "\"make\" must be options in quotes"),
            (
                "[commands]\n\" \" = \"--exclusive\"",
                "\" \" names no command",
            ),
            ("commands", "line 1"),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains(reason), "{text}: {error}");
        }
    }
}
