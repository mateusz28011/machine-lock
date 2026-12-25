# machine-lock

Put `machine-lock run` in front of a heavy command, and as many heavy commands run at once on the
machine as you allow, whichever project, terminal or script started them.

    machine-lock run cargo build                    # beside others, as many as there are slots
    machine-lock run --use cores=6 ./gradlew test   # beside others, as long as 6 cores are free
    machine-lock run --exclusive cargo bench        # alone on the machine
    machine-lock status                             # what runs, what waits, and why

It is made for a machine on which several coding agents, checkouts or terminals work at once: they
start what they need when they need it, and the machine takes on only what it can carry. A test that
measures time does not run beside a build.

`run` answers with a short result instead of the whole output, and the command survives when the call
that started it is cut off. Without the word `run`, the command runs in the foreground as if
`machine-lock` were not there. It is one program without a daemon.

## Install

With Rust 1.89 or newer:

    git clone https://github.com/mateusz28011/machine-lock
    cargo install --path machine-lock

## Run a command as a job

    $ machine-lock run cargo test
    job 2 running · if this call is cut off: machine-lock wait 2
    job 2 failed · exit 101 · waited 0s · ran 1s
       Compiling api v0.1.0
        Finished test profile in 1.02s
    running 3 tests
    test parses_a_date ... ok
    test parses_a_time ... FAILED
    test rejects_an_empty_text ... ok
    ---- parses_a_time stdout ----
    thread 'parses_a_time' panicked at src/lib.rs:41:5:
    assertion `left == right` failed
    test result: FAILED. 2 passed; 1 failed
    Log: machine-lock log 2

The first line comes at once. The answer comes when the command has ended: how it ended, how long it
waited and ran, and where the rest is. For a command that failed, it has the last lines of the output,
and before them the first ones that name an error if they are further up; for one that passed, only
the last line. `machine-lock log 2` prints everything, `machine-lock log 2 --tail 50` the end.

If there is no room, the job waits, and says why:

    $ machine-lock run --use cores=6 npx vitest run
    job 6 waiting · 1 ahead · needs cores=6, 4 of 12 free · in the way: 3, 4 · if this call is cut off: machine-lock wait 6
    job 6 running
    job 6 passed · waited 3m 18s · ran 41s
    Log: machine-lock log 6

**Start it in the background** if your shell or agent can do that and tells you when it has ended.
Nobody has to poll. If a call may not take long, `--answer-in 9m` makes it answer after that time at
the latest, with status 75, and the job goes on:

    job 6 waiting · 1 ahead · needs cores=6, 4 of 12 free · in the way: 3, 4 · waiting 9m 0s
    Continue: machine-lock wait 6

`machine-lock wait 6` gives the same answer as `run`, as often as you ask, also after the job has
ended. It takes `--answer-in` too. `machine-lock set defaults.answer_in 9m` makes that the rule for
everybody, and the variable `MACHINE_LOCK_ANSWER_IN` for one environment. Both count only for the
outermost call: a script inside a job would take the early answer for a failure.

**A call that is cut off** changes nothing. If `run` or `wait` is killed, whether by a time limit, with
its whole process group or because the terminal closed, the job goes on, and `machine-lock wait` finds
it. Ctrl-C is different: it cancels the job.

**A job ends with the session that started it**, so that no build runs on for nobody. The session is
the nearest program behind the call that is more than a shell: the agent, the terminal, or a tool such
as make. `machine-lock explain run <command>` says which process that is, and
`MACHINE_LOCK_REQUESTER` can name another one. With `--outlive-session` the job goes on by itself.
A job inside another command ends with that command in any case.

**`machine-lock cancel 6 7`** stops jobs with everything they started. They are asked to end, and after
10 seconds (`jobs.stop_after`) they are killed. It works only for jobs. It says which process runs any
other command, and leaves it alone.

The same command in the same folder can run twice. `run` says so when another one is still there,
and does not stop you.

A job has no terminal and no input, and its two outputs go to one log. For anything that asks questions,
and for the output as it comes, leave out `run`.

With `--json`, `run` and `wait` print one object on stdout, and everything else on stderr:

    {"id":7,"state":"failed","exit_code":101,"signal":null,"waited_ms":0,"ran_ms":1022,"log":"/…/jobs/7/log","reason":null}

`state` is `waiting`, `running`, `passed`, `failed`, `cancelled`, `interrupted`, `gave_up` or
`unknown`.

## Run a command here

    machine-lock [options] [--] <command> [args...]

The command keeps its terminal, its input and output and its exit status. If this call is killed while
it waits, the command never starts.

## Options

With or without `run`:

