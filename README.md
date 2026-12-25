# machine-lock

Put `machine-lock` in front of a heavy command, and the machine runs heavy commands in a fair order,
whichever project, terminal or script started them.

    machine-lock --shared cargo build      # beside other shared commands, two at once by default
    machine-lock pytest tests/timing       # alone on the machine
    machine-lock status                    # who holds the lock, who waits, for how long

It is one program without a daemon or a configuration file. It is meant for a machine on which
several checkouts, terminals or coding agents work at once: no more builds run at a time than you
allow, and a test that measures time does not run beside a build.

## Install

With Rust 1.89 or newer:

    git clone https://github.com/mateusz28011/machine-lock
    cargo install --path machine-lock

## Use

    machine-lock [--shared|--exclusive] [--timeout MINUTES] [--] <command> [args...]

Any command works, in any language:

    machine-lock --shared cargo build --release
    machine-lock --shared cmake --build build --parallel
    machine-lock --shared ./gradlew assemble
    machine-lock --shared npx vitest run
    machine-lock pytest tests/timing

The command is not run by a shell. (Windows itself runs `.cmd` and `.bat` files, which `npx` and
`gradlew` are there, through its command interpreter, so arguments with special characters may be
refused.) For more than one command, start a shell yourself:

    machine-lock --shared sh -c 'cmake --build build --parallel && ctest --test-dir build'

### The two kinds

- `--exclusive`, the default: the command runs alone. Use it for tests that depend on time, for
  benchmarks and for anything that needs all the memory.
- `--shared`: such commands run beside each other, but never beside an exclusive one. Use it for
  builds and for tests that do not care about time. Two run at once, or as many as
  `MACHINE_LOCK_SHARED_LIMIT` says. If it is `1` for everybody, every command runs alone.

Commands get the lock in the order in which they arrived. While an exclusive command waits, shared
commands that came later wait behind it, even if there is room for one.

### While it waits

A command that has to wait says why, on stderr:

    machine-lock: /…/machine.lock is busy (exclusive: pid 4711 in /work/app: pytest tests/timing); 1 waiting ahead of you (0 exclusive, 1 shared); waiting ...
    machine-lock: acquired

`machine-lock status` prints the same at any time:

    lock: /…/machine.lock
    held by:
      exclusive  for   3 min  pid 4711 in /work/app: pytest tests/timing
    waiting, first to last:
      1. shared     for   2 min  pid 4720 in /work/api: cargo build
      2. exclusive  for    12 s  pid 4733 in /work/web: npx vitest run

`status` is a command of `machine-lock` only as the very first word. `machine-lock -- status` runs a
program named `status`.

### A lock inside a lock

A script that uses `machine-lock` can itself be started with `machine-lock`. Under an exclusive hold
the inner calls run at once. Under a shared hold only an inner `--shared` does. An inner exclusive
call would run beside the other shared command, so it stops with status 2.

## Exit status

| Status | Meaning |
|---|---|
| that of the command | the command ran |
| 2 | wrong usage, or the lock file cannot be used |
| 124 | gave up after the timeout |
| 126 | the command cannot be run |
| 127 | the command was not found |
| 129 | the process that queued the command is gone |

On Unix, a command killed by a signal ends `machine-lock` by the same signal.

## Environment

| Variable | Meaning |
|---|---|
| `MACHINE_LOCK_FILE` | Absolute path of the lock file. Programs exclude each other when they use the same file. |
| `MACHINE_LOCK=off` | Run the command without the lock. |
| `MACHINE_LOCK_SHARED_LIMIT` | How many shared commands run at once, `2` if not set. Set it once for the whole machine, for example in your shell's profile: each command goes by the number that it sees. |
| `MACHINE_LOCK_TIMEOUT_MINUTES` | How long to wait at most, like `--timeout`, which wins. Fractions are allowed; `0` or `none` means no limit. |
| `CI` | When it is set, and not to `0` or `false`, the limit is 45 minutes unless you give another. Otherwise there is none. |
| `MACHINE_LOCK_REQUESTER` | The id of a process to watch as well as the parent. When either ends, the waiting command leaves the queue. |

