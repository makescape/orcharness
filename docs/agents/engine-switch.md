<!-- Written on 2026-12-07 for the inser client: switching engine in an open session. -->

## Switching engine in an open session

Until 07/12/2026 a session kept the engine `harness_start` gave it; the only way to another engine was to close the
task and reopen it with `harness_resume` on that engine (a new kernel, the reopen recap). Since then a message of
`harness_send` can name another engine: the same open session (same task id, worktree or folder, kernel, cards, budget,
transcript) goes on with that engine from this message on, and the new engine receives the context of the conversation.

### Contract

`harness_send` takes three optional fields beside the message (`SendEngine` in `orcharness-rpc`, `session.rs`;
`SendEngine` in `packages/harness-client/src/contract.ts`):

```json
{ "taskId": "desk-…", "consigne": "…", "attachments": [], "model": null, "effort": null, "fast": null,
  "engine": "codex", "account": null, "instance": null, "idempotencyKey": "…" }
```

- `engine`: an engine id, as `harness_start` takes it. Absent, `null`, or the session's own engine with no `account` or
  `instance`: an ordinary send, unchanged. The session's own engine with an `account` or `instance` that binds to its
  current instance: ordinary send too.
- `account` and `instance` require `engine`. An explicit instance takes precedence over an account. When both
  are absent, `resume_target` keeps the current identity on the same engine and uses the new engine's default
  on a switch. Account names are local to an engine, even when two engines have a login with the same name.
