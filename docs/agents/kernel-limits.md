## Kernel resource limits

DEV-ESC-87, 08/11/2026. Previously, nothing limited a kernel: a cell (or a process it started) could use all the machine's
memory or all its cores.

### What is limited

Two limits per kernel, for the Python process and everything it starts together, in every mode (including Full access), for
each task, worker and sub-agent (`delegate` uses its task kernel's configuration):

- **memory**: what the kernel and its processes hold together;
- **cell CPU time**: user and system time, from all its processes and all cores, counted from the start of the cell.
  This differs from wall time (`exec_timeout`, 60 s): it stops a cell using multiple cores (threads, two subprocesses; a
  `multiprocessing.Pool` does not start in a confined cell on macOS, `kernel-python.md`) earlier, whereas wall time would let it burn the machine until the end.

On Linux, a confined kernel and each background command also get a process and file-size limit. The cgroup's
`pids.max` allows 512 processes and threads in total. If no kernel cgroup can hold it (an SSH session's scope, for
one), `RLIMIT_NPROC` allows 1,024 tasks beyond those the real user runs when the kernel starts. The system counts
every task of that user against this limit, so a fixed 1,024 refused the first fork of every kernel on a machine
already past it (0.5.1 to 0.5.3, fixed in 0.5.4). The fallback does not apply to root
or to processes with the Linux capabilities that bypass this resource limit. `RLIMIT_FSIZE` limits each output
file to 1 GiB. Stricter inherited limits still apply. The file-size limit does not bound the combined size of
multiple files.

Sole owner: `limits/` in `orcharness-kernel-python` (`KernelLimits`, `Watch`, one `Meter` per platform). `orcharness-kernel-core` only resolves
the values (`Harness::kernel_limits`) and journals them; the Windows job remains in `orcharness-kernel-sandbox` (`appcontainer/usage.rs`),
which creates it.

### Defaults and configuration

- Memory: half the machine's RAM, at least 2 GiB and at most 32 GiB (4 GiB if the system reports nothing;
  `default_memory`). On the measurement machine (48 GiB), 24 GiB.
- Cell CPU: 4 × `exec_timeout`, or 240 s for 60 s (four cores busy for the entire timeout). A background command
  ([background commands](kernel-jobs.md)) gets the same ratio to its own timeout, and the kernel's memory cap.
- In a container made for the run (`ORCHARNESS_KERNEL_SANDBOX=container`, Terminal-Bench bench): no default limit, the container
  holds the run's resources and the bench does not change. An explicitly supplied value still applies there.
- Configuration: `HarnessConfig::kernel_memory` and `cell_cpu` (`Cap::Default`, `Cap::Off`, `Cap::Set`); CLI
  `--kernel-memory <Mio|off>` and `--cell-cpu <s|off>`. The app uses the defaults (no on-screen setting yet).

Verified under the default limits: a pandas cell (100,000-row DataFrame, `groupby`) passes, with pandas 2.3.3, numpy 2.0.2
and matplotlib 3.9.4 importable, in 0.66 s (macOS, test `an_ordinary_cell_passes_under_the_default_caps` run with
`ORCHARNESS_KERNEL_PYTHON` pointing to a venv containing them).

### How each platform enforces the limit

| Platform | Memory | Cell CPU | `heldBy` |
| --- | --- | --- | --- |
| Windows | launcher job, `JOB_OBJECT_LIMIT_JOB_MEMORY`: allocations above the limit fail, Python raises `MemoryError`, kernel stays alive | job accounting (including dead processes), read by the host | `job` |
| Linux, delegated cgroup v2 | kernel cgroup, `memory.max`, `memory.swap.max=0`, `memory.oom.group=1`: the kernel stops the whole group | `cpu.stat` (`usage_usec`) | `cgroup` |
| Linux without delegation | watcher: sum of RSS for launcher descendants (`/proc/<pid>/task/*/children`) | their `utime+stime+cutime+cstime` | `watch` |
| macOS | watcher: sum of `phys_footprint` for the process group (`proc_listpids` + `proc_pid_rusage`) | `ri_user_time+ri_system_time` and those of waited-for children | `watch` |

**Decisions**:

- **macOS: no `setrlimit`.** Measured 08/11/2026 (macOS 26, Python 3): `RLIMIT_AS`, `RLIMIT_DATA` and `RLIMIT_RSS`
  refuse any value below the process's virtual size (`setrlimit` → `EINVAL` at 1, 8 and 64 GiB, accepted at 1 TiB),
  which exceeds 400 GiB for every process because of the shared cache. That leaves only monitoring from the host: one
  thread per kernel samples every 25 ms during a cell and every 250 ms between cells (one sample costs 8 µs), and kills
  the group (`killpg`) above the limit. Measured overshoot before stopping: 285 to 400 MiB above a 256 MiB limit for a
  cell writing 16 MiB at a time as fast as it can (≈ 10 GiB/s); at 100 ms intervals, it was 1.3 GiB.
- **Linux: cgroup v2 when delegated, otherwise monitoring, with the reason in the journal.** The cgroup is created next
  to the harness's (`<parent>/orcharness-kernel-<pid>-<n>`, the parent must belong to the user and distribute the `memory`
  controller, as does systemd's `user@<uid>.service` subtree), and the kernel enters it before its first instruction (`0`
  written to `cgroup.procs` in `pre_exec`). If it cannot enter, it is relaunched without a cgroup. Groups left behind by
  a dead orcharness are removed on the next creation. `RLIMIT_AS` was not used as a fallback: it limits each process, not
  the tree, and address space, not memory (glibc arenas, OpenBLAS threads). In unprivileged Docker, `/sys/fs/cgroup` is
  read-only: `heldBy: watch` and the note "cgroup v2: the memory controller is not delegated to /sys/fs/cgroup: limits
  enforced by sampling" (measured).
