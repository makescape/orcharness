# Quota fallback (`quota.fallback`)

Experimental, off by default. Owner: `host/codeharness-host/src/fallback/` (`decide.rs` pure decision, `policy.rs` file,
`mod.rs` host edge, `relay.rs` the relay after a refused turn). Turn it on per machine: `flags.json` `{"quota.fallback": true}`, `CODEHARNESS_FLAGS` or `--flag`.

## Contract

Before a turn is dispatched (`harness_send` on an idle session, `harness_resume` on a closed task), the host reads the
policy file, then real usage, and may move the task to another provider instance of this machine:

- The switch is the window's own engine switch: an idle session is closed, then `resume` reopens it on the fallback with
  this turn first; `resume` journals `task.engine_changed` (`fromInstance`/`toInstance`) and the engine starts from the
  recap. No second switch path exists.
- Never onto an instance the policy does not list for the current one. An empty list is an explicit refusal.
- Never during a turn: a running, starting or failed session is left alone; the session is closed under the sessions
  lock only while idle on the instance decided for.
- Another sign-in to the same subscription (same provider, address and organization, as the account reads) is no
  fallback: it shares the used-up window. It is skipped with its reason.
- Unknown usage is unknown, never zero: no reading of the current instance (or only windows without a percentage)
  decides nothing; a fallback whose usage is unknown is skipped.
- A fallback that is unknown on this machine, disabled, unavailable, signed out or without its engine's program is
  skipped with its reason; the next one in order is tried. An API-key instance has no window to exhaust.
- Exhausted means a window at 100 % or more whose reset time is still ahead (or unknown).
- Nothing is remembered between dispatches: on a fallback, the instance the task left ("home") is read again before
  every dispatch, and the task returns to it as soon as its window reads open.
- Another engine never inherits the composer's model (`turn.model` is cleared); the same engine keeps it.
- The flag off: `resume` and `send` run exactly as before, no file read, no account read, nothing journaled.

## Policy file: `<data>/engine-fallbacks.json`

```json
{ "fallbacks": { "claude": ["claude-travail-1", "codex"], "claude-cle": [] } }
```

Keys and values are instance ids (`providers.json`). Read again before every dispatch, so an edit applies without a
restart. Refused whole (feature off, reason journaled and printed) on invalid JSON, an unknown field, an invalid id, an
instance listing itself, a duplicate, or more than 8 fallbacks. An id unknown on this machine is not an error: it is
skipped at decision time. A cycle (`a → b → a`) is allowed: at most one switch per dispatch, onto an instance just read
as open, so it never turns round. No file: nothing falls back, but a task on a fallback still goes home.

## Journal: `engine.<engine>.quota_fallback`

Signed by the engine the journal last names (`record_engine_fact`), so `task_engine` and `record_engine_change` read the
same before and after it. Ignored by the transcript projection. Payload:

| field | meaning |
| --- | --- |
| `decision` | `switch`, `return`, `stay`, `off` (policy unreadable), `failed` (the reopening failed) |
| `reason` | French sentence, why |
| `from`, `to` | instance left, instance chosen (`null` unless switch, return or failed) |
| `home` | instance the fallback chain started from, after this decision (`null` when home) |
| `window` | `{limit, used, resetsAtMs, live}` of the exhausted window, when one decided |
| `skipped` | `[{instance, reason}]` fallbacks passed over, in policy order |

Nothing is journaled when the flag is off, during a turn, or when the policy says nothing of the instance and the task
is not on a fallback. A switch that cannot be journaled does not happen. The task is on a fallback when its last
`task.engine_changed` directly follows a `switch` decision to its current instance; a `failed` entry, a return or a
later change chosen in the window ends the chain. This survives a restart: the journal alone carries it.

## Tests (13/11/2026 hardening)

