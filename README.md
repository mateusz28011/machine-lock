# machine-lock

Many coding agents work on one machine, and each of them starts builds and tests. `machine-lock` is the
queue between them: put `machine-lock run` in front of a heavy command, and as many run at once as you
allow, whichever project, terminal or script started them.

    machine-lock run cargo test                     # beside others, as many as there are slots
    machine-lock run --use cores=6 ./gradlew test   # beside others, as long as 6 cores are free
    machine-lock run --lock-path target cargo test  # one build at a time in this target directory
    machine-lock run --exclusive --reason "measure latency" cargo bench        # with no other load on the machine
    machine-lock status                             # what runs, what waits, and why

- **Nobody polls.** The call answers when the job has ended, with a few lines instead of the whole output.
- **A call that is cut off loses nothing.** The job goes on, and `machine-lock wait` gets its answer.
- **Nothing is fixed.** How many run at once, who goes first and what a command needs are settings. Any
  number, and any resource that you give a name.
- **One small program** for macOS, Linux and Windows, without a daemon.

## Install

On macOS and Linux:

    curl -fsSL https://github.com/mateusz28011/machine-lock/releases/latest/download/install.sh | sh

On Windows:

    powershell -c "irm https://github.com/mateusz28011/machine-lock/releases/latest/download/install.ps1 | iex"

Then once, for Claude Code, Codex and Antigravity, whichever of them you have:

    machine-lock setup

`machine-lock update` gets the newest version, for them too.

