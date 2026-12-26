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

    /// How many words of the command the rule names, and whether as they are typed. Nothing if it is
    /// about others. See `best`.
    fn matches(
        &self,
        command: &Candidate,
        folder: &Path,
        is_of_folder: bool,
    ) -> Option<(usize, bool)> {
        let words = || self.key.split_whitespace();
        let count = words().count();
        let first = words().next()?;
        let is_typed = first == command.words[0];
        let is_same_file = || command.file.is_some() && command.file == shell::path(folder, first);
        let is_other_file = || is_of_folder && command.file.is_some() && !is_same_file();
        let is_same = count <= command.words.len()
            && words().zip(command.words).skip(1).all(|(a, b)| a == b)
            && (is_typed && !is_other_file() || is_same_file());
        is_same.then_some((count, is_typed))
    }
}

/// A command as the rules are compared with it.
pub struct Candidate<'a> {
    pub words: &'a [String],
    /// The first word, if it is a path. Then it can be written in many ways.
    pub file: Option<PathBuf>,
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
                file: None,
            };
            let rule = best(&rules, &command, Path::new(""), true).map(|rule| rule.key.as_str());
            assert_eq!(rule, expected, "{words:?}");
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
                file: shell::path(&root, path),
            };
            let rule = best(&rules, &command, &root, true).map_or("", |rule| &rule.key);
            assert_eq!(rule, expected, "{path} {more}");
        }
        // The same words in another folder are another file, unless the rules are for all folders.
        let words = ["./gradlew".to_owned()];
        let command = Candidate {
            words: &words,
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
