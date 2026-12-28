# Background commands

`kernel.jobs` lets a cell start commands that outlive it. It is on by default since 21/11/2026; reopen the session
after changing machine flags.

`orcharness.run(command, timeout=600)` starts a command and returns a handle at once. `command` is a shell command line
(run as `/bin/sh -c command`) or a list of arguments; `orcharness.start_job(argv, timeout=600)` remains for argument
lists. The handle has `id`, `running`, `status()`, `tail(lines=50)`, `output()` (the last 200 lines retained),
`wait(timeout=None)` and `cancel()`. `orcharness.job(id)` rebuilds a handle. Use `handle.wait()` in the main thread
of a cell to wait for the command. The host returns its final status as soon as it ends, subject to the command's
own limit. An explicit wait timeout returns the current status, which may still be `running`. The cell's wall time
limit pauses while waiting and resumes when the call returns. Interrupting the cell or stopping the turn ends the wait.
Read the `status` field of the returned dictionary to tell whether a command is still `running`.
Use `wait()` to wait for progress. Repeated status reads within a kernel reuse a running result for up to 250 ms.
Completed results can also satisfy later status reads and waits locally, with up to 32 results cached per kernel.
When a refresh reaches the harness, an unchanged status reuses the previous authorization and journal entry.

## Code Mode

