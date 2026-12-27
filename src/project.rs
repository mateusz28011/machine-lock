//! What a project says about its commands, in `.machine-lock.toml`.

use std::cell::OnceCell;
use std::cmp::Reverse;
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

    /// How well the rule fits, the best is the greatest: how many words that say what runs it names, how
    /// many words at all, in which form, and whether the first one is as it was typed. Nothing if it is
    /// about others.
    fn matches(
        &self,
        command: &Candidate,
        folder: &Path,
        is_of_folder: bool,
    ) -> Option<(usize, usize, Reverse<usize>, bool)> {
        let key = self.forms();
        let first = *key[0].first()?;
        let is_typed = first == command.forms[0][0];
        let is_same_file = || command.file.is_some() && command.file == shell::path(folder, first);
        let is_other_file = || is_of_folder && command.file.is_some() && !is_same_file();
        if !(is_typed && !is_other_file() || is_same_file()) {
            return None;
        }
        let begins_with = |(form, key): (&Vec<&str>, &Vec<&str>)| {
            key.len() <= form.len() && key.iter().zip(form).skip(1).all(|(a, b)| a == b)
        };
        let form = command.forms.iter().zip(&key).position(begins_with)?;
        let count = key[form.max(1)].len();
        // A `run` that could be left out.
        let has_run = form < 2 && count > 1 && command.forms[1].len() > command.forms[2].len();
        Some((count - usize::from(has_run), count, Reverse(form), is_typed))
    }

    /// Whether the command, which it matches, says no more than this.
    pub fn is_whole(&self, command: &Candidate) -> bool {
        let forms = self.forms();
        let mut forms = forms.iter().zip(&command.forms);
        forms.any(|(key, form)| key.len() == form.len() && key.iter().skip(1).eq(form[1..].iter()))
    }

    fn forms(&self) -> [Vec<&str>; 3] {
        forms(self.key.split_whitespace().collect(), true)
    }
}

/// A command as the rules are compared with it.
pub struct Candidate<'a> {
    forms: [Vec<&'a str>; 3],
    /// The first word, if it is a path. Then it can be written in many ways.
    file: Option<PathBuf>,
}

impl<'a> Candidate<'a> {
    pub fn new(words: &'a [String], file: Option<PathBuf>) -> Self {
        let forms = forms(words.iter().map(String::as_str).collect(), false);
        Candidate { forms, file }
    }
}

/// The words as they are typed, without those that never change what runs, and also without the `run` of
/// a script: `pnpm -s run test`, `pnpm run test`, `pnpm test`. `cargo +nightly test` is `cargo test` as
/// well, but a rule that names a toolchain is for that one. Other options can change what or how much
/// runs, such as `-r`.
fn forms(typed: Vec<&str>, is_rule: bool) -> [Vec<&str>; 3] {
    let mut plain = typed.clone();
    let program = shell::name(typed.first().unwrap_or(&""));
    let has =
        |words: &[&str], at: usize, any: &[&str]| words.get(at).is_some_and(|w| any.contains(w));
    match program {
        "cargo" if !is_rule && typed.get(1).is_some_and(|word| word.starts_with('+')) => {
            plain.remove(1);
        }
        "npm" | "pnpm" | "yarn" => {
            let silent = ["-s", "--silent"];
            while has(&plain, 1, &silent) {
                plain.remove(1);
            }
            if program != "yarn" && has(&plain, 1, &["run-script"]) {
                plain[1] = "run";
            }
            while has(&plain, 1, &["run"]) && has(&plain, 2, &silent) {
                plain.remove(2);
            }
        }
        _ => (),
    }
    let mut bare = plain.clone();
    let needs_run = |script: &str| match program {
        "npm" => !["test", "start", "stop", "restart"].contains(&script),
        "pnpm" => OF_PNPM.contains(&script),
        "yarn" => OF_YARN.contains(&script),
        _ => true,
    };
    if has(&plain, 1, &["run"]) && plain.get(2).is_some_and(|script| !needs_run(script)) {
        bare.remove(1);
    }
    [typed, plain, bare]
}

