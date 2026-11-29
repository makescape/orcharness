<!-- Written on 2026-11-08 (DEV-ESC-100); the short English rule lives in AGENTS.md ("Engine accounts"). -->

## Restarting a dead engine

Finding (DEV-ESC-98, 08/11/2026, on an SSH machine): a session never restarted its engine. As soon as its process exited
(crash, kill, program update, sleep, OOM), every following turn failed on "fin de flux" (end of stream) and a new session
was needed. Since DEV-ESC-100 (08/11/2026), the session restarts its engine on the next turn.

**Detection.** `Engine::exited` (`codeharness-core`, default `None`) says how the engine process ended: `EngineExit`
(`engine_exit.rs`) with `code`, `signal` (Unix), the last 5 non-empty stderr lines (at most 300 characters each, redacted
by `codeharness_store::redact` before the journal, which redacts them again), `reason` (the stream closed, "fin de flux", or the
reason for a stop by codeharness) and `cap` (codeharness stopped it for a cap). Codex (`AppServer::exit`), Claude Code
(`ClaudeProcess::exit`) and ACP agents (`AgentProcess::exit`) read it through `try_wait` on their child; a process whose
output has closed has 2 s to finish, then is killed (nothing can talk to it anymore). Claude Code and an ACP agent stopped
by codeharness retain the cause: an exhausted budget (`abandon_turn`), the turn timeout and a stopped turn are caps; a refused session (unknown tool, violated rule) is not a cap. Claude Code that dies during its `initialize` (at first turn, it starts on demand) also
reports it.

**When.** The host (`engine_restart.rs` in `codeharness-host`, `LiveEngine`) checks `exited` before each turn, after trust and
MCP servers, before the model, and after a failed turn. Death between turns: `task.engine_exited` (no turn), then restart.
Death during a turn: the turn fails (`turn.failed`, raw engine error), then `task.engine_exited` with that turn number; the
session error becomes "Codex s’est arrêté pendant le tour (code 3 · fin de flux · …). Le prochain message le relance, avec
un résumé des tours précédents." (Codex stopped during the turn (code 3 · end of stream · …). The next message restarts it,
with a summary of previous turns.) The failed turn is never replayed: the next user message restarts it. If stopped by
codeharness (cap, refusal), the turn's error remains its own.

**Resume.** Native resume is not possible: codeharness opens Codex threads as `ephemeral`, launches Claude Code with
`--no-session-persistence`, and an ACP agent on `session/new` (codeharness does not use `session/load`). The closest resume is
therefore an engine switch: a new engine, its program chosen again (`engine.<id>.program` journaled again), receiving in its
notes `restart_recap` (`codeharness-core`, `resume/recap.rs`): turns from the journal as on reopen, prefaced with "Your engine
process stopped and codeharness started a new one… The Python kernel was not restarted with the engine". The task's kernel,
cards, budget and worktree remain: only the engine is new. A worker keeps its coordinator note before this summary. The last
selected model (`Turn.model`) is reapplied. `task.engine_restarted` journals `number` (session restarts), `recent` (counted
in the window), `max`, `windowSecs`, `resume: "recap"` and the summary given to the engine.

**No loop.** `RestartBudget` (`engine_exit.rs`): at most 3 restarts in 5 minutes, like 3 kernel crashes in 5 minutes; a
restart after a cap does not count (DEV-ESC-87). One attempt per message. A restart that fails (`task.engine_restart_failed`,
with error) counts as a crash: "Codex n’a pas pu être relancé (…). Le prochain message réessaie, au plus 3 fois en 5 min."
(Codex could not be restarted (…). The next message retries, at most 3 times in 5 min.) Beyond that,
`task.engine_restart_refused` and "Codex a déjà été relancé 3 fois en 5 min : codeharness ne le relance plus pour l’instant.
Réessaie dans quelques minutes, ou choisis un autre moteur ou compte dans le sélecteur de modèle (reprise avec résumé)."
(Codex has already been restarted 3 times in 5 min: codeharness will not restart it for now. Try again in a few minutes, or
choose another engine or account in the model picker (resume with summary).) A refused restart does not count: when the
oldest one exits the window, the limit opens again. The session remains open and readable (`Idle` state, transcript,
journal); changing engine or account closes and reopens the task, with a new budget.