When the client opens a session with [Code Mode](../../rpc/README.md#code-mode)
or the standalone `orcharness-kernel run` command receives `--code-mode`,
the same persistent Python cell can select build diagnostics with `job.diagnostics(limit=20)`.
Use an existing command or argument list that the task authorizes.

```python
job = orcharness.run(command)
job.wait()
report = job.diagnostics(limit=20)
print(report["status"], report.get("exitCode"), report["truncated"])
print(report["byFile"])
```

The host scans the retained masked window before the ordinary tail cut, with the
same taint handling. It groups common compiler messages by source file, with
`(other)` for unlocated messages. Errors take priority over warnings. The display
keeps 1 to 200 distinct entries within a 16 KiB grouping budget. `captureTruncated`
flags an evicted prefix. `captureComplete` stays false while the final line may
still be partial. `truncated` also covers clipped diagnostics. The parser
is heuristic. Always use job status for the outcome, even with no matches.
Ordinary `tail()` and `output()` keep their existing behavior.

## Job lifecycle

**Rights.** A command runs in its own kernel process with the task kernel's profile: the same sandbox, the worktree
writable as it is to a cell, read-only in Plan mode, protected paths denied, unconfined in Full access like the
kernel. The harness evaluates each `rlm.job_start` separately from the cell that computed it. Auto allows confined jobs
unless the policy refuses them. The former Ask mode required its own card for each uncovered job. Its `HOME` is its
own scratch directory, also in `ORCHARNESS_KERNEL_JOB_SCRATCH`. On macOS it has the kernel's network as well, with a
credential of its own that ends with it, and shares the task's package caches
([connections of the kernel](web-access.md#connections-of-the-kernel-macos)): an answer « once » to a card it raised is for
that command, and the card goes when it ends. Before
21/11/2026 a job was always read-only: a build or a test run that writes could not run as one.

**Limits.** Eight commands at once; a timeout from 1 s to 24 h (`timeout=None`); positive fractions are rounded up
to seconds. The job kernel gets the task kernel's startup budget (15 s), capped by the job timeout.
If it runs out of startup time, the result says `launch_failed` and explains that the command never ran.
At most the latest 1 MiB of combined output is
kept in a rolling buffer, `tail()` replies capped at 16 KiB with detected credentials masked; the kernel's memory cap and a CPU time cap in
proportion to the command's own timeout, as a cell's is to `exec_timeout` (4 x the timeout by default: before
03/12/2026 a command had the cell's 240 s and ended `failed` past it, with no reason); the last 32 records keep their output in
memory while the session is open, and the journal keeps status, exit code and duration across reopen. The timeout
covers startup and output drainage. Backends: Seatbelt, Landlock and the bench container (whose process-group
cleanup is the kernel's own). Windows waits for AppContainer validation and the SSH host fallback for its own.

**Ending.** After the command exits, the runner drains any remaining output for up to 200 ms, even if a descendant
keeps the pipe open. The harness then kills the remaining processes in the job group.
Close, a mode change (profile change), Git restore, rebase and task revocation cancel running
commands. Stopping a turn (DEV-INS-327, 28/12/2026) cancels those that turn started, waited for or not, before its
checkpoint; those of earlier turns go on. Interrupting only the cell cancels none, and neither does a turn that ends
at a limit. A cancelled or timed-out command first gets SIGTERM, sent to its kernel's process group, and up to 3 s to clean
up (git's `index.lock`, a half-written file); then the group is killed, 4 s after the stop at the latest. Reopen reconciles unfinished entries to interrupted without replaying them. On macOS, cleanup
covers the process group; a program that deliberately calls `setsid` can orcharness it while remaining sandboxed. Linux
Landlock uses the normal PID-namespace launcher, which also bounds detached descendants.

**Telling the model.** The journal has `kernel.job_started` (`id`, `command` cut at 2000 characters, `timeout`) and
`kernel.job_finished` (`id`, `status`, `exitCode`, `durationMs`, and `limit` as in `kernel.result` when the status
is `cpu_limit` or `memory_limit`, [kernel limits](kernel-limits.md)). The line the model reads then names the cap and
its value. A command that ended before or during a cell is
told with that cell's result (`[orcharness] Background commands finished:` and one line per command), recorded as
`kernel.jobs_noticed`; the others open the next turn's prompt (`[orcharness background commands finished]`, `rlmJobs` of
`turn.started`). Each is told once. A command whose end a `wait()` or a status read already returned (the `status` of
that call's `host.result` summary, recorded since 04/12/2026) is not told again: before, every command a cell had
waited for came back in a notice after that cell. The first cell result after a command starts also reminds the model, in English,
how to wait and which status field to read, unless a cell already called `wait()` (before 04/12/2026 the reminder was
in French and came even after a cell that had waited).

**Wakes.** An idle session takes a turn by itself when its commands end: on by default for the task's own commands,
turned off by `harness_wake_set {taskId, on: false}`. The host groups completions under the existing wake admission
and ceiling, without enabling the durable queue of human turns. The commands of a turn the user stopped start none,
even one that had ended just before: the next message tells them (`a_user_stop_ends_the_background_commands_of_its_turn_and_none_wakes_the_task`). Queued human turns take priority, and a human turn
hears of finished commands too. The one-shot CLI `run` waits after its last consigne for commands left running, at
most `--background-wait` minutes (30 by default, 0 for none), and gives the model a turn when they end (up to 20 such
turns, completions within a minute grouped); past the wait, closing the task stops what still runs.

The model reads the same rules in its instructions (`JOBS_NOTE` of `harness/task.rs`).


### Measuring job use in a benchmark journal

Run `bun tools/bench/scripts/jobs-report.ts /path/to/journal.sqlite3` on a locally available journal.
The script opens SQLite read-only and reports, per task, the cells that start jobs, the share of jobs
with a wait in the same cell, the waits that returned a final status, the measured durations and the
approval card counts. Starts with no matching cell are counted separately and stay in the share's denominator. A wait that returned `running` counts as a wait attempt. A later cell's wait
does not count toward the start cell. Jobs without an observed completion have no measured duration.
The report reads both inline code and request-reference journal layouts and includes neither code nor
command text. These are counts of recorded activity. They do not measure how many turns a different
instruction would have needed.

The historical journals for Orcharness #73 were unavailable in the local checkouts. Keep the existing
`JOBS_NOTE` until those journals can be measured and comparable runs hold model, effort and task constant.
