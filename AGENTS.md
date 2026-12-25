# Working on machine-lock

[README.md](README.md) says what it does, [docs/reference.md](docs/reference.md) the rest.

## Check

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings
    cargo test

The tests use pools in temporary directories, never the pool of the machine. They never prove an order by
sleeping: they wait for a file or for a report. GitHub tests Linux on every pull request. For macOS and
Windows run `gh workflow run ci.yml --ref <branch>`, and do so for every change to `run_*.rs`, `job/` or
`ledger.rs`: processes, signals and file locks differ on each system.

Run `cargo test` without `&` behind it: such a command gets no Ctrl-C, and the tests about it fail.

## Rules

- **One behaviour, four texts.** A change to a command, option, exit status, setting or answer changes
  `--help` in `src/main.rs`, `README.md`, `docs/reference.md` and `skills/machine-lock/` in the same commit.
  `tests/cli/documents.rs` runs the commands that they show. Whether the sentences are still true, you
  have to read.
- **The reader of every message is an agent** that has seen nothing else. Say what is so and what to call
  next, in as few words as possible.
- **Nothing is fixed.** A number, an order or a list that somebody could want different is a setting.
- **Any process can be killed at any moment.** What a dead one leaves is found out from file locks of the
  system, never from a clock or a process id alone.
- **It is public.** No names of private projects, machines or people, in examples and tests too.

## Parts

`schedule.rs` decides who starts, as a function of plain data. `ledger.rs` keeps the files of the pool so
that any process can be killed at any moment. `pool.rs` is what a program uses to get a place.
`run_unix.rs` and `run_windows.rs` run the command. `job/` is all of `run`, `wait`, `log` and `cancel`: a
supervisor, which is started apart from its caller, has the job's place, its command and its folder
`jobs/ID` in the pool, and `run` and `wait` only look at that. For each command there is a file
`requests/ID.lease` in the pool that is locked for as long as the command waits or runs, and a record
`requests/ID.json`.

What a job uses goes from `Group::spent` in `job/unix.rs` and `job/windows.rs` to `job/usage.rs`, which makes
means and peaks of it. `job/advice.rs` decides from plain data whether to say something, and `job/tune.rs`
collects that data from the kept jobs and writes the text. Prefer silence there: agents do what they read.

`rules.rs` finds the rule of a command, for `run`, `explain` and the hook alike. `shell.rs` reads for it
which commands a text starts. `hook.rs` answers the programs of agents. The repository is itself the plugin
that calls it, in three forms: `.claude-plugin/` with `hooks/hooks.json` for Claude Code and Codex, and
`.antigravity-plugin/` with `hooks.json` for Antigravity. All three take `skills/`. After a change to them
run `claude plugin validate .` and `agy plugin validate .`; both warn about the files of the others. Codex
asks all its users to trust the hook again when its line in `hooks/hooks.json` changes.

## Release

Set the version in `Cargo.toml` (`cargo check` writes it to `Cargo.lock`) and in the `plugin.json` of
`.claude-plugin/` and `.antigravity-plugin/`, merge that, and push a tag of the same name, such as `v0.2.0`.
`release.yml` tests, builds and publishes it.
