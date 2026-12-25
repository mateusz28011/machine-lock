# Tune the queue

A command asks for resources, and the pool has so much of each. Tuning is making both numbers true.

## 1. Measure

    machine-lock status --recent             # what runs and waits, and how long the last jobs waited and ran
    machine-lock explain run cargo test      # what this command asks for, and who says so
    machine-lock settings                    # what there is

Then see what the command really takes: run it once with `machine-lock run /usr/bin/time -l cargo test`
(`-v` on Linux). User and system time divided by the real time is the number of cores, and the maximum
resident set size is the memory of its biggest process. You are done when you can name the resource that
the waiting jobs lack, and how much of it they would really use.

## 2. Say what the command needs

This is a fact about the project, so it comes first. Write it to `.machine-lock.toml` in the root of the
repository, and every agent there runs the plain command from then on:

```toml
[commands]
"npm test" = "--use cores=1"
"./gradlew" = "--use cores=6,memory=8"
"cargo bench" = "--exclusive"
```

The words are the first ones of the command, as agents type it. What you write **replaces** the slot that
a command asks for by default, so jobs with `cores=1` run side by side until the cores are used up.

| What you see | What to write |
|---|---|
| Jobs wait for a slot, and each uses little of the machine | `--use cores=N` with the measured number |
| Side by side everything crawls, or the memory runs out | `--use cores=N,memory=N` for the big ones |
| A result is a time, or a test fails only beside others | `--exclusive` for that command alone |
| Two commands fight over a port, a device or a licence | `machine-lock set resources.simulator 1`, then `--use slots=1,simulator=1` for both |

While an exclusive job runs, everybody else stands still, and usually already while it waits. Split the few
tests that need it from the rest of the suite.

## 3. Then the machine

These settings hold for every agent and every project at once, so tell your user the old and the new
value:

| What you see | What to set |
|---|---|
| Ordinary jobs of many projects wait for slots, and half of the cores stand idle | `machine-lock set slots 4` |
| Small jobs wait behind a big one | `machine-lock set queue.backfill true` |
| One project takes all the places | `machine-lock set queue.order fair` |
| A job that hangs keeps its place | `machine-lock set defaults.run_limit 1h` |

`machine-lock help settings` explains each one.

## 4. Check

`machine-lock explain run <command>` names your rule as the one that counts. Then start several of the
jobs at once: they run side by side, and none runs much longer than alone. If one does, the machine
carries less than you wrote: raise what the command asks for.
