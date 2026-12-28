# Reference

What [README.md](../README.md) leaves out.

## Install, update and remove

**The program.** The installer puts one file where `machine-lock` is already, or into `~/.local/bin`; on
Windows into `%LOCALAPPDATA%\Programs\machine-lock`, which it adds to your `Path`. `MACHINE_LOCK_BIN` names
another folder. If the new version does not come from GitHub, `MACHINE_LOCK_RELEASE` is the address or the
folder that has the packages and their `SHA256SUMS`:

    curl -fsSL https://github.com/mateusz28011/machine-lock/releases/latest/download/install.sh | MACHINE_LOCK_BIN=/opt/tools sh

With Rust 1.89 or newer you can build it:
`cargo install --locked --git https://github.com/mateusz28011/machine-lock`.

**The plugin.** `machine-lock setup` calls the plugin commands of `claude`, `codex` and `agy`, whichever are in
the `PATH`; `machine-lock setup codex` only those of one. It can be called again at any time. A session that
runs already does not have the plugin yet. Codex asks once, at its next start, whether you trust the hook.

**Update.** `machine-lock update` runs the installer for the folder that the program is in, and `setup` for
those agents that have the plugin. What runs or waits goes on undisturbed.

Before upgrading from 0.3.x, let running and waiting commands finish and update every caller.
The first command that creates or opens the queue for writing upgrades an idle pool to format 2
under its mutex. A busy old pool refuses new submissions until it drains. Older programs refuse
format 2 because they cannot enforce directory locks or the memory threshold.

**Remove.** Delete the program and the folder of the pool, which `machine-lock settings` names, and call
`claude plugin uninstall machine-lock`, `codex plugin remove machine-lock@machine-lock` or
`agy plugin uninstall machine-lock`.

## Jobs

`machine-lock run` starts the command as a job: apart from its caller, without a terminal and without
input, with both its outputs in one log.

**When it answers.** The first line comes at once and has the number of the job. The answer comes when the
command has ended. `--answer-in 9m` makes `run` and `wait` answer after that time at the latest, with status
75, while the job goes on:

    job 6 waiting · 1 ahead · needs cores=6, 4 of 12 free · in the way: 3 (31m, silent for 27m), 4 (9m) · waiting 9m 0s
    Continue: machine-lock wait 6

`machine-lock set defaults.answer_in 9m` makes that the rule for everybody, and the variable
`MACHINE_LOCK_ANSWER_IN` for one environment. Both count only for the outermost call: a script inside a
job would take the early answer for a failure.

**What the answer has.** For a command that failed, the last lines of the output, and before them the first
ones that name an error, each with the lines that say more about it. Lines that only say that a test passed
are left out. In a log of many megabytes only a part at both ends is searched. The line `While it ran` has the
highest load of the machine and the least free disk of that time: with a load far above the number of cores,
or with no disk left, a test can fail that is right. For a command that passed, only the last line.
`ran 14m 5s (5m 37s of it in the queue)` is a script whose own parts had to wait.
`machine-lock log 2` prints everything.

**A call that is cut off** changes nothing. If `run` or `wait` is killed, whether by a time limit or with
its whole process group, the job goes on, and `machine-lock wait` finds it. Ctrl-C is different: on `run` it
cancels the job, on `wait` it only ends the waiting. On Windows, a program that closes all its processes
together with a job object that nobody may leave ends the job as well.

**A job ends with the session that started it.** The session is the nearest program behind the call that is
neither a shell nor a wrapper: the agent, the terminal, or a tool such as make. This is a guess from the
processes, so ask `machine-lock explain run <command>` which one it is. If it names a launcher that ends with
each call, add the name of that program to the list in `rules.wrappers`, which `machine-lock settings` shows.
For a single call, `MACHINE_LOCK_REQUESTER` names the process. With `--outlive-session` the job goes on by
itself, and the answer of a job that ended with its session says so. An `ssh` call is a session too:
`ssh host 'machine-lock run --answer-in 0s make'` ends the job with the connection, unless it has that option.
A job inside another command ends with that command in any case.

**Cancel.** `machine-lock cancel 6 7` stops jobs with the processes that they started. They are asked to
end, and after 10 seconds (`jobs.stop_after`) they are killed. Then the jobs that were started inside of
them end in the same way, and `cancel` answers when all have ended. If something does not end even so,
`cancel` names it and ends with status 2. A job of another session that is still there goes on, unless you
say `cancel --force`: somebody waits for its result. A shell in the terminal that an agent was started from
counts as the session of that agent. A process that has left the process group of the job
lives on; on Windows none can. `cancel` works only for jobs. It says which process runs any other command,
and leaves it alone. If several callers cancel a job, the first cancellation reason stands.

**Twice the same.** The same command in the same folder can run twice. `run` says so when another one is
still there, and does not stop you.

