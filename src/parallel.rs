//! Advisory checks for commands whose parallelism or isolation can be seen in their arguments.

use crate::shell::{self, Language, Step};

const MAX_WRAPPERS: usize = 8;

#[derive(Default)]
struct Analysis {
    exclusive: bool,
    build_or_test: bool,
    opaque: bool,
    timing: bool,
    warnings: Vec<String>,
}

pub fn warnings(words: &[String], exclusive: bool, jobs: u64) -> Vec<String> {
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let mut analysis = Analysis {
        exclusive,
        ..Analysis::default()
    };
    analysis.inspect(&words, jobs, 0);
    if exclusive && !analysis.timing && (analysis.build_or_test || analysis.opaque) {
        analysis.warnings.push(
            "exclusive build or test: keep --exclusive when timing or isolation requires it. For ordinary work, reserve cores and memory with --use and shared output paths with --lock-path on every writer.".into(),
        );
    }
    analysis.warnings
}

/// Reads bounded script text supplied by the caller. Each line stands on its own.
pub fn script_warnings(text: &str, jobs: u64, exclusive: bool) -> Vec<String> {
    let mut analysis = Analysis {
        exclusive,
        ..Analysis::default()
    };
    for line in text.lines() {
        let line = line.trim_start().trim_start_matches('@').trim_start();
        let first = line.split_whitespace().next().unwrap_or_default();
        if first.eq_ignore_ascii_case("rem") || first.starts_with("::") {
            continue;
        }
        analysis.inspect_text(line, Language::Sh, jobs, 0);
    }
    analysis.warnings
}