- `fallback::tests::end_to_end` (Unix): a real session of the scripted ACP agent with a real kernel. Turn 1 on the
  default instance; its window exhausted, the resume goes to a second instance of the same driver, from the recap (the
  agent's first prompt names turn 1), runs a kernel cell after its card, and journals the `switch` right before
  `task.engine_changed`; still exhausted, the next resume `stay`s after reading the home window again; reopened, the
  task goes `return` home. A `worker.spawned` in the journal then keeps a send on its instance (`stay`, reason said).
- `a_declarative_instance_serves_as_a_fallback_only_with_its_flag`: with `providers.declarative` on, an
  `openai-compatible-*` instance listed in the policy is chosen (API key, no window) and binds with its own key; with
  that flag off it is skipped as an entry of no driver.
- A switch target of the same driver reuses the engine already resolved; a target whose driver no longer resolves,
  or that is being updated, or that does not bind, leaves the send on its instance (`stay`), never an error.

## Limits (phase 1)

- No RPC method, card or TypeScript contract change: observable through the journal and tests only. The window learns
  of a switch by the `task.engine_changed` notice and the session state, not by a dedicated update; its composer may
  still show the old instance until it reloads the session.
- A send does not carry the window's `workers` choice and the journal does not record it, so a switch from `send`
  would reopen without the workers tools. Kept safe rule: a coordinator with spawned workers (`worker.spawned`), or a
  worker task, is never switched from `send`, only at its resume (tested end to end). A session with the workers on
  that has spawned none yet still switches from `send` and loses the tools until the window reopens it.
- Reading usage may start the engine's CLI (Claude Code's probe, Codex's app-server): a dispatch on a policy-listed
  instance waits for it. Instances absent from the policy cost nothing.
- If the reopening fails after the session closed, the error says so and the task stays closed, resumable; the turn
  text is not resent automatically.
- No identity check beyond "an instance of this machine's book": the policy author vouches that its instances are theirs.

## Phase 2: RPC (13/11/2026)

`harness_quota_fallbacks` (reads) returns `QuotaFallbacks` (`file`, `state`: `absent` | `ready` | `refused`, `reason`,
`fallbacks`, `maxFallbacks`); `harness_quota_fallbacks_save` (works) takes `{fallbacks}`, checks it whole with
`policy::parse`, then replaces the file (`modules::replace`: written whole; a file that did not read is kept beside as
`engine-fallbacks.json.illisible`). Refused while the flag is off, naming it, before any file is read. Lines above that say "no RPC" describe phase 1.

## Refused turns (phase 3, 26/11/2026)

**Classification (core).** `Engine::refusal()` says why the provider refused the turn that just failed, journaled as
`refusal` in `turn.failed` (`codeharness_core::refusal`): `quota` (`limit`, `resetsAtMs`), `rate_limited`
(`retryAfterMs`), `overloaded`, `connection`, `spend_cap`. Claude reads the turn's `rate_limit_event` whose status is
`rejected` first (window and reset time), then the assistant `error`, `api_error_status` and the result's words (a plain
429 is never a quota); Codex reads `codexErrorInfo` (`usageLimitExceeded`, `rateLimitExceeded`, `serverOverloaded`,
the spend limits, the connection failures) and names the used-up window from the last `account/rateLimits/updated`;
an ACP agent is read by its error's words.

**Temporary refusals (core).** `rate_limited` and `connection` are waited out, then the same session goes on, within
the four continuations of a turn (`runtime.turn_continued`, `cause` the kind, `waitedMs`): the provider's delay, else
15 s doubled at each attempt, never more than 2 min. A stop ends the wait without another request. A quota or a
spending limit is never retried on the same account. `overloaded` keeps the continuation it already had.

**The relay (host, `relay.rs`).** With the flag on, a session whose turn failed tells the relay (`Postman::turn_ended`);
a thread of the daemon (`relay::spawn`, next to the schedules) looks at it within 250 ms, and at every pending relay
every 5 s:

- Only the task's last `turn.failed`, with a `quota` refusal and no `turn.started` since, is answered. A spending
  limit is never relayed: a billed account needs the user's word.
- Durable intent: the task is written to `<data>/quota-relays.json` (`{version: 1, relays: {task: {failedSeq,
  dueMs}}}`) before anything is done, and removed once it went on. A file that does not read stops the relay and is
  kept as it is. A restart replays the file; an entry whose task took a turn since is dropped, so a relay done before
  the stop is never done twice.
- Stopped first: an `engine.execution_unconfirmed` in the refused turn blocks the task (`blocked`, once): the old
  attempt may still write, the user checks the worktree and resumes it.
- The decision is `decide`'s, the instance that refused read as exhausted on the refused window whatever its usage
  says. A switch is the window's engine switch (an idle session closed and reopened, a closed task resumed), with a
  first prompt saying the previous turn stopped at its account's limit and that the worktree keeps its files; the
  engine starts from the recap.
- No relay: the task waits (`wait`, `dueMs`) until the window's reset time plus 30 s, or an hour when the provider gave
  none; then the turn is sent as a window sends it (`resume`), the dispatch's own fallback applying (home first). A
  refusal again starts a new cycle.
- Journal: the decisions are `engine.<engine>.quota_fallback` with `cause: {failedSeq, refusal}`; the transcript shows
  them as `relay decision=… from=… to=… limit=… resets=… due=… · reason` notices, the ones without a cause stay out.

**Workers and plans.**

- A worker's relays are approved with it: `WorkerSource::relays` gives the policy's list for its instance (flag on),
  journaled as `worker.relays` in its `task.created` and part of its route digest (only when not empty, so a route
  approved before keeps its digest). The relay of a worker uses only those (the instance it fell back from too); the
  others are skipped as `relais non approuvé pour ce travailleur`.
- A worker or a coordinator is relayed by closing its idle session, then resuming it as a closed task; a coordinator
  keeps its workers tools. Workers it starts while on a relay take the instance it fell back from (the identity
  their plan approved) and are relayed themselves when refused.
- While a worker awaits its relay (its last turn's first end is a `quota` refusal, the flag on, no `blocked` decision),
  the plan and `wait`/`result` read it as working, never failed: a node after it waits. A later second end of the
  refused turn (an old attempt's) changes nothing, and an accepted checkpoint is only a turn that started and ended
  on the engine now journaled (`task.engine_changed` closes any turn left open).

Tests: `fallback::relay_tests` (journal-only unhappy paths, then a real session of the scripted ACP agent refused for
its weekly limit after it wrote a file, relayed to a second instance that goes on from that file; a worker held to its
approved relays), `refusals` in `tests/end_to_end` (temporary limits), `plans::an_automatic_plan_waits_for_a_worker_
relayed_after_its_quota_ran_out` (worker A refused after writing, B done, the integration waiting, a late end of the old
A ignored, a restart in the middle of the relay, A going on from its file, then the integration on A's and B's accepted
results), the engines' `refusal` tests.
