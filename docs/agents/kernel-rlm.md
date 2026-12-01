# Experimental Python runtime

Set `kernel.rlm=on` for top-level `await` and bounded model subcalls; it includes background commands. Set
`kernel.rlm_state=on` independently for explicit JSON persistence, and `kernel.rlm_variables=on` to keep the
namespace's JSON variables through a kernel restart. These flags default off. Background commands have
their own flag, `kernel.jobs`, on by default since 21/11/2026. Reopen the session after changing machine flags.

## Cells

The Python namespace stays live between cells and normal turns, including compaction. Async cells get an event loop
scoped to the cell. termorcharness cancels unfinished tasks at the boundary and restarts a kernel that cannot drain them: no
later cell may observe code still running from an earlier one. Run long commands or work that must outlive a cell
as background commands. The cell's active wall time budget is 60 s on the desktop.

## Background commands

`termorcharness.run(command, timeout=600)` starts a command and returns a handle at once. `command` is a shell command line
(run as `/bin/sh -c command`) or a list of arguments; `termorcharness.start_job(argv, timeout=600)` remains for argument
lists. The handle has `id`, `running`, `status()`, `tail(lines=50)`, `output()` (the last 200 lines retained),
`wait(timeout=None)` and `cancel()`. `termorcharness.job(id)` rebuilds a handle. Use `handle.wait()` in the main thread
of a cell to wait for the command. The host returns its final status as soon as it ends, subject to the command's
own limit. An explicit wait timeout returns the current status, which may still be `running`. The cell's wall time
limit pauses while waiting and resumes when the call returns. Interrupting the cell or stopping the turn ends the wait.
Read the `status` field of the returned dictionary to tell whether a command is still `running`.
Use `wait()` to wait for progress. Repeated status reads within a kernel reuse a running result for up to 250 ms.
Completed results can also satisfy later status reads and waits locally, with up to 32 results cached per kernel.
When a refresh reaches the harness, an unchanged status reuses the previous authorization and journal entry.

**Rights.** A command runs in its own kernel process with the task kernel's profile: the same sandbox, the worktree
writable as it is to a cell, read-only in Plan mode, protected paths denied, unconfined in Full access like the
kernel. It can do nothing a cell could not, so it needs no extra confinement; in Ask mode its start is a card of its
own (« Lancer en arrière-plan : … »). Its `HOME` is its own scratch directory, also in `TERMORCHARNESS_JOB_SCRATCH`. Before
21/11/2026 a job was always read-only: a build or a test run that writes could not run as one.

**Limits.** Eight commands at once; a timeout from 1 s to 24 h (`timeout=None`); at most 1 MiB of combined output
kept, `tail()` replies capped at 16 KiB with detected credentials masked; the last 32 records keep their output in
memory while the session is open, and the journal keeps status, exit code and duration across reopen. The timeout
covers startup and output drainage. Backends: Seatbelt, Landlock and the bench container (whose process-group
cleanup is the kernel's own). Windows waits for AppContainer validation and the SSH host fallback for its own.

**Ending.** Close, a mode change (profile change), Git restore, rebase, plan materialization and task revocation
cancel running commands. Reopen reconciles unfinished entries to interrupted without replaying them. On macOS, cleanup
covers the process group; a program that deliberately calls `setsid` can termorcharness it while remaining sandboxed. Linux
Landlock uses the normal PID-namespace launcher, which also bounds detached descendants.

**Telling the model.** The journal has `kernel.job_started` (`id`, `command` cut at 2000 characters, `timeout`) and
`kernel.job_finished` (`id`, `status`, `exitCode`, `durationMs`). A command that ended before or during a cell is
told with that cell's result (`[termorcharness] Background commands finished:` and one line per command), recorded as
`kernel.jobs_noticed`; the others open the next turn's prompt (`[termorcharness background commands finished]`, `rlmJobs` of
`turn.started`). Each is told once. The first cell result after a command starts also reminds the model how to wait
and which status field to read.

**Wakes.** An idle session takes a turn by itself when its commands end: on by default for the task's own commands,
turned off by `harness_wake_set {taskId, on: false}`. The host groups completions under the existing wake admission
and ceiling, without enabling the durable queue of human turns. Queued human turns take priority, and a human turn
hears of finished commands too. The one-shot CLI `run` waits after its last consigne for commands left running, at
most `--background-wait` minutes (30 by default, 0 for none), and gives the model a turn when they end (up to 20 such
turns, completions within a minute grouped); past the wait, closing the task stops what still runs.

The model reads the same rules in its instructions (`JOBS_NOTE` of `harness/task.rs`).

## Model subcalls

