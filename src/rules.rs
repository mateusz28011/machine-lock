//! Which rule a command has. `run`, `explain` and the hook for agents all ask here, so that they find the
//! same one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::options::{Amount, CORES, Need, Options, SLOTS};
use crate::project::{Candidate, Project, best};
use crate::schedule;
use crate::settings::Settings;
use crate::shell::{self, Call, Language, Step, name};

/// So deep is `sh -c` looked into.
const DEEPEST: usize = 5;
/// No `cd` leads to a longer path than macOS has. Each folder on the way is searched for rules.
const LONGEST_PATH: usize = 1024;
/// The options of `cd` that do not change where it goes.
const OF_CD: [&str; 3] = ["--", "-P", "-L"];
/// The words of a shell among the wrappers: no other program can start them.
const OF_SHELLS: [&str; 3] = ["time", "exec", "command"];

/// Those wrappers that run a program of a project. It is known which of their options have a value, so the
/// place of the program is certain, or nothing is found.
const RUNNERS: [&str; 9] = [
    "npx",
    "bunx",
    "pnpm exec",
    "yarn exec",
    "npm exec",
    "uv run",
    "poetry run",
    "pipenv run",
    "bundle exec",
];
#[rustfmt::skip]
const WITH_A_VALUE: [&str; 13] = [
    "-p", "--package", "-w", "--with", "--with-editable", "--with-requirements", "--extra", "--group",
    "--only-group", "--no-group", "--python", "--env-file", "--filter",
];
#[rustfmt::skip]
const WITHOUT_ONE: [&str; 19] = [
    "-y", "--yes", "--no", "--no-install", "--bun", "-r", "--recursive", "--all-extras", "--all-groups",
    "--dev", "--no-dev", "--frozen", "--locked", "--exact", "--isolated", "--active", "--no-sync",
    "--no-project", "--no-env-file",
];

/// The rules that a command has.
#[derive(Debug, Default)]
pub struct Found {
    /// Their words.
    pub keys: Vec<String>,
    /// What they say, the most important first, and where each of them is.
    pub says: Vec<(String, Options)>,
    /// The words and the file of the rule that says what the command needs, if that is a single one, and
    /// the command is all that would run.
    pub rule: Option<(String, PathBuf)>,
    /// Whether what the command needs is said by a project, and not only by the settings.
    pub is_of_project: bool,
    /// Whether the command has no more words than that rule.
    pub is_whole: bool,
    /// The word in front of which `machine-lock` belongs.
    pub place: usize,
    /// Whether that is behind `xargs`, which reads the input and makes words of it.
    pub is_behind_xargs: bool,
}

impl Found {
    pub fn need(&self) -> Option<(&String, &Need)> {
        let mut needs = self.says.iter();
        needs.find_map(|(source, options)| Some((source, options.need.as_ref()?)))
    }
}

#[derive(Default)]
pub struct Resolved {
    pub rule: Option<Found>,
    /// The command calls machine-lock, or contains shell text we cannot inspect safely.
    pub may_queue: bool,
}

/// The commands of a text and what the search found for each one.
pub type Commands = Vec<(Resolved, Call)>;

pub struct Search<'a> {
    settings: &'a Settings,
    settings_file: PathBuf,
    /// Where the next command runs, if that is known.
    folder: Option<PathBuf>,
    /// The project of the folder for which it was asked last.
    project: Option<(PathBuf, Rc<Project>)>,
    /// Whether an earlier command has switched the queue off.
    is_off: bool,
    depth: usize,
}

impl<'a> Search<'a> {
    pub fn new(settings: &'a Settings, settings_file: PathBuf, folder: Option<PathBuf>) -> Self {
        Search {
            settings,
            settings_file,
            folder,
            project: None,
            is_off: false,
            depth: 0,
        }
    }

    /// The project of the current folder.
    pub fn project(&mut self) -> Option<Rc<Project>> {
        let folder = self.folder.as_ref()?;
        if !self.project.as_ref().is_some_and(|(of, _)| of == folder) {
            self.project = Some((folder.clone(), Rc::new(Project::of(folder))));
        }
        self.project.as_ref().map(|(_, project)| project.clone())
    }

