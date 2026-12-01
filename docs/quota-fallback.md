# Quota fallback (`quota.fallback`)

Experimental, off by default. Owner: `host/termorcharness-host/src/fallback/` (`decide.rs` pure decision, `policy.rs` file,
`mod.rs` host edge, `relay.rs` the relay after a refused turn). Turn it on per machine: `flags.json` `{"quota.fallback": true}`, `TERMORCHARNESS_FLAGS` or `--flag`.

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
`refusal` in `turn.failed` (`termorcharness_core::refusal`): `quota` (`limit`, `resetsAtMs`), `rate_limited`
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
  limit is never relayed: a billed account needs the user's word. Since 29/11/2026 a turn ended by a stop or an
  interruption (`reason: interrupted`, the user's Stop included) is never answered, whatever refusal it carries; nor
  is it parked by `quota.wait` (`quota_wait::refused`).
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

## Waiting for the quota in the session (`quota.wait`, 28/11/2026)

Experimental, off by default, settable from a window. Separate from the relay above, which it does not change and
whose file it never uses. Owner: `host/termorcharness-host/src/quota_wait.rs` (decision, wake loop, start-up sweep) and
the admission state of `session.rs`. With both flags on, both run: the relay answers from its file as described above,
and the session's wait does what this section says.

**Reset time: structured fields only.** `resetsAtMs` of a `quota` refusal comes from Claude Code's `rate_limit_event`
with status `rejected` (`resetsAt`) or from Codex's last `account/rateLimits/updated` (the used-up window's
`resetsAt`). An error's words never give a time (`classify_text` always leaves it empty), so an ACP agent never waits.
The delay is `resetsAtMs` minus the wall clock, checked (no overflow, strictly ahead, at most 7 days with the grace).

**When a refused turn parks.** At the end of the turn, under the session's admission lock, all of these hold:
`quota.wait` on, not a worker; the turn is the task's last and its `turn.failed` carries a `quota` refusal with a reset
time in range; no interruption since the turn was admitted; no other turn admitted meanwhile; the turn journaled only
bookkeeping (`turn.*` lifecycle, `engine.message`, `budget.*`, `session.engine_ready`, `task.engine_exited`,
`engine.<x>.init|usage|context|isolation|rate_limits|rate_limit`; any other kind, known or not, is an action); and the
request can be sent again as it was (text only: no attachment, no review, no `/command`, not a goal's or mail's turn).

- A refusal without a reset time, or with one already past, changes nothing and is not journaled.
- Interrupted: `cancelled`. Another turn admitted: `replaced`. Actions, or a request that cannot be resent:
  `no_wake`, with the reset time in the reason and on the status line. Past a cap: `gave_up`.
- Parked: `wait`. The idle session's status line (`TaskView.error`, through the usual `Status` update) reads
  `En attente de quota jusqu'à HH:MM` (local time; `jusqu'au JJ/MM à HH:MM` on another day). No RPC or contract change.

**Wake.** The due time is a monotonic `Instant`: the reset delay plus 10 s from parking. A wall-clock jump after
parking neither advances nor delays it. A thread of the daemon (`quota_wait::spawn`, started only with the flag on)
looks every second at the open sessions alone: no provider instance, account, usage or secret is read. A due wait goes
through `HarnessHost::wake_quota`: the reset gate, the holds (deletion, apply, publication) and an engine update
refuse it as they refuse a send, and it is tried again at the next tick. Then `Session::claim_quota_wake`, under the
admission lock, checks the wait is still there and due, the session idle with nothing queued and not closing, and the
deadline not passed. It journals `resume`, then admits `Turn::goal(consigne)` through the same admission as a send.
The engine, model and permission mode are the session's, and the budget applies as to any turn.

**Bounds.** A request (its first refused turn, `originSeq`) wakes at most 3 times. All its waits end within 7 days of
its first parking, grace included, with no extra margin. A woken turn refused again (no action) parks again with the
same origin and count. Beyond either cap: `gave_up`, and the task stays failed.

