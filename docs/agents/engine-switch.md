<!-- Written on 2026-12-07 for the inser client: switching engine in an open session. -->

## Switching engine in an open session

Until 07/12/2026 a session kept the engine `harness_start` gave it; the only way to another engine was to close the
task and reopen it with `harness_resume` on that engine (a new kernel, the reopen recap). Since then a message of
`harness_send` can name another engine: the same open session (same task id, worktree or folder, kernel, cards, budget,
transcript) goes on with that engine from this message on, and the new engine receives the context of the conversation.

### Contract

`harness_send` takes three optional fields beside the message (`SendEngine` in `termorcharness-rpc`, `session.rs`;
`SendEngine` in `packages/harness-client/src/contract.ts`):

```json
{ "taskId": "desk-…", "consigne": "…", "attachments": [], "model": null, "effort": null, "fast": null,
  "engine": "codex", "account": null, "instance": null, "idempotencyKey": "…" }
```

- `engine`: an engine id, as `harness_start` takes it. Absent, `null`, or the session's own engine with no `account` or
  `instance`: an ordinary send, unchanged. The session's own engine with an `account` or `instance` that binds to its
  current instance: ordinary send too.
- `account`, `instance`: the new engine's, only beside `engine` (alone: refused, "`account` et `instance` accompagnent
  `engine` : nomme le moteur"). Absent: the instance this task last ran on with that engine, else its default one
  (`resume_instance`, `resume_account`, as `harness_resume` does).
- `model`, `effort`, `fast` of that message are the new engine's. They are handed to the new engine before the switch
  (`Engine::set_model`); an engine that refuses them there refuses the switch ("Claude Code refuse le modèle ou l’effort
  choisi (…) : choisis-en un de ce moteur, ou n’en nomme aucun pour ses réglages par défaut"), and the session stays on
  its engine. Named none, the new engine runs on the last choice this task journaled for it (`task.model_selected` is
  per engine), else its defaults: a model of the engine before never reaches the new one. Termorcharness keeps no
  catalog of its own to check a name against: Codex only stores the choice and reads it at `turn/start`, so a model it
  does not know fails that first turn with the usual message and the session goes back to Codex's defaults
  ([task-runtime.md](task-runtime.md)). A client takes the model from `harness_models` for the new engine, or sends none.
- The answer is `null`, as for any send, once the new engine started and the message was admitted. The session's view
  (`subscribe`, `harness_sessions`) then names the new `engine`, `instance` and `account`.

**Capability.** `harness_status` announces it with `engineSwitchProtocol: 1`. An older host has no such field and
ignores `engine` on `harness_send` (no `deny_unknown_fields`): it would send the message on the session's current
engine. A client checks the field before naming an engine, and otherwise falls back on close then `harness_resume`.
`PROTOCOL_VERSION` is unchanged: only optional fields were added.

**`harness_resume`.** It already took `engine`; the field is now optional. Absent, the task reopens on the engine its
journal names last (`Harness::task_engine`: the last `task.engine_changed`, else the last engine that signed an event);
a task no engine ran yet is refused ("aucun moteur n’a encore tourné pour cette tâche : nomme `engine`"). Named
otherwise than the journal's engine, it is the existing switch by reopening (new kernel, reopen recap). A task still
open is refused by `harness_resume` as before: an open session switches through `harness_send`.

### Refusals

Each refusal admits nothing: the client keeps its message.

| Case | Where | Message |
| --- | --- | --- |
| Unknown engine | `engine_named`, before anything | `moteur … non branché au harness (…)` |
| Instance unknown, removed, disabled, of another engine, signed out | `bind_instance` | the instance's own reason (`instance … indisponible : …`, `l’instance … a été retirée`, …) |
| Program of that engine being updated | `refuse_during_update` | the update's refusal |
| Session not open here, prepared and unclaimed, closed | `send_on` | as for a send (`tâche … inconnue dans cette fenêtre de l'app`, …) |
| A turn runs, or another operation between turns | `Session::switch_engine` | `l’agent travaille encore : attends la fin du tour pour changer de moteur` |
| A card or a question waits for the user | `send_on` | `une demande attend ta réponse dans cette session : réponds-y avant de changer de moteur` |
| Task held (deletion, restore, apply, …) | `hold` | that hold's refusal; a switch holds the task too (`Hold::EngineSwitch`) |
| Session with workers on (dev mode `workers`) | session thread | `cette session a des travailleurs : ferme-la, puis reprends-la sur l’autre moteur` |
| A native agent on either side (`Isolation::Native`) | session thread | `le changement de moteur en cours de session ne prend pas en charge un agent natif …` |
| New engine does not start, or refuses the model | session thread | `<Nouveau> n’a pas pu démarrer (…) : la session reste sur <Ancien>. Ton message n’est pas parti ; renvoie-le, ou choisis un autre moteur.` |

### What happens

The host (`HarnessHost::send_on`, `sessions.rs`) checks and binds the target, holds the task (`Hold::EngineSwitch`),
and asks the session's thread to switch (`Command::SwitchEngine`, `Session::switch_engine`), which marks the session
between turns: no message, mail or wake is admitted meanwhile, and its state reads `starting`. The thread
(`switch_engine` in `session.rs`):

1. builds the recap from the journal (`switched_recap`, below);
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

`switched_recap` (`termorcharness-core`, `resume/recap.rs`) is the recap a restarted engine reads, with its own head:
"The user switched this task from <old> to you (<new>) between two turns, in the same session. You did not take part
in the earlier conversation; below is what the journal kept of it … The Python kernel was not restarted …". It keeps,
per turn, the request, the engine's last message, a failure or a cut-off, the restores between turns, then the files
changed since the task base. Bounds (shared with every recap): 12,000 characters in all (`RECAP_MAX_CHARS`), 2,000 per
request or answer (`PART_MAX_CHARS`, cut with `[…]`), a quarter of the budget for the file list (then "… and N more
file(s) omitted"), and the oldest turns dropped first with "(N earlier turn(s) left out.)". Tool calls and cell outputs
are not replayed: the worktree and the kernel hold their effects. Under `runtime.context` the runtime rebuilds the
history itself and the engine gets its short note instead, as on a restart. The recap is journaled in the
`task.engine_changed` event, so a client can show what the new engine was told.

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
- Not verified with real accounts: the tests use the scripted Claude Code (`fake_claude.py`) and Codex
  (`daemon_codex.py`) through `termorcharnessd`.

### Tests

`host/termorcharness-host/tests/engine_switch.rs` (daemon, scripted engines): Codex → Claude Code → Codex in one open
session, old process gone, recap in the new engine's instructions, bounded, sends without `engine` staying put, a keyed
switch replayed once, then a new daemon reopening on the last engine without naming it; refusal during a turn and for
an unknown engine; a new engine that cannot start (session kept, revert journaled, keyed retry after repair); an effort
the new engine refuses. `termorcharness-core`: `a_switched_recap_names_both_engines_and_stays_bounded`,
`a_switch_in_session_and_its_revert_leave_the_task_on_the_engine_that_runs`. `termorcharness-host`:
`a_send_that_names_an_engine_is_checked_and_announced` (`rpc.rs`).