    /// The commands that a shell would start for this text, each with its rules if it has any. Nothing
    /// if the text is not understood. It is an error if rules cannot be read.
    pub fn text(&mut self, text: &str, language: Language) -> Result<Commands, String> {
        self.steps(shell::read(text, language).unwrap_or_default(), true)
    }

    fn steps(&mut self, steps: Vec<Step>, read_rules: bool) -> Result<Commands, String> {
        let mut commands = Vec::new();
        // The folders and switches of the shells around the current one.
        let mut around = Vec::new();
        for step in steps {
            match step {
                Step::Open => around.push((self.folder.clone(), self.is_off)),
                Step::Close => {
                    if let Some(shell) = around.pop() {
                        (self.folder, self.is_off) = shell;
                    }
                }
                Step::Command(call) => {
                    let words: Vec<_> = call.words.iter().map(|word| word.text.clone()).collect();
                    if !self.follow(&words) {
                        commands.push((self.resolve(&words, read_rules)?, call));
                    }
                }
            }
        }
        Ok(commands)
    }

    /// Takes note of a command that changes the shell itself. False if it is another one.
    fn follow(&mut self, words: &[String]) -> bool {
        match words {
            [export, variables @ ..] if export == "export" => {
                let last = variables.iter().rev().find_map(|word| switch(word));
                self.is_off = last.unwrap_or(self.is_off);
            }
            [variable, ..] if variable.starts_with("$env:") => {
                let assignment = words.concat().replacen("$env:", "", 1);
                self.is_off = switch(&assignment).unwrap_or(self.is_off);
            }
            [cd, options @ .., folder]
                if (cd == "cd" || cd == "Set-Location")
                    && options
                        .iter()
                        .all(|option| OF_CD.contains(&option.as_str())) =>
            {
                // A folder that cannot be known leaves the last one.
                let current = self.folder.clone().unwrap_or_default();
                let is_real =
                    |path: &PathBuf| path.is_absolute() && path.as_os_str().len() <= LONGEST_PATH;
                let next = shell::path(&current, folder).filter(is_real);
                self.folder = next.or(self.folder.take());
            }
            _ => return false,
        }
        true
    }

    /// The rules of one command. The words as they are typed go first. Then it is what the command only
    /// starts: the program behind `env` or `timeout 600`, the script behind `bash`, the text of `sh -c`.
    pub fn command(&mut self, words: &[String]) -> Result<Option<Found>, String> {
        Ok(self.resolve(words, true)?.rule)
    }

    fn resolve(&mut self, words: &[String], read_rules: bool) -> Result<Resolved, String> {
        let is_assignment = |word: &&String| shell::assignment(word).is_some();
        let start = words.iter().take_while(is_assignment).count();
        let places = places(words, start, &self.settings.wrappers);
        let (mut is_off, mut seen) = (self.is_off, 0);
        let mut resolved = Resolved::default();
        for (count, &place) in places.iter().enumerate() {
            let last = words[seen..place]
                .iter()
                .rev()
                .find_map(|word| switch(word));
            (is_off, seen) = (last.unwrap_or(is_off), place);
            let program = name(&words[place]);
            if is_off {
                break;
            }
            if program == "machine-lock" {
                resolved.may_queue = true;
                break;
            }
            // Once a rule wins, keep looking only for an existing queue invocation.
            let mut rule = None;
            if read_rules && resolved.rule.is_none() {
                let is_path = words[place].contains(std::path::is_separator);
                rule = self.look(&words[place..], is_path)?;
                if rule.is_none()
                    && is_path
                    && let Some(tool) = self.tool(&words[place])
                {
                    let mut typed = words[place..].to_vec();
                    typed[0] = tool;
                    rule = self.look(&typed, false)?;
                }
            }
            let interpreter = self.settings.interpreters.iter().any(|own| own == program);
            if interpreter {
                let read_inner = read_rules && resolved.rule.is_none() && rule.is_none();
                match interpreted(&words[place..]) {
                    Interpreted::Text(text) => {
                        let inner = self.inner_text(text, read_inner)?;
                        resolved.may_queue = inner.may_queue;
                        rule = rule.or(inner.rule);
                    }
                    Interpreted::Script(script) if read_inner => rule = self.look(script, true)?,
                    Interpreted::Module(module) if read_inner => rule = self.look(module, false)?,
                    _ => {}
                }
            }
            if let Some(mut found) = rule {
                self.put_in_front(&mut found, words, &places[..=count]);
                resolved.rule = Some(found);
            }
            if interpreter {
                break;
            }
        }
        Ok(resolved)
    }

