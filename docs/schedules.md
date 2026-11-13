# Schedules (flag `schedules`, phase 1)

Owner: `host/escape-host/src/schedules/`. Off by default (`Stage::Experimental`). Off: no thread, no file read.

## Contract

At the times of `<data>/schedules.json` the host starts an ordinary task through `harness_start` (`rpc::dispatch`,
the call a window makes; in a daemon, through its shutdown gate). The core knows nothing of schedules: engine places,
the queue, budgets, project trust, session placement and the sandbox apply unchanged. No RPC method, card kind or
TypeScript contract change; observable through the journal. Time rules only: nothing listens, no port opens.

The loop (`schedules::spawn`) ticks every 30 s and re-reads the file each tick (applied without restart). Started by
`Daemon::listen` (`escaped`, `escape-server`). The window's embedded host must call
`escape_host::schedules::spawn(Arc::clone(&host))` after opening it (desktop change, not done in phase 1).

## File

```json
{
  "schedules": [
    {
      "id": "nightly-review",
      "enabled": true,
      "rule": { "times": ["02:30"], "days": ["mon", "tue", "wed", "thu", "fri"] },
      "project": "/Users/me/code/app",
      "prompt": "Review yesterday's commits and list risky changes.",
      "engine": "codex",
      "instance": "codex",
      "mode": "auto",
      "model": "gpt-5.5",
      "effort": "medium"
    }
  ]
}
```

- `id`: `[a-z][a-z0-9-]{0,39}`, unique. `enabled`: required. `instance`, `model`, `effort`: optional.
- `rule`: either `times` (1 to 24 local `HH:MM`) or `everyMinutes` (15 to 720, slots from each local midnight:
  0, n, 2n... before the next midnight), plus optional `days` (`mon`..`sun`, default every day).
- `mode`: `plan`, `ask` or `auto`. `full` is refused when the file is read.
- Unknown fields, a bad entry or more than 32 schedules: the whole file is refused, nothing runs, the reason is
  journaled once (`schedules.refused`). A missing file schedules nothing.
- The project folder is checked at start time (a missing folder is a start failure).

## Firing rules

- The rule is in the machine's local time zone. A time skipped by spring forward fires at the first instant after
  the gap; a time repeated by fall back fires once, at its first occurrence.
- Only slots after both the last handled slot and the moment the entry was first seen (as written) fire. A missed
  run (asleep, app closed) fires once on return: the latest slot only, never a burst.
- A slot whose previous run is still `starting` or `running` is skipped. A skipped or failed slot is not retried.
- 3 failed starts in a row disable the schedule (in the state file) until its entry changes.
- Editing an entry (any field, `enabled` included) starts it over: failures forgotten, no past slot fired.
- Clock moved back: no slot fires twice. A last slot more than 48 h ahead of the clock restarts the schedule from now.

## State

`<data>/schedules-state.json` (0600, written whole via a temporary file and rename): per schedule the entry digest,
`since`, `lastSlot`, `lastTask`, `failures`, `disabled`. Unreadable: moved to `schedules-state.json.illisible`,
`schedules.state_reset` journaled, every schedule starts over from now (a run may be lost, never replayed).
A task started by a slot has the id `desk-sched-<schedule>-<slot Unix seconds>`; before starting, the host checks the
journal for it, so a restart between the start and the state write does not start it again. `harness_start` returns
before the session journals `task.created`, so the slot is also marked handled with `starting: <task id>` in the state
file *before* the start, and cleared after it. A host that died in between finds the mark at its next start: a task
the journal knows ran; one it does not was lost, journaled `schedule.skipped` (`start_interrupted`), never started
again under that id. A mark that cannot be written starts nothing (`start_failed`, counted as a failure).

## Journal (machine events, task id `""`)

| Kind | Payload |
| --- | --- |
| `schedule.fired` | `schedule`, `slot`, `taskId`, `at`, `lateSeconds`, `engine`, `instance`, `mode`, `project` |
| `schedule.skipped` | `schedule`, `slot`, `taskId`, `at`, `reason`: `previous_running` (+ `previousTask`), `start_failed` (+ `error`, `failures`), `already_started`, `start_interrupted` (+ `error` when the journal did not read), `clock_reset` (`anchor`, no slot) |
| `schedule.disabled` | `schedule`, `failures`, `reason`, `at` |
| `schedules.refused` | `file`, `reason` |
| `schedules.state_reset` | `file`, `reason`, `at` |

The prompt is never journaled by the scheduler (the task's own turn journals its consigne as usual).

## Limits

Up to 30 s late. No webhook, no cron syntax, no per-schedule time zone. Not on the window's embedded host until the
desktop calls `spawn`. No UI or RPC: phase 2.

## Phase 2: RPC and the window's host (13/11/2026)

`harness_schedules` (reads) returns `Schedules`: each entry as written with its `run` (`sinceMs`, `lastSlotMs`,
`lastTask`, `failures`, `disabled`) when the kept state is about that very entry (same digest), `null` otherwise, plus
the bounds a form needs. Reading never sets a broken state file aside (`state::peek`); the loop does at its next tick.
`harness_schedules_save` (works) takes `{schedules}`, checks it whole with `file::parse` (so `full` and unknown
fields are refused before anything is written), then replaces the file; the loop reads it at its next tick.
Refused while the flag is off, naming it, before any file is read. Lines above that say "no RPC" describe phase 1. The desktop's embedded host calls `schedules::spawn` after opening (escape `src-tauri/src/harness/mod.rs`).
