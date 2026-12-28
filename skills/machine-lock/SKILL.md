---
name: machine-lock
description: Run builds, test suites and benchmarks through `machine-lock`, the queue that all agents on this machine share. Use before you start a heavy command, when an answer is a job number or exit status 75, or when commands wait long while the machine stands idle.
---

# machine-lock

A **heavy** command keeps several cores busy or runs for more than some ten seconds: builds, test suites,
type checks of a whole project, benchmarks. Start each one as a job, and the queue runs as many at once,
of all agents, as the machine carries:

    machine-lock run cargo test

Everything light you run directly. So does a server that stays up, which would keep its place forever.

Before an ordinary build or test, including a batch script, omit `--exclusive`. Reserve cores and
memory with `--use` and use the same `--lock-path` on every writer to shared outputs. Isolate only
timing or tests that require it. Check `machine-lock explain` for fixed worker counts above the
budget or inside exclusive builds. Use `MACHINE_LOCK_JOBS` instead of a fixed `-j` count.

When delegating to a subagent, pass on the queue rules, scope and output paths. Claude Code and
Codex also receive a reminder on `SubagentStart`. Give an explicit `--reason` for isolation.
With `queue.reason_after` enabled, an exclusive command needs it unless a supervised runtime
limit is shorter. Split independent measurements into short batches. If `run` or `wait` warns
on stderr about a blocked peer, check external workers and use `machine-lock insights` to review
possible serial measurements. A missing CPU peak still permits a warning based on the average.
Never size a reservation from that average alone. Leave other sessions' jobs alone.

## Run a job

1. **Start it so that you are called when it ends.** In Claude Code and Antigravity that is a background
   command. In Codex, let the call go on after its first answer and wait with an empty `write_stdin` and
   the longest `yield_time_ms`, 300000. With any other tool, start it in the foreground with the longest
   time limit that the tool takes.
2. **Go on with other work.** The call answers by itself when the job has ended. Independent jobs you
   start all at once, and the queue puts them in order.
3. **Read the answer.** You have a result when it says `passed`, `failed`, `cancelled` or `gave up`. After
   `interrupted` nobody knows it, and parts may still run: look at `machine-lock status` first. If the call
   was cut off, or ended with status 75, the job still goes on: get its answer with `machine-lock wait ID`,
   started like in step 1. The first line of `run` has the ID, and so has `machine-lock status --recent`.
4. **Before you mend what failed**, read `While it ran`. With a load of twice the cores or more, or with less
   than a few GB of disk, a time limit or a write may have failed and not the code: make room first,
   then retry only the failed test.
5. **When a line says what the job `asked for` and `used`**, correct the rule as it says in the same piece of
   work, and commit it with that, or tell your user where the project wants no other changes. Leave the rule
   if a compiler server, a build daemon or Docker does the work: their cores are not in the number.

For a script, use `run --json` or `wait --json`. A usage error returns status 2 and one object with
a null `id`. Read `reason` and correct the call.

## Give it the plain command

- **Output.** Let the call print straight to you, without `| tail` or `| grep`, which would get only the
  answer. That is about twenty lines: the ID, the lines that name the error, and the exit status is that of
  the job. All the rest is kept, so search it with `machine-lock log ID | grep …` instead of running the
  command again. If a file or another program needs the whole output, leave out `run`:
  `machine-lock pg_dump app > app.sql`. In a pipeline put it in front of the first command with a rule
  that needs a place. If another stage has `--use none`, queue the whole pipeline in a foreground
  shell instead. Its parts can then share one place and avoid waiting for each other forever.
  The hook recognizes a call inside a shell command. A mention in a comment or message does not count.
- **Build jobs.** Write no number of your own. Cargo, `cmake --build` and `pytest -n auto` find theirs in the
  environment, as a share of the machine. Others, such as make, Ninja, Jest, Vitest, Playwright and Gradle, need
  it as an argument: `machine-lock run sh -c 'make -j"$MACHINE_LOCK_JOBS"'`.
- **Several steps** that belong together are one job: `machine-lock run sh -c 'make && make test'`.
- **Shared build folder.** Give every writer the same exact path, as in
  `machine-lock run --lock-path target cargo test`. Repeat for more paths. Nested calls share the
  outer locks. A parent path does not lock its children.
- **Before tuning**, run `machine-lock insights` for usable and rejected samples, exclusive runs
  that held others back and available RAM over the last day. Matching Git worktree folders share
  history. Use `machine-lock insights --json` for all groups and readings. Keep timed tests isolated.
- **Low available RAM.** If `pressure.min_free_memory` is set, leave a waiting job in the queue.
  With `adaptive.enabled`, check learned reservations with `machine-lock explain cargo test`.
  Explicit resource requests take precedence. Both features are off by default.
- **A server that a test needs** starts and ends inside the job of the test. As a job of its own it
  keeps its place, and an `--exclusive` test waits for it forever.
- **A script that calls `machine-lock` for its own parts** asks for nothing itself:
  `machine-lock run --use none scripts/verify`.
- **A result that is a time**, such as a benchmark, needs the machine alone, however short it is:
  `machine-lock run --exclusive --reason "measure latency" cargo bench`. Meanwhile all other heavy work waits, so builds and ordinary
  tests leave that option out.
- **A script or batch file of your own** hides from the rules what it starts, so say what that needs:
  `machine-lock run --use cores=4 sh /tmp/build.sh`.
- **A command that waits for a service**, such as a review by another model, does not load the machine:
  `machine-lock run --use none --run-limit 20m codex exec …`. You still get one answer at its end.
- **A command that may hang**, such as a test that waits for a server, gets a limit, or it keeps its place
  from everybody: `machine-lock run --run-limit 10m npm test`.
- **A job that has to outlive you**, because your own run ends before the job does, as headless runs do:
  `machine-lock run --outlive-session --answer-in 0s npm test`. Whoever comes next calls `wait` with its ID.
- **A command that asks questions** needs your terminal: `machine-lock npm init`, without `run`.

## The others

`machine-lock status` shows what runs and what waits, and why. A job that you no longer need goes on, and
keeps the others waiting, even after you stopped the call that waits for it: `machine-lock cancel ID`.

The jobs of other agents are somebody's work, so cancel only those that you started. If one of theirs has been
`silent` for far longer than such a command ever is, it may hang: tell your user, who can decide on
`cancel --force`.

If jobs wait long while the machine stands idle, if tests fail only beside others, or if you set up a
project that has no `.machine-lock.toml`, read [TUNING.md](TUNING.md).

If there is no `machine-lock` on this machine, run the command directly and tell your user that
https://github.com/mateusz28011/machine-lock says how to install it. If `machine-lock --help` lacks something
that you read here, the program is older than this skill: tell your user to call `machine-lock update`, or
to install it once more if `--help` lacks that too.