    /// Finds the place for `machine-lock` before the last of these programs, each of which starts the
    /// next one. It is in front of all of them: a `timeout` is then one for the job and not for the
    /// caller, and `sudo` does not lead to the pool of another user. Only what belongs to the shell, and
    /// `xargs`, stay before it.
    fn put_in_front(&self, found: &mut Found, words: &[String], places: &[usize]) {
        let is_xargs = |place: &usize| name(&words[*place]) == "xargs";
        let stays = |place: &usize| is_xargs(place) || OF_SHELLS.contains(&words[*place].as_str());
        let (last, before) = places.split_last().expect("a program");
        let staying = before.iter().rposition(stays).map_or(0, |last| last + 1);
        // What stands between them can also be the value of an option.
        let is_wrapper =
            |place: &&usize| wrapper(&words[**place..], &self.settings.wrappers).is_some();
        let first = before[staying..].iter().find(is_wrapper);
        found.place = *first.unwrap_or(last);
        found.is_behind_xargs = before[..staying].iter().any(is_xargs);
    }

    /// The name of a program that is installed for a project alone, by Node or in a virtual environment of
    /// Python. Everywhere else a program with that name could be another one.
    fn tool(&self, program: &str) -> Option<String> {
        let folder = self.folder.clone().unwrap_or_default();
        let file = shell::path(&folder, program)?;
        let directory = file.parent()?;
        let is_of_python = || {
            let programs = directory
                .file_name()
                .is_some_and(|name| name == "bin" || name.eq_ignore_ascii_case("Scripts"));
            let environment = directory.parent().filter(|_| programs);
            environment.is_some_and(|folder| folder.join("pyvenv.cfg").is_file())
        };
        if !directory.ends_with("node_modules/.bin") && !is_of_python() {
            return None;
        }
        let name = name(program);
        Some(name.strip_suffix(".cmd").unwrap_or(name).to_owned())
    }

    /// The rules that begin with the first of these words, which can be a file.
    fn look(&mut self, words: &[String], is_file: bool) -> Result<Option<Found>, String> {
        let project = self.project();
        let folder = self.folder.clone().unwrap_or_default();
        let file = shell::path(&folder, &words[0]).filter(|_| is_file);
        let candidate = Candidate::new(words, file);
        let of_project = match &project {
            Some(project) => project.rule(&candidate)?,
            None => None,
        };
        let root = project.as_ref().map_or(Path::new(""), |found| &found.root);
        let of_pool = best(&self.settings.commands, &candidate, root, false);
        let of_pool = of_pool.map(|rule| (rule, self.settings_file.as_path()));
        let rules: Vec<_> = of_project.into_iter().chain(of_pool).collect();
        let says = rules.iter().map(|(rule, file)| {
            let source = format!("\"{}\" in {}", rule.key, file.display());
            let mut options = rule.options.clone();
            if let Some(folder) = &self.folder {
                for path in &mut options.lock_paths {
                    // This folder can differ from the one of the outer command after a cd.
                    *path = folder.join(&*path).to_string_lossy().into_owned();
                }
            }
            (source, options)
        });
        let mut needs = rules.iter().filter(|(rule, _)| rule.options.need.is_some());
        let rule = needs.next();
        Ok(rules.first().map(|(first, _)| Found {
            keys: vec![first.key.clone()],
            is_of_project: rule.is_some_and(|(_, file)| *file != self.settings_file),
            is_whole: rule.is_some_and(|(rule, _)| rule.is_whole(&candidate)),
            rule: rule.map(|(rule, file)| (rule.key.clone(), file.to_path_buf())),
            says: says.collect(),
            ..Found::default()
        }))
    }

