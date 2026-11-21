# Shared orchestration budget (DEV-ESC-110)

The experimental `orchestration.pool` flag defaults to off. A shared budget
belongs to the coordinator. It covers that task, its workers and the
sub-agents of either. Existing task-local budgets remain independent
ceilings. The smaller available allowance governs execution.

## Journal and protocol

The host accepts `harness_budget_set { taskId, tokens?, usd?, shared }`.
The shared form applies to the coordinator. Worker IDs are refused. Omitting
both limits clears the ceilings, retaining spend. A read returns limits,
known tokens, known priced USD and measurement completeness. Both operations
are gated by the same protocol capability. Numbers must be finite and
positive and token limits must be JSON-safe integers.

- `budget.pool_set { tokens?, usd? }` records an explicit human decision.
- `budget.pool_usage { from, turn, source, delta: { tokens, usd } }` records a
  usage delta under the coordinator. `usd: null` means some of it is unpriced.
- `budget.pool_unmeasured { from, turn, source }` records omitted telemetry.
- `budget.pool_warning { limit, used, budget, ratio }` records the first
  warning after a limit change. `budget.pool_exceeded` records the crossing.

The source is the coordinator or worker task ID. The usage source identifies
an engine or a delegated agent. Process a cumulative engine report through
the task's existing report-delta logic. Commit the individual and shared
usage records in one SQLite transaction. The worker's later deletion cannot
remove the coordinator's copy. Rebuild the pool by summing those deltas
from the coordinator journal. Payment estimates come from the same price
table as the task-local budget. Expose incomplete totals as such.

## Enforcement

Check the shared ceiling before a turn, after a wait for an engine slot,
before a worker is created, and before an automatic coordinator wake.
Check it again after an engine usage report and before the next tool or
delegation. Usage already incurred is attributed even after a ceiling is
crossed. Parallel engine calls can report spend late, so a budget is an
admission and stop rule based on reported spend. It cannot reserve an exact
provider charge before the provider reports it.

Delegated agents on a shared pool commit usage as each engine reports it.
Their cumulative reports have independent watermarks. A completed or
interrupted agent still accounts for its trailing report and records missing
measurement. A Codex engine waiting on its socket rechecks the same shared
budget, including when a sibling crosses the limit. It leaves pending tool
requests unanswered when interrupted.

Before answering a Codex tool under a token ceiling, compare the remaining
pool to two recent request sizes plus the serialized response size. This
allows for one late report and the proposed continuation. An insufficient
balance publishes `budget.pool_early_stop` so peers stop while settling
their own reports. A new explicit budget clears the early stop while
preserving usage and completeness. Provider calls can still report in
batches, so the estimate does not imply a hard provider-side token cap.

Codex's thread-level absolute counters supply the accounting delta. A
rate-limit update can repeat the same total and nonzero last request.
The live loop and stop drain use the same watermark, which persists across
turns and is reset on a new thread. The last request supplies the admission
estimate.

If measurement is incomplete for a configured ceiling, further admissions
are refused because the remaining allowance is unknown. The user may clear
that ceiling explicitly; this keeps the recorded usage and its incompleteness.

```
Coordinator / worker / sub-agent usage
  |
  v
Coordinator journal (durable deltas)
  |
  +--> known counters + measurements missing
  |
  +--> ceiling crossed --> hold wake / refuse launch / stop next step
```

A failed write interrupts the turn. A restart uses recorded usage and settlement
evidence. On a forced stop the Codex adapter requests interruption, then drains
trailing usage for that turn without answering any pending tools. The harness
persists the remaining delta before acknowledging the failure. The
`budget.inference_settled` event records the phase and whether final accounting
was confirmed. An observed completed provider turn with metering can settle a
failed harness turn. A provider interruption or missing telemetry leaves the
recorded deltas as a lower bound. Reopening preserves both an explicitly settled
receipt and an incomplete one. The desktop budget editor and Missions tab read the
coordinator journal after reconnect.
