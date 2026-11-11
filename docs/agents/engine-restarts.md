<!-- Written on 2026-11-08 (DEV-ESC-100); the short English rule lives in AGENTS.md ("Engine accounts"). -->

## Restarting a dead engine

Finding (DEV-ESC-98, 08/11/2026, on an SSH machine): a session never restarted its engine. As soon as its process exited
(crash, kill, program update, sleep, OOM), every following turn failed on "fin de flux" (end of stream) and a new session
was needed. Since DEV-ESC-100 (08/11/2026), the session restarts its engine on the next turn.

**Detection.** `Engine::exited` (`escape-core`, default `None`) says how the engine process ended: `EngineExit`
(`engine_exit.rs`) with `code`, `signal` (Unix), the last 5 non-empty stderr lines (at most 300 characters each, redacted
by `escape_store::redact` before the journal, which redacts them again), `reason` (the stream closed, "fin de flux", or the
reason for a stop by escape) and `cap` (escape stopped it for a cap). Codex (`AppServer::exit`), Claude Code
(`ClaudeProcess::exit`) and ACP agents (`AgentProcess::exit`) read it through `try_wait` on their child; a process whose
output has closed has 2 s to finish, then is killed (nothing can talk to it anymore). Claude Code and an ACP agent stopped
by escape retain the cause: an exhausted budget (`abandon_turn`) and turn timeout are caps; a refused session (unknown
tool, violated rule) is not a cap. Claude Code that dies during its `initialize` (at first turn, it starts on demand) also
reports it.

**When.** The host (`engine_restart.rs` in `escape-host`, `LiveEngine`) checks `exited` before each turn, after trust and
MCP servers, before the model, and after a failed turn. Death between turns: `task.engine_exited` (no turn), then restart.
Death during a turn: the turn fails (`turn.failed`, raw engine error), then `task.engine_exited` with that turn number; the
session error becomes "Codex s’est arrêté pendant le tour (code 3 · fin de flux · …). Le prochain message le relance, avec
un résumé des tours précédents." (Codex stopped during the turn (code 3 · end of stream · …). The next message restarts it,
with a summary of previous turns.) The failed turn is never replayed: the next user message restarts it. If stopped by
escape (cap, refusal), the turn's error remains its own.

**Resume.** Native resume is not possible: escape opens Codex threads as `ephemeral`, launches Claude Code with
`--no-session-persistence`, and an ACP agent on `session/new` (escape does not use `session/load`). The closest resume is
therefore an engine switch: a new engine, its program chosen again (`engine.<id>.program` journaled again), receiving in its
notes `restart_recap` (`escape-core`, `resume/recap.rs`): turns from the journal as on reopen, prefaced with "Your engine
process stopped and escape started a new one… The Python kernel was not restarted with the engine". The task's kernel,
cards, budget and worktree remain: only the engine is new. A worker keeps its coordinator note before this summary. The last
selected model (`Turn.model`) is reapplied. `task.engine_restarted` journals `number` (session restarts), `recent` (counted
in the window), `max`, `windowSecs`, `resume: "recap"` and the summary given to the engine.

**No loop.** `RestartBudget` (`engine_exit.rs`): at most 3 restarts in 5 minutes, like 3 kernel crashes in 5 minutes; a
restart after a cap does not count (DEV-ESC-87). One attempt per message. A restart that fails (`task.engine_restart_failed`,
with error) counts as a crash: "Codex n’a pas pu être relancé (…). Le prochain message réessaie, au plus 3 fois en 5 min."
(Codex could not be restarted (…). The next message retries, at most 3 times in 5 min.) Beyond that,
`task.engine_restart_refused` and "Codex a déjà été relancé 3 fois en 5 min : escape ne le relance plus pour l’instant.
Réessaie dans quelques minutes, ou choisis un autre moteur ou compte dans le sélecteur de modèle (reprise avec résumé)."
(Codex has already been restarted 3 times in 5 min: escape will not restart it for now. Try again in a few minutes, or
choose another engine or account in the model picker (resume with summary).) A refused restart does not count: when the
oldest one exits the window, the limit opens again. The session remains open and readable (`Idle` state, transcript,
journal); changing engine or account closes and reopens the task, with a new budget.

**Program update** (DEV-ESC-82). An update is refused during a turn of that engine, and a turn during its update, under the
session lock: a restart, which happens in a turn, therefore cannot overlap it. As a precaution, it waits for an update in
progress for the same engine (at most `UPDATE_TIMEOUT`), then chooses the program again: a session whose engine died
while updating restarts on the new program.

**Same everywhere.** The same `escape-host` code runs in the app, in `escaped` (dev `daemon`) and in `escape-server`.
**Workers** are sessions: same restart. **Sub-agents** (`delegate`) are not restarted: one turn, one engine each; their
report tells the coordinator, in English, "The sub-agent's engine process ended before its report (signal 9)… A sub-agent
is not restarted; delegate again if you still need its report." (`agents.rs`, tested in `tests/end_to_end/modes_agents.rs`).
The CLI (`escape-harness`) does not restart.

**Console.** The transcript projects the four events as notices (`projection/harness.rs`); `engine-restarts.ts` writes them
in the thread between turns: "Codex s’est arrêté · signal 9." (Codex stopped · signal 9.), "Moteur relancé · reprise avec
résumé · Codex, relance 1 sur 3 en 5 min." (Engine restarted · resume with summary · Codex, restart 1 of 3 in 5 min.)
in neutral style; "Relance de Codex impossible · …" (Could not restart Codex · …) and "Moteur non relancé · …" (Engine not
restarted · …) as errors (red), never amber. The Journal summarizes them and marks the last two as `err`. `journal check`
warns about an engine exit that is not a cap (`engine.exited`) and a refused restart.

**Tests.** `escape-host` (`engine_restart/tests.rs`, scripted ACP agent `fake_acp.py`, which writes its pid to `<log>.pid`,
dies at `initialize` while `<log>.broken` exists, and `FAKE_TURN=crash` dies during the first turn): agent killed between
turns, then next turn succeeds on a restarted agent that read the summary; agent that dies on every startup, three failed
restarts then refusal; death during a turn, error with the cause and without the stderr secret, then next turn succeeds
without replaying the first. Engines: `FAKE_TURN=crash` in `fake_app_server.py` and `fake_claude.py` (code 3, stderr
redacted), Claude timeout cap. `escape-core`: budget, window and cap, stderr redaction, child status.

**Not verified**: in the real app (no turn with a model), a real Codex or Claude Code killed, Windows (signal does not exist
there: only exit code), a real SSH machine.