    fn inner_text(&mut self, text: &str, read_rules: bool) -> Result<Resolved, String> {
        let steps = (self.depth < DEEPEST)
            .then(|| shell::read(text, Language::Sh))
            .flatten();
        let Some(steps) = steps else {
            // A second queued stage could wait forever for a producer hidden in this text.
            return Ok(Resolved {
                rule: None,
                may_queue: true,
            });
        };
        let around = (self.folder.clone(), self.is_off);
        self.is_off = false;
        self.depth += 1;
        let commands = self.steps(steps, read_rules);
        self.depth -= 1;
        (self.folder, self.is_off) = around;
        let commands = commands?;
        let may_queue = commands.iter().any(|(resolved, _)| resolved.may_queue);
        let rules = commands
            .into_iter()
            .map(|(resolved, _)| resolved.rule)
            .collect();
        let rule = together(rules, &self.settings.policy.capacities);
        Ok(Resolved { rule, may_queue })
    }
}

/// The rules of a text with these commands, which run one after the other. It needs the most of each
/// resource that one of them needs, and of the cores also what goes with the slots of one.
fn together(commands: Vec<Option<Found>>, capacities: &BTreeMap<String, u64>) -> Option<Found> {
    let count = commands.len();
    let found: Vec<Found> = commands.into_iter().flatten().collect();
    if found.is_empty() {
        return None;
    }
    let has_default_need = found.iter().filter(|found| found.need().is_some()).count() < count;
    let is_alone = count == 1;
    let (mut keys, mut sources) = (Vec::new(), Vec::new());
    let mut most: Option<Need> = None;
    let mut shares = Vec::new();
    for found in &found {
        add_new(&mut keys, &found.keys);
        if let Some((source, need)) = found.need() {
            add_new(&mut sources, std::slice::from_ref(source));
            shares.extend(schedule::share_of_cores(need, capacities).map(|share| {
                match need.has_all(SLOTS) {
                    true => Amount::All,
                    false => Amount::Units(share.rounded_up()),
                }
            }));
            most = Some(match most {
                Some(most) => most.or_more(need),
                None => need.clone(),
            });
        }
    }
    // Who names cores gets no others, so those of a slot have to be named too.
    if most
        .as_ref()
        .is_some_and(|most| most.amount(CORES).is_some())
    {
        for share in shares {
            let share = Need::Use(BTreeMap::from([(CORES.to_owned(), share)]));
            most = most.map(|most| most.or_more(&share));
        }
    }
    // The text needs the default place if some of its commands leave the need to the default
    // and the rest ask for nothing.
    let need = most.filter(|need| !(has_default_need && need.is_nothing()));
    let need = Options {
        need,
        ..Options::default()
    };
    let rule = found[0].rule.clone().filter(|_| is_alone);
    let is_whole = found[0].is_whole;
    let is_of_project = found.iter().any(|found| found.is_of_project);
    let mut says = vec![(sources.join(" and "), need)];
    for (source, mut options) in found.into_iter().flat_map(|found| found.says) {
        options.need = None;
        // The time that one command may run is too short for all of them.
        options.run_limit = options.run_limit.filter(|_| is_alone);
        says.push((source, options));
    }
    Some(Found {
        keys,
        says,
        rule,
        is_of_project,
        is_whole,
        ..Found::default()
    })
}

fn add_new(all: &mut Vec<String>, more: &[String]) {
    for text in more {
        if !all.contains(text) {
            all.push(text.clone());
        }
    }
}