**Program update** (DEV-ESC-82). An update is refused during a turn of that engine, and a turn during its update, under the
session lock: a restart, which happens in a turn, therefore cannot overlap it. As a precaution, it waits for an update in
progress for the same engine (at most `UPDATE_TIMEOUT`), then chooses the program again: a session whose engine died
while updating restarts on the new program.

**Same everywhere.** The same `codeharness-host` code runs in the app, in `codeharnessd` (dev `daemon`) and in `codeharness-server`.
**Workers** are sessions: same restart. **Sub-agents** (`delegate`) are not restarted: one turn, one engine each; their
report tells the coordinator, in English, "The sub-agent's engine process ended before its report (signal 9)… A sub-agent
is not restarted; delegate again if you still need its report." (`agents.rs`, tested in `tests/end_to_end/modes_agents.rs`).
The CLI (`codeharness`) does not restart.

**Console.** The transcript projects the four events as notices (`projection/harness.rs`); `engine-restarts.ts` writes them
in the thread between turns: "Codex s’est arrêté · signal 9." (Codex stopped · signal 9.), "Moteur relancé · reprise avec
résumé · Codex, relance 1 sur 3 en 5 min." (Engine restarted · resume with summary · Codex, restart 1 of 3 in 5 min.)
in neutral style; "Relance de Codex impossible · …" (Could not restart Codex · …) and "Moteur non relancé · …" (Engine not
restarted · …) as errors (red), never amber. The thread omits an exit with neither a code nor a signal when its reason
matches the journaled failure of the same turn. The Journal summarizes them and marks the last two as `err`. `journal check`
warns about an engine exit that is not a cap (`engine.exited`) and a refused restart.

**Tests.** `codeharness-host` (`engine_restart/tests.rs`, scripted ACP agent `fake_acp.py`, which writes its pid to `<log>.pid`,
dies at `initialize` while `<log>.broken` exists, and `FAKE_TURN=crash` dies during the first turn): agent killed between
turns, then next turn succeeds on a restarted agent that read the summary; agent that dies on every startup, three failed
restarts then refusal; death during a turn, error with the cause and without the stderr secret, then next turn succeeds
without replaying the first. Engines: `FAKE_TURN=crash` in `fake_app_server.py` and `fake_claude.py` (code 3, stderr
redacted), Claude timeout cap. `codeharness-core`: budget, window and cap, stderr redaction, child status.

**Not verified**: in the real app (no turn with a model), a real Codex or Claude Code killed, Windows (signal does not exist
there: only exit code), a real SSH machine.

## Timeouts of a turn