`machine-lock` sets these for the command. With `MACHINE_LOCK=off` it sets only `MACHINE_LOCK_JOBS`.

| Variable | Meaning |
|---|---|
| `MACHINE_LOCK_KIND` | `shared` or `exclusive` |
| `MACHINE_LOCK_JOBS` | The number of cores, or one per 2 GB of memory where that is fewer. For tools that do not choose a good number themselves: `machine-lock --shared sh -c 'cmake --build build --parallel "$MACHINE_LOCK_JOBS"'` |
| `MACHINE_LOCK_HELD` | Which hold the command runs under. An inner `machine-lock` compares it with the real holders. |

The lock file is `machine.lock` in a directory of the user, with mode 0700 on macOS and Linux:

- macOS: `~/Library/Application Support/machine-lock`
- Linux: `$XDG_STATE_HOME/machine-lock`, or `~/.local/state/machine-lock`
- Windows: `%LOCALAPPDATA%\machine-lock`

So by default each user has a lock of their own. To share one between users, set `MACHINE_LOCK_FILE`
to a path that all of them can reach. On macOS and Linux everyone who can reach the directory can
write to the files that `machine-lock` creates; on Windows the directory's permissions decide. Do not
delete the files while a command holds the lock or waits for it: the next command would create new
ones and run beside it.

## When things end early

**Ctrl-C.** The terminal sends it to the command, and `machine-lock` waits for the command to end. A
command that still waits for the lock leaves the queue.

**`kill`.** `machine-lock` passes TERM and HUP on to the command. A waiting one leaves the queue.

**`kill -9` of `machine-lock`.** On macOS and Linux the command runs on. The lock stays for as long as
the command, or something that it started, has the files open that it inherited from `machine-lock`.
So a daemon that it started can keep the lock then, and a command that closes inherited files gives
it up. The busy line of a waiting command says that the pid is no longer running. On Windows the
command and what it started are ended together with `machine-lock`; they may run a moment longer than
the lock is held.

**`kill -9` of a waiting command.** Its place in the queue expires after 10 seconds, and the next
command that wants the lock removes it.

**The terminal or script that asked is gone.** A waiting command leaves the queue instead of running
later for nobody. This looks at the process that started `machine-lock` itself, so do not start it in
the background of a shell that then ends. A command that already runs is not affected.

**Daemons.** The lock is free as soon as the command itself ends. A compiler server or build daemon
that it left behind lives on and does not hold the lock. On Windows, once Ctrl-C was pressed, what the
command left behind is ended with it.

## Limits

- It knows only the commands that were started with it. Others run whenever they like.
- Work that a command leaves running in the background is not waited for.
- The lock file has to be on a local disk. Network file systems were not tested.
- Two containers, or a container and its host, use different locks unless they share the lock's
  directory. Sharing it was not tested.
- The holder's command line is written to the lock's files, so keep passwords out of arguments.
- A waiting command normally looks at the lock every 0.2 s, so it does not start at the very moment
  when its turn comes.
- The order of arrival comes from the clock. When the clock is set back, commands that arrive later
  can get in front of those that already wait.
- The tests pass on macOS and Linux. For Windows the program is built and linted, but its tests have not
  been run there yet.

## For coding agents

Text for an `AGENTS.md`, or another file with instructions for agents:

```markdown
Several agents share this machine. Run heavy commands through `machine-lock`:

- builds, and tests that do not depend on time: `machine-lock --shared <command>`
- tests that depend on time, and benchmarks: `machine-lock <command>`

A line that ends in "waiting ..." is normal: the command starts when its turn comes. Do not kill it,
do not start it a second time, and do not go around the lock. `machine-lock status` shows who
holds it.
```

## Development

    cargo test

The tests use lock files in temporary directories, never the lock of the machine.

## License

[MIT](LICENSE)