/// The places among the words of a command where a program can begin: the first one, and after a program
/// that only starts another, that one. Nobody knows here which options have a value, so after an option
/// both the next word and the one behind it can be the program.
fn places(words: &[String], start: usize, wrappers: &[String]) -> Vec<usize> {
    let mut places = Vec::new();
    let (mut is_program_next, mut can_be_a_value) = (true, false);
    let mut behind = start;
    while let Some(word) = words.get(behind) {
        let place = behind;
        behind += 1;
        if !is_program_next {
            break;
        }
        // A number belongs to `timeout 600`, or to an option.
        let is_number = word.starts_with(|c: char| c.is_ascii_digit());
        let is_assignment = shell::assignment(word).is_some();
        if !places.is_empty() && (word.starts_with('-') || is_number || is_assignment) {
            // `command -v cargo` only looks for it.
            if matches!(word.as_str(), "-v" | "-V") && words[place - 1] == "command" {
                break;
            }
            can_be_a_value = word.starts_with('-') && word != "--" && !word.contains('=');
            continue;
        }
        places.push(place);
        let wrapper = wrapper(&words[place..], wrappers);
        behind = place + wrapper.unwrap_or(1);
        let called = format!("{} {}", name(word), words[place + 1..behind].join(" "));
        if RUNNERS.contains(&called.trim_end()) {
            match behind_the_options(words, behind) {
                Some(program) => behind = program,
                None => break,
            }
        }
        is_program_next = can_be_a_value || wrapper.is_some();
        can_be_a_value = false;
    }
    places
}

/// The place of the program that one of `RUNNERS` starts, whose options begin at `at`.
fn behind_the_options(words: &[String], mut at: usize) -> Option<usize> {
    loop {
        let word = words.get(at)?.as_str();
        at += match word {
            "--" => return (at + 1 < words.len()).then_some(at + 1),
            _ if !word.starts_with('-') => return Some(at),
            _ if WITH_A_VALUE.contains(&word) => 2,
            _ if WITHOUT_ONE.contains(&word) => 1,
            _ => match word.split_once('=') {
                Some((name, _)) if WITH_A_VALUE.contains(&name) => 1,
                _ => return None,
            },
        };
    }
}

/// The words that a new rule in the folder `root` would have for exactly this call, without what only
/// starts it. Nothing if they are too many for a rule, or if a rule cannot have them.
pub fn words_for_a_rule(
    words: &[String],
    settings: &Settings,
    folder: &Path,
    root: &Path,
) -> Option<String> {
    const MOST: usize = 6;
    let mut places = places(words, 0, &settings.wrappers).into_iter();
    let place = places.find(|place| wrapper(&words[*place..], &settings.wrappers).is_none())?;
    let mut words = words[place..].to_vec();
    // A rule has the path of a script as it is seen from its own folder.
    if words[0].contains(std::path::is_separator)
        && let Some(file) = shell::path(folder, &words[0])
        && let Ok(own) = file.strip_prefix(root)
        && folder != root
    {
        let own = own.to_string_lossy();
        let start = if own.contains(std::path::is_separator) {
            ""
        } else {
            "./"
        };
        words[0] = format!("{start}{own}");
    }
    // In a rule that would have to be written twice, and both mean the same.
    if cfg!(windows) {
        words[0] = words[0].replace('\\', "/");
    }
    let is_strange = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\');
    let is_plain = |word: &String| !word.is_empty() && !word.contains(is_strange);
    (words.len() <= MOST && words.iter().all(is_plain)).then(|| words.join(" "))
}

/// How many words the wrapper has with which these begin, such as two for `rtk proxy`.
fn wrapper(words: &[String], wrappers: &[String]) -> Option<usize> {
    let length = |wrapper: &String| {
        let own: Vec<_> = wrapper.split_whitespace().collect();
        let is_here = own.len() <= words.len()
            && own[0] == name(&words[0])
            && own.iter().zip(words).skip(1).all(|(a, b)| a == b);
        is_here.then_some(own.len())
    };
    wrappers.iter().filter_map(length).max()
}

/// Whether an assignment such as `MACHINE_LOCK=off` switches the queue off, the way past it for somebody
/// who knows better, or on again. None if it is about something else. PowerShell has it as
/// `$env:MACHINE_LOCK = 'off'`, a command of its own.
fn switch(assignment: &str) -> Option<bool> {
    let (name, value) = shell::assignment(assignment)?;
    (name == "MACHINE_LOCK").then_some(value == "off")
}

