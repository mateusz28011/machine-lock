# Tune the queue

A command asks for resources, and the pool has so much of each. Tuning is making both numbers true.

## 1. Look

    machine-lock status --recent             # what runs and waits, and how long the last jobs waited and ran
    machine-lock explain run cargo test      # what this command asks for, and who says so
    machine-lock settings                    # what there is

Compare the cores in use with the real load (`uptime`; on Windows, Task Manager's numbers from
PowerShell). You are done looking when you can name the resource that the waiting commands lack.

## 2. Change one number

| What you see | What to change |
|---|---|
| Jobs wait for `slots`, and half of the cores stand idle | `machine-lock set slots 4` |
| Side by side everything crawls, or the memory runs out | say what the big commands need: `--use cores=6,memory=16` |
| A test fails only beside others | `--exclusive` for that test, not for the whole suite |
| Two commands fight over a port, a device or a licence | count it: `machine-lock set resources.simulator 1`, and `--use slots=1,simulator=1` for both |
| Small jobs wait behind a big one | `machine-lock set queue.backfill true` |
| One project takes all the places | `machine-lock set queue.order fair` |

Exclusive jobs are the most expensive ones: while one waits and runs, everybody else stands still. Give
it to commands that measure time, and split those from the rest of a suite.

## 3. Write it where it belongs

**What a command needs** is a fact about the project. Write it to `.machine-lock.toml` in the root of
the repository and commit it, and every agent there runs the plain command from then on:

```toml
[commands]
"cargo bench" = "--exclusive"
"./gradlew" = "--use cores=6,memory=8"
```

The words are the first ones of the command as it is typed.

**What the machine has** is a setting of the pool. `machine-lock set` changes it at once and for every
agent, so tell your user the old and the new value. `machine-lock help settings` explains each one.

## 4. Check

`machine-lock explain run <command>` names your rule as the one that counts. After some more jobs,
`machine-lock status --recent` shows shorter waits, and the jobs do not run longer than before. If they
do, the machine carries less than you thought: go back by one step.