- **Windows: the existing job**, named by the host (`Local\orcharness-kernel-<pid>-<n>`, refused if it already exists) so
  the host can open it and read its accounting. The name and limit are passed to the launcher through
  `ORCHARNESS_KERNEL_LAUNCH_JOB_NAME` and `ORCHARNESS_KERNEL_LAUNCH_JOB_MEMORY`, which it removes from the child's environment; an unreadable
  limit makes launch fail. The job holds *committed* memory, not resident memory. While the host keeps the job open, the
  launcher's death is no longer enough to close it: `kill` terminates the job (`TerminateJobObject`) before killing the
  launcher.
- **CPU: no `RLIMIT_CPU`.** It counts the process's entire lifetime, not a cell, and a cell could raise its soft limit.
  CPU time is read from the host, like memory. Above the limit, the cell is interrupted (as with wall time); if it ignores
  the interruption, the kernel is stopped after the grace period.

### What the model sees and what is journaled

`kernel.result` carries `status` `memory_limit` or `cpu_limit` and `limit` (`{"kind": "memory", "limitBytes", "usedBytes"}`
or `{"kind": "cpu", "limitMs", "usedMs"}`); the model receives the same result, with an actionable `error` in English
(without "orcharness" or "sandbox" in the sentence; example numbers):

- memory, kernel stopped: "Memory limit reached: the kernel and the processes it started held 612 MiB, over the 256 MiB
they may hold together, so the kernel was stopped. Variables and imports of earlier cells are gone. Use less memory at
once: read large files in chunks (`chunksize=` and `usecols=` in pandas), use smaller dtypes, try the approach on a sample
first, and `del` large objects you no longer need.";
- memory, allocation refused (Windows): the `MemoryError` traceback, then "Memory limit reached: an allocation failed
because … may hold at most 256 MiB together. The kernel kept its state. …";
- CPU: "CPU time limit reached: the cell used 1.1 s of CPU time, every process and core of the kernel counted, over the
1.0 s a cell may use, so it was interrupted. The kernel kept its state. Split the work into smaller cells, use fewer
parallel processes or threads, or try the approach on a sample first.", or "… and, as it ignored the interrupt, the kernel
was stopped. Variables and imports of earlier cells are gone. …".

A process left by a cell that grows between cells stops the kernel right away; the next cell runs on a fresh kernel and its
result carries `kernelRestarted` ("Memory limit reached after the previous cell: … This cell ran on a new kernel …").

`task.created.kernelLimits` gives the resolved values (`memoryBytes`, `cellCpuMs`); each `kernel.started.limits` says how
they are enforced (`memoryBytes`, `cellCpuMs`, `heldBy`, `note` when a stronger mechanism could not be used) and, after a
limit stop, `stoppedFor` (same form as `limit`). A limit stop is not a crash: it does not count toward the three restarts
allowed in 5 min. The UI shows "Mémoire dépassée" (memory limit exceeded) and "Temps CPU dépassé" (CPU time limit exceeded);
the backoffice (`/v1/outcomes`) counts them like any failed cell.

On Linux, `kernel.started.limits` also reports the configured `processTasks`, `processHeldBy` (`cgroup` or `uid`),
and `fileBytes`. A cell's file-size error reports the effective per-file maximum. A failure to start another task
can report the process limit as a possible cause because Linux uses `EAGAIN` for several kinds of refusal.
When the sandbox launcher reports that error before Python starts, the handshake error preserves the original
diagnostic and identifies the configured cap. Under the UID fallback, parallel test suites and unrelated
applications share that allowance. Set `RUST_TEST_THREADS` per test suite to bound their concurrency.

### Tests

`kernel/cli/tests/end_to_end/kernel_limits.rs` (low limits: 256 MiB, 1 s; each cell that exceeds is bounded on its own, a
limit that fails to hold makes the test fail, not the machine): allocation exceeding the limit four times in a row
(reason, value, kernel restarted without `CrashLoop`), process growing between two cells (except Windows: the job refuses
the process's allocation itself, nothing is stopped), CPU loop interrupted then kernel stopped if it persists, two busy
subprocesses counted together, ordinary cell under the defaults, journal and result sent to the model by the harness.
Unit tests in `limits/` (values, messages, `/proc` reading, macOS group).

Run on 08/11/2026: macOS (Seatbelt); Linux 7.2 in Docker (`rust:1`, non-root user) without delegation (`heldBy: watch`)
and with a cgroup v2 subtree delegated to the user in the systemd style (`--cap-add SYS_ADMIN --cgroupns=private`,
remounted writable by root before handing control back; `heldBy: cgroup`, no group left behind).

### Gaps and not yet done

- macOS and Linux without delegation: the limit is enforced by sampling, so it can be exceeded by what a cell allocates
  in 25 ms; a process that leaves the group (`setsid`, macOS) escapes accounting just as it already escapes `killpg`.
- CPU time of a process that dies without being waited for by another kernel process is lost from accounting (macOS,
  Linux without delegation).
- Not verified on Windows: only `cargo clippy --target x86_64-pc-windows-msvc` for `orcharness-kernel-sandbox`, `orcharness-kernel-python` and
  `orcharness-kernel-platform` ran (the rest of the workspace does not compile for Windows from macOS). The Windows memory message
  assumes Python raises `MemoryError` when a job commit fails.
- No CPU rate limit (share of the machine): neither `cpu.max` nor `JOB_OBJECT_CPU_RATE_CONTROL`. No setting in the app.
