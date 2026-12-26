//! The documents and the skill for agents name only commands, options and settings that there are. What they
//! say about them has to be read by somebody.

use std::fs;
use std::path::Path;

use crate::support::Place;

const DOCUMENTS: [&str; 4] = [
    "README.md",
    "docs/reference.md",
    "skills/machine-lock/SKILL.md",
    "skills/machine-lock/TUNING.md",
];

fn read(name: &str) -> String {
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(name));
    // Git may write the files with the line ends of Windows.
    text.expect(name).replace("\r\n", "\n")
}

/// The words of a command, as a shell would see them. Knows quotes, comments and the end at a pipe.
fn words(command: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (vec![], None::<String>, None);
    for character in command.chars() {
        match (quote, character) {
            (Some(open), _) if open == character => quote = None,
            (None, '\'' | '"') => {
                quote = Some(character);
                word.get_or_insert_default();
            }
            (None, ' ') => words.extend(word.take()),
            (None, '#' | '|') if word.is_none() => break,
            _ => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    words
}

/// The arguments of each `machine-lock` that a document shows, in a line of its own or in the text.
/// Without those that only show a form, such as `machine-lock [options]`.
fn commands(text: &str) -> Vec<Vec<String>> {
    let lines = text.lines().filter_map(|line| line.strip_prefix("    "));
    let lines = lines.map(|line| line.strip_prefix("$ ").unwrap_or(line).to_owned());
    // A command in the text can go on in the next line. Every second part is between backticks.
    let spans = text.split("\n\n").flat_map(|part| {
        let part = part.replace('\n', " ");
        let spans: Vec<_> = part
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect();
        spans
    });
    lines
        .chain(spans)
        .filter_map(|command| command.strip_prefix("machine-lock ").map(words))
        .filter(|words| !words.iter().any(|word| word.starts_with('[')))
        .collect()
}

#[test]
fn the_documents_show_only_commands_that_work() {
    let place = Place::new();
    for name in ["cores", "memory"] {
        place.ask(&["set", name, "64"]);
    }
    let help = place.ask(&["--help"]);
    for document in DOCUMENTS {
        let commands = commands(&read(document));
        assert!(commands.len() > 5, "{document}: {commands:?}");
        // First the settings, because another command can use what they add.
        let (settings, others): (Vec<_>, Vec<_>) =
            commands.iter().partition(|words| words[0] == "set");
        for words in settings {
            if words.len() > 1 && words[1] != "NAME" {
                place.ask(&words.iter().map(String::as_str).collect::<Vec<_>>());
            }
        }
        place.ask(&["set", "slots", "2"]);
        for words in others {
            let known = [
                "wait", "log", "cancel", "status", "usage", "priority", "settings", "setup",
                "update", "help",
            ];
            let is_only_named = known.contains(&words[0].as_str()) || words.len() == 1;
            if words[0] == "--help" {
                continue;
            }
            if is_only_named {
                let form = format!("machine-lock {}", words[0]);
                assert!(help.contains(&form), "{document}: {words:?}");
                continue;
            }
            // Everything else starts a program, and `explain` reads it in the same way.
            let start = usize::from(words[0] == "explain");
            let mut asked = vec!["explain"];
            asked.extend(words[start..].iter().map(String::as_str));
            let answer = place.ask(&asked);
            assert!(
                answer.starts_with("asks for "),
                "{document}: {words:?}: {answer}"
            );
        }
    }
}

#[test]
fn the_documents_name_only_options_that_there_are() {
    let place = Place::new();
    let help = place.ask(&["--help"]);
    let known: Vec<_> = help
        .split(|c: char| !(c.is_alphanumeric() || c == '-'))
        .collect();
    // The option that shows the help, and those of other programs in examples.
    let foreign = [
        "--help",
        "--build",
        "--cwd",
        "--dir",
        "--filter",
        "--git",
        "--global",
        "--interactive",
        "--locked",
        "--max-workers",
        "--maxWorkers",
        "--parallel",
        "--part",
        "--prefix",
        "--test-dir",
        "--workers",
    ];
    for document in DOCUMENTS {
        let text = read(document);
        for word in text.split(|c: char| !(c.is_alphanumeric() || c == '-')) {
            let is_option = word.len() > 2 && word.starts_with("--") && !word.starts_with("---");
            if is_option && !foreign.contains(&word) {
                assert!(known.contains(&word), "{document}: there is no {word}");
            }
        }
    }
}

#[test]
fn the_rules_in_the_documents_are_rules() {
    for document in DOCUMENTS {
        let text = read(document);
        for block in text.split("```toml\n").skip(1) {
            let (block, _) = block.split_once("\n```").expect("an end of the block");
            let place = Place::new();
            for name in ["cores", "memory"] {
                place.ask(&["set", name, "64"]);
            }
            // The one block with all settings belongs into the pool, the others into a project.
            let of_the_pool = block.contains("[queue]");
            let file = match of_the_pool {
                true => place.pool.join("settings.toml"),
                false => place.root.join(".machine-lock.toml"),
            };
            fs::write(&file, block).unwrap();
            assert!(
                place.ask(&["settings"]).contains("queue.order"),
                "{document}"
            );
            for line in block
                .lines()
                .filter(|line| !of_the_pool && line.starts_with('"'))
            {
                let (command, _) = line.split_once(" = ").expect("a rule");
                let mut asked = vec!["explain".to_owned()];
                asked.extend(words(command.trim_matches('"')));
                let asked: Vec<_> = asked.iter().map(String::as_str).collect();
                let answer = place.ask(&asked);
                assert!(
                    answer.contains(".machine-lock.toml)"),
                    "{document}: {line}: {answer}"
                );
            }
        }
    }
}

/// Agents find a skill by these two fields, and read further files only if they are there.
#[test]
fn the_skill_can_be_found_and_is_whole() {
    let text = read("skills/machine-lock/SKILL.md");
    let header = text.strip_prefix("---\nname: machine-lock\ndescription: ");
    let (description, body) = header
        .and_then(|text| text.split_once("\n---\n"))
        .expect("a header");
    assert!(
        !description.contains('\n') && description.len() <= 1024,
        "{description}"
    );
    assert!(
        !description.contains(": "),
        "a colon would end the text: {description}"
    );
    for link in body.split("](").skip(1) {
        let (target, _) = link.split_once(')').expect("a link");
        assert!(!read(&format!("skills/machine-lock/{target}")).is_empty());
    }
}