/// `pnpm NAME` with one of these names is no script, but `pnpm run NAME` is.
#[rustfmt::skip]
const OF_PNPM: [&str; 54] = [
    "add", "approve-builds", "audit", "bin", "cache", "ci", "config", "create", "dedupe", "deploy", "dlx",
    "doctor", "env", "exec", "fetch", "help", "i", "import", "info", "init", "install", "licenses", "link",
    "list", "ln", "login", "logout", "ls", "outdated", "pack", "patch", "prune", "publish", "rb", "rebuild",
    "remove", "rm", "root", "run", "search", "self-update", "server", "set", "setup", "store", "un",
    "uninstall", "unlink", "up", "update", "upgrade", "version", "view", "why",
];

#[rustfmt::skip]
const OF_YARN: [&str; 51] = [
    "add", "audit", "autoclean", "bin", "cache", "check", "config", "create", "dedupe", "dlx", "exec",
    "explain", "global", "help", "import", "info", "init", "install", "licenses", "link", "list", "login",
    "logout", "node", "npm", "outdated", "owner", "pack", "patch", "plugin", "policies", "prune", "publish",
    "rebuild", "remove", "run", "search", "set", "stage", "tag", "team", "unlink", "unplug", "up",
    "upgrade", "upgrade-interactive", "version", "versions", "why", "workspace", "workspaces",
];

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
        let admin = link
            .trim()
            .strip_prefix("gitdir: ")
            .map(|path| shell::normalize(&self.root.join(path)));
        let main = admin
            .as_deref()
            .and_then(Path::parent)
            .filter(|dir| dir.ends_with(".git/worktrees"))
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|path| path.is_absolute())
            .unwrap_or(&self.root);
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
            let command = Candidate::new(&words, None);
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
            "yarn run" = "--use cores=1"
            "yarn test" = "--use cores=1"
            "yarn run ci" = "--use cores=1"
            "yarn" = "--use cores=1"
            "npm run uninstall" = "--use cores=1"
            "npm run ci" = "--use cores=1"
            "npm run test" = "--use cores=1"
            "npm" = "--use cores=1"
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
            ("pnpm run -s", ("pnpm run", true)),
            ("pnpm -s run lint", ("pnpm run", false)),
            ("pnpm run run", ("pnpm run", false)),
            // One installs, the other is a script.
            ("pnpm ci", ("pnpm", false)),
            ("pnpm run ci", ("pnpm run ci", true)),
            ("pnpm run --silent ci", ("pnpm run ci", true)),
            ("npm uninstall lodash", ("npm", false)),
            ("npm run-script -s uninstall", ("npm run uninstall", true)),
            ("npm ci", ("npm", false)),
            ("npm test", ("npm run test", true)),
            ("yarn ci", ("yarn run ci", true)),
            // Another amount, and maybe another folder.
            ("pnpm -r test", ("pnpm -r test", true)),
            ("pnpm --filter web test", ("pnpm", false)),
            ("pnpm -C web test", ("pnpm", false)),
            ("yarn run test", ("yarn test", true)),
            ("yarn run-script test", ("yarn", false)),
            ("cargo +nightly test", ("cargo test", true)),
            ("cargo +nightly test -q", ("cargo test", false)),
            ("cargo +nightly bench -q", ("cargo +nightly bench", false)),
            ("cargo +nightly bench", ("cargo +nightly bench", true)),
            ("cargo +stable bench", ("cargo", false)),
            ("cargo bench", ("cargo", false)),
            ("cargo +nightly", ("cargo", true)),
        ] {
            let words: Vec<_> = command.split(' ').map(str::to_owned).collect();
            let candidate = Candidate::new(&words, None);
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
            let command = Candidate::new(&words, shell::path(&root, path));
            let rule = best(&rules, &command, &root, true).map_or("", |rule| &rule.key);
            assert_eq!(rule, expected, "{path} {more}");
        }
        // The same words in another folder are another file, unless the rules are for all folders.
        let words = ["./gradlew".to_owned()];
        let command = Candidate::new(&words, shell::path(&root.join("api"), &words[0]));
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
