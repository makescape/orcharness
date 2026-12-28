<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Budgets and engine places

The Kernel advertises `turnLimitsProtocol: 1`. The start, send and resume RPCs accept
`maxSteps` (positive 32-bit integer) and `maxCostUsd` (finite positive number).
The limits belong to this message, including a queued message recovered after a restart.
They do not change the durable task budget. Steps count the main turn's tool calls.
The host stops before executing a call above the smaller of the two step limits.
Cost counts usage deltas for this message, including reported sub-agent usage.
A missing report at completion or continuation, an unpriced model or a cost at or above
the ceiling ends the turn with an error. An in-flight request can cross the limit before
its cost arrives. Workers are separate tasks with separate budgets.

A task has a budget in tokens and dollars, and an engine has a limit on concurrent turns (DEV-ESC-32, 08/11/2026). Sole owner, `orcharness-kernel-core`: `harness/budget/` (`prices.rs`, `spend.rs`, `mod.rs`) and `harness/places.rs`; the engine does not apply the rule, and the model is only told of it at 80% (below, **Model note**).

- **Tokens** are reported per model and turn through `EngineStep::Usage`.
  [TokenUsage](../../kernel/core/src/usage.rs) separates uncached input, cache reads,
  short writes, long or unspecified writes, and output including reasoning.
  Each report replaces the previous one. `Spend::report` adds only the difference.
  Codex counts increases in `tokenUsage.total` for each thread and uses
  `tokenUsage.last` only until the first cumulative report. Its `inputTokens`
  includes cache reads and writes, and `outputTokens` includes reasoning.
  Claude reports each request (`claude.request`), then the result's `usage`,
  including any remaining output even on failure. Since 04/12/2026 a streamed
  request is journaled at `message_stop`, the next request's start or the turn's
  result, with its full `outputTokens` and `startedAtMs` from `message_start`.
  The native CLI's unstreamed request is still journaled at its first frame
  without these fields. ACP reports end-of-turn usage with cache reads separate
  from input and reasoning added to output.
