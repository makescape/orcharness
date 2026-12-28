<!-- Written on 2026-11-08 (DEV-ESC-100); the short English rule lives in AGENTS.md ("Engine accounts"). -->

## Restarting a dead engine

Finding (DEV-ESC-98, 08/11/2026, on an SSH machine): a session never restarted its engine. As soon as its process exited
(crash, kill, program update, sleep, OOM), every following turn failed on "end of stream" and a new session
was needed. Since DEV-ESC-100 (08/11/2026), the session restarts its engine on the next turn.

**Detection.** `Engine::exited` (`orcharness-kernel-core`, default `None`) says how the engine process ended: `EngineExit`
(`engine_exit.rs`) with `code`, `signal` (Unix), the last 5 non-empty stderr lines (at most 300 characters each, redacted
by `orcharness_kernel_store::redact` before the journal, which redacts them again), `reason` (the stream closed, "end of stream", or the
reason for a stop by orcharness) and `cap` (orcharness stopped it for a cap). Codex (`AppServer::exit`), Claude Code
(`ClaudeProcess::exit`) and ACP agents (`AgentProcess::exit`) read it through `try_wait` on their child; a process whose
output has closed has 2 s to finish, then is killed (nothing can talk to it anymore). Claude Code and an ACP agent stopped
by orcharness retain the cause: an exhausted budget (`abandon_turn`), the turn timeout and a stopped turn are caps; a refused session (unknown tool, violated rule) is not a cap.
Since 01/12/2026 Claude Code is stopped for an exhausted budget, the tool-call limit, the turn timeout or a stopped turn
only when its interrupt is not confirmed within the request timeout: confirmed, its process and session stay, `exited`
stays `None`, and the host restarts nothing (`abandon_request` in `orcharness-kernel-engine-claude`). Claude Code that dies during its `initialize` (at first turn, it starts on demand) also
reports it.

**When.** The host (`engine_restart.rs` in `orcharness-kernel-host`, `LiveEngine`) checks `exited` before each turn, after trust and
MCP servers, before the model, and after a failed turn. Death between turns: `task.engine_exited` (no turn), then restart.
Death during a turn: the turn fails (`turn.failed`, raw engine error), then `task.engine_exited` with that turn number; the
session error becomes "Codex stopped during the turn (code 3 · fin de flux · …). The next message starts it again,
with a summary of the previous turns." For an engine that keeps its sessions (below) it ends "The next message starts it again,
in its conversation, or with a summary of the previous turns if it cannot resume it." The failed turn is never
replayed: the next user message restarts it. If stopped by orcharness (cap, refusal), the turn's error remains its own.