/// What an interpreter gets to run.
enum Interpreted<'a> {
    /// A file, and the words behind it.
    Script(&'a [String]),
    /// The commands of `sh -c TEXT`.
    Text(&'a str),
    /// The name behind `python -m`, which is that of the program too, and the words behind it.
    Module(&'a [String]),
    Other,
}

fn interpreted(words: &[String]) -> Interpreted<'_> {
    let is_shell = name(&words[0]).ends_with("sh");
    let mut is_value = false;
    for (place, word) in words.iter().enumerate().skip(1) {
        let Some(option) = word.strip_prefix(['-', '+']) else {
            if std::mem::take(&mut is_value) {
                continue;
            }
            return Interpreted::Script(&words[place..]);
        };
        if option.starts_with('-') {
            continue;
        }
        if is_shell && option.contains('c') && !option.contains('n') {
            let text = words.get(place + 1);
            return text.map_or(Interpreted::Other, |text| Interpreted::Text(text));
        }
        let is_of_module = !is_shell && !option.contains('c') && option.ends_with('m');
        if is_of_module && place + 1 < words.len() {
            return Interpreted::Module(&words[place + 1..]);
        }
        // A shell that only checks a script or reads stdin, and Python with a text or a module.
        let runs_no_file = if is_shell { ['n', 's'] } else { ['c', 'm'] };
        if option.is_empty() || option.contains(runs_no_file) {
            return Interpreted::Other;
        }
        // `bash -o pipefail` and `python -W error`.
        is_value = option.ends_with(if is_shell { ['o', 'O'] } else { ['W', 'X'] });
    }
    Interpreted::Other
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::built_in_settings;
    use crate::project::Rule;

    /// What the rules say about a command: their words, the need, and the limit of the run.
    fn rules_for(words: &[&str]) -> Option<(String, Option<String>, bool)> {
        let mut settings = built_in_settings();
        for (key, options) in [
            ("yarn test", "--use cores=4,memory=2 --run-limit 10m"),
            ("yarn e2e", "--use cores=1,simulator=1"),
            ("cargo bench", "--exclusive"),
            ("env", "--use slots=2"),
            ("scripts/verify", "--use none"),
            ("make", "--label build"),
            ("npx cargo bench", "--use cores=1"),
        ] {
            settings.commands.push(Rule::parse(key, options).unwrap());
        }
        let words: Vec<_> = words.iter().map(|word| (*word).to_owned()).collect();
        let mut search = Search::new(&settings, PathBuf::from("s"), None);
        let found = search.command(&words).unwrap()?;
        let need = found
            .need()
            .map(|(source, need)| format!("{need} ({source})"));
        let has_limit = found.says.iter().any(|(_, says)| says.run_limit.is_some());
        Some((found.keys.join(","), need, has_limit))
    }

    #[test]
    fn a_text_for_a_shell_needs_the_most_of_what_its_commands_need() {
        let test = "cores=4,memory=2 (\"yarn test\" in s)";
        let both = "cores=4,memory=2,simulator=1 (\"yarn test\" in s and \"yarn e2e\" in s)";
        let bench_and_e2e = "exclusive,simulator=1 (\"cargo bench\" in s and \"yarn e2e\" in s)";
        let bench = "exclusive (\"yarn test\" in s and \"cargo bench\" in s)";
        #[rustfmt::skip]
        let cases = [
            ("yarn test", "yarn test", Some(test), true),
            ("cd app && CI=1 yarn test --watch=false", "yarn test", Some(test), true),
            // The limit is for the test alone, and not for what else is in the text.
            ("yarn install && yarn test", "yarn test", Some(test), false),
            ("yarn test a; yarn test b", "yarn test", Some(test), false),
            ("yarn test && yarn e2e", "yarn test,yarn e2e", Some(both), false),
            ("yarn test && cargo bench", "yarn test,cargo bench", Some(bench), false),
            ("cargo bench; yarn e2e", "cargo bench,yarn e2e", Some(bench_and_e2e), false),
            ("cd app && scripts/verify", "scripts/verify", Some("none (\"scripts/verify\" in s)"), false),
            // What is beside the script does not queue for itself.
            ("scripts/verify && yarn build", "scripts/verify", None, false),
            ("make", "make", None, false),
        ];
        for (text, keys, need, has_limit) in cases {
            let expected = (keys.to_owned(), need.map(str::to_owned), has_limit);
            assert_eq!(rules_for(&["sh", "-c", text]), Some(expected), "{text}");
        }
        for text in [
            "yarn build",
            "echo yarn test",
            "yarn test 'a",
            "machine-lock run yarn test",
        ] {
            assert_eq!(rules_for(&["sh", "-c", text]), None, "{text}");
        }
    }

    #[test]
    fn a_new_rule_gets_the_words_that_name_the_command() {
        let settings = built_in_settings();
        for (command, expected) in [
            ("cargo test", Some("cargo test")),
            ("cargo test --all", Some("cargo test --all")),
            ("cargo test a b c d e", None),
            ("cargo test \"a\"", None),
            ("/usr/bin/time -l cargo test", Some("cargo test")),
            ("timeout -k 5 600 env CI=1 yarn test", Some("yarn test")),
            (
                "bash scripts/verify --fast",
                Some("bash scripts/verify --fast"),
            ),
            #[cfg(unix)]
            ("../gradlew test", Some("./gradlew test")),
            #[cfg(unix)]
            ("./test.sh", Some("web/test.sh")),
            #[cfg(unix)]
            ("/opt/tool x", Some("/opt/tool x")),
            ("python3 -m pytest", Some("python3 -m pytest")),
            ("npx --yes vitest run", Some("vitest run")),
            ("npx --what vitest run", None),
        ] {
            let words: Vec<_> = command.split(' ').map(str::to_owned).collect();
            let folder = Path::new("/work/app/web");
            let found = words_for_a_rule(&words, &settings, folder, Path::new("/work/app"));
            assert_eq!(found.as_deref(), expected, "{command}");
        }
    }

    #[test]
    fn a_program_is_the_same_whoever_of_a_project_starts_it() {
        for (command, expected) in [
            ("npx yarn test", Some("yarn test")),
            ("npx --yes yarn test --all", Some("yarn test")),
            ("npx -p make yarn test", Some("yarn test")),
            ("npx --package=make -- yarn test", Some("yarn test")),
            ("bunx --bun yarn test", Some("yarn test")),
            ("pnpm exec -r yarn test", Some("yarn test")),
            ("yarn exec yarn test", Some("yarn test")),
            ("npm exec -- yarn test", Some("yarn test")),
            ("uv run --with make --frozen yarn test", Some("yarn test")),
            ("uv run python -m make -j8", Some("make")),
            ("poetry run make", Some("make")),
            ("pipenv run make", Some("make")),
            ("CI=1 timeout 60 bundle exec make", Some("make")),
            ("python -m make", Some("make")),
            ("python3 -W error -um make all", Some("make")),
            ("node_modules/.bin/yarn test", Some("yarn test")),
            ("../node_modules/.bin/yarn test", Some("yarn test")),
            // A rule with these words says more.
            ("npx cargo bench", Some("npx cargo bench")),
            // Nobody knows where the program is.
            ("npx --what make", None),
            ("npx --what=make yarn test", None),
            ("npx -c make", None),
            ("npx -p make", None),
            ("npx --", None),
            ("uv run -m make", None),
            ("uv sync make", None),
            ("pnpm add make", None),
            ("bin/yarn test", None),
            ("node_modules/yarn test", None),
            ("python -c make", None),
            ("python -m", None),
            ("python -mmake", None),
        ] {
            let words: Vec<_> = command.split(' ').collect();
            let keys = rules_for(&words).map(|(keys, ..)| keys);
            assert_eq!(keys.as_deref(), expected, "{command}");
        }
    }

    #[test]
    fn the_words_as_they_are_typed_go_first() {
        let (keys, need, _) = rules_for(&["env", "CI=1", "yarn", "test"]).unwrap();
        assert_eq!(keys, "env");
        assert_eq!(need.as_deref(), Some("slots=2 (\"env\" in s)"));
    }
}