| Option | Meaning |
|---|---|
| `--use NAME[=N],...` | ask for this much of these resources, such as `cores=4,memory=8`; without a number, 1 |
| `--all NAME` | ask for all of one resource |
| `--exclusive` | run alone |
| `--priority N` | go before waiting commands with a lower number; 0 if not given, and it can be negative |
| `--timeout DURATION` | give up waiting after `90s`, `5m` or `1h`; `none`: never |
| `--try` | do not wait: end with status 4 if there is no room now |
| `--label TEXT` | a text to show in `status` |

Only with `run`:

| Option | Meaning |
|---|---|
| `--answer-in DURATION` | answer after this time at the latest, while the job goes on; `0s`: at once. Also for `wait` |
| `--outlive-session` | let the job go on when the session ends that started it |
| `--json` | answer with one JSON object. Also for `wait` |

Without `--use`, `--all` or `--exclusive` a command asks for what [its project](#what-a-project-says)
or the settings say about it, and otherwise for one slot.

The command is not run by a shell. (Windows itself runs `.cmd` and `.bat` files, which `npx` and
`gradlew` are there, through its command interpreter, so arguments with special characters may be
refused.) For more than one command, start a shell yourself:

    machine-lock run sh -c 'cmake --build build --parallel && ctest --test-dir build'

To run a program that is named like one of the words of `machine-lock`, put `--` before it:
`machine-lock -- status`.

## See what goes on

`machine-lock status` shows everybody:

    pool: /…/machine-lock
    in use: cores 8 of 12 · gpu 0 of 1 · memory 8 of 48 · slots 1 of 2
    running:
      3  cores=2,slots=1   3m 40s  cargo doc  (/work/api, job of claude 4711)
      4  cores=6,memory=8   1m 5s  ./gradlew test  (/work/app, make 4733)
    waiting, first to last:
      5  exclusive            48s  nightly: cargo bench  (/work/api, job of claude 4711)
         0 ahead · needs the machine alone · in the way: 3, 4
      6  cores=6              12s  npx vitest run  (/work/web, job of codex 4802)
         1 ahead · needs cores=6, 4 of 12 free · in the way: 3, 4

The numbers are those of the commands. They only go up and are never used again. At the end is who
started the command, and `job` if it was with `run`. `--recent` adds the 20 jobs that ended last, with
their results and how long each waited and ran. `--json` has the same for programs.

A command without `run` tells the same on stderr when it has to wait, and says when it starts:

    machine-lock: 14 waiting · 1 ahead · needs cores=6, 4 of 12 free · in the way: 11, 12
    machine-lock: 14 running · waited 3m 18s

`machine-lock priority 14 5` lets a waiting command go first. `machine-lock explain <command>` says what
a command would ask for, who says so, and what it would wait for; `explain run <command>` also when
`run` would answer and with whom the job would end. It runs nothing.

## The pool

All commands with the same pool share what its owner allows. A command counts only against the
resources that it names, and an exclusive one against everything. `machine-lock settings` lists every
setting, its value and where it comes from. `machine-lock set` changes one for everybody, at once:

    machine-lock set slots 20
    machine-lock set resources.licenses 500       # any name, any whole number
    machine-lock set queue.backfill true
    machine-lock set "commands.cargo bench" --exclusive

It writes `settings.toml` in the pool's directory. You can edit that file as well. This is what
applies where it says nothing:

```toml
[resources]          # what there is; add your own
slots = "auto"       # one per six cores, at least 2
cores = "auto"       # those of the machine
memory = "auto"      # that of the machine, in GB
gpu = 1

[queue]
order = "arrival"    # or "fair": first the project with the fewest commands running
backfill = false     # may a command that fits now pass an earlier one that does not fit yet?
max_passed = 20      # after being passed so often a command is passed no more; "none": no limit

[defaults]
use = "slots=1"      # what a command asks for if nobody says more; or "exclusive"
timeout = "none"     # how long a command waits before it gives up
answer_in = "none"   # how long `run` and `wait` take at most before they answer

[jobs]
overcommit = 2.0     # see "How many build jobs"
variables = ["CMAKE_BUILD_PARALLEL_LEVEL", "CARGO_BUILD_JOBS"]
stop_after = "10s"   # how long a cancelled job has to end by itself before it is killed

[answer]
lines = 20           # lines of output in the answer about a job that failed
keep_days = 7        # how long jobs that ended are kept, with their logs
keep_mb = 500        # how much their logs may take together; the oldest go first

[commands]           # like the file of a project, for all of them
```

- The numbers are what commands ask for, not what they use: nobody measures or limits a command.
- With less room than before, whoever runs goes on, and nobody new starts until there is room.
- `machine-lock set slots 0` pauses the queue: what runs goes on, what waits stays. Another resource
  set to 0 pauses only the commands that ask for it.
- A command that asks for more than there is of something is refused. If it already waits when the
  number is lowered, it ends with status 2 and the reason.

### Who goes first

A higher priority goes first. Among equals it is the order of arrival, or with `order = "fair"` the
project with the fewest commands running. A project is a repository, or a folder outside of one, and
a second worktree counts as a project of its own.

A command that does not fit yet keeps its place: later ones that want the same resource, or the machine
alone, wait behind it even if there is room for them. Commands that compete with it for nothing pass.
`backfill = true` lets the others pass as well, which uses the machine better and makes big commands
wait longer. A command that was passed `max_passed` times goes before everybody else, whatever their
priority.

### How many build jobs

The command finds in `MACHINE_LOCK_JOBS` how many parallel jobs it should start: the cores that it
asked for, or else its share of the cores by slots, times `overcommit`. Builds seldom keep all their
jobs busy, so twice the share is a good start. The share is never more than the cores there are, nor
than one job per 2 GB of memory. Who asks for a number of cores gets that number: `--use cores=8` means
8 jobs, however little memory there is.

The same number is in the variables that `jobs.variables` lists. One that you have set yourself stays
as it is, and if you have set `MACHINE_LOCK_JOBS`, the others get your number. For other tools: `machine-lock run sh -c 'make -j"$MACHINE_LOCK_JOBS"'`.

## What a project says

A file `.machine-lock.toml` in the repository says once what its commands need, for everybody who works
there:

```toml
[commands]
"cargo bench" = "--exclusive"
"pytest tests/timing" = "--exclusive"
"./gradlew" = "--use cores=6,memory=8"
```

- A name stands for the first words of a command, whole and as you type them. The longest one
  that fits counts. Words inside `sh -c '...'` are not looked at.
- The value is options as on the command line. Put a text with spaces in quotes:
  `"make" = "--exclusive --label 'timing suite'"`.
- The file is looked for from the current folder up to the root of the repository. The nearest one with
  a rule for the command counts, then the settings of the pool. The command line goes before both.

## One inside another

A script that uses `machine-lock` can itself be started with `machine-lock`. The inner command runs at
once, in the place of the outer one. If it asks for something itself, or a rule does so for it, the
outer one must have that, or the inner one is refused with status 2. It never waits, because the outer
one would wait for it forever. This is the same with and without `run`.

## Exit status

Of `run` and `wait`, which say how the job is:

| Status | Meaning |
|---|---|
| 0 | the job passed |
| 1 | it failed; the answer has the exit status of the command |
| 2 | wrong usage, the pool cannot be used, or the command can never start |
| 3 | no job has this number, also for `log` and `cancel` |
| 4 | `--try`: there is no room now, and no job was started |
| 75 | it still waits or runs; ask again with `wait` |
| 124 | it gave up waiting after the timeout |
| 125 | nobody knows: the process that watched over it was killed |
| 130 | it was cancelled |

Without `run`:

| Status | Meaning |
|---|---|
| that of the command | the command ran |
| 2 | wrong usage, the pool cannot be used, or the command can never start |
| 3 | `priority`: no command with this number waits |
| 4 | `--try`: there is no room now |
| 124 | gave up waiting after the timeout |
| 126 | the command cannot be run |
| 127 | the command was not found |
| 129 | the process that asked for the command is gone |

On Unix, a command killed by a signal ends `machine-lock` by the same signal.

## Environment

| Variable | Meaning |
|---|---|
| `MACHINE_LOCK_DIR` | Absolute path of the pool's directory |
| `MACHINE_LOCK=off` | Run the command at once and without a place. This works even if the pool is broken. |
| `MACHINE_LOCK_REQUESTER` | The id of a process to watch as well as the parent. When either ends, the waiting command leaves the queue. With `run`: the process that the job ends with. |
| `MACHINE_LOCK_ANSWER_IN` | As `--answer-in`, for every `run` and `wait` that is not inside another command |

The command gets these, besides the variables for its build jobs. With `MACHINE_LOCK=off` it gets
only the first.

| Variable | Meaning |
|---|---|
| `MACHINE_LOCK_JOBS` | [How many build jobs](#how-many-build-jobs) it should start |
| `MACHINE_LOCK_HELD` | Which place it runs in. An inner `machine-lock` compares it with the real ones. |

Unless `MACHINE_LOCK_DIR` says otherwise, the pool is a directory of the user, with mode 0700 on macOS
and Linux:

- macOS: `~/Library/Application Support/machine-lock`
- Linux: `$XDG_STATE_HOME/machine-lock`, or `~/.local/state/machine-lock`
- Windows: `%LOCALAPPDATA%\machine-lock`

So by default each user has a pool of their own. To share one between users, create a directory that all
of them can write to, without the sticky bit, and set `MACHINE_LOCK_DIR` to it. On macOS and Linux the
files in it get the permissions of the directory. Everybody who can write there can change the
settings, and can read the command lines.

## When things end early

This is about commands without `run`. A job does not mind what becomes of the call that started it; what
does end it is [above](#run-a-command-as-a-job).

**Ctrl-C.** The terminal sends it to the command, and `machine-lock` waits for the command to end. A
command that still waits for its place leaves the queue.

**`kill`.** `machine-lock` passes TERM and HUP on to the command. A waiting one leaves the queue.

**`kill -9` of `machine-lock`.** On macOS and Linux the command runs on. Its place stays taken for as
long as the command, or something that it started, has the files open that it inherited from
`machine-lock`. So a daemon that it started can keep the place then, and a command that closes
inherited files gives it up. `status` says that its `machine-lock` is gone. On Windows the command and
what it started are ended together with `machine-lock`; they may run a moment longer than the place is
held.

**`kill -9` of a waiting command.** It is out of the queue at once. The others notice within about a
second.

**The terminal or script that asked is gone.** A waiting command leaves the queue instead of running
later for nobody. This looks at the process that started `machine-lock` itself, so do not start it in
the background of a shell that then ends. A command that already runs is not affected.

**Daemons.** The place is free as soon as the command itself ends. A compiler server or build daemon
that it left behind lives on and does not keep it. On Windows, once Ctrl-C was pressed, what the command
left behind is ended with it.

**The process that watches over a job is killed** with `kill -9`, or the system runs out of memory. The
result is then unknown, and `wait` says so with status 125. On macOS and Linux the command may run on
and keep its place; `machine-lock cancel` stops it then too. On Windows it is ended.

**A stopped `machine-lock`** (`kill -STOP`, a debugger). One that waits keeps its turn. If its turn
comes, the place is its own, and the others go on with what is left. One that is stopped in the few
milliseconds in which it changes the pool holds up the others, because nobody can know what it was
about to write: what runs goes on, what waits stays, and new commands end with status 2 after 10
seconds and name the process, for you to continue or to end. Ctrl-Z cannot cause this.

## Limits

- It knows only the commands that were started with it. Others run whenever they like.
- Work that a command leaves running in the background is not waited for.
- The pool has to be on a local disk. Network file systems were not tested.
- Two containers, or a container and its host, have different pools unless they share its directory.
  Sharing it was not tested.
- The command line is written to the pool, so keep passwords out of arguments.
- The longer a command has waited, the less often it looks whether it may start: four times a second at
  first, once a second after a minute. It can start that much later than it could.
- Nothing limits the log of a job while it runs.
- `gpu=1` says that a GPU is free, not which one.
- Do not delete the pool's directory, or files in it, while commands use it. That ends all that is
  promised here: the next command makes a new pool that knows nothing of those that still run, so it can
  run beside an exclusive one, and the numbers start again from 1.
- A settings file that cannot be read lets nobody start until it is put right.
- The tests run on macOS, Linux and Windows. On Windows it is known from its tests only.

## For coding agents

Text for an `AGENTS.md`, or another file with instructions for agents:

```markdown
Run builds, tests and other heavy commands with `machine-lock run <command>`, in the background if you
can. If the answer is a job number instead of a result, call `machine-lock wait <number>`. Do not poll
and do not set job counts.
```

For benchmarks and tests that depend on time, add: "Run benchmarks with
`machine-lock run --exclusive <command>`."

That is not needed if the project's `.machine-lock.toml` names the commands that must run alone.
`machine-lock --help` tells an agent the rest.

## Development

    cargo test

The tests use pools in temporary directories, never the pool of the machine.

The parts: `schedule.rs` decides who starts, as a function of plain data. `ledger.rs` keeps the files of the
pool so that any process can be killed at any moment. `pool.rs` is what a program uses to get a
place. `run_unix.rs` and `run_windows.rs` run the command. `job/` is all of `run`, `wait`, `log` and
`cancel`: a supervisor, which is started apart from its caller, has the job's place, its command and its
folder `jobs/ID` in the pool, and `run` and `wait` only look at that. For each command there is a file
`requests/ID.lease` in the pool that is locked for as long as the command waits or runs, and a record
`requests/ID.json`. The system unlocks the file when a process dies, so no clock decides who is still
there.

## License

[MIT](LICENSE)