**Resume.** Since 01/12/2026 (parity gap 2) a restarted engine goes on in its own conversation when it keeps its
sessions (`Engine::loads_sessions`): Claude Code and an ACP agent that declares `loadSession` (OpenCode). The new engine is
connected with `restart_recap` in its notes, as before, then `resume_natively` (`engine_restart.rs`) loads the session the
journal names (`native_session`: the last `engine.<id>.session`, none after a change of engine, account or permission mode, a
checkpoint restore or a rebase, nor for a task that saw a secret; [task-runtime.md](task-runtime.md#history-and-resume)), with the notes that session was opened with and its journaled cost: one attempt. Loaded, the
recap is never used, `engine.<id>.resume` is journaled, and the first prompt starts with `RESUMED_NOTE`
(`orcharness-kernel-core`, `engine.rs`: the conversation is restored, the Python kernel may be new). A session the engine
refuses or no longer has leaves the engine on the recap, in a new session. Codex threads stay `ephemeral` and a Codex
restart always reads the recap: a resumed thread sends no raw events, so its tool list cannot be checked
([task-runtime.md](task-runtime.md#history-and-resume)). A session that took in a conversation of the CLI never falls back
on a recap: it goes on in it or the message is refused ([native-import.md](native-import.md)). The recap a restart reads is `restart_recap`
(`orcharness-kernel-core`, `resume/recap.rs`): turns from the journal as on reopen, prefaced with "Your engine process stopped
and orcharness started a new one… The Python kernel was not restarted with the engine". Either way a new engine has
its program chosen again (`engine.<id>.program` journaled again). The task's kernel, cards, budget and worktree remain:
only the engine is new. A worker keeps its coordinator note before this summary. The last selected model
(`Turn.model`) is reapplied. `task.engine_restarted` journals `number` (session restarts), `recent` (counted in the
window), `max`, `windowSecs`, and `resume`: `"native"` when the engine loaded its session, else `"recap"` with the summary
given to the engine (`recap`). The console's notice text ("reprise avec résumé") lives in the client and does not read
`resume` yet.

**No loop.** `RestartBudget` (`engine_exit.rs`): at most 3 restarts in 5 minutes, like 3 kernel crashes in 5 minutes; a
restart after a cap does not count (DEV-ESC-87). One attempt per message. A restart that fails (`task.engine_restart_failed`,
with error) counts as a crash: "Codex could not be restarted (…). The next message tries again, at most 3 times in 5 min." Beyond that,
`task.engine_restart_refused` and "Codex was already restarted 3 times in 5 min: orcharness does not restart it for now.
Try again in a few minutes, or choose another engine or account in the model picker (resume with a summary)." A refused restart does not count: when the
oldest one exits the window, the limit opens again. The session remains open and readable (`Idle` state, transcript,
journal); changing engine or account closes and reopens the task, with a new budget, or switches the open session
through `harness_send` with `engine`, which also starts a new budget ([engine-switch.md](engine-switch.md)).

**Program update** (DEV-ESC-82). An update is refused during a turn of that engine, and a turn during its update, under the
session lock: a restart, which happens in a turn, therefore cannot overlap it. As a precaution, it waits for an update in
progress for the same engine (at most `UPDATE_TIMEOUT`), then chooses the program again: a session whose engine died
while updating restarts on the new program.

**Same everywhere.** The same `orcharness-kernel-host` code runs in the app, in `orcharness-kerneld` (dev `daemon`) and in `orcharness-kernel-server`.
**Workers** are sessions: same restart. **Sub-agents** (`delegate`) are not restarted: one turn, one engine each; their
report tells the coordinator, in English, "The sub-agent's engine process ended before its report (signal 9)… A sub-agent
is not restarted; delegate again if you still need its report." (`agents.rs`, tested in `kernel/cli/tests/end_to_end/modes_agents.rs`).
The CLI (`orcharness`) does not restart.

**Console.** The transcript projects the four events as notices (`projection/harness.rs`); `engine-restarts.ts` writes them
in the thread between turns: "Codex s’est arrêté · signal 9." (Codex stopped · signal 9.), "Moteur relancé · reprise avec
résumé · Codex, relance 1 sur 3 en 5 min." (Engine restarted · resume with summary · Codex, restart 1 of 3 in 5 min.)
in neutral style; "Relance de Codex impossible · …" (Could not restart Codex · …) and "Moteur non relancé · …" (Engine not
restarted · …) as errors (red), never amber. The thread omits an exit with neither a code nor a signal when its reason
matches the journaled failure of the same turn. The Journal summarizes them and marks the last two as `err`. `journal check`
warns about an engine exit that is not a cap (`engine.exited`) and a refused restart.

**Tests.** Native resume through the daemon: `kernel/host/tests/claude_resume.rs` (scripted Claude Code,
`claude -p`): a task closed then reopened on a new daemon gets `--resume` with its journaled session, the same system
prompt and no recap, its earlier cost not charged again, and its transcript removed with it; an engine dead during a
turn restarts with `--resume` (`resume: "native"`); a refused resume, a checkpoint restore and an engine switch start
from the recap. In the Linux test with a borrowed CLI login, a token with fewer than five minutes
remaining is renewed by the CLI on the host. The next sandboxed process loads the same session and keeps
its history. When the CLI changes its subscription, the next turn is refused before sending that history.
`orcharness-kernel-host` (`engine_restart/tests.rs`, scripted ACP agent `fake_acp.py`, which writes its pid to `<log>.pid`,
dies at `initialize` while `<log>.broken` exists, and `FAKE_TURN=crash` dies during the first turn): agent killed between
turns, then next turn succeeds on a restarted agent that read the summary; agent that dies on every startup, three failed
restarts then refusal; death during a turn, error with the cause and without the stderr secret, then next turn succeeds
without replaying the first. Engines: `FAKE_TURN=crash` in `fake_app_server.py` and `fake_claude.py` (code 3, stderr
redacted), Claude timeout interrupted with its session kept. `orcharness-kernel-core`: budget, window and cap, stderr redaction, child status.

**Not verified**: in the real app (no turn with a model), a real Codex or Claude Code killed, Windows (signal does not exist
there: only exit code), a real SSH machine.

## Timeouts of a turn

What each timeout of a turn measures in the current code (29/11/2026). None was changed by the stop work of that day; once the
provider took the prompt, a requested stop does not wait for them ([task-runtime.md](task-runtime.md#stopping-a-turn)). Later
that day the turn timeout of Claude Code, Codex and ACP agents became one that the model's activity extends, and the Claude
stall watchdog went from 6 minutes to 300 s ([below](#a-turn-timeout-that-activity-extends)).

| Timeout | Value, where | Measures, from | At expiry | Origin |
| --- | --- | --- | --- | --- |
| Turn timeout | 900 s, `TURN_TIMEOUT` (`orcharness-kernel-host/src/engines.rs`); `--turn-timeout` in the CLI, same default | the engine's own time, from the prompt or a continuation, and again from each tool result sent back; once spent and the prompt accepted, Claude Code, Codex and ACP agents are cut only when the model of the current request also wrote nothing new for `ACTIVITY_WINDOW` (300 s, `orcharness-kernel-core/src/engine.rs`), and at the latest at `ACTIVITY_CEILING` (4) turn timeouts | Claude Code interrupted, its session kept once the interrupt is confirmed (stopped as a cap otherwise); an ACP agent cancelled then stopped as a cap; Codex `turn/interrupt`, its thread kept. The turn fails; the host starts a stopped engine again at the next message | 900 s: no reason written here; already in the snapshot imported at the extraction (commit 9e2372e, 11/11/2026). 300 s: pi 1.7.0's idle timeout ([below](#a-turn-timeout-that-activity-extends)) |
| Claude stall watchdog | 300 s, `ClaudeConfig::stall_timeout` (orcharness mode only) | silence of foreground frames (text, thinking, tool use, and since 01/12/2026 Claude Code's own API retries, `api_retry`, journaled as `claude.api_retry`; never a ping) while orcharness waits for the model | the request is interrupted; once confirmed the turn continues (`Claude request stalled`, one of four continuations); unconfirmed, the turn fails | commit 94728aa (22/11/2026) brought it from 45 to 6 min after Terminal-Bench stalls of 7 to 20 min that produced almost nothing ([below](#continuing-after-a-turn-error-the-session-survives)); 300 s since 29/11/2026, pi 1.7.0's idle timeout; not a bound on genuine reasoning |
| Engine restarts | 3 in 5 min, `MAX_RESTARTS`, `RESTART_WINDOW` (`engine_exit.rs`) | restarts of one session's engine after an exit that is not a cap | `task.engine_restart_refused`; the window opens again when the oldest restart leaves it | DEV-ESC-100, "like 3 kernel crashes in 5 minutes"; no measurement written |
| Cell | 60 s, `HarnessConfig::exec_timeout`; `--cell-timeout` in the CLI | a cell's wall time from its dispatch, paused while a host call blocks | SIGINT: a cell that stops returns `interrupted`; one that goes on 2 s more (`interrupt_grace`) has its kernel killed, and the model reads `timed_out`. Either error names the limit, says what was lost (variables and imports, on a kill) and kept (files on disk), and points to `orcharness.run(command, timeout=600)` when background commands are on (`time_limit` of `exec.rs`). Since 04/12/2026 a kill journals why, never shown to the model: `kernel.result` `outcome.killed` (`interruptRaised`, whether the kernel raised `KeyboardInterrupt` in the cell, which it marks on its stderr; `stderrTail`). Not raised: the cell never came back to Python, as in a `re` match that backtracks (C code that holds the interpreter, so no handler runs); raised: the cell caught or lost it, as in a `__del__` (`a_killed_kernel_says_whether_the_interrupt_was_raised`) | no reason written here; already in the imported snapshot (commit 9e2372e) |

Each one is changed where the table names it; the machine host (desktop, `orcharness-kerneld`, `orcharness-kernel-server`) has no
setting for any of them.

### A turn timeout that activity extends

Since 29/11/2026 the turn timeout of Claude Code, Codex and ACP agents no longer cuts a turn whose model is still writing,
within a ceiling. It cuts when the turn timeout (900 s, `--turn-timeout`) has passed since the prompt or the last tool
result sent back, as before, and either the model of the current request wrote nothing new for `ACTIVITY_WINDOW` (300 s)
or `ACTIVITY_CEILING` (4) turn timeouts have passed since that prompt or result (3,600 s with 900 s). The deadline is
`min(max(turn timeout, last activity + 300 s), prompt + 4 × turn timeout)` (`orcharness_kernel_core::engine::turn_deadline`).
Before the engine shows that the provider accepted the prompt (`Engine::prompt_accepted`), there is no extension at
all. Codex and native ACP watch the stop from acceptance. Kernel ACP checks while waiting for the first reply
after sending `session/prompt`, and Claude Code starts at `initialize`. An early stop supplies no proof of
acceptance or cost ([Stopping a turn](task-runtime.md#stopping-a-turn)).
Without a stop, a silent turn is cut at the same instant, with the same error and the same
events. At the cut Claude Code is interrupted and keeps its session once the interrupt is confirmed (since 01/12/2026);
it is stopped as a cap only when it is not, as an ACP agent always is. Only the receive loop waits
for the extended deadline. During Claude's recovery of a cut or stalled request, the turn timeout still bounds the
receipt of new frames, as before: a recovery that has not ended by then fails as a cap. A terminal result already
buffered can still be settled after it when the interrupt's receipt never came, then the engine is torn down. The stall watchdog fires only before the turn timeout, as before, and past
it no longer shortens the receive wait. A frame read after the deadline it was waited for has passed never extends it.

**What pi does.** pi 1.7.0 (`github.com/earendil-works/pi`) bounds a model request by two undici timers, both 300 s by
default (`httpIdleTimeoutMs`, `packages/coding-agent/docs/settings.md`, "Network and retries"; `configureHttpDispatcher`
in `packages/coding-agent/src/core/http-dispatcher.ts`). `headersTimeout` bounds the wait for the complete response
headers, and `bodyTimeout` the wait between two chunks of the body, never the request's total length. A request that
fails is retried only when its error is classed as retryable (`isRetryableAssistantError`), and while retries remain (`retry.maxRetries`, 3,
`packages/coding-agent/src/core/settings-defaults.ts`; the loop in `packages/ai/src/utils/retry.ts`). Any body chunk resets
pi's body timer. orcharness counts only what each engine's list below says is new output of the model.

**Activity, a closed list per engine.** Only new text or reasoning of the model of the current request, after acceptance:
- Claude Code (`events::fresh_output`): a main-thread `stream_event` `content_block_delta` whose `text_delta` or
  `thinking_delta` is not empty, of the session `system/init` announced: a frame naming another session is never this
  turn's (`matches_active_turn`), whatever its prompt echo. Without an echo and without a session, a frame is taken for
  the running prompt, since orcharness sends one at a time; that case stays ambiguous. Not a block or message start or stop, a complete `assistant` frame, a tool call's
  arguments, an API ping, a `keep_alive`, a status, an MCP ping, a sub-agent's frame or a background task. The stall
  watchdog keeps its own, wider list (`events::foreground_progress`), unchanged.
- Codex (`MODEL_ACTIVITY`, `orcharness-kernel-engine-codex/src/engine.rs`): `item/agentMessage/delta`, `item/plan/delta`,
  `item/reasoning/summaryTextDelta` and `item/reasoning/textDelta` with a `delta` that is not empty, only with this
  thread's `threadId` and this turn's `turnId` (both required by the 0.172.0 schema). Not items starting or completing (a
  native command that ends is not the model writing), a reasoning part announced, rate limits, token usage, warnings, an
  `error` announcing a retry, a command's output, raw response items, server requests, or an unknown method.
- ACP (`turn::model_activity`, `orcharness-kernel-engine-acp/src/engine/turn.rs`): a `session/update` of this session's running
  prompt that is an `agent_message_chunk` or `agent_thought_chunk` with text that is not empty. Not a `tool_call` (its
  ids can repeat) or `tool_call_update`, usage, mode, command or plan updates, requests, another session's update, or an
  unknown notification. An update names the session, not the prompt: a late one of the previous prompt counts, and only
  the ceiling bounds that.

**Decision: why activity extends the turn timeout instead of 300 s of silence cutting the turn.** Nothing in this repository
shows what Codex or an ACP agent sends while its model reasons at length; cutting at 300 s of silence could cut a healthy
turn that the code before let live 900 s. The rule kept is never stricter than before. Cutting after 300 s of silence will
need an observation of a real engine. Claude Code's stall watchdog already does that within the turn (below), and only
continues the turn.

**Why a ceiling.** The factor 4 is chosen, without a measurement, to bound an engine that is broken or hostile and keeps
sending listed frames, or whose frames cannot be told fresh from late ones (ACP). A turn whose model writes without end and
without calling a tool is cut at four turn timeouts, with the turn timeout's error. Within the ceiling it is also bounded
by the budget in tokens and dollars as far as the engine reports usage during the turn (an ACP agent reports its tokens
only in its final answer to `session/prompt`: its turn can cross the budget before that answer), the tool-call limit (`max_tool_calls`, [task-runtime.md](task-runtime.md#turn-limits)),
the model's output limit and a stop of the turn. While waiting for frames, the driver checks every
`STOP_POLL` (1 s) from the point described above. An interruption does not end the turn, and a close raises the stop only with plans or RLM on
([task-runtime.md](task-runtime.md#stopping-a-turn)): such a close can now wait up to the ceiling instead of the turn
timeout.

**Unchanged.** The stall watchdog's mechanism (what restarts it, the recovery, `MAX_CONTINUED`), the restarts, the stop, the
budget and the transports. Engines bounded by a sub-call's own deadline are not extended: a web search (Claude Code and
Codex) and Codex's RLM sub-calls (`connect_until` with a deadline). The direct API engine keeps its timeout as it was (native
OpenCode's 900 s `TURN_TIMEOUT` went with its driver on 01/12/2026: OpenCode is an ACP agent, extended as above).

**Limits.** The 300 s comes from pi, and the factor 4 is chosen; neither was measured here. Orcharness sees the engine's
notifications, not the provider's stream: while a model reasons and its engine reports no non-empty delta (Codex or an ACP
agent without reasoning deltas, Claude Code's thinking with its text omitted, seen only at the block's start and stop in
the fake), or while it writes a tool call's arguments, it is not seen as active, and past the turn timeout it is cut as
before. No real engine was run against these paths. Tests (short injected clocks, fakes with a lifetime of their own), in
each engine: a turn writing past the turn timeout is not cut; a silent turn is cut at the turn timeout with the same
error; noise does not extend it (Claude Code: API pings, `keep_alive`, a status, a sub-agent's text, a main-thread block
stop and an empty text delta; Codex: another turn's and another thread's deltas, rate limits, an `error` announcing a
retry, a command's output, a native command's item started and completed, an empty delta, a reasoning part announced, an
unknown method; ACP: usage, mode, command and plan updates, a `tool_call_update`, a repeated `tool_call`, another
session's text, an empty chunk, an unknown notification); a turn that falls silent is cut the window after its last
activity; a turn that never stops writing is cut at four turn timeouts; a stop that comes a second after the fake's
stream ended, while the engine waits in a turn its activity extended, is seen within a second (`claude.rs`, `codex.rs`,
`acp.rs`). For Claude Code, another session's output neither accepts nor extends a turn, and an extended turn past the
stall watchdog waits without spinning (CPU time measured). For Codex,
`a_ready_queue_does_not_keep_a_wait_past_its_deadline` (`client.rs`) checks that unrelated answers already queued do not
hold `next_message` or a request past its deadline: a defect that existed before this work. A frame read just after its
deadline passed is not tested: the race cannot be produced without an injected clock. For Claude Code,
`a_recovery_never_waits_past_the_turn_timeout` checks that a reasoning cut just before the turn timeout, whose aborted
result comes after it, fails as a cap with no continuation. `the_turn_deadline_is_never_earlier_than_the_turn_timeout_nor_past_its_ceiling`
(`orcharness-kernel-core`) checks the rule itself.

## Continuing after a turn error the session survives

Finding (Terminal-Bench, 18/11/2026): Claude Code ended a turn with "API Error: Claude's response exceeded the 128000
output token maximum"; the turn failed and the task with it, although the session was alive and the task passed 12 of
its 14 tests. Since then `Engine::continuable_failure` (`orcharness-kernel-core`, default `false`) says that the error `next` just
returned left a session a new turn goes on from. For terminal API errors, Claude sets it only for a response cut by
the output limit or an overloaded API (`events::continuable` in `orcharness-kernel-engine-claude`). A refusal, a login error,
and a usage limit stay fatal: the turn fails.

In orcharness mode, a main-thread `message_delta` with `stop_reason: max_tokens` before any `text` or `tool_use`
block normally triggers an interrupt before Claude Code retries from scratch. The direct CLI and the SDK bridge
use partial stream events with Claude Code's default thinking display. The stop reason and block types suffice even
with omitted thinking text. After the active prompt's terminal result, a confirmed abort is reported as a
continuable error (`reasoning cut by the output limit`). Stream and terminal usage are reconciled and charged
against the budget before the next prompt. `Engine::output_cut_before_answer` selects a short continuation about the
output limit and the next action. For the main turn, it asks the model to use `run_code` in small, verified steps.

Claude Code 2.1.331 supports continuing a truncated thinking block via the API beta
`thinking-resumption-2026-07-17`, gated by the server flag `tengu_thinking_block_resumption`. When `resumable`
is the boolean `true` on the stream event or its `delta`, orcharness leaves the request running and records
`engine.claude.thinking_resumable` with the request ID and attempt. An assistant frame with
`resumed_from_incomplete_thinking: true` records `engine.claude.thinking_resumed` with its request ID. These events
contain only metadata. Each turn allows three cuts to resume in Claude Code, including across follow-up prompts.
After three, orcharness interrupts even when the signal is present. A cut without the signal is interrupted immediately.
The SDK bridge forwards both fields unchanged. The flag was off on both of the owner's accounts on 24/11/2026.
The resumable stream has been tested with fake Claude Code through the direct CLI and the SDK bridge.

On 24/11/2026, Terminal-Bench `photonic-waveguide-routing` on Claude Code 2.1.331 produced these cuts before any
cell ran. The repeated attempts each took about 20 minutes and cost $2.56.

| Job | Model, effort | Outcome |
| --- | --- | --- |
| `tb3h-escape-20261124-1213` | Opus 5.5, max | Three cuts in a row, 20 minutes and 128,000 output tokens each, no cell. Stopped by hand. |
| `tb3h-escape-20261124-1329` | Opus 5.5, high | Cut after 25 minutes at 128,000 output tokens, no cell. |
| `tb3h-escape-20261124-1403` | Opus 5, max | Cut after 14 minutes at 64,000 output tokens, no cell. |

orcharness sends no reasoning text in continuation prompts. On Terminal-Bench (`photonic-waveguide-routing`,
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

A request that stalls can also continue. In orcharness mode the watchdog measures the absence of foreground progress
for `ClaudeConfig::stall_timeout` (300 s since 29/11/2026, 6 minutes before) while orcharness waits for the model. Pings do not reset it;
Claude Code's own retries of a failing API do (`api_retry`, journaled as `claude.api_retry` with `attempt`,
`maxRetries`, `retryDelayMs`, `errorStatus` and `error`): they are not a stalled stream, and Claude Code bounds them
itself (`api_retries_are_journaled_and_keep_the_stall_watchdog_quiet`, fake `FAKE_TURN=api_retry`). The hard
turn deadline takes precedence. The engine interrupts the request and waits for the active prompt's terminal result.
It preserves a natural success or failure, refuses tool and permission requests during cancellation, and reports a
confirmed abort as continuable (`Claude request stalled`). Stream usage and terminal usage are reconciled before any
continuation. If Claude Code does not confirm the interrupt or the active request never ends, the turn fails.
Native mode leaves orcharness's stall watchdog disabled because Claude Code's own tools can run silently. Claude Code
keeps its own API stream watchdog configuration. Measured on Terminal-Bench (22/11/2026): 27 silences of 7 to 20 minutes across the run
produced almost nothing (the next request's input grew by 62 to 1,163 tokens), the API stream having stalled
(anthropics/claude-code#54434); no long silence produced more than 9,400 tokens, so no genuine thinking lasted near
6 minutes. 300 s is pi 1.7.0's idle timeout (`httpIdleTimeoutMs`, `packages/coding-agent/docs/settings.md`): nothing was
measured between 5 and 6 minutes, and the observations show stalls, not a bound on genuine reasoning. Claude Code runs with
`--include-partial-messages` in this mode (`ClaudeConfig::agent_command`, `kernel/claude-sdk/src/protocol.ts` for the bridge), so
visible thinking streams `thinking_delta` frames (fake `reasoning_cut_with_marker`); with its text omitted, the fake
(`reasoning_cut_once`) sends only the block's start and stop, and what a real Claude Code sends in between is not
recorded. The turn allows four consecutive continuations (`MAX_CONTINUED`). A completed message, plan, question or
tool request resets that allowance and its backoff. Tests: `a_stalled_request_is_interrupted_and_the_turn_continues`, `the_stall_watchdog_waits_300_seconds`,
`a_stalled_request_is_interrupted_through_the_sdk_bridge` (fake Claude Code `FAKE_TURN=stall_once`).

A refusal ends the turn because orcharness turns off Claude Code's own refusal fallback (`CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1`,
`ClaudeConfig::refusal_fallback`): a run is answered by the model under test. The flag `claude.refusal_fallback`
(experimental, off) leaves Claude Code its fallback: a refused answer is retried on another model, kept for the session,
and journaled as `engine.claude.refusal` with `fallback: true` and both models. Claude Code picks that model by refusal
category, and for `claude-opus-5-5` only `bio`, `cyber` and `frontier_llm` have a route (Claude Code 2.1.336): any other
category, such as the `reasoning_extraction` refusals of the harness v2 bench (03/12/2026), still ended in
`model_refusal_no_fallback`. So the flag also sets `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1`, Claude Code's catch-all
route to the same fallback model, and the switch covers every category. Which model that route arms depends on the
login: Claude Code arms `claude-opus-5`, but on a first-party login without the scope `user:profile` it walks the Opus
line-up down to `claude-opus-4-8`. On Linux and Windows the CLI's login reaches a sandboxed Claude Code as its access
token alone (`accounts::CLI_TOKEN_ONLY`), and with a token alone Claude Code assumes `user:inference` only. So, with the
flag on, orcharness also passes that login's real scopes in `CLAUDE_CODE_OAUTH_SCOPES`, read from the same entry as
the token (none if the entry lists none), and the run falls back to the model the CLI itself would use. This is tied to
the flag on purpose: Claude Code gates other behaviours on `user:profile`, and they are not inventoried yet. Whatever the flag,
the login's plan and rate-limit tier go with the token (`CLAUDE_CODE_SUBSCRIPTION_TYPE`, `CLAUDE_CODE_RATE_LIMIT_TIER`,
from `subscriptionType` and `rateLimitTier` of the same entry, a plain word only): without them Claude Code 2.1.340 ran
Sonnet 5.5 as its default on a Max login whose own CLI, and the catalog this process lists, run Opus 5.5 (09/12/2026,
#204; test `the_token_carries_its_login_s_plan_and_tier_on_both_transports`). The CLI's `--claude-refusal-fallback` asks for
the same thing, and the bench's report shows the value the engine got. Harbor's Claude Code agent leaves the
fallback on, and Unharnessed's published Terminal-Bench run shows "Claude Opus 5.5 → Claude Opus 5" on tasks Opus 5.5
refused (21/11/2026); a score measured with it on must say so. Tests:
`the_refusal_fallback_flag_leaves_claude_code_its_fallback`,
`the_refusal_fallback_flag_reaches_claude_code_through_the_sdk_bridge`,
`the_engine_and_the_bench_record_agree_on_the_refusal_fallback`,
`with_the_refusal_fallback_the_token_carries_its_login_s_scopes_on_both_transports`,
`without_the_fallback_or_without_scopes_no_scopes_are_passed`.

With the fallback on, a refusal the fallback model repeats (`model_refusal_no_fallback`,
`Engine::refused_by_every_model`) starts a new session instead of failing the turn. Such a refusal follows what the
session read, not the model: on harness-v2 (04/12/2026, runs 42 and 43) a prompt injection in a task file got every
later request refused, Opus 5.5 then Opus 5, and the turn ended after a minute with nothing written. The turn loop
journals `runtime.turn_continued` with `cause: "model_refusal"` and `newSession: true`, drops the session
(`Engine::reset_context`: same worktree, same kernel) and sends `RESTART_AFTER_REFUSAL` followed by the user's request (it asks for the remaining work, not a status: on
run 49 the third session ended on a list of what was still missing),
twice per turn at most (`MAX_RESTARTED_AFTER_REFUSAL`); the third such refusal fails the turn. Without the fallback,
the model under test refused alone and the turn fails as before. Tests:
`a_turn_every_model_refused_goes_on_in_a_new_session_twice_at_most` (`kernel/cli/tests/end_to_end/refusals.rs`),
`only_a_refusal_the_asked_fallback_model_also_refused_asks_for_a_new_session`.

The host also sets the lifetime of Claude Code's prompt-cache writes (since 01/12/2026) from
`ORCHARNESS_KERNEL_CLAUDE_CACHE_TTL` (`5m` or `1h`, read at each connection, `engines.rs`), as the CLI does from
`--claude-cache-ttl`. Unset, the SDK bridge chooses (22/12/2026, `claude-sdk/src/cache.ts`): five minutes, then one hour from the first
message that comes more than five minutes after Claude Code's last answer, changed in the running session with
`applyFlagSettings`, and one hour at once for a resumed session. Another value refuses the connection. It reaches Claude Code as `CLAUDE_CODE_PROMPT_CACHE_TTL` (test
`the_claude_cache_ttl_of_the_machine_reaches_claude_code`). One hour pays each write 2 times the input price instead of
1.25, and keeps the cache across a pause of up to an hour. No cache warming is done: nothing measured asks for it.

The turn loop (`harness/turn/mod.rs`) then journals `runtime.turn_continued` (`error`, `attempt`, `max`, `cause`) and
starts a continuation in the same session. `cause` is `output_cut` when `Engine::output_cut_before_answer` selects
the short prompt above and `failure` when the loop uses `CONTINUE_AFTER_FAILURE` (`harness/messages.rs`). A reasoning
cut has one continuation per turn. Its thread notice reads
"Answer cut: the model reached its output limit while reasoning, without running anything. Trying again."
A second such cut fails the turn with the engine's error. If the journaled `turn.failed` error equals the last
`output_cut` continuation's error in that turn, the `turn.failed` notice reads
"Turn stopped: the model reached its output limit again while reasoning, without running anything. Split the request into smaller steps, or ask it to start by writing code."
Other failures display the journaled error. Only `output_cut` continuations produce a notice, so older events without
`cause` remain silent. When Claude Code natively resumes thinking, `engine.claude.thinking_resumed` displays
"Reasoning resumed after a cut." The preceding `engine.claude.thinking_resumable` event is silent.
Other continuable errors have a separate allowance of four per turn
(`MAX_CONTINUED`; one Terminal-Bench turn met five stalled streams). The journal uses the attempt and maximum for the
applicable allowance. The budget and the runtime's room are checked first,
as for the final-message request. Tests: `a_response_cut_by_the_output_limit_continues_in_the_same_turn` and
`a_refusal_ends_the_turn_and_is_never_continued`, `continuations_stop_after_four_and_the_turn_fails`
(`kernel/engine-claude/tests/claude.rs`, fake Claude Code `FAKE_TURN=cut_once`, `cut_always` and `refusal`).
A stop requested meanwhile ends the turn before any continuation; only the engine's own error is continued (a pool or
journal error never is); the failed request is measured before the next starts; Claude Code's "API Error" text is
not passed on as an agent message. Each continuation opens a new engine timeout, as each tool result already does.
After an overloaded API, Claude Code has already spent its own retries. Since 01/12/2026 an overloaded or failing
server (529, any 5xx, Claude Code's `server_error`, Codex's `serverOverloaded`, `internalServerError` and a 5xx after
its own retries) is the transient refusal `overloaded`: the turn loop waits it out (15 s, doubled at each attempt, at
most 120 s) before the same session goes on, even when Claude Code also flags it as continuable, which used to continue
it at once (`an_overload_or_server_error_is_waited_out_then_the_same_session_goes_on` and
`a_continuable_overload_is_waited_out_too` in `kernel/cli/tests/end_to_end/refusals.rs`).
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

The bridge (`kernel/claude-sdk/src/main.ts`) counts every write to stdout and stderr until the stream has taken it, and has
one way out, `finish`: once, after the replies of the controls it just rejected are written and every write drained
(at most `FLUSH_MS`, 700 ms, so that `EXIT_GRACE_MS` and it stay within the host's 2 s), with the status set so far:
1 after a fatal frame, and 1 when output may not have reached the host (a failed write, or writes still pending at
the deadline), never a clean exit over lost output. It runs as soon as its session's
stream ends after closing, `EXIT_GRACE_MS` after closing at the latest, and at once without a session or on SIGTERM. A
shutdown read while `initialize` waits for the tools list starts no Claude Code and still answers that `initialize`.
A Claude Code that ends on its own, even cleanly, is a fatal error the host sees at once instead of at its turn limit.
Claude Code's own graceful stop is kept: it protects the transcript a resumed session reads.

Tests: `kernel/claude-sdk/tests/lifecycle.test.ts` (through the fake Claude Code: shutdown with a live session and Claude Code
gone after it, Claude Code ending cleanly during a turn, a shutdown read with the tools list, an `initialize` cut by a
shutdown, a 4 MiB reply through a plain pipe read a little late (whole, status 0) or too late (status 1), the end of
input, a refused frame) and `shutdown_tests` in
`stream.rs` (a child ignoring SIGTERM is gone after `Drop` and after `exit`, a bridge that stopped reading with a full
stdin is killed at once).
