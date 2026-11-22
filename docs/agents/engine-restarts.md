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

## Continuing after a turn error the session survives

Finding (Terminal-Bench, 18/11/2026): Claude Code ended a turn with "API Error: Claude's response exceeded the 128000
output token maximum"; the turn failed and the task with it, although the session was alive and the task passed 12 of
its 14 tests. Since then `Engine::continuable_failure` (`escape-core`, default `false`) says that the error `next` just
returned left a session a new turn goes on from. Claude sets it (`events::continuable` in `escape-engine-claude`) for a
response cut by the output limit and for an overloaded API only; a refusal, a login error, a usage limit or anything
else stays fatal, and a refusal stays visible as before.

A response cut at the output limit while the model is still reasoning, before any text or tool call, is continued
with that reasoning. Claude Code would drop it: a non-interactive session gets the reasoning as `omitted`, and its own
recovery tells the model "That reasoning was not kept ... reason much more briefly" and retries from scratch; Opus 5.5
at max effort then reasons the same ground again, up to the limit again (20 minutes a time, no cell run, on
Terminal-Bench, 22/11/2026). Escape mode and the SDK bridge both ask for the reasoning's text with
`--thinking-display summarized`, preserving the configured thinking mode. `ClaudeEngine::track_reasoning` keeps
the most recent 160,000 UTF-8 bytes of the main thread's reasoning, and a `message_delta` with
`stop_reason: max_tokens` and no text nor tool call marks it cut. The engine then interrupts Claude Code before its
retry, reports a continuable error (`réflexion coupée par la limite de sortie`) and hands the reasoning back through
`Engine::cut_reasoning`. After the terminal result the engine refreshes the context measurement. The turn loop fits
the most recent complete UTF-8 characters and the `<previous_reasoning>` wrapper within 80% of the measured window,
including context already used, and journals the number of reasoning characters actually sent (`reasoningChars`).
When that room is unknown or the wrapper and a nonblank suffix cannot fit, it uses the short continuation. Unharnessed, which keeps such a
reasoning in context, passed the task this lost (photonic-waveguide-routing, 14/14 on our server). Tests:
`a_reasoning_cut_at_the_output_limit_continues_with_it` and its SDK bridge twin (fake Claude Code
`FAKE_TURN=reasoning_cut_once`).

A request that stalls can also continue. In escape mode the watchdog measures the absence of foreground progress
for `ClaudeConfig::stall_timeout` (6 minutes) while escape waits for the model. Pings do not reset it, and the hard
turn deadline takes precedence. The engine interrupts the request and waits for the active prompt's terminal result.
It preserves a natural success or failure, refuses tool and permission requests during cancellation, and reports a
confirmed abort as continuable (`requête Claude figée`). Stream usage and terminal usage are reconciled before any
continuation. If Claude Code does not confirm the interrupt or the active request never ends, the turn fails.
Native mode leaves Escape's stall watchdog disabled because Claude Code's own tools can run silently. Claude Code
keeps its own API stream watchdog configuration. Measured on Terminal-Bench (22/11/2026): 27 silences of 7 to 20 minutes across the run
produced almost nothing (the next request's input grew by 62 to 1,163 tokens), the API stream having stalled
(anthropics/claude-code#54434); no long silence produced more than 9,400 tokens, so no genuine thinking lasted near
6 minutes. Tests: `a_stalled_request_is_interrupted_and_the_turn_continues`,
`a_stalled_request_is_interrupted_through_the_sdk_bridge` (fake Claude Code `FAKE_TURN=stall_once`).

A refusal ends the turn because escape turns off Claude Code's own refusal fallback (`CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1`,
`ClaudeConfig::refusal_fallback`): a run is answered by the model under test. The flag `claude.refusal_fallback`
(experimental, off) leaves Claude Code its fallback: a refused answer is retried on another model, kept for the session,
and journaled as `engine.claude.refusal` with `fallback: true` and both models. Harbor's Claude Code agent leaves the
fallback on, and Unharnessed's published Terminal-Bench run shows "Claude Opus 5.5 → Claude Opus 5" on tasks Opus 5.5
refused (21/11/2026); a score measured with it on must say so. Test:
`the_refusal_fallback_flag_leaves_claude_code_its_fallback`.

The turn loop (`harness/turn/mod.rs`) then journals `runtime.turn_continued` (`error`, `attempt`, `max`) and starts a
continuation turn in the same session with `CONTINUE_AFTER_FAILURE` (`harness/messages.rs`): the cut response never ran
its tool call, so the model checks the files and redoes that step in smaller pieces. At most 4 per turn
(`MAX_CONTINUED`; one Terminal-Bench turn met five stalled streams); past them the error fails the turn as any other. The budget and the runtime's room are checked first,
as for the final-message request. Tests: `a_response_cut_by_the_output_limit_continues_in_the_same_turn` and
`a_refusal_ends_the_turn_and_is_never_continued`, `continuations_stop_after_four_and_the_turn_fails`
(`crates/escape-engine-claude/tests/claude.rs`, fake Claude Code `FAKE_TURN=cut_once`, `cut_always` and `refusal`).
A stop requested meanwhile ends the turn before any continuation; only the engine's own error is continued (a pool or
journal error never is); the failed request is measured before the next starts; Claude Code's "API Error" text is
not passed on as an agent message. Each continuation opens a new engine timeout, as each tool result already does,
and at most four continuations can open one. After an overloaded API, Claude Code has already spent its own retries.
A reviewer's session can also continue at most four times. Its continuation preserves the read-only review and
verdict instructions (`runtime.auxiliary_continued`, tests `a_cut_review_answer_continues_and_still_gives_a_verdict`
and `a_reasoning_cut_in_review_resumes_with_a_bounded_read_only_prompt`).
