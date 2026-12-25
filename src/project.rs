//! What a project says about its commands, in `.machine-lock.toml`.

use std::path::{Path, PathBuf};

use toml_edit::DocumentMut;

use crate::files;
use crate::options::Options;

const FILE: &str = ".machine-lock.toml";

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

    /// How many words of the command the rule names, or nothing if it is about others.
    fn matches(&self, command: &[String]) -> Option<usize> {
        let words = || self.key.split_whitespace();
        let count = words().count();
        let same = count <= command.len() && words().zip(command).all(|(a, b)| a == b);
        same.then_some(count)
    }
}

/// The rule that names the most words of the command.
pub fn best<'a>(rules: &'a [Rule], command: &[String]) -> Option<&'a Rule> {
    let matching = rules.iter().filter(|rule| rule.matches(command).is_some());
    matching.max_by_key(|rule| rule.matches(command))
}

pub struct Project {
    /// The root of the repository, or the folder itself where there is none.
    pub root: PathBuf,
    /// The files with rules, the nearest first.
    files: Vec<PathBuf>,
}

impl Project {
    /// Looks from `folder` upwards to the root of its repository. Without a repository the rules may
    /// be in any folder above.
    pub fn of(folder: &Path) -> Self {
        let mut files = Vec::new();
        for directory in folder.ancestors() {
            let file = directory.join(FILE);
            if file.is_file() {
                files.push(file);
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

    /// The rule for the command from the nearest file that has one, and that file.
    pub fn rule(&self, command: &[String]) -> Result<Option<(Rule, &Path)>, String> {
        for file in &self.files {
            if let Some(rule) = best(&read(file)?, command) {
                return Ok(Some((rule.clone(), file)));
            }
        }
        Ok(None)
    }

    /// All rules of each file, the nearest first.
    pub fn rules(&self) -> Result<Vec<Vec<Rule>>, String> {
        self.files.iter().map(|file| read(file)).collect()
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
            let rule = best(&rules, &words).map(|rule| rule.key.as_str());
            assert_eq!(rule, expected, "{command}");
        }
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