`termorcharness.llm_query(prompt, context=None, agent=None)` accepts up to 48 KiB of explicit input and returns `status`, `text` and `truncated`. The default is the parent's engine and model. An allowed declared agent can select its own model. The deadline-aware adapter is currently Codex app-server. The child uses a read-only kernel, with one level of delegation. Input that contains a detected secret is refused. The parent lends its engine place while the child waits and runs. The 60-second subcall deadline covers placement and provider I/O. The host does not retry it automatically.

A task token budget is required. Queries run sequentially, at most four per turn, and usage is charged to the task and any shared budget. An in-flight provider call may exceed a budget before emitting its usage report. Missing usage prevents further RLM queries in that session. The journal records the result and measurement status even for failed queries.

## JSON state

`termorcharness.state.save(name, value)` stages JSON data for the next successful checkpoint. `termorcharness.state.load(name)` reads it by name. termorcharness saves up to 1 MiB per entry and 8 MiB per session in a private, atomically replaced file. It checks for detected secrets and refuses staging in a tainted task. Reopen lists the names available at the current checkpoint. Restore and rebase invalidate the previous state, and a fork starts with empty state. Python code, functions, imports and process handles are never deserialized.

## Variables through a kernel restart

`kernel.rlm_variables` is independent of `kernel.rlm_state` and of the `rlm.state_save` permission: it writes nothing
to disk. With its final result, each cell that Python ends, failed or not, carries the namespace's top-level variables
whose value is pure JSON: `int` within 64 bits, `float` finite and under 2^63, `str`, `bool`, `None`, and `list` and
`dict` of these with string keys, nested at most 32 deep. Exact types only, compared by identity: a tuple, a subclass
(numpy scalar, `IntEnum`, `OrderedDict`), an object, a function, a module, a DataFrame or an array is left out, never
converted, and no hook of the cell's classes runs (the cyclic collector is off during the walk). Private names
(`_x`), keywords, non-ASCII names and the kernel's own (`termorcharness`, `HostError`) are left out.

The host keeps the last snapshot in memory, the task's only. It checks it again as untrusted input (names, nesting,
1 MiB per variable, 256 variables, 4 MiB in all, the largest left out first; integers out of range refused, not read
as floats) and drops every variable whose name, key, decoded string or number holds a secret, of a known format or
from the task's secret files. A snapshot replaces the previous one whole, so a deleted variable does not come back. A
result without one keeps the previous; an interrupted or timed-out cell drops it; a crash or a cap keeps it. A
tainted session keeps none and drops what it had as soon as it is seen tainted; a checkpoint restore or a rebase drops
it too.

When the kernel restarts within the session (crash, memory or CPU cap, mode change), the snapshot is checked again
against the secrets known then and set in the new kernel's namespace before its first cell, through the init frame,
read with the JSON parser; the kernel itself refuses its own, private and keyword names. That cell's result tells the
model how many variables came back, never their names, and that imports, functions, other objects and open files must
be redone; the note goes through the result's normal masking. With nothing to set, the loss warning stays.

What it does not do: nothing survives closing the task or stopping the host; a reopened or forked task starts with
an empty kernel, as before. The init frame is written by a thread, under the kernel's start deadline. The kernel bounds
its walk (about a million elements, a container counting 16) before allocating; measured on macOS with 2.6 MiB of
variables and 100 000 other objects: about 24 ms per cell in the kernel.

See the [corpus benchmark](../../tools/bench/rlm/README.md) for the comparison with `run_code` alone.

### Known defects: keep `kernel.rlm_variables` off (review of 28/11/2026)

Two rounds of review left these open, and the flag was merged off by default for that reason. With it on:

- Data from a Full access kernel crosses into a confined one: a cell in Full access can load a credential from the
  user's home into a variable, and after a switch to Auto or Plan the confined kernel gets it back, although its
  sandbox denies the file. A snapshot is not bound to the confinement that produced it.
- A secret the host rejected can be replayed: the init of a new kernel uses the cached secrets before refreshing
  them, and filtering leaves the cached snapshot whole; once the secret file is removed or rotated, a later restart
  can give the old value back.
- A startup process that sends `Result` before `Ready` gets its raw variables into the client's status error, outside
  the journal's masking; a restore or rebase whose bookkeeping fails after the worktree changed can keep stale
  variables; a snapshot encoded after the cell's interrupt window can outlast its deadline and still be accepted.
- With the flag off the host still decodes the `variables` field of a result frame it receives (bounded by the frame
  size) before dropping it.

To come back to: a snapshot bound to the confinement profile that produced it and dropped at any change of it,
secrets refreshed before every init, and decoding bounded before any work in the host.