impl Analysis {
    fn inspect(&mut self, words: &[&str], jobs: u64, depth: usize) {
        if depth == MAX_WRAPPERS {
            return;
        }
        let Some((program, args)) = words
            .iter()
            .position(|word| shell::assignment(word).is_none())
            .and_then(|start| words[start..].split_first())
        else {
            return;
        };
        let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
        let program = program.to_ascii_lowercase();
        let is_script = program.ends_with(".cmd");
        let program = program.trim_end_matches(".exe").trim_end_matches(".cmd");

        match program {
            "time" | "hyperfine" | "perf" | "criterion" => {
                self.timing = true;
                return;
            }
            "env" | "command" | "exec" | "rtk" | "npx" => {
                let mut args = args;
                if (program == "rtk" && args.first() == Some(&"proxy"))
                    || (program == "npx" && args.first() == Some(&"-y"))
                    || args.first() == Some(&"--")
                {
                    args = &args[1..];
                }
                self.inspect(args, jobs, depth + 1);
                return;
            }
            "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" => {
                // A combined short option such as -lc is common in agent calls.
                if let Some(text) = args
                    .iter()
                    .take_while(|arg| arg.starts_with('-'))
                    .position(|arg| {
                        arg.strip_prefix('-').is_some_and(|flags| {
                            !flags.starts_with('-') && flags.contains('c') && !flags.contains('n')
                        })
                    })
                    .and_then(|place| args.get(place + 1))
                {
                    self.inspect_text(text, Language::Sh, jobs, depth + 1);
                } else {
                    self.opaque = true;
                }
                return;
            }
            "pwsh" | "powershell" => {
                if let Some(text) = args
                    .iter()
                    .position(|arg| {
                        arg.eq_ignore_ascii_case("-command") || arg.eq_ignore_ascii_case("-c")
                    })
                    .and_then(|place| args.get(place + 1))
                {
                    self.inspect_text(text, Language::PowerShell, jobs, depth + 1);
                } else {
                    self.opaque = true;
                }
                return;
            }
            "cmd" => {
                match args.iter().position(|arg| {
                    arg.eq_ignore_ascii_case("/c") || arg.eq_ignore_ascii_case("/k")
                }) {
                    Some(place) if place + 2 == args.len() => {
                        self.inspect_text(args[place + 1], Language::Sh, jobs, depth + 1)
                    }
                    Some(place) if place + 1 < args.len() => {
                        self.inspect(&args[place + 1..], jobs, depth + 1)
                    }
                    _ => self.opaque = true,
                }
                return;
            }
            "python" | "python3" | "py" => {
                self.opaque = true;
                return;
            }
            _ if is_script
                || [".bat", ".ps1", ".sh", ".py"]
                    .iter()
                    .any(|suffix| program.ends_with(suffix)) =>
            {
                self.opaque = true;
                return;
            }
            _ => {}
        }

        if matches!(program, "npm" | "pnpm" | "yarn")
            && let ["exec", rest @ ..] = args
        {
            let rest = rest.strip_prefix(&["--"]).unwrap_or(rest);
            self.inspect(rest, jobs, depth + 1);
            return;
        }

        let args = args.split(|arg| *arg == "--").next().unwrap_or_default();
        let subcommand = args
            .iter()
            .find(|arg| !arg.starts_with(['-', '+']))
            .copied();
        let options = match program {
            "cmake" if args.first() == Some(&"--build") => &["-j", "--parallel"][..],
            "ctest" => &["-j", "--parallel"],
            "make" | "gmake" | "ninja" => &["-j", "--jobs"],
            "cargo" if matches!(subcommand, Some("bench")) => {
                self.timing = true;
                return;
            }
            "cargo"
                if matches!(
                    subcommand,
                    Some("build" | "test" | "check" | "clippy" | "doc" | "b" | "t" | "c")
                ) =>
            {
                &["-j", "--jobs"]
            }
            "vitest" | "jest" if matches!(subcommand, Some("bench")) => {
                self.timing = true;
                return;
            }
            "vitest" | "jest" | "playwright" => &["--maxWorkers", "--workers"],
            "msbuild" => &["/m:", "/maxcpucount:"],
            "npm" | "pnpm" | "yarn" | "bun" => {
                let script = match args {
                    ["run" | "run-script", script, ..] => *script,
                    [script, ..] => *script,
                    [] => return,
                };
                if script == "bench" || script == "benchmark" || script.starts_with("bench:") {
                    self.timing = true;
                } else if ["build", "test", "lint", "typecheck", "check", "verify"]
                    .iter()
                    .any(|task| {
                        script == *task
                            || script
                                .strip_prefix(*task)
                                .is_some_and(|rest| rest.starts_with(':'))
                    })
                {
                    self.build_or_test = true;
                }
                return;
            }
            _ => return,
        };
        self.build_or_test = true;
        if jobs == 0 {
            return;
        }
        if let Some(count) = fixed_count(args, options)
            .filter(|count| *count > jobs || (self.exclusive && *count > 0))
        {
            let warning = if count <= jobs {
                format!(
                    "hard-coded parallelism: {program} requests {count} jobs. Use MACHINE_LOCK_JOBS if you switch to a shared budget."
                )
            } else {
                format!(
                    "hard-coded parallelism: {program} asks for {count} jobs, but machine-lock supplies {jobs}. Use MACHINE_LOCK_JOBS or request more cores explicitly."
                )
            };
            if self.warnings.len() < 3 && !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
    }

    fn inspect_text(&mut self, text: &str, language: Language, jobs: u64, depth: usize) {
        let Some(steps) = shell::read(text, language) else {
            self.opaque = true;
            return;
        };
        for step in steps {
            if let Step::Command(call) = step {
                let words: Vec<_> = call.words.iter().map(|word| word.text.as_str()).collect();
                self.inspect(&words, jobs, depth);
            }
        }
    }
}

/// A later flag supersedes an earlier flag, even if its value is a shell variable.
fn fixed_count(args: &[&str], flags: &[&str]) -> Option<u64> {
    let mut fixed = None;
    for (place, arg) in args.iter().enumerate() {
        for &flag in flags {
            let Some(suffix) = arg.strip_prefix(flag) else {
                continue;
            };
            let value = match suffix {
                "" if flag.ends_with(':') => continue,
                "" => args.get(place + 1).copied().unwrap_or_default(),
                value if flag.ends_with(':') => value,
                value if value.starts_with('=') => &value[1..],
                value
                    if flag == "-j"
                        && value.starts_with(|c: char| c.is_ascii_digit() || c == '$') =>
                {
                    value
                }
                _ => continue,
            };
            fixed = value.parse::<u64>().ok();
        }
    }
    fixed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnose(args: &[&str], exclusive: bool, jobs: u64) -> Vec<String> {
        warnings(
            &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
            exclusive,
            jobs,
        )
    }

    #[test]
    fn recognized_tools_warn_for_a_fixed_count_above_the_budget() {
        for args in [
            &["cargo", "+stable", "test", "--jobs=12"][..],
            &["cmake", "--build", "Builds", "--parallel", "12"],
            &["CTEST.EXE", "-j12"],
            &["C:\\tools\\ninja.exe", "-j", "12"],
            &["npx", "vitest", "run", "--maxWorkers=12"],
            &["pnpm", "exec", "vitest", "run", "--maxWorkers=12"],
            &["cmd.exe", "/c", "cmake --build out -j12"],
            &["rtk", "proxy", "make", "-j", "12"],
        ] {
            let found = diagnose(args, false, 4);
            assert_eq!(found.len(), 1, "{args:?} {found:?}");
            assert!(found[0].contains("12 jobs"));
            assert!(found[0].contains("supplies 4"));
            assert!(diagnose(args, false, 12).is_empty());
        }
    }

    #[test]
    fn shell_checks_find_commands_and_skip_variables_and_data() {
        let text =
            "echo 'make -j99'; cmake --build out -j 12 && cargo test -j \"$MACHINE_LOCK_JOBS\"";
        let found = diagnose(&["bash", "-lc", text], false, 4);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("cmake asks for 12"));
        assert!(diagnose(&["cargo", "test", "--", "-j12"], false, 4).is_empty());
        assert!(diagnose(&["ninja", "-j12", "-j", "4"], false, 4).is_empty());
        assert!(
            diagnose(
                &["sh", "-c", "make -j12 -j \"$MACHINE_LOCK_JOBS\""],
                false,
                4
            )
            .is_empty()
        );
    }

    #[test]
    fn exclusive_hints_are_conditional_and_skip_explicit_benchmarks() {
        for args in [
            &["cargo", "test"][..],
            &["cmd.exe", "/c", "verify.bat"],
            &["sh", "-c", "cd app && npm run build"],
        ] {
            let found = diagnose(args, true, 8);
            assert_eq!(found.len(), 1);
            assert!(found[0].contains("--lock-path"));
        }
        assert!(diagnose(&["cargo", "bench"], true, 8).is_empty());
        assert!(diagnose(&["cmd.exe", "/c", "cargo", "bench"], true, 8).is_empty());
        assert!(diagnose(&["sh", "-c", "cargo build && cargo bench"], true, 8).is_empty());
        assert!(
            diagnose(
                &["pwsh", "-Command", "cargo build; hyperfine cargo"],
                true,
                8
            )
            .is_empty()
        );
    }

    #[test]
    fn batch_style_lines_are_checked_without_reading_comments_or_echoes() {
        let text = "@echo off\r\nREM ninja -j48\r\n:: ninja -j48\r\n@cmake --build out -j 12 || exit /b 1\r\necho ctest -j48\r\n";
        let found = script_warnings(text, 4, false);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("cmake asks for 12"));
    }
}
