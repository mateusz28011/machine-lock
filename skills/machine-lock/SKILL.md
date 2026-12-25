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

## Run a job

1. **Start it in the background** if your shell tool tells you when a background command has ended.
   If it does not, start it in the foreground with the longest time limit that the tool takes.
2. **Go on with other work.** The call answers by itself when the job has ended. Independent jobs you
   start all at once, and the queue puts them in order.
3. **Read the answer.** You have a result when it says `passed`, `failed` or `cancelled`. If the call was
   cut off, or ended with status 75, the job still goes on: get its answer with `machine-lock wait ID`,
   started like in step 1. The first line of `run` has the ID, and so has `machine-lock status --recent`.

## Give it the plain command

- **Output.** Let the call print straight to you, without `| tail` and without `> file`. The answer is
  about twenty lines: the ID, the lines that name the error, and the exit status is that of the job. All
  the rest is kept, so search it with `machine-lock log ID | grep …` instead of running the command again.
- **Build jobs.** Builds find their number of jobs in the environment, as a share of the machine. Leave
  out `-j`. A tool that needs it as an argument gets it with
  `machine-lock run sh -c 'make -j"$MACHINE_LOCK_JOBS"'`.
- **Several steps** that belong together are one job: `machine-lock run sh -c 'make && make test'`.
- **A script that calls `machine-lock` for its own parts** asks for nothing itself:
  `machine-lock run --use none scripts/verify`.
- **A result that is a time**, such as a benchmark, needs the machine alone, however short it is:
  `machine-lock run --exclusive cargo bench`.
- **A command that may hang**, such as a test that waits for a server, gets a limit, or it keeps its place
  from everybody: `machine-lock run --run-limit 10m npm test`.
- **A command that asks questions** needs your terminal: `machine-lock npm init`, without `run`.

## The others

`machine-lock status` shows what runs and what waits, and why. The jobs of other agents are somebody's
work: cancel only IDs that you started.

If jobs wait long while the machine stands idle, if tests fail only beside others, or if you set up a
project that has no `.machine-lock.toml`, read [TUNING.md](TUNING.md).

If there is no `machine-lock` on this machine, run the command directly and tell your user that
https://github.com/mateusz28011/machine-lock says how to install it. If `machine-lock --help` lacks something
that you read here, the program is older than this skill: tell your user to call `machine-lock update`.
