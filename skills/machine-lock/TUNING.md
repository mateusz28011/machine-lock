# Tune the queue

A command asks for resources, and the pool has so much of each. Tuning is making both numbers true.

## 1. Measure

    machine-lock insights                    # learned estimates, rejected jobs, exclusive advice and RAM history
    machine-lock usage                       # what each command asked for and used, how long it waited, what to write
    machine-lock status --recent             # what runs and waits, and the last jobs
    machine-lock explain run cargo test      # what this command asks for, and who says so
    machine-lock settings                    # what there is

A command that is not in the list you run once with `machine-lock run`; the line about what to write needs
three jobs. You are done when you can name the resource that the waiting jobs lack, and how much of it they
would really use.

In `insights`, compare the last request with the estimate. Matching package directories in linked
worktrees contribute to the same estimate. Explicit rules still win. Before replacing `--exclusive`,
check whether the result depends on timing or a shared output. Reserve that output on every writer.
With the RAM threshold enabled, `machine-lock insights --json` has up to one reading per minute of
queue activity from the last 24 hours. An idle period has no readings.

The numbers are those of the job's own processes. Judge these cases yourself:

- **Something else works for it**, such as Docker, a Gradle daemon or `sccache`: the numbers are too low.
  Count what that takes, and keep the rule.
- **It hardly used a core** and nothing works for it: it waits for a service, so take away its cores and
  leave the rest, such as `gpu=1`. With nothing left that is `--use none`.
- **It keeps more cores busy than it asks for:** first give the tool its number, as in
  `sh -c 'npx vitest run --maxWorkers="$MACHINE_LOCK_JOBS"'`. The same goes for Playwright (`--workers`),
  Gradle (`--max-workers`), make and Ninja (`-j`), `go test` (`-p`) and `xcodebuild` (`-jobs`). Raise `cores`
  only if that is not possible.
- **The jobs in the list were small**, such as builds with little to compile: a build gets as many jobs as
  it asks for, so ask for what the big one can use. One that waited for the lock of another build, as in
  Cargo's `Blocking waiting for file lock`, looks small too.
- **The calls had more words than the rule**, such as one test file of a suite: the list has their numbers, but
  they say nothing about the whole. Run the plain command three times, or write a rule for the longer words.
- **It had the machine alone:** keep that if its results are times. If only a few are, split it as in step 2.

## 2. Say what the command needs

This is a fact about the project, so it comes first. Write it to `.machine-lock.toml` in the root of the
repository, and every agent there runs the plain command from then on:

```toml
[commands]
"npm test" = "--use cores=1"
"./gradlew" = "--use cores=6,memory=8"
"cargo bench" = "--exclusive"
```

The words are the first ones of the command, as agents type it. Variables, `env`, `timeout 900`, `bash`,
`sh -c`, `npx`, `uv run` or `python -m` in front change nothing, and a script goes by its path in the repository.
What you write **replaces** the slot that a command asks for by default. A slot counts as its share of the
cores, such as six of twelve with two slots, so jobs with `cores=1` fit in where another slot does not. Write
what the command can use, not what this machine has: on a smaller one it takes all there is.

`pnpm run test` has the rule of `pnpm test`, and so with `npm` and `yarn`. Options between the words make other
words: `pnpm test`, `pnpm -r test` and `pnpm -C web test` need a line each, and so does
`pytest -x tests/timing` beside `pytest tests/timing`. `machine-lock explain run <command>` says whether a rule
counts.

| What you see | What to write |
|---|---|
| Jobs wait for a slot, and each uses little of the machine | `--use cores=N` with the number under `used at most`, rounded up |
| Side by side everything crawls, or the memory runs out | `--use cores=N,memory=N` for the big ones |
| A result is a time, or a test fails only beside others | `--exclusive` for that command alone |
| Two commands fight over a port, a device, a licence | `machine-lock set resources.simulator 1`, then `--use slots=1,simulator=1` for both |
| Two builds use one build folder, such as `target` or `.next` | `--lock-path target` or `--lock-path .next` on every writer |
| Containers fill the memory of the machine that Docker runs in | `machine-lock set resources.docker 8` for the GB that it has, then `--use cores=2,docker=3` |

To pause new load below 4 GB available, set `pressure.min_free_memory` to `4GB`. Zero turns it off.
To learn from repeated measured runs, set `adaptive.enabled` to `true`. The defaults are
`adaptive.min_samples = 5` and `adaptive.headroom = 1.25`. An explicit budget wins.

A command that must never run beside the queue needs a rule in any case, if only `--use slots=1`: the hook of
the machine-lock plugin refuses what has a rule and is started without `machine-lock`, and lets everything
else pass. A script that queues for its own parts gets `--use none`, and passes too. Without that its parts
share the one place of the script, and nothing adds them up, so let a script that runs heavy parts side by
side start each of them with `machine-lock run`.

While an exclusive job runs, all other heavy work stands still. So split a suite in which only a few tests
measure time: the script that runs it gets `--use none`, and starts the rest with its `cores` and those few
with `--exclusive`. In one project a minute of such tests kept the whole machine for 25. A suite that takes one
core gets `--use cores=1`, not `--exclusive`. Who holds only a named
thing, such as an agent that keeps a simulator for an hour, does not hold up an exclusive job; so if that
thing works hard, add its `cores`.

Give a server its place only for as long as it is needed, and in the foreground of its job:
`machine-lock run --answer-in 0s --use docker=3,cores=1 docker compose up`, without `-d`, so that `cancel`
ends it. A server that an exclusive test needs starts inside the job of that test, as in
`machine-lock run --exclusive scripts/test-with-server`, or the test waits forever for the place of the server.

## 3. Then the machine

These settings hold for every agent and every project at once, so tell your user the old and the new
value:

| What you see | What to set |
|---|---|
| Ordinary jobs of many projects wait for slots, and half of the cores stand idle | `machine-lock set slots 4` |
| Big jobs start late, because small ones keep passing them | `machine-lock set queue.max_passed 2` |
| One project takes all the places | `machine-lock set queue.order fair` |
| A job that hangs keeps its place | `machine-lock set defaults.run_limit 1h` |
| `load` stays far above the cores in use | nothing yet: a job takes more than it asks for, so correct its rule, or the work was started without `machine-lock`; find out which |

`machine-lock help settings` explains each one.

Calls that your own tool cuts off after ten minutes need no setting: give `run` and `wait` `--answer-in 9m`,
or set `MACHINE_LOCK_ANSWER_IN=9m` in the environment of that tool alone. For everybody it would break
`machine-lock run cargo test && ./deploy`, which stops at the status 75 of a job that is still well.

## 4. Check

`machine-lock explain run <command>` names your rule as the one that counts. Then start several of the
jobs at once: they run side by side, and none runs much longer than alone. If one does, the machine
carries less than you wrote: raise what the command asks for.

### When the queue stalls

Use `machine-lock set queue.reason_after 5m` to require an explanation for long or unbounded
exclusive reservations. Use `none` to restore the default. Keep the timing step isolated and
let separate setup and build jobs share the machine. Check `serial_measurements` in
`machine-lock insights --json` for past jobs that left others waiting.


After `queue.warn_after` (5m), check `machine-lock status` for exclusive blockers, spare capacity
and low average CPU use. Check external workers before lowering a reservation. Review fixed
worker flags in batch files with `machine-lock explain` and use `MACHINE_LOCK_JOBS`.
Jobs with at least three matching successes and a maximum duration up to `queue.short_below`
(30s) get preference within ties, subject to backfill and a finite pass limit. Set either
duration to `none` to turn its feature off.