- **Dollars** are API equivalents. [Prices](../../kernel/core/src/harness/budget/prices.rs)
  compiles the table with `PRICES_AS_OF` set to 2026-12-21.
  The Claude rows use [Anthropic's first-party prices](https://platform.claude.com/docs/en/about-claude/pricing)
  read on 13/11/2026, 22/11/2026 and 01/12/2026. They include Haiku 5.5's higher
  rates above 100,000 prompt tokens, dated aliases for Haiku 4.5 and Opus 4.5,
  and separate `@fast` rates for Opus 5.5, Opus 5, Fable 5.2 and Mythos 5.2.
  Claude cache writes cost 1.25× the input rate for 5 minutes or 2× for 1 hour.
  [The shared OpenAI table](../../kernel/core/src/harness/budget/openai-prices.json)
  supplies Standard API reference rates in USD per million tokens for `gpt-6.1-sol`,
  `gpt-6.2-sol`, `gpt-6.2-astra` and `gpt-6.3-astra`. These rates estimate API
  equivalents independently of subscription charges. An absent tier uses the Standard
  reference. Explicit `default` and `standard` select that rate. Other tiers, including
  Codex's `@fast`, stay unpriced. A null cache-write rate matters only when that kind
  has nonzero usage. For example, a long or unspecified write on `gpt-6.1-sol` has no rate.
  A directly reported USD cost takes precedence. Without a usable cost or rate,
  `budget.unpriced` warns once per model. The task's token budget still applies.
  A per-message `maxCostUsd` stops the turn when its cost cannot be established.
- **Prompt size** selects the tier for the whole report. For the four GPT models above,
  `long` applies strictly above 272,000 prompt tokens, including reads and writes.
  At exactly 272,000 the Standard rates apply. `Spend::add` evaluates each report
  separately. A model's largest earlier prompt in the same turn sets a floor so
  output reported later still uses the corresponding rate. A report spanning
  multiple requests or a short request following a long one can therefore cost
  more than the underlying requests. The compiled tiers never lower a rate.
- **Estimates** in `budget.usage` mark the application of a higher prompt tier.
  `added.estimated` describes the increment. The task-wide `estimated` stays set
  across turns and reopens. The bench sets `costEstimated` when the run or a
  worker had an estimate, and leaves its cold cost unknown. Nonfinite costs
  stay unknown. Prompt sizes saturate to avoid selecting a cheaper tier by
  overflow. Writes of unspecified duration count as long writes and have
  no separate estimate flag.
- **Not done: usage journaled before the tiers is not repriced** (28/11/2026). A task reopened after this change restores the dollar total its journal holds (`spend.rs`): a long-context request counted at the standard rate before the tiers keeps that lower amount, so the dollar limit of such a task can still be crossed by the difference. Only usage reported from now on is counted at its tier. A task that matters can be given a fresh limit, or forked.
- **Not done: prices overridden by the user** (28/11/2026). A user's file over the compiled table was tried and removed after two reviews: an invalid file falls back to prices that may be below what the user meant, so a dollar limit could be crossed unseen, and making that safe touches every path where a limit is set or a turn starts (a limit set while the turn waits for a place, costs counted on the fallback staying in the total after the file is fixed, the file changing between its check and its opening). The table is compiled into the binary. Update OpenAI rates in `openai-prices.json` and the matching `PRICES_AS_OF` in `prices.rs`. Claude rates stay in `prices.rs`.
- **Journal**: `budget.set` (`tokens`, `usd`, `pricesAsOf`) when a budget is set; `budget.usage` on every report, even if the turn later fails (`source` `engine` or `agent`, task totals `tokens` and `usd`, `priced`, `unpriced`, `estimated`, `added`, `models`); `budget.warning` at 80% of a limit, once per limit and budget; `budget.exceeded` at 100%. The turn then stops: `Engine::abandon_turn` (Codex interrupts its turn and keeps its thread; Claude Code and an ACP agent stop, and the session must be reopened), checkpoint as at every turn end, then `turn.failed` with `reason: budget`; worktree and checkpoints remain. While the budget is spent, a turn fails the same way before the engine starts. `Harness::set_budget` changes it (empty budget: no limit), what has been spent remains. A reopened task rereads its budget, cumulative usage and alerts from the journal (`Spend::journaled`), across all turns. A task with a budget whose engine reported nothing in a turn says so (`budget.unmeasured`, `source: engine`): the scripted engine and container bench report nothing.
- **Model note** (29/11/2026): once a limit of the task's own budget is at 80% or more, the next completed tool result of the turn carries a note in English for the model (`budget_note`, `harness/turn/mod.rs`), with the tool-call note under the same `--- turn limit ---` header ([task-runtime.md](task-runtime.md), "Turn limits"). It says which limit, what the engine reported so far against it (tokens, or API-equivalent dollars, marked as a possible overestimate when tiers applied) and its share, floored; that reports can lag, so the real figure may be higher; that at the limit the turn is stopped after its checkpoint, even before the final answer; to wrap up and give the final answer (with `orcharness.say(text, final=True)` in explicit mode); and that the user can raise the budget and continue. It gives no amount left: usage is only known from the engine's reports, which lag (an ACP agent reports once at the end of its prompt). Each limit is told once per turn, also in a turn that starts above 80% (crossed earlier, the task possibly reopened): the model of that turn may not hold the earlier note, and an engine that reports at the end of its prompt crosses the share after its last tool result. The state is a per-turn list, nothing journaled: a reopened task rebuilds its totals from the journal as before and its next turn is told on its first tool result. A context rebuilt from the journal (`runtime.context`: another engine, a compaction) leaves the note out of the results it replays (`project_range`, `harness/runtime/context.rs`), so a budget raised since is never contradicted by an old request to wrap up; a context rebuilt in the middle of a turn that was already told is not told again in that turn. Dollars show cents from $1 up and two significant digits below. `budget.warning`, `budget.exceeded` and the stop at 100% are unchanged; no flag, as a budget is opt-in already. Only the results orcharness owns carry it: a refused call does not (the next completed result does), nor a turn without a tool result. **Not covered**: a sub-agent's own turn inside `delegate` (its usage reaches the task when the call returns, so only the result of the cell that called `delegate` can carry the note); and native-tools mode, where the engine's own tools answer the model and orcharness only answers permission requests, which carry no text for it.
- **Usage over time** (30/11/2026): `harness_usage_summary` (`{sinceMs, untilMs}`, read, RPC contract `UsageSummaryCall` / `UsageSummary`) answers the tokens and API-equivalent cost of a UTC period per 15-minute slot, provider and model, for the usage page of a window. Every real time zone is a whole number of quarter hours from UTC (India +5:30, Nepal +5:45, Chatham +12:45), so a window regroups the slots exactly into its local hours and days, daylight saving included. Refused: an empty period, a bound that is not a multiple of 15 minutes, more than 100 days, a host that is not ready. Pure counting in `orcharness-kernel-core/src/harness/usage_summary.rs`; the host (`reads.rs`) reads the journal and maps each engine to its provider with the registry (`activity::provider_of`). What counts is each `budget.usage` of a task, as the budget counted it: since this change it carries `engine` (the turn's engine as in `turn.started`, or the sub-agent's `launch.engine` as in `agent.started`) and, on each entry of `models`, `usd` (`null` without a price) and `estimated`, from the same `Spend::add` as the budget, prompt floor included; the read-only estimates below leave `Spend::journaled` unchanged. An older report finds its engine in its `agent.started`, else its `turn.started` (read with `Journal::usage_read` when the turn started before the period), else the engine's own usage event of its turn; its cost is its `added.usd`, exact with one model, split in proportion to each model's price with several (`costSplit: "proportional"`, shown "≈"). Tokens without a price are counted with `costUsd: null`. `budget.pool_usage` (a copy of a worker's report in its coordinator) and events without a task are never counted. The journal has an index `events_by_kind_ts(kind, ts_ms)`, created on every read-write open with `IF NOT EXISTS` and without raising the schema version, so an older orcharness still opens the journal; `Journal::kinds_between` reads one indexed range per kind (90 days of a journal of one million events, 50 000 of them `budget.usage`: about 150 ms in a release build on a Windows laptop, test `usage_read_of_90_days_in_a_million_events_is_fast`, `#[ignore]`).
- **Usage of a deleted task** (30/11/2026): deleting a task (`Harness::delete_task`) replaces its journal by one `usage.retained` event (task `""`, no turn, at the time of the deletion) holding `deletedTask` and its slots per engine and model: numbers and model names, never a consigne or a path. `Journal::delete_task_retaining` inserts it and deletes the task's events in one SQLite transaction: a failed deletion leaves both as they were, and a deletion asked twice writes one rollup, as the second finds nothing left. A task that never reported usage leaves none. `harness_usage_summary` reads every `usage.retained` (one per deleted task, whatever its time) and counts the slots that fall in the period, the deleted task among the distinct tasks of its providers. `harness_factory_reset` erases them with the rest of the data, on purpose.
- **Sub-agents**: counted in the task that launches them, based on the last report from their engine, at the end of the `delegate` call (not during it); if a sub-agent's engine reports nothing, this is stated (`budget.unmeasured`, `source: agent`, `agentId`) when the task has a budget.
- **Workers**: a separate task, with its own budget, same limits as the coordinator at launch, its own cumulative usage; the coordinator does not count what its workers spend. A job with 8 workers can therefore spend up to 9 times the budget.
- **Places**: `HarnessConfig::max_agents` (registry id, `Engine::id`: `codex`, `claude`, an ACP agent; an absent engine has no limit) caps concurrent turns for an engine, including all tasks on the host. A place is held by a turn, including pending cards, and released at its end: an idle session holds none. Without a place, the turn waits in the queue, first come first served (`turn.queued` with `limit` and `running`, then `turn.placed`), never a silent failure; Interrupt (`agents_stop`) removes it (`turn.failed`, `reason: interrupted`). A worker with no place is still launched by `spawn_task`; its first turn waits, and `wait` reports it in queue (`WorkerStep::Queued`). A coordinator releases its place during `wait`, which its workers can take, and takes it back afterward (if interrupted, it takes it back above the limit to finish its turn). Sub-agents do not take places: they live within their task's turn. `Harness::engine_places` returns limits, running turns and queue, for "Exécution et file" (Execution and queue; DEV-ESC-45).
- **CLI**: `--budget-tokens`, `--budget-usd` (budget for each launched task, `HarnessConfig::budget`) and `--max-agents codex=2,claude=3`, on all commands that open the harness (`run`, `demo`, `usecase`, `bench`, `task fork`). Not yet: a budget passed through `harness_start` and `harness_resume` (optional field), or configured in the console; the host opens the harness without a budget.
- **In the app** (DEV-ESC-45, 08/11/2026): each machine keeps its limits in `engine-limits.json` in its data (`orcharness-kernel-host/src/places/`, sole owner on the host side: `{"limits": {"codex": 2}}`, private, written all at once through a temporary file rename), read when the host opens and passed to `HarnessConfig::max_agents`. Absent: no limits. Unreadable, or a limit outside 1 to 8: no limits at all, never a partial set, and `error` explains this on screen; a new limit replaces this file, moved aside as `engine-limits.json.illisible`. `harness_engine_places` (read: each engine in the registry in order, then any others counted by the harness, with `limit`, `running` and `queued`: task and `sinceMs`, from `Harness::engine_places`) and `harness_set_engine_limit` (registry `engine`, `limit` from 1 to 8 or `null`; in `STARTS_WORK`), RPC, both return this `PlacesView`. A limit is written first, then applied immediately by `Harness::set_engine_limit`, without restarting the app: a queued turn that now has a place starts, a running turn is never stopped by a lower limit; an unwritten limit is not applied. An SSH machine has its own limits in `~/.orcharness/data`; with an older `orcharness-kernel-server` ("unknown method"), the screen says so and its sessions start without a limit. The transcript projects `turn.queued` (`moteur prises/limite`) and `turn.placed` (`moteur`) as notices, which the thread displays as plain text, and the status line of a queued turn says "En file : Codex est plein (2/2)" (Queued: Codex is full (2/2)), neutral (`queuedTurn`, `engine-places.ts`). Prototype limits previously kept in `localStorage` (`escape.slots.limits.v1`) did not control anything: removed once when the screen opens (`dropFormerLimits`), never applied.

### Activity and cost coverage (21/12/2026)

`harness_activity` groups turns by local day and hour, and token increments by local
day. Both activity and usage summary map Codex's journaled `orcharness` and `codex` to
`chatgpt`. They match complete engine names and legacy aliases. A name containing
`codex` somewhere inside it is insufficient.

`Journal::activity_read` reads one SQLite snapshot. For tasks with cumulative reports
in the window, it streams earlier reports of the same kind to establish each thread's
highest counter. It leaves out earlier prompts, tool results and unrelated tasks.
If the counter was 100 before the boundary and reads 120 inside it, activity counts
20. A duplicate or a late lower reading contributes zero. A new thread starts at zero.

Both RPCs prefer recorded increments and preserve a recorded zero. Activity counts
sub-agent costs under the parent turn. Usage summary assigns those reports to the
sub-agent's engine. Neither view sums cumulative task costs.

| Field | How to read it |
| --- | --- |
| `costUsd` | Sum of the priced portion, or `null` if no amount is available. |
| `costComplete` | Activity only. False if a turn or part of a report lacks a price. |
| `costEstimated` | Optional in RPC 4 on activity rows and usage buckets. Treat absence as false. True if any contribution used a prompt-tier estimate or a reference price for historical usage. |
| `costSplit` | Usage summary only. `proportional` means several models shared a recorded total and the split was inferred. |

Coverage and estimation are independent. If an older report has no amount, the
readers can estimate it from measured token counts and a known model and tier.
Missing or unsupported rates leave those tokens in an unpriced bucket, separate
from priced usage of the same model. Historical estimates never alter a task's
recorded spending, warnings or limits. A retained rollup keeps its estimate flag.

### Prompt cache misses (01/12/2026)

The bench (`cache_trace`) and live sessions (`CacheWatch`) share the request counter reader
in `harness/usage_summary/cache.rs`. Claude requests are scoped to a session and parent,
Codex requests to a thread, and direct requests to a driver. The live comparison is per task.
It starts over after a compaction, context reconstruction or resume, engine exit, restart,
switch, task reopening, return to a checkpoint (a turn taken back) or harness restart. It skips unmeasured cache reads, empty usage and
additional streaming increments for one direct request. The bench keeps its own trace.

The comparison uses the smaller of the previous cached prefix (reads plus writes) and
the current input. A drop in reuse greater than 1,024 tokens produces `cache.miss`.
The journal retains `missedTokens`, `promptTokens`, `cachedTokens`, `model`, `modelChanged`,
`idleMs` and `reason`. Direct drivers can report a selected model just as Claude can.
`model_changed` takes precedence over `idle` (five minutes since the previous request,
using start times where available). The remaining category, `prefix_changed`, is a
heuristic. Counters alone cannot distinguish a changed prompt from a provider cache
eviction or routing change. The notice reports the measured drop without asserting a cause.

Before applying an explicitly changed model in an ongoing Claude session, the host journals
`cache.model_change` with `engine`, `fromModel`, `toModel` and `estimatedUncachedTokens`, and sends the
corresponding transcript notice. The estimate is the cached prefix last observed for the main Claude
conversation (cache reads plus writes). It is available when that conversation reported a model and a
nonzero cached prefix. The models are compared, not their names: `opus` is no change for a session that ran
`claude-opus-5-6`. What the engine cannot resolve (`Engine::resolved_model`) is not announced. A later `cache.miss` reports the measured result of the new request.