What each timeout of a turn measures in the current code (29/11/2026). None was changed by the stop work of that day; once the
provider took the prompt, a requested stop does not wait for them ([task-runtime.md](task-runtime.md#stopping-a-turn)).

| Timeout | Value, where | Measures, from | At expiry | Origin |
| --- | --- | --- | --- | --- |
| Turn timeout | 900 s, `TURN_TIMEOUT` (`codeharness-host/src/engines.rs`); `--turn-timeout` in the CLI, same default | the engine's own time, from the prompt or a continuation, and again from each tool result sent back, whatever the engine sends meanwhile | Claude Code interrupted then stopped as a cap; an ACP agent cancelled then stopped as a cap; Codex `turn/interrupt`, its thread kept. The turn fails; the host starts a stopped engine again at the next message | no reason written here; already in the snapshot imported at the extraction (commit 9e2372e, 11/11/2026) |
| Claude stall watchdog | 6 min, `ClaudeConfig::stall_timeout` (codeharness mode only) | silence of foreground frames (text, thinking, tool use; never a ping) while codeharness waits for the model | the request is interrupted; once confirmed the turn continues (`requête Claude figée`, one of four continuations); unconfirmed, the turn fails | commit 94728aa (22/11/2026) brought it from 45 to 6 min after Terminal-Bench stalls of 7 to 20 min that produced almost nothing ([below](#continuing-after-a-turn-error-the-session-survives)); not a bound on genuine reasoning |
| Engine restarts | 3 in 5 min, `MAX_RESTARTS`, `RESTART_WINDOW` (`engine_exit.rs`) | restarts of one session's engine after an exit that is not a cap | `task.engine_restart_refused`; the window opens again when the oldest restart leaves it | DEV-ESC-100, "like 3 kernel crashes in 5 minutes"; no measurement written |
| Cell | 60 s, `HarnessConfig::exec_timeout`; `--cell-timeout` in the CLI | a cell's wall time from its dispatch, paused while a host call blocks | SIGINT: a cell that stops returns `interrupted`; one that goes on 2 s more (`interrupt_grace`) has its kernel killed, and the model reads `timed_out` | no reason written here; already in the imported snapshot (commit 9e2372e) |

Each one is changed where the table names it; the machine host (desktop, `codeharnessd`, `codeharness-server`) has no
setting for any of them.

## Continuing after a turn error the session survives

Finding (Terminal-Bench, 18/11/2026): Claude Code ended a turn with "API Error: Claude's response exceeded the 128000
output token maximum"; the turn failed and the task with it, although the session was alive and the task passed 12 of
its 14 tests. Since then `Engine::continuable_failure` (`codeharness-core`, default `false`) says that the error `next` just
returned left a session a new turn goes on from. For terminal API errors, Claude sets it only for a response cut by
the output limit or an overloaded API (`events::continuable` in `codeharness-engine-claude`). A refusal, a login error,
and a usage limit stay fatal: the turn fails. With `quota.wait` on, a usage limit whose reset time came in a structured
field may then wait in the open session and send the same request again (`docs/quota-fallback.md`, "Waiting for the
quota in the session").

In codeharness mode, a main-thread `message_delta` with `stop_reason: max_tokens` before any `text` or `tool_use`
block normally triggers an interrupt before Claude Code retries from scratch. The direct CLI and the SDK bridge
use partial stream events with Claude Code's default thinking display. The stop reason and block types suffice even
with omitted thinking text. After the active prompt's terminal result, a confirmed abort is reported as a
continuable error (`réflexion coupée par la limite de sortie`). Stream and terminal usage are reconciled and charged
against the budget before the next prompt. `Engine::output_cut_before_answer` selects a short continuation about the
output limit and the next action. For the main turn, it asks the model to use `run_code` in small, verified steps.

Claude Code 2.1.331 supports continuing a truncated thinking block via the API beta
`thinking-resumption-2026-07-17`, gated by the server flag `tengu_thinking_block_resumption`. When `resumable`
is the boolean `true` on the stream event or its `delta`, codeharness leaves the request running and records
`engine.claude.thinking_resumable` with the request ID and attempt. An assistant frame with
`resumed_from_incomplete_thinking: true` records `engine.claude.thinking_resumed` with its request ID. These events
contain only metadata. Each turn allows three cuts to resume in Claude Code, including across follow-up prompts.
After three, codeharness interrupts even when the signal is present. A cut without the signal is interrupted immediately.
The SDK bridge forwards both fields unchanged. The flag was off on both of the owner's accounts on 24/11/2026.
The resumable stream has been tested with fake Claude Code through the direct CLI and the SDK bridge.

On 24/11/2026, Terminal-Bench `photonic-waveguide-routing` on Claude Code 2.1.331 produced these cuts before any
cell ran. The repeated attempts each took about 20 minutes and cost $2.56.

| Job | Model, effort | Outcome |
| --- | --- | --- |
| `tb3h-escape-20261124-1213` | Opus 5.5, max | Three cuts in a row, 20 minutes and 128,000 output tokens each, no cell. Stopped by hand. |
| `tb3h-escape-20261124-1329` | Opus 5.5, high | Cut after 25 minutes at 128,000 output tokens, no cell. |
| `tb3h-escape-20261124-1403` | Opus 5, max | Cut after 14 minutes at 64,000 output tokens, no cell. |

codeharness sends no reasoning text in continuation prompts. On Terminal-Bench (`photonic-waveguide-routing`,
22/11/2026), a user message containing 121,453 characters of the model's own reasoning was refused as
`[reasoning_extraction]` four seconds later. Anthropic explains the safeguards, and Claude Code issue reports
describe refusals after quoting displayed thinking or requesting a checkpoint.
[Claude Help Center](https://support.claude.com/en/articles/16049681)
[Claude Code #93584](https://github.com/anthropics/claude-code/issues/93584)
[Claude Code #102572](https://github.com/anthropics/claude-code/issues/102572)

The Messages API documents preserving thinking by replaying the complete, unmodified signed block as assistant
content. In this integration, Claude Code owns the conversation history and handles any native resumption.
[Claude Platform Docs](https://platform.claude.com/docs/en/build-with-claude/thinking)

The tests `a_reasoning_cut_continues_with_a_short_prompt` and
`a_reasoning_cut_continues_with_a_short_prompt_through_the_sdk_bridge` exercise omitted and visible thinking
(`FAKE_TURN=reasoning_cut_once` and `reasoning_cut_with_marker`). Both check the exact continuation, that no
thinking text appears in any prompt, and that the cell runs. The test
`the_reasoning_cut_prompt_contains_no_thinking_across_both_transports` checks the prompts independently of the kernel.

A request that stalls can also continue. In codeharness mode the watchdog measures the absence of foreground progress
for `ClaudeConfig::stall_timeout` (6 minutes) while codeharness waits for the model. Pings do not reset it, and the hard
turn deadline takes precedence. The engine interrupts the request and waits for the active prompt's terminal result.
It preserves a natural success or failure, refuses tool and permission requests during cancellation, and reports a
confirmed abort as continuable (`requête Claude figée`). Stream usage and terminal usage are reconciled before any
continuation. If Claude Code does not confirm the interrupt or the active request never ends, the turn fails.
Native mode leaves codeharness's stall watchdog disabled because Claude Code's own tools can run silently. Claude Code
keeps its own API stream watchdog configuration. Measured on Terminal-Bench (22/11/2026): 27 silences of 7 to 20 minutes across the run
produced almost nothing (the next request's input grew by 62 to 1,163 tokens), the API stream having stalled
(anthropics/claude-code#54434); no long silence produced more than 9,400 tokens, so no genuine thinking lasted near
6 minutes. Tests: `a_stalled_request_is_interrupted_and_the_turn_continues`,
`a_stalled_request_is_interrupted_through_the_sdk_bridge` (fake Claude Code `FAKE_TURN=stall_once`).

A refusal ends the turn because codeharness turns off Claude Code's own refusal fallback (`CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1`,
`ClaudeConfig::refusal_fallback`): a run is answered by the model under test. The flag `claude.refusal_fallback`
(experimental, off) leaves Claude Code its fallback: a refused answer is retried on another model, kept for the session,
and journaled as `engine.claude.refusal` with `fallback: true` and both models. Harbor's Claude Code agent leaves the
fallback on, and Unharnessed's published Terminal-Bench run shows "Claude Opus 5.5 → Claude Opus 5" on tasks Opus 5.5
refused (21/11/2026); a score measured with it on must say so. Test:
`the_refusal_fallback_flag_leaves_claude_code_its_fallback`.

The turn loop (`harness/turn/mod.rs`) then journals `runtime.turn_continued` (`error`, `attempt`, `max`, `cause`) and
starts a continuation in the same session. `cause` is `output_cut` when `Engine::output_cut_before_answer` selects
the short prompt above and `failure` when the loop uses `CONTINUE_AFTER_FAILURE` (`harness/messages.rs`). A reasoning
cut has one continuation per turn. Its thread notice reads
“Réponse coupée : le modèle a atteint sa limite de sortie en plein raisonnement, sans rien exécuter. Nouvelle tentative en cours.”
A second such cut fails the turn with the engine's error. If the journaled `turn.failed` error equals the last
`output_cut` continuation's error in that turn, the `turn.failed` notice reads
“Tour arrêté : le modèle a de nouveau atteint sa limite de sortie en raisonnant, sans rien exécuter. Découpe la demande en étapes plus petites, ou demande-lui de commencer par écrire du code.”
Other failures display the journaled error. Only `output_cut` continuations produce a notice, so older events without
`cause` remain silent. When Claude Code natively resumes thinking, `engine.claude.thinking_resumed` displays
“Raisonnement repris après une coupure.” The preceding `engine.claude.thinking_resumable` event is silent.
Other continuable errors have a separate allowance of four per turn
(`MAX_CONTINUED`; one Terminal-Bench turn met five stalled streams). The journal uses the attempt and maximum for the
applicable allowance. The budget and the runtime's room are checked first,
as for the final-message request. Tests: `a_response_cut_by_the_output_limit_continues_in_the_same_turn` and
`a_refusal_ends_the_turn_and_is_never_continued`, `continuations_stop_after_four_and_the_turn_fails`
(`crates/codeharness-engine-claude/tests/claude.rs`, fake Claude Code `FAKE_TURN=cut_once`, `cut_always` and `refusal`).
A stop requested meanwhile ends the turn before any continuation; only the engine's own error is continued (a pool or
journal error never is); the failed request is measured before the next starts; Claude Code's "API Error" text is
not passed on as an agent message. Each continuation opens a new engine timeout, as each tool result already does.
After an overloaded API, Claude Code has already spent its own retries.
Review and summary sessions use the same two allowances. The short continuation keeps the original summary
requirements or asks the reviewer to inspect missing evidence in the read-only kernel and return the requested
verdict and report. The journal records `runtime.auxiliary_continued` (`role`, `error`, `attempt`, `max`, `cause`).
Auxiliary continuations are silent in the thread.
Tests include `two_reasoning_cuts_fail_after_one_continuation`,
`the_fourth_resumable_reasoning_cut_interrupts_and_the_limit_survives_the_continuation`,
`a_reasoning_cut_in_review_resumes_with_a_short_read_only_prompt` and
`two_reasoning_cuts_end_the_review_after_one_continuation`.

## Closing the SDK bridge (26/11/2026)

`ClaudeProcess` (`stream.rs`) never kills a process group it no longer owns. On Unix the bridge leads its own group,
and its group id stays its own until its status is collected: both `exit` (which learns how the bridge ended, then
collects it) and `Drop` watch it without collecting it (`waitid` with `WNOWAIT`) and kill its whole group first, so a
Claude Code that outlives its bridge (one that ignores SIGTERM) dies with it; once collected (`reaped`), nothing is
killed any more. `exit` leaves a running bridge whose stream is open untouched (it returns `None` without collecting
anything). `Drop` sends `shutdown` without blocking (a non-blocking write of one short frame): a bridge that stopped
reading gets no grace period, it is killed at once; otherwise it gets up to 2 s (`SHUTDOWN_GRACE`). Windows keeps its
`taskkill /T` of a bridge still running, with two limits: the `shutdown` write there can block on a bridge that
stopped reading, and a bridge that exits first, outside a kill-on-close Job Object, leaves its tree to itself. Once the bridge has ended, the stderr tail waits up to 200 ms for
its last lines (`STDERR_SETTLE`), read by another thread. Before, once a session had started, the SDK kept the bridge's
event loop alive after `session.close()`: the bridge never exited and every task closed 2 s late.

The bridge (`claude-sdk/src/main.ts`) counts every write to stdout and stderr until the stream has taken it, and has
one way out, `finish`: once, after the replies of the controls it just rejected are written and every write drained
(at most `FLUSH_MS`, 700 ms, so that `EXIT_GRACE_MS` and it stay within the host's 2 s), with the status set so far:
1 after a fatal frame, and 1 when output may not have reached the host (a failed write, or writes still pending at
the deadline), never a clean exit over lost output. It runs as soon as its session's
stream ends after closing, `EXIT_GRACE_MS` after closing at the latest, and at once without a session or on SIGTERM. A
shutdown read while `initialize` waits for the tools list starts no Claude Code and still answers that `initialize`.
A Claude Code that ends on its own, even cleanly, is a fatal error the host sees at once instead of at its turn limit.
Claude Code's own graceful stop is kept: it protects the transcript a resumed session reads.

Tests: `claude-sdk/tests/lifecycle.test.ts` (through the fake Claude Code: shutdown with a live session and Claude Code
gone after it, Claude Code ending cleanly during a turn, a shutdown read with the tools list, an `initialize` cut by a
shutdown, a 4 MiB reply through a plain pipe read a little late (whole, status 0) or too late (status 1), the end of
input, a refused frame) and `shutdown_tests` in
`stream.rs` (a child ignoring SIGTERM is gone after `Drop` and after `exit`, a bridge that stopped reading with a full
stdin is killed at once).