**A server** is a job that nobody waits for: `machine-lock run --answer-in 0s npm run dev`. `log` shows whether
it is ready, and `cancel` stops it. It keeps its place for as long as it runs, so it is better started
without `machine-lock` if it does little.

**The process that watches over a job is killed** with `kill -9`, or the system runs out of memory. The
result is then unknown, and `wait` says so with status 125: look at `machine-lock status` and at what the
command has left before you start it again. On macOS and Linux the command may run on and keep its place;
`machine-lock cancel` stops it then too, and ends with status 2 if it cannot. On Windows it is ended.

**For programs.** With `--json`, `run` and `wait` print one object on stdout, and everything else on stderr:

    {"id":7,"state":"failed","exit_code":101,"signal":null,"waited_ms":0,"ran_ms":1022,"parts_waited_ms":0,"log":"/…/jobs/7/log","reason":null,"conditions":{"load":9.4,"cores":12,"disk_free":212000000000},"usage":{"cores_mean":2.1,"cores_peak":2.8,"memory_peak":910000000},"advice":null}

On a usage error the exit status is 2, `id` is null and `reason` explains the error. The state is
`refused` for `run` and `unknown` for `wait`. Put `--json` before the command passed to `run`.

`state` is `waiting`, `running`, `passed`, `failed`, `cancelled`, `interrupted`, `gave_up`, `unknown`, or
`refused` if no job was started. `conditions` is what the answer calls `While it ran`; on Windows there is
no `load`. `usage` and `advice` are explained [below](#what-a-command-uses).

## What a command uses

While a job runs, `machine-lock` looks again and again at what its processes take: every second, or up to
every five seconds if there are so many processes that a look takes long.

- `cores_mean`: how many cores they kept busy, on average over the whole time.
- `cores_peak`: the same over the busiest ten seconds, because a build that compiles on eight cores and then
  links on one needs its eight. A gap longer than ten seconds between readings, including
  the first reading after startup, makes this value null. The cumulative CPU time still gives a mean.
- `memory_peak`: the most bytes that all of them had together. Memory that several processes share can
  count more than once, and a peak between two looks is missed.

What the system does not tell is null, and so is `usage` if nobody could look at the end of the job. Work
that other programs do for the job is not in these numbers: a compiler server, a build daemon, Docker or a GPU.

**The answer** of a job that passed has one more line if its command asks for at least twice what it uses,
or uses one and a half times what it was told to:

    It asked for cores=1 and used at least 7.6 cores, like the 2 before: let it start no more than $MACHINE_LOCK_JOBS processes, or write --use cores=8 for "vitest run" in .machine-lock.toml

The line comes after three such jobs with the same request, each of 30 seconds or more
(`answer.advise_after`; `none` turns it off). To ask for less, the most that any kept job of this command ever
used has to fit. Jobs that did not pass count for nothing, and neither do those with other jobs inside or
those inside others, with `--use none` or with `MACHINE_LOCK=off`. Whether less would do, these do not show
either:

- A call with more words than the rule. `npm test -- one.test.ts` may do only a part of the work, so it never
  lowers the rule for `npm test`. It can raise it, because the whole takes at least as much.
- A job during which the load rose by over one more than the cores it used: a build daemon may have worked for it.
- A job that ran while the load was more than 1.5 for each core, and so may have got less than it wanted.

Windows has no load, so the last two are not noticed there.
A build that starts as many jobs as `MACHINE_LOCK_JOBS` says is never told to ask for more.

An exclusive job is told only if another one waited for it, for `answer.advise_after` or longer, because its
result may be a time. If `--exclusive` comes from the call and not from a rule, the first such job is enough:

    It had the machine alone and used at most 4.6 cores, while 2 jobs waited: if no result is a time, start it with --use cores=5, and if a few are, start those alone and the rest like that

**The list** of `machine-lock usage` has each rule, or the label and words of a command without one, with
the jobs that are kept and passed. The times are means. `waited` has also the time that parts of a
script waited before they started, which is in `ran` too:

    jobs  ran  waited  asks for  used at most       command
       5   2m      4m  cores=6   1.9 cores, 1.1 GB  npm test  (/work/web)
          It asked for cores=6 and used at most 1.9 cores, like the 4 before: write --use cores=2 for "npm test" in /work/web/.machine-lock.toml

All worktrees of a repository count together, but each file with rules counts for itself. For a command that
hardly used a core the line says so only here, because the numbers cannot tell whether it waits or something
else works for it. `--json` has the same as a list of objects.

## Queue insights

`machine-lock insights` reads the same recent job window as adaptive scheduling, even when learning
is off. It shows the number of usable samples, one rejection reason per skipped job, the latest
request and the estimate for an ordinary default request. The estimate can differ from a command's
actual reservation. Check the current rule with `machine-lock explain cargo test`.

The text lists up to 20 groups, putting exclusive recommendations and the most measured commands
first. `machine-lock insights --json` returns one object with totals, `rejected` counts, `commands` and
`pressure`. Each command includes the latest job ID, the common folder, a display name, sample counts,
the last request, a nullable budget and optional `exclusive_advice`. No command or rule is changed.

A suggestion to replace `--exclusive` requires at least three measured exclusive runs long enough
for `answer.advise_after` and another job observed waiting that long during a run. With the configured
headroom, two copies must fit in the CPU and memory capacities. Timing tools and benchmark names
are skipped. Review isolation requirements before changing anything. When only a shared output
needs protection, reserve the same `--lock-path` on all writers. Disabling advice also silences these
suggestions.

When `pressure.min_free_memory` is positive, queue passes save at most one available RAM reading
per minute for 24 hours, up to 1,440 readings. There is no background polling. Each entry under
`pressure.readings` has `at_ms` (Unix milliseconds), `available` and `minimum` (bytes). The summary
counts readings below their threshold at the time, not blocked jobs or minutes. Missing readings
and failed history writes do not block jobs. Turning the threshold off stops sampling.

## Options

With or without `run`:

| Option | Meaning |
|---|---|
| `--lock-path PATH` | reserve this exact path in this pool together with the resources. Repeat for more paths |
| `--use NAME[=N],...` | ask for this much of these resources, such as `cores=4,memory=8`; without a number, 1 |
| `--all NAME` | ask for all of one resource |
| `--use none` | ask for nothing, for a script that puts `machine-lock` in front of its own parts. It starts at once, and its parts queue like any other command |
| `--reason TEXT` | explain why the command needs exclusive access. One nonempty line, stored up to 200 characters in `exclusive_reason` on exclusive requests and shown in `explain` |
| `--exclusive` | run while nobody else loads the machine, that is, asks for slots, cores, memory or a GPU. Those who have only [things of their own names](#the-pool) stay. With `--use port=1` besides, it waits for that too |
| `--priority N` | go before waiting commands with a lower number; 0 if not given, and it can be negative |
| `--timeout DURATION` | give up waiting after `90s`, `5m` or `1h`; `none`: never |
| `--try` | do not wait: end with status 4 if there is no room now |
| `--label TEXT` | a text to show in `status` |

Only with `run`:

| Option | Meaning |
|---|---|
| `--run-limit DURATION` | end the job when it has run for this time; it counts as failed. The time in the queue does not count |
| `--answer-in DURATION` | answer after this time at the latest, while the job goes on; `0s`: at once. Also for `wait` |
| `--outlive-session` | let the job go on when the session ends that started it |
| `--json` | answer with one JSON object. Also for `wait` |

Without `--use`, `--all` or `--exclusive` a command asks for what [its project](#rules-for-commands)
or the settings say about it, and otherwise for one slot. With slots and without `cores` it also takes
[its share of the cores](#the-pool).

**Shared output directories.** Use `machine-lock run --lock-path target cargo test` and the same
option for every other writer. The queue grants all paths and resources together. It creates no file
there. Paths from rules and the command line add up. Relative paths start at the command's working
directory, including a known `cd` in a shell rule. Existing symlinks are resolved. A directory may
still be missing. Windows and case-insensitive macOS volumes fold case. The parent and a subdirectory
have different keys. `status --json` lists reserved paths under `lock_paths`.

The lock belongs to a queue place. Nested calls share the outer locks, so siblings inside one place
can run together. Ask for every path on the outer command or let each part queue independently.
A command with `--use none` cannot reserve a path. Commands outside the pool or with the queue off
can still write there.

The command is not run by a shell. (Windows itself runs `.cmd` and `.bat` files, which `npx` and
`gradlew` are there, through its command interpreter, so arguments with special characters may be
refused.) For more than one command, start a shell yourself:

    machine-lock run sh -c 'cmake --build build --parallel && ctest --test-dir build'

Variables may stand before the command, as in a shell: `machine-lock run CI=true yarn test`. They count as if
they stood before `machine-lock` itself.

To run a program that is named like one of the words of `machine-lock`, or has a `=` in its name, put `--`
before it: `machine-lock -- status`.

## See what goes on

`machine-lock status` shows everybody:

    pool: /…/machine-lock
    in use: cores 8 of 12 · gpu 0 of 1 · memory 8 of 48 · slots 1 of 2
    machine: load 9 on 12 cores · 212 GB of disk free
    running:
      3  cores=2,slots=1   3m 40s  cargo doc  (/work/api, job of claude 4711, silent for 2m)
      4  cores=6,memory=8   1m 5s  ./gradlew test  (/work/app, make 4733)
    waiting, first to last:
      5  exclusive            48s  nightly: cargo bench  (/work/api, job of claude 4711)
         0 ahead · needs the machine alone · in the way: 3 (4m, silent for 2m), 4 (1m)
      6  cores=6              12s  npx vitest run  (/work/web, job of codex 4802)
         1 ahead · needs cores=6, 4 of 12 free · in the way: 3 (4m, silent for 2m), 4 (1m)

The numbers are those of the commands. They only go up and are never used again. At the end is who started
the command, and `job` if it was with `run`. A job that prints nothing for a minute or more is `silent`: it
may hang, or just say little. The line `machine` counts everything on it, the load as the average of the
last minute. If that stays far above what is in use, commands take more than they ask for, or something was
started without `machine-lock`. `--recent` adds the 20 jobs that ended last, with their results and how long
each waited and ran, and behind them up to 20 older ones of the repository in which you call it, with all its
worktrees. `--json` has the same for programs.

A command without `run` tells the same on stderr when it has to wait, and says when it starts:

    machine-lock: 14 waiting · 1 ahead · needs cores=6, 4 of 12 free · in the way: 11 (3m), 12
    machine-lock: 14 running · waited 3m 18s

`machine-lock priority 14 5` lets a waiting command go first. `machine-lock explain <command>` says what a
command would ask for, who says so, and what it would wait for; `explain run <command>` also when `run`
would answer and with whom the job would end. It runs nothing. Its first line has always this form, so that
scripts can read it: `asks for`, spaces, what is asked for, such as `cores=6,slots=1`, `exclusive`,
`exclusive,port=1` or `none`, two spaces, and in brackets who says so, which is `(the default)` if nobody
does.

## The pool

All commands with the same pool share what there is. A command that asks for slots and does not name `cores`
takes its share of those too: one of two slots on twelve cores is six cores, one of twenty is 0.6. So an
ordinary build and one with `cores=8` are not counted as if each had the machine for itself. With both named,
as in `cores=6,slots=1`, it is what it says. While `slots` or `cores` is set to 0 there are no shares.

Otherwise a command counts only against the resources that it names, and an exclusive one against all that
name `slots`, `cores`, `memory` or `gpu`. Every other name is a thing that only so many can use at a time: a
port, a device, a licence. Who holds nothing but such a thing does not disturb a benchmark, and may hold it
for hours. So for a command that also works hard ask for both, such as `--use simulator=1,cores=4`.

Unless `MACHINE_LOCK_DIR` says otherwise, the pool is a directory of the user, with mode 0700 on macOS
and Linux:

- macOS: `~/Library/Application Support/machine-lock`
- Linux: `$XDG_STATE_HOME/machine-lock`, or `~/.local/state/machine-lock`
- Windows: `%LOCALAPPDATA%\machine-lock`

So by default each user has a pool of their own. To share one between users, create a directory that all
of them can write to, without the sticky bit, and set `MACHINE_LOCK_DIR` to it. On macOS and Linux the
files in it get the permissions of the directory. Share a pool only with people whom you
trust: everybody who can write there can change the settings, read the command lines and stop the queue.
The folder of a job, with its log, belongs to its user alone on macOS and Linux. On Windows it has the
permissions of the shared directory, so others may read and change it.

## Settings

**Available RAM.** `machine-lock set pressure.min_free_memory 4GB` pauses new requests for slots,
cores, memory, GPUs or exclusive use while available memory is below the threshold. Named resources
alone can still start. Running jobs continue. Each queue pass checks again. `--try` returns 4 if
blocked. Set the value to 0 to disable the check. MB and GB are decimal, MiB and GiB binary.
Linux reports MemAvailable, Windows available physical memory and macOS an estimate from free and
inactive pages. An unavailable reading permits admission. This is a snapshot, not a memory limit.

**Adaptive budgets.** `machine-lock set adaptive.enabled true` lets the queue learn from `run` jobs.
It looks at up to 500 recent jobs (more if `adaptive.min_samples` is higher), with a 500 ms search
budget. Linked Git worktrees share history at the same relative directory within one repository.
Arguments must match, with absolute paths inside each checkout compared relative to that checkout.
The main worktree path is saved on new jobs. Older records can use their saved rule location or a
surviving checkout. Without enough information the original folder stays separate.
Learning needs successful complete jobs with both peaks,
and a run time of at least `answer.advise_after` (30 s if disabled). Nested jobs, jobs outside the
queue and measurements distorted by other load are skipped. The default is five qualifying samples.
Each maximum times `adaptive.headroom` is rounded up to whole cores and GiB, capped at capacity.
One slot stays reserved. An explicit resource rule, command option or `defaults.use` takes precedence.
With insufficient history or a disabled resource the ordinary request stands. Use `machine-lock explain
cargo test` to see the choice. No rule is written to disk.

`machine-lock settings` lists every setting, its value and where it comes from. `machine-lock set` changes
one for everybody, at once, and `machine-lock set "commands.cargo bench" --exclusive` adds a rule. It
writes `settings.toml` in the pool's directory. You can edit that file as well. The file may be at most
1 MiB. An edit with `set` or `unset` that would exceed this limit leaves the file unchanged.
The following settings apply by default.

```toml
[resources]          # what there is; add your own
slots = "auto"       # one per six cores, at least 2
cores = "auto"       # those of the machine
memory = "auto"      # that of the machine, in GB
gpu = 1

[pressure]
min_free_memory = 0  # bytes, or e.g. "4GB" or "512MiB". Zero disables the check

[adaptive]
enabled = false      # learn CPU and memory reservations for default requests
min_samples = 5      # at least one
headroom = 1.25      # at least 1

[queue]
order = "arrival"    # or "fair": first the project with the fewest commands running
backfill = true      # may a command that fits now pass an earlier one that does not fit yet?
short_below = "30s"  # prefer known short jobs, or "none" to disable
reason_after = "none" # require a reason for unbounded or long exclusive reservations, e.g. "5m"
warn_after = "5m"    # report delays in status, or "none" to disable
max_passed = 5       # after being passed so often a command is passed no more; "none": no limit

[defaults]
use = "slots=1"      # what a command asks for if nobody says more; or "exclusive"
timeout = "none"     # how long a command waits before it gives up
answer_in = "none"   # how long `run` and `wait` take at most before they answer
run_limit = "none"   # how long a job may run

[jobs]
overcommit = 2.0     # see "How many build jobs"
memory = 2.0         # GB that one build job is thought to need
variables = ["CMAKE_BUILD_PARALLEL_LEVEL", "CARGO_BUILD_JOBS", "PYTEST_XDIST_AUTO_NUM_WORKERS"]
stop_after = "10s"   # how long a cancelled job has to end by itself before it is killed
keep_awake = true    # the machine does not fall asleep while a command runs

[answer]
lines = 20           # lines of output in the answer about a job that failed
keep_days = 7        # how long jobs that ended are kept, with their logs
keep_mb = 500        # how much their logs may take together; the oldest go first
advise_after = "30s" # how long a job has to run to show what its command needs; "none": say nothing

[rules]              # see "Rules for commands"
wrappers = [         # the programs that only start another one
  "env", "time", "timeout", "gtimeout", "nohup", "nice", "ionice", "stdbuf", "setsid", "caffeinate",
  "exec", "command", "sudo", "doas", "xargs", "rtk", "rtk proxy",
  "npx", "bunx", "pnpm exec", "yarn exec", "npm exec",
  "uv run", "poetry run", "pipenv run", "bundle exec",
]
interpreters = ["sh", "bash", "zsh", "dash", "ksh", "fish", "python", "python3"]   # those that run a script

[commands]           # like the file of a project, for all of them
```

- The numbers are what commands ask for, not what they use: nobody limits a command.
- A new capacity, order or `backfill` counts for those that wait already. What a command asks for, its
  priority and its timeout are settled when it joins the queue.
- Old jobs are cleared away when another one ends. One that ended less than ten minutes ago stays.
  If a supervisor left no final record, the first cleanup that would remove the log or job starts
  a ten-minute grace period. This can only happen once both the supervisor and command are gone.
- `machine-lock unset NAME` takes a setting, a resource or a rule out of the file again.
- With less room than before, whoever runs goes on, and nobody new starts until there is room.
- `machine-lock set slots 0` pauses the queue: what runs goes on, what waits stays. Another resource
  set to 0 pauses only the commands that ask for it by name.
- A command line that asks for more than there is of something, or for a resource that is not in the settings,
  is refused. If a command already waits when the number is lowered below what it asks for, it ends with
  status 2 and the reason. With a rule [it is different](#rules-for-commands).

### Exclusive reservations

Set `queue.reason_after` to a duration to require `--reason` before an exclusive request enters
the queue. This includes rules and foreground commands, which have no enforced runtime limit.
A supervised job with an effective `--run-limit` strictly below that duration is exempt.
The waiting or answer timeout never counts as a runtime limit. A rule can supply the reason.
Without a reason the command exits with status 2 before creating a job. `explain` previews
the refusal. A command running inside an existing reservation needs no new reason.
Set `none` (the default) to disable this check. Use `0s` to cover all exclusive reservations.

An attached `run` or `wait` can warn once on stderr, even with `--json`, when a fresh sample
shows less than half the reserved CPU in use and this job is blocking another for at least
`queue.warn_after`. Short calls can end before a sample is available. The job keeps its reservation.

After a successful or cancelled standalone exclusive job, `insights` and the job answer can flag
possible serial measurements if another job waited through at least `queue.warn_after` of the run.
This uses a measured mean of at most a quarter of the machine's cores, even with brief peaks.
Live warnings can resume on a fresh reading after a sampling gap. Serial measurement advice
also works with a missing peak. The text says CPU peak unavailable and `cores_peak` stays null in
JSON. Such a run cannot teach a resource budget.
Check for external work, separate shared setup and build steps, and split independent measurements
into smaller batches. Text shows up to 20 candidates. `insights --json` lists them in
`serial_measurements`. Setting `queue.warn_after` to `none` disables both diagnostics.

### Who goes first

A higher priority goes first. Among equals it is the order of arrival, or with `order = "fair"` the
project with the fewest commands running. A project is a repository, or a folder outside of one, and
a second worktree counts as a project of its own.

Within a tie in priority and project load, shorter jobs can move ahead. The estimate is the
longest of at least three recent successful, fully measured standalone runs of the same command
in the same project folder with the same reservation. Matching Git worktrees share history.
`explain` shows the estimate when available, as does `estimated_run_ms` in queue records.
This works independently of adaptive budgets. The queue prefers estimates at or below
`queue.short_below` (default 30s). This preference never crosses an exclusive request or a path
lock and requires backfill and a finite pass limit. Set the threshold to `none` to disable it.

After a wait of `queue.warn_after` (default 5m), `status` and the `warnings` array in
`status --json` identify the delay and may flag an exclusive blocker, unreserved capacity or
a running job averaging less than half its reserved cores. Running averages refresh about every
30 seconds. Samples older than a minute are ignored. Check external workers before reducing a
reservation. Set the threshold to `none` to disable these warnings.

A command that does not fit yet can be passed by later ones that do. That keeps the machine busy, and a big
command waits a little longer: once it was passed `max_passed` times it goes before everybody else, whatever
their priority, and those that want the same resource wait behind it even if there is room for them. With
`backfill = false` they always do. Commands that compete with it for nothing pass in any case, and do not
count.

### How many build jobs

`explain`, foreground commands and `run` give advice on exclusive builds and tests and on
recognized fixed worker counts such as `-j 12` above the supplied budget. For exclusive builds
even a smaller fixed count can be a problem when switching to a shared budget. Checks include
simple shell commands and local UTF-8 batch files up to 1 MiB, without executing scripts or
following nested includes. They can miss dynamic commands or flag branches that never run.
Advice never changes arguments, reservations or exit codes.


The command finds in `MACHINE_LOCK_JOBS` how many parallel jobs it should start: the cores that it asked
for, or else its share of the cores by slots, times `overcommit`. Builds seldom keep all their jobs busy, so
twice the share is a good start. The share is never more than the cores there are, nor than one job per 2 GB
of memory (`jobs.memory`). Who asks for a number of cores gets that number: `--use cores=8` means 8 jobs,
however little memory there is.

The same number is in the variables that `jobs.variables` lists. One that you have set yourself stays
as it is, and if you have set `MACHINE_LOCK_JOBS`, the others get your number. Vitest 4 reads
`VITEST_MAX_WORKERS`, but puts it above `maxWorkers` in the project's own configuration; add it to the list if
that is what you want.

Cargo, `cmake --build` and pytest-xdist (`-n auto`) read such a variable. Most other tools take the number only
as an argument, and without it many of them count the cores of the whole machine:

| Tool | Argument |
|---|---|
| Jest, Vitest | `--maxWorkers=N` |
| Playwright | `--workers=N` |
| Gradle | `--max-workers=N` |
| make, Ninja | `-jN` |
| go test | `-p N` for the packages |
| xcodebuild | `-jobs N` |

Give it to them in a shell, because the variable is there only inside the job:
`machine-lock run sh -c 'make -j"$MACHINE_LOCK_JOBS"'`. The rule for `make` counts there too.

## Rules for commands

A file `.machine-lock.toml` in the repository says what its commands need, and `[commands]` in the settings
says the same for all projects:

```toml
[commands]
"cargo bench" = "--exclusive"
"pytest tests/timing" = "--exclusive"
"./gradlew" = "--use cores=6,memory=8"
```

- A name stands for the first words of a command, whole and as you type them. The longest one
  that fits counts.
- If there is no rule for the words as you type them, it is looked for behind what only starts the command:
  variables, and programs such as `env`, `timeout 900`, `npx` and `uv run` (`rules.wrappers`). So a rule for
  `vitest` counts for `npx vitest` and for `node_modules/.bin/vitest`, and one for `pytest` for `uv run pytest`,
  `python -m pytest` and the `pytest` of a virtual environment, as in `.venv/bin/pytest`. Behind `npx` or
  `uv run` with an option that `machine-lock` does not know, no rule is found; write one with those words.
- `pnpm run test` and `pnpm -s test` have the rule for `pnpm test`, and the other way round. The same goes for
  `npm` and `yarn`, and `cargo +nightly test` has the rule for `cargo test`. `npm ci` is no script, so it is
  another command than `npm run ci`.
- All other options are words. In a repository with several packages, `pnpm test`, `pnpm -r test`,
  `pnpm -C web test` and `pnpm --filter web test` need a line each. A rule for `pytest tests/timing` does not
  count for `pytest -x tests/timing`, so add a line for that too, or keep the options behind the path.
- A script is the same file however you write it: with or without `./`, from another folder, with its whole
  path, or behind `bash` or `python3` (`rules.interpreters`). In a rule its path starts at the folder of the
  file with the rule, and `./build.sh` typed in another folder is another script. A rule in the settings
  starts at the root of the repository, and counts as well wherever somebody types the same words.
- `sh -c '...'` has the rules of the commands in its text, also after a `cd` in it. If there are several, the
  job asks for the most of each resource that one of them asks for, the cores that go with a slot included,
  and runs alone if one of them has to. A rule’s `--run-limit` applies only when the command is
  alone apart from `cd`. A rule with `--use none` covers only its own command. If the rest leave their
  needs unspecified, even with a priority or label, the job uses `defaults.use`.
- `machine-lock explain <command>` names the rules that count. They are the same for `run` and for
  [the hook](#the-hook).
- A repository can come to a machine that has less than its rules ask for. A rule for `cores=12` then takes all
  the cores there are, and `run` says so in a line; the same goes for every resource, and for the rules in the
  settings. A resource that only the file of the project names, such as `simulator=1`, counts as 1 until
  somebody says how many there are: `machine-lock set resources.simulator 2`.
- The value is options as on the command line. Put a text with spaces in quotes:
  `"make" = "--exclusive --label 'timing suite'"`.
- The file is looked for from the current folder up to the root of the repository. The nearest one with
  a rule for the command counts, then the settings of the pool. The command line goes before both.

## The hook

On `SubagentStart` the Claude Code and Codex plugin supplies queue guidance in
`hookSpecificOutput.additionalContext`. It covers shared budgets, isolation, batch size and
task scope. With `MACHINE_LOCK=off` the hook stays silent on this event.

`machine-lock hook` is for the programs of agents: Claude Code, Codex and Antigravity call it before each
shell command, once [the plugin](../README.md#tell-your-agents) is installed. It reads what they tell on
stdin, and refuses a command that has a rule and does not go through the queue. The agent then reads:

    `cargo test` goes through the queue that all agents on this machine share. Call `cd api && machine-lock run cargo test --all` instead, in the background if you can. `run` prints a short result when its job has ended, so `| tail` is not needed.

- **Refused** is a command that [has a rule](#rules-for-commands), wherever a shell would start it: after `&&`
  or `|`, in `$(...)`, in `if` and in loops.
- **The call to make instead** is the text of the agent with `machine-lock run` in it. If that text is longer
  than 200 characters, the reason only names the commands in front of which it belongs.
- **What only starts the command** becomes part of the job: `machine-lock run timeout 600 cargo test` stops the
  job after ten minutes, while a `timeout` in front of `machine-lock run` would only stop the waiting. Behind
  `xargs`, `time`, `exec` and `command` it goes in front of the command itself.
- **Without `run`** it is where a program or a file needs the input or the output: in `$(...)`, with `<` or
  behind `|`, in front of `|` unless that program only shows what it gets (`tail`, `less`), and with `> file`
  unless the errors go there too, as in `> log 2>&1`. `grep` and `tee` need the whole output too. To search
  it more than once, use `run`, and then `machine-lock log ID | grep ...`.
- **In a pipeline** the hook normally selects the first command with a rule. If one stage has
  `--use none` and another needs a place, queue the whole pipeline in a foreground shell, as in
  `machine-lock sh -c 'scripts/produce | make'`. A reader holding the only slot could otherwise block
  the very job that supplies its input. If one command already goes through the queue, the others pass, as in
  `machine-lock pg_dump a | psql b`. They run together, so two that each need a place could wait for each other
  forever. A mention in a message or comment does not count as a call. If the hook cannot parse a
  nested shell or would have to look more than five shells deep, it leaves the other stages alone
  because the nested command may already be queued.
- **A `| tail` or `| head` at the very end** is left out of that call: the answer of `run` is short, and
  behind a `|` the shell forgets that the command failed.
- **What passes:** everything without a rule, a rule that asks for nothing (`--use none`), and words that
  are only text, such as `git commit -m "cargo test"` or the lines of a heredoc.
- **To run one beside the queue** all the same, put `MACHINE_LOCK=off` in front of it, and in PowerShell
  `$env:MACHINE_LOCK='off';`.
- The rules are those of the folder in which the command runs. It follows `cd web && ...`, but no `cd` to a
  folder that only the shell knows, such as `cd "$DIR"`.
- It is never in the way. If the event, a rule or the settings cannot be read, or the text is longer than
  100 KB or has a quote or bracket that never closes, the command passes.
- It only refuses. It never approves a command, so your own permissions stay as they are.
- It is looked for in the `PATH` and where the installer puts it, and never in the folder in which the agent
  works: a program there with this name does not run. For Antigravity on Windows it has to be in the `PATH`.
- It does not look into scripts: a script that starts a heavy command needs a rule itself.

## One inside another

A script that uses `machine-lock` can itself be started with `machine-lock`. The inner command runs at
once, in the place of the outer one. If it asks for something itself, or a rule does so for it, the
outer one must have that (with slots also [their share of the cores](#the-pool)), or the inner one is refused
with status 2. It never waits, because the outer one would wait for it forever. The place stays taken until
the jobs inside have ended too. This is the same with and without `run`.

If the parts of a script need different things, start it with `--use none`. Then each part queues for
itself, and nothing is held in between. `cancel` ends the parts as well. If such a script starts itself again
for a part, give the part an argument of its own and a rule with it, such as `"./ci.sh --part=build"`: with the
same words it has the same rule, and never gets a place.

## Exit status

Of `run` and `wait`, which say how the job is:

| Status | Meaning |
|---|---|
| 0 | the job passed |
| 1 | it failed, or it ran longer than its run limit; the answer says which |
| 2 | wrong usage, the pool cannot be used, or the command can never start |
| 3 | no job has this number, also for `log` and `cancel` |
| 4 | `--try`: there is no room now, and no job was started |
| 75 | it still waits or runs; ask again with `wait` |
| 124 | it gave up waiting after the timeout |
| 125 | nobody knows its result: the process that watched over it was killed, or the result could not be saved |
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
| `MACHINE_LOCK=off` | Run the command at once and without a place. Without `run`, this works even if the pool is broken; a job needs the pool for its record and its log. |
| `MACHINE_LOCK_REQUESTER` | The id of a process to watch as well as the parent. When either ends, the waiting command leaves the queue. With `run`: the process that the job ends with. |
| `MACHINE_LOCK_ANSWER_IN` | As `--answer-in`, for every `run` and `wait` that is not inside another command |

The command gets these, besides the variables for its build jobs. With `--use none` it gets only the
second, and with `MACHINE_LOCK=off` and without `run` only the first.

| Variable | Meaning |
|---|---|
| `MACHINE_LOCK_JOBS` | [How many build jobs](#how-many-build-jobs) it should start |
| `MACHINE_LOCK_INSIDE` | The numbers of the commands around it, from the outermost to its own, and the pool. An inner `machine-lock` counts those that still run. |

## When a command without `run` ends early

A job does not mind what becomes of the call that started it. What does end it is [above](#jobs).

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

**A stopped `machine-lock`** (`kill -STOP`, a debugger). One that waits keeps its turn. If its turn
comes, the place is its own, and the others go on with what is left. One that is stopped in the few
milliseconds in which it changes the pool holds up the others, because nobody can know what it was
about to write: what runs goes on, what waits stays, and new commands end with status 2 after 10
seconds and name the process, for you to continue or to end. Ctrl-Z cannot cause this.

## Limits

- It knows only the commands that were started with it. Others run whenever they like.
- Work that a command leaves running in the background is not waited for.
- While a command runs, macOS and Windows do not fall asleep by themselves. Closing a laptop still sends it to
  sleep, and Linux is not kept awake.
- The pool has to be on a local disk. Network file systems were not tested.
- Two containers, a container and its host, or Windows and its Linux (WSL) have different pools, so they do
  not wait for each other. Containers can share the directory, which was not tested; Windows and WSL cannot.
- In a sandbox that forbids writing outside the project, no command can join the queue. The error says what to
  write where so that the sandbox lets it write to the pool: for Codex `writable_roots` under
  `[sandbox_workspace_write]` in its `config.toml`, for Claude Code `sandbox.filesystem.allowWrite` in its
  `settings.json`. `machine-lock setup` tells it for Codex, and changes nothing there. On Linux the directory
  has to exist for Claude Code: any command that was queued outside of the sandbox makes it. Until then
  `MACHINE_LOCK=off cargo test` runs a command beside the queue.
- The command line is written to the pool, so keep passwords out of arguments.
- The longer a command has waited, the less often it looks whether it may start: four times a second at
  first, once a second after a minute. It can start that much later than it could.
- What a job starts inside its place shares that place, and nothing adds it up: a script with one slot that runs
  three suites side by side loads the machine three times. Give the script `--use none`, and start each suite in
  it with `machine-lock run`.
- Writers of the same build folder have to name it with `--lock-path`. See
  [Tune the queue](../skills/machine-lock/TUNING.md).
- Nothing limits the log of a job while it runs, so mind servers that print without end.
- `gpu=1` says that a GPU is free, not which one.
- Do not delete the pool's directory, or files in it, while commands use it. That ends all that is
  promised here: the next command makes a new pool that knows nothing of those that still run, so it can
  run beside an exclusive one, and the numbers start again from 1.
- If the pool is stuck for a moment, `run` needs up to 15 seconds to join the queue, also with a shorter
  `--answer-in`.
- A settings file that cannot be read lets nobody start until it is put right. `status`, `wait`, `log` and
  `cancel` still work, with the built-in settings.
- The tests run on macOS, Linux and Windows. On Windows it is known from its tests only.