- `model`, `effort`, `fast` of that message are the new engine's. They are handed to the new engine before the switch
  (`Engine::set_model`); an engine that refuses them there refuses the switch ("Claude Code refuse le modèle ou l’effort
  choisi (…) : choisis-en un de ce moteur, ou n’en nomme aucun pour ses réglages par défaut"), and the session stays on
  its engine. Named none, the new engine runs on the last choice this task journaled for it (`task.model_selected` is
  per engine), else its defaults: a model of the engine before never reaches the new one. Orcharness keeps no
  catalog of its own to check a name against: Codex only stores the choice and reads it at `turn/start`, so a model it
  does not know fails that first turn with the usual message and the session goes back to Codex's defaults
  ([task-runtime.md](task-runtime.md)). A client takes the model from `harness_models` for the new engine, or sends none.
- The answer is `null`, as for any send, once the new engine started and the message was admitted. The session's view
  (`subscribe`, `harness_sessions`) then names the new `engine`, `instance` and `account`.

**Capability.** `harness_status` announces it with `engineSwitchProtocol: 1`. An older host has no such field and
ignores `engine` on `harness_send` (no `deny_unknown_fields`): it would send the message on the session's current
engine. A client checks the field before naming an engine, and otherwise falls back on close then `harness_resume`.
`PROTOCOL_VERSION` is unchanged: only optional fields were added.

**`harness_resume`** accepts an optional `engine`. By default the latest `task.engine_changed` or signed
`engine.<id>.*` event determines which engine to resume. Choosing another engine reopens the task on a new
kernel with a recap. Use `harness_send` for a session that is still open.

### A fork before its first turn

Name `engine` explicitly when the journal has no engine event yet. A newly forked task can already name an
instance in `task.created`, even after its worktree was released. The host checks the provider registry and
exact built-in instance IDs to identify its owner. On that same engine it keeps the instance. On a switch it
binds the chosen engine's default unless the caller named an account or instance. Every target must be ready.
An unknown, removed or ambiguous source instance requires an explicit target identity. The same applies to
a named account without either a recorded engine or an instance. A legacy task with neither uses the default.

For a change before the first engine event, the host supplies the proven engine and instance together. The
core checks the instance against the journal before using the engine in `task.engine_changed.from`. An existing
engine event always takes precedence. A first switch from Claude Code to Codex therefore projects as
`claude>codex` without creating a handoff for a turn that never ran. Older entries remain unchanged. When the
caller explicitly selects a target and no source can be established, the historical format repeats the target
in `from`. In that case the notice alone cannot identify the previous engine.

### Refusals

Each refusal admits nothing: the client keeps its message.

| Case | Where | Message |
| --- | --- | --- |
| Unknown engine | `engine_named`, before anything | `engine … is not plugged into the harness (…)` |
| Named account without a known engine or instance | `resume_target` | `the saved account has no known engine: choose an account or instance explicitly` |
| Instance unknown, removed, disabled, of another engine, signed out | `bind_instance` | the instance's own reason (`instance … unavailable: …`, `instance … was removed`, …) |
| Program of that engine being updated | `refuse_during_update` | the update's refusal |
| Session not open here, prepared and unclaimed, closed | `send_on` | as for a send (`task … unknown in this app window`, …) |
| A turn runs, or another operation between turns | `Session::switch_engine` | `the agent is still working: wait for the end of the turn to switch engines` |
| A card or a question waits for the user | `send_on` | `a request is waiting for your answer in this session: answer it before switching engines` |
| Task held (deletion, restore, apply, …) | `hold` | that hold's refusal; a switch holds the task too (`Hold::EngineSwitch`) |
| Session with workers on (dev mode `workers`) | session thread | `this session has workers: close it, then resume it on the other engine` |
| A native agent on either side (`Isolation::Native`) | session thread | `switching engines during a session does not support a native agent …` |
| New engine does not start, or refuses the model | session thread | `<New> could not start (…): the session stays on <Old>. Your message was not sent; send it again, or choose another engine.` |

### What happens

The host (`HarnessHost::send_on`, `sessions.rs`) checks and binds the target, holds the task (`Hold::EngineSwitch`),
and asks the session's thread to switch (`Command::SwitchEngine`, `Session::switch_engine`), which marks the session
between turns: no message, mail or wake is admitted meanwhile, and its state reads `starting`. The thread
(`switch_engine` in `session.rs`):

1. fits the journaled conversation into the new engine's context budget (`Harness::engine_handoff`);
2. journals `task.engine_changed` with `from`, `to`, the accounts and instances as a reopen does, and `inSession: true`,
   `afterTurn` (the last turn number) and `recap` (what the new engine reads);
3. points the task at the new engine's agent (`Task::set_engine`) and reloads its user skills, MCP servers and
   declared agents, as a session start does;
4. connects the new engine from the recap (`LiveEngine::switch`, `engine_restart.rs`), starts its process and empty
   conversation (`Engine::warm`, no model request, skipped under `runtime.context`), and hands it the named model;
5. only then drops the old engine, whose process stops with it (Codex's app-server killed and reaped, Claude Code's
   process group ended), resets the restart budget, and sets the session's model to the new engine's;
6. updates the session's view and its sub-agents' engine.

The host then frees the session and admits the message in the same critical section (`Session::after_switch`), so no
other message runs on the new engine first. The turn runs as any turn: same kernel (Python variables kept), same
worktree, same checkpoints, numbered after the previous ones in the same transcript.

### Context given to the new engine

The Kernel builds the handoff from the redacted journal projection also used by
`runtime.context`. If it fits, requests and answers are transferred whole, with prior tool calls
and results tagged as historical observations. What a cell printed goes with its result: 8,192 bytes of each
output at most, its two ends, then 2,048, 512 or none when the whole does not fit, so that outputs never cause a refused
switch or a summary. The output of a cell that met a secret is left out, and known values are masked again. The budget uses the incoming model's available
catalog limit minus room for the incoming prompt, instructions and output. Claude Code chooses
its default model at launch. For direct Claude sessions, a missing model or `default` uses the
smallest usable allowance among the local Anthropic catalog's Claude models. A family alias
such as `opus` or `sonnet[1m]` uses the smallest allowance in that family. This does not select
or change the model. An unknown model, an incomplete set of limits or a gateway alias keeps
the conservative 32,768-token estimate. The portable checkpoint still has a 96,000-byte ceiling.

When an open task's history does not fit, the Kernel uses its isolated auxiliary runtime on the
outgoing engine to summarize older turns. Recent turns are kept whole. The bounded, reusable
summary is journaled as `task.handoff`; restoring or rebasing the task or editing or compacting
its history invalidates it. If the context still does not fit, the switch is refused before the
message is admitted. A task already closed can use a saved handoff and the journaled tail.
When the last turn was refused because the outgoing subscription is used up (`refusal.kind: "quota"`),
that engine cannot summarize: the handoff then keeps the task's first request, or its last compaction's
summary, and the latest whole turns that fit, and says that the turns between are left out.
`task.engine_changed.recap` holds the portable context the new engine was given, for the first
turn with or without `runtime.context`.

A native session of the engine switched away from is never loaded again (`task.engine_changed` is in `ENDS_SESSIONS`,
`resume/native.rs`): it misses the turns the other engine ran. Switching back to Claude Code therefore starts a new
Claude Code session from the recap.

### Failure and recovery

- **The new engine does not start** (program missing, process that exits, refused sign-in at `initialize`, model or
  effort refused): its half-started engine is dropped, the task goes back to the old engine's skills, MCP servers and
  agents, a second `task.engine_changed` the other way carries `reverted: true` and the `error`, and the call fails with
  the message above. The old engine never stopped: the next message runs on it, in its conversation. No message was
  admitted, so nothing is lost or replayed; the same `idempotencyKey` may be sent again once the cause is fixed.
- **Idempotency.** The request digest covers `engine`, `account` and `instance`: the same key with another engine is
  refused as any changed request. A key already admitted answers as admitted without switching again; a keyed switch
  that failed admitted nothing and may be retried with its key.
- **Daemon stopped during or after the switch.** The change is journaled before the new engine starts, and the journal
  is what a reopen reads: the task reopens on the engine switched to (`harness_resume` without `engine`, and
  `harness_sessions`, name it). Stopped mid-switch, the engines go as they do whenever the daemon stops; the message was
  not admitted and stays the client's. Stopped after the revert, the task reopens on the old engine.
- **Observability.** `task.engine_changed` is projected into the transcript as before (`from>to`); the inSession,
  afterTurn, recap and reverted fields are in its payload.

### Limits

- Workers (`workers` dev mode) and native agents (`Isolation::Native`, agy) refuse the in-session switch: close, then
  `harness_resume` on the other engine.
- A revert also bars native resume of the old engine's earlier session (a second `task.engine_changed`): a later reopen
  starts it from the recap. Safe, at the cost of Claude Code's cache for that reopen.
- Only an engine that checks the model when it is set refuses it before the switch (Claude Code once started); Codex
  checks it at the turn.

### Tests

`kernel/host/tests/engine_switch.rs` (daemon, scripted engines): Codex → Claude Code → Codex in one open
session, old process gone, recap in the new engine's instructions, bounded, sends without `engine` staying put, a keyed
switch replayed once, then a new daemon reopening on the last engine without naming it; refusal during a turn and for
an unknown engine; a new engine that cannot start (session kept, revert journaled, keyed retry after repair); an effort
the new engine refuses. `orcharness-kernel-core`: `a_switched_recap_names_both_engines_and_stays_bounded`,
`a_switch_in_session_and_its_revert_leave_the_task_on_the_engine_that_runs`. `orcharness-kernel-host`:
`a_send_that_names_an_engine_is_checked_and_announced` (`rpc.rs`).

A local acceptance run on Linux used orcli to switch from Claude Code to Codex on both
harnesses. It checked the task id and two markers in a user message over 3,000 characters.
The Kernel run also checked the result of reading a Python variable created before the switch.

### Orcharness Bash

Bash also advertises `engineSwitchProtocol` and accepts a target engine on `harness_send` or
`harness_resume`. Between turns it opens a fresh native conversation with a text handoff from
its own journal, in the same Bash task and working directory. It does not carry over the
previous engine's model or effort. Bash keeps its one-tool runtime and allows 96 KiB (20 KiB
for OpenCode) for the serialized history and incoming message. Past it, the handoff keeps the first
message and the latest ones, and says how many are left out.