The installer needs no rights of an administrator, and compares the checksum. To choose the folder, or to
build it yourself, see [the reference](docs/reference.md#install-update-and-remove).

## Tell your agents

`machine-lock setup` gives them a plugin with two parts:

- A [skill](skills/machine-lock/SKILL.md) teaches an agent when to use the queue, how to get its answers, and
  how to tune it.
- A [hook](docs/reference.md#the-hook) refuses a heavy command that the agent starts without `machine-lock`, and
  tells it what to call instead. Heavy is what has a [rule](#say-what-a-command-needs); everything else passes.
  A mention of `machine-lock` in a quoted message or comment does not queue a pipeline stage.
  Claude Code and Codex subagents receive queue and isolation guidance at startup.
  Codex asks once, at its next start, whether you trust the hook, and does not run it before that.

For other agents there is the skill alone:

    npx skills add mateusz28011/machine-lock --global

Without skills, put this into `AGENTS.md`, or whatever file your agents read:

```markdown
Run builds, tests and other heavy commands with `machine-lock run <command>`, in the background if you
can: it answers when the job has ended. If the call is cut off or ends with status 75, call
`machine-lock wait <number>`; `machine-lock status --recent` has the number. Write no job counts of your
own: Cargo, CMake and `pytest -n auto` find theirs, and others get it with
`machine-lock run sh -c 'make -j"$MACHINE_LOCK_JOBS"'`. For a command that asks questions, leave out `run`.
```

## What a job answers

    $ machine-lock run cargo test
    job 2 running · if this call is cut off: machine-lock wait 2
    job 2 failed · exit 101 · waited 0s · ran 1s
       Compiling api v0.1.0
        Finished test profile in 1.02s
    running 3 tests
    test parses_a_time ... FAILED
    ---- parses_a_time stdout ----
    thread 'parses_a_time' panicked at src/lib.rs:41:5:
    assertion `left == right` failed
    test result: FAILED. 2 passed; 1 failed
    While it ran: load 9 on 12 cores · 212 GB of disk free
    Log: machine-lock log 2

The first line comes at once, the rest when the command has ended. For a command that failed you get the
end of its output, before that the first lines that name an error, and what the machine was like: a test
that ran out of time beside others, or out of disk, may be fine alone. For a command that passed, only the
last line. If there is no room yet, the job waits, says why, and starts by itself:

    $ machine-lock run --use cores=6 npx vitest run
    job 6 waiting · 1 ahead · needs cores=6, 4 of 12 free · in the way: 3 (4m), 4 (1m) · starts by itself · if this call is cut off: machine-lock wait 6
    job 6 running
    job 6 passed · waited 3m 18s · ran 41s
    Log: machine-lock log 6

From there on:

    machine-lock wait 6               # the same answer again, or the first one after a cut-off call
    machine-lock log 6 --tail 100     # more of the output, or all of it without --tail
    machine-lock cancel 6             # stop the job; one of another session only with --force
    machine-lock status --recent      # find a job whose number is lost

For scripts, `run --json` and `wait --json` print one object on stdout. Even a usage error gives a
`reason` and a null `id` with exit status 2.

A job ends with the session that started it, so that nothing runs on for nobody. `machine-lock explain
run <command>` says which process that is, and `--outlive-session` lets the job go on without it.

Three options sound alike:

| Option | Meaning |
|---|---|
| `--timeout 5m` | gives up if the job has not started after 5 minutes: status 124 |
| `--run-limit 5m` | ends the job when it has run for 5 minutes, so that one that hangs does not keep its place: status 1 |
| `--answer-in 5m` | answers after 5 minutes at the latest, and the job goes on: status 75 |

After status 75 a shell would skip what follows `&&`, so put commands that belong together into one job:

    machine-lock run sh -c 'cmake --build build && ctest --test-dir build'

## Say what a command needs

A file `.machine-lock.toml` in the repository says it once, for everybody who works there:

```toml
[commands]
"cargo bench" = "--exclusive"
"pytest tests/timing" = "--exclusive"
"./gradlew" = "--use cores=6,memory=8"
```

The words are the first ones of the command, as you type them. The rule also counts if something else only
starts the command, as in `CI=true cargo bench`, `timeout 900 cargo bench` or `sh -c 'cd api && cargo bench'`,
and one for `vitest` or `pytest` also for `npx vitest` and `uv run pytest`. A script has its rule by its path
in the repository, however you call it. On a machine that has less than a rule asks for, the command takes all
there is. [How rules are compared](docs/reference.md#rules-for-commands)

A command that nobody says anything about asks for one slot, and with it takes that share of the cores: one of
two slots on twelve cores is six of them. One that asks for `cores=6` takes six cores and no slot; for both,
write `--use cores=6,slots=1`. A script that puts `machine-lock` in front of its own parts asks for nothing
itself: `"scripts/verify" = "--use none"`. This exemption covers only that script. A command beside it
with just a priority still needs its usual place. If a pipeline combines such a script with a heavy
command, run the whole pipeline in one shell under `machine-lock` so they share a place.

These are budgets: `machine-lock` adds them up and does not limit what a command really takes. But it
measures that, and if a job asks for far more or far less than it uses, time and again, its answer says what
to write instead:

    It asked for cores=6 and used at most 1.9 cores, like the 4 before: write --use cores=2 for "npm test" in .machine-lock.toml

`machine-lock usage` shows the same for all commands at once. [What is measured](docs/reference.md#what-a-command-uses)

Give every writer of the same directory the same `--lock-path`. Paths are relative to the command's
working directory. Repeat the option to reserve several paths together. A parent and its subdirectory
are different locks. Only commands in this pool that ask for the lock take part.

Two optional settings help when builds compete for RAM or CPU:

    machine-lock set pressure.min_free_memory 4GB   # pause new load below 4 GB available
    machine-lock set adaptive.enabled true          # learn from successful measured jobs

Both are off by default. After five suitable runs of the same command in the same project folder, adaptive
mode reserves a slot and the measured CPU and memory peaks plus 25%, rounded up. Explicit resource
requests win. Check the choice with `machine-lock explain cargo test`.

Matching folders in linked Git worktrees share measurements, even after a worktree is removed.
Different packages and repositories stay separate. Use `machine-lock insights` to see which samples
count, why others were skipped, and how low available RAM fell during queue checks in the last day.
It also flags repeated exclusive runs that left room for waiting jobs. Keep benchmarks isolated.
`machine-lock insights --json` includes all groups and timestamped RAM readings.

### Keep long measurements from blocking the queue

Set `machine-lock set queue.reason_after 5m` to require `--reason` for exclusive reservations
without a runtime limit or with a limit of at least five minutes. This check is off by default.
Use a short explanation such as `--reason "measure latency without interference"`. Give ordinary
builds a shared budget and split independent measurements into smaller batches.

While you are attached, `run` and `wait` warn once on stderr if your job uses less than half its
reserved cores and blocks another job past `queue.warn_after`. Check `machine-lock insights`
for possible serial measurements after a job ends. A missing CPU peak still permits warnings
based on the measured average. Adaptive budgets still require both peaks. Warnings never stop a running job.

## Say what the machine has

    machine-lock settings                         # every setting, its value and where it comes from
    machine-lock set slots 20                     # how many ordinary commands run at once
    machine-lock set resources.licenses 500       # a resource of your own: any name, any whole number
    machine-lock set queue.order fair             # first the project with the fewest commands running
    machine-lock set queue.max_passed 20          # how many may pass a command that does not fit yet
    machine-lock set slots 0                      # pause: what runs goes on, what waits keeps its place

Settings apply to everyone. By default there is one slot per six cores. Up to five competing
commands may pass an earlier one. Among equals, jobs that took at most 30 seconds in at least
three matching successful runs get preference. Set `queue.short_below` to `none` to disable it.
After five minutes of waiting, `machine-lock status` flags delays, exclusive blockers and signs
of unused capacity. Set `queue.warn_after` to change this threshold or `none` to silence warnings.

Use `machine-lock explain` before reserving the whole machine for a build. It flags unnecessary
isolation and fixed worker counts that may override the budget, including in local batch files.
The command and its reservation stay as requested.

While a
command runs, macOS and Windows do not fall asleep by themselves. Each command finds in
`MACHINE_LOCK_JOBS`, `CARGO_BUILD_JOBS` and `CMAKE_BUILD_PARALLEL_LEVEL` how many jobs to start: the cores that
it asked for by number, or else twice its share of them, because builds seldom keep all their jobs busy.
[All settings](docs/reference.md#settings)

## In the foreground

Without the word `run`, a command keeps your terminal, its input and output, and its exit status:

    machine-lock git rebase --interactive main

## Good to know

- When upgrading from 0.3.x, let the queue drain and update every caller. The first write upgrades
  the pool to format 2. Older versions then refuse to use it.
- It knows only the commands that were started with it.
- Each user has a queue of their own, unless you [share one](docs/reference.md#the-pool).
- The command line and the output of a job are written to disk: keep passwords out of both. Nothing limits
  the output while the job runs.
- `cancel` ends the process group of the job, or its job object on Windows. A process that has left the
  group lives on.
- The pool has to be on a local disk.

Options, exit statuses, variables and what happens when something is killed: [reference](docs/reference.md).

## License

[MIT](LICENSE)
