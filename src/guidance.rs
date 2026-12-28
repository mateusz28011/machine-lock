//! Advice for a command about to run. Never edit its arguments or reservation.
use crate::options::Need;
use crate::settings::Settings;
use crate::{files, parallel, shell};
use std::path::Path;

pub fn warnings(words: &[String], need: &Need, settings: &Settings) -> Vec<String> {
    if !need.is_load() || words.is_empty() {
        return Vec::new();
    }
    let jobs = settings.jobs(need);
    let mut notes = parallel::warnings(words, need.is_exclusive(), jobs);
    let command = shell::name(&words[0].to_ascii_lowercase()).to_owned();
    let mut scripts = vec![&words[0]];
    if command == "cmd"
        && let Some(start) = words
            .iter()
            .position(|w| w.eq_ignore_ascii_case("/c") || w.eq_ignore_ascii_case("/k"))
    {
        let args = &words[start + 1..];
        if let Some(first) = args.first() {
            scripts.push(first);
        }
        for pair in args.windows(2) {
            if pair[0].eq_ignore_ascii_case("call") {
                scripts.push(&pair[1]);
                break;
            }
        }
    }
    for script in scripts {
        let path = Path::new(script);
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd"))
            || script.starts_with(r"\\")
            || script.starts_with("//")
        {
            continue;
        }
        // No interpreter, PATH search, recursive includes or special files.
        if std::fs::symlink_metadata(path).is_ok_and(|d| d.is_file() && d.len() <= 1024 * 1024)
            && let Ok(text) = files::read(path)
        {
            for message in parallel::script_warnings(&text, jobs, need.is_exclusive()) {
                if !notes.contains(&message) {
                    notes.push(message);
                }
            }
        }
    }
    notes
}