**What ends a wait.**

- The user's interruption (`harness_interrupt`), or Stop (`harness_stop`, which raises the interruption too): `cancelled`,
  the status line says `Attente du quota annulée`.
- Any admitted turn, a message sent by the user or queued durably, a mail or a goal's turn: `replaced`. The admission
  takes the wait away before the turn is queued, so a wake can never send a replaced request.
- An interruption while the woken turn runs: that turn is interrupted as usual, and if it is refused again it does not
  park (`cancelled`).
- Closing the session: `abandoned`.
- A stop of the daemon: the wait is in memory and is gone. At the next start with the flag on, a task whose last
  `task.quota_wait` is a `wait` gets an `abandoned` entry (journal entries of the last 14 days). With the flag off at
  restart, nothing is journaled.

**Journal and thread.** Every decision is a `task.quota_wait` event (`decision`: `wait`, `resume`, `cancelled`,
`replaced`, `no_wake`, `gave_up`, `abandoned`; `reason` in French; for a wait and what ends it, `failedSeq`,
`originSeq`, `resetsAtMs`, `wake`, `maxWakes`). It appears in the thread as a
`quota wait decision=… resets=… wake=n/3 · reason` notice. A failed journal write is printed on stderr and does not
stop the wait.

**Tests.**

- `quota_wait::tests`: the range check (past, now, the 7-day edge with the grace, overflow); bookkeeping versus actions;
  the parked request; no reset time (including a time in an error's words), a past one, a spending limit, another
  turn's refusal; each reason said (interrupted, replaced, not resendable, acted, wake cap, deadline, beyond 7 days);
  the start-up sweep, once.
- `session::quota_wait_tests`: wake once at its time with its own text, and a refusal again keeps the origin and
  counts a wake; cancel before the wake, interruption during the woken turn, interruption before the park; a message
  replaces the wait and only its own request wakes after its refusal; close abandons; a deadline passed during a hold
  gives up.
- `tests/quota_wait.rs`, `termorcharnessd` with the scripted Codex on the non-default instance `codex-b`, reset two
  seconds ahead, real clock: parked with its status line, woken, the second prompt the fake received equal to the
  first, journal `turn.failed`, `wait`, `resume`, `turn.started`, `turn.finished` in order, no engine change; a
  message replacing the wait, refused in turn, the only one woken; a turn that ran a cell (`no_wake`) and a time in
  an error's words (nothing); an interruption (no wake); the daemon killed and started again (`abandoned`, no wake).

**Limits.** Text-only requests are woken: a turn with attachments, a review, a command, or a goal's or mail's turn
gets `no_wake`. A worker never waits. The wake sends the same text again, so an engine that kept the refused prompt in
its own session sees it twice. The window has no dedicated state or cancel button: the status line, the thread notices
and "Interrompre" are all it has. Not tried against a real used-up account, Claude Code included (its structured
event is covered by `termorcharness-engine-claude`'s classification tests only).

### Known defects: keep `quota.wait` off (review of 28/11/2026)

Two rounds of review left these open, and the flag was merged off by default for that reason. With it on:

- An interrupt or a close can lose to a wake-up that is already queued: the turn starts although the user cancelled.
- With orchestration mail or wakes enabled, a claimed wake-up goes through the durable queue and can run after a
  daemon restart, before a newer instruction, even with the flag turned off since.
- A message that replaces the parked one, and is itself rejected before a turn starts (a refused model change), can
  inherit the earlier refusal and be sent later without that model choice.
- If the engine exits while parked and the user signs the same instance into another account, the wake-up runs on
  that account.
- A worker refused on its first prompt can start another turn after its plan recorded the failure.
- A replacement whose durable write fails still clears the parked request and its wake-up count; with
  `quota.fallback` also on, each flag can retry the same refusal; the embedded (in-process) host parks without a timer;
  the notices are appended to the journal directly and miss the live transcript.

The review is in the Codescape report `2026-11-28-pi-unharnessed-comparaison.md` (« Suite donnée »).
