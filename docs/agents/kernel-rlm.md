# Experimental Python runtime

Set `kernel.rlm=on` for top-level `await`, background commands on supported sandboxes and bounded model subcalls. Set `kernel.rlm_state=on` independently for explicit JSON persistence. Both flags default off. Reopen the session after changing machine flags.

## Cells and jobs

The Python namespace stays live between cells and normal turns, including compaction. Async cells get an event loop scoped to the cell. Escape cancels unfinished tasks at the boundary and restarts a kernel that cannot drain them. Use a job for shell work that needs to outlive a cell.

`escape.start_job([program, *args], timeout=600)` takes an argument vector. Each job runs with a dedicated read-only worktree profile and its own writable `ESCAPE_JOB_SCRATCH`. The resolved arguments are evaluated by the host policy. Ask mode requires a separate job approval. Four jobs may run at once, and timeouts range from 1 to 3600 seconds. `status()`, `tail(lines=50)` and `cancel()` use the job's session-local ID. `escape.job(id)` reconstructs a handle. The job keeps at most 1 MiB of combined output. `tail()` caps individual replies at 16 KiB and masks detected credentials before returning. The last 32 job records retain their output in memory while the session is open. The journal keeps terminal status and duration across reopen.

The timeout includes startup and output drainage. Close, sandbox profile changes, Git restore, rebase and task revocation cancel active jobs. Reopen reconciles unfinished job entries to interrupted without replaying them. On macOS, cleanup covers the process group. A program that deliberately calls `setsid` can escape process-group cleanup while remaining sandboxed. Linux Landlock uses the normal PID-namespace launcher, which also bounds detached descendants. Jobs are refused on the unconfined host and bench-container backends and on Windows pending AppContainer validation.

Completed jobs produce a transcript notice and appear in the next model turn. The existing `harness_wake_set {taskId, on}` opt-in lets an open, idle session react automatically. The host groups completions under the existing wake admission and ceiling. Queued human turns take priority. The next human turn can still pick up news after a wake that failed before the prompt reached the engine. The one-shot CLI closes its task after its prompts and therefore cancels outstanding jobs.

## Model subcalls

`escape.llm_query(prompt, context=None, agent=None)` accepts up to 48 KiB of explicit input and returns `status`, `text` and `truncated`. The default is the parent's engine and model. An allowed declared agent can select its own model. The deadline-aware adapter is currently Codex app-server. The child uses a read-only kernel, with one level of delegation. Input that contains a detected secret is refused. The parent lends its engine place while the child waits and runs. The 60-second subcall deadline covers placement and provider I/O. The host does not retry it automatically.

A task token budget is required. Queries run sequentially, at most four per turn, and usage is charged to the task and any shared budget. An in-flight provider call may exceed a budget before emitting its usage report. Missing usage prevents further RLM queries in that session. The journal records the result and measurement status even for failed queries.

## JSON state

`escape.state.save(name, value)` stages JSON data for the next successful checkpoint. `escape.state.load(name)` reads it by name. Escape saves up to 1 MiB per entry and 8 MiB per session in a private, atomically replaced file. It checks for detected secrets and refuses staging in a tainted task. Reopen lists the names available at the current checkpoint. Restore and rebase invalidate the previous state, and a fork starts with empty state. Python code, functions, imports and process handles are never deserialized.

See the [corpus benchmark](../../bench/rlm/README.md) for the comparison with `run_code` alone.
