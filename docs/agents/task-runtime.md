Frozen since 12/11/2026 pending the decisive benchmark (`tools/bench/decisive/`): no new behaviour here; bug fixes only.
One exception decided by the owner on 19/11/2026: the reviewer's guidance on open choices ("Programmable review"),
a weakness the benchmark found, fixed here rather than worked around in the bench tooling.
A second exception, granted on 21/11/2026: the goal loop, designed in [goal-loop.md](goal-loop.md).

# Experimental task loop (09/11/2026)

## Scope and ownership

`codeharness-core/src/harness/runtime/` owns the task loop, around each engine's inference loop.
The kernel runs tools; it does not decide when the task ends or what history is sent to the provider. Claude keeps
its inference loop in the official binary launched by the public SDK. Codex keeps its loop in the app-server.
This is not a direct model API client like the harness described by MiaAI_lab.

```
Console / CLI / codeharness-server
             |
             v
 codeharness-core : context -> candidate -> declared tests -> review -> correction (0..2)
             |                                          |
             v                                          v
 Engine (Codex / Claude SDK)                    Independent auxiliary engine
             |                                          |
             v                                          v
 task kernel                                  isolated read-only kernel
             |
             v
 masked journal: canonical history, evidence and decisions
```

The loop is in the harness. A model response becomes a candidate. Explicitly supplied deterministic criteria, then an
independent review, produce `verified`, `unverified`, `needs_human` or `corrections_exhausted`. Without deterministic
criteria, even a favorable review remains `unverified`. The reviewer receives conversational constraints and can read
the worktree; it changes nothing. Declared checks use the task kernel and go through the existing authorization policy.
The reviewer does not have the bench's hidden oracles. A review is not universal proof of compliance with the request.

At most two corrections; lack of progress (same tree and same check results) stops earlier. Summary, review and correction
inferences count against the task budget. A review error is a visible turn error, with a checkpoint of writes before it
stops. Cancellation is observed between auxiliary steps; a provider call already blocked remains bounded by its timeout.
Do not present cancellation as instantaneous.

## Options and return to the historical path

Three flags. `claude.sdk` is on by default since 12/11/2026 (see [Claude Agent SDK](#claude-agent-sdk)); `runtime.context`
and `runtime.verify` are experimental and off by default, with the Settings → Development options `runtime-context` and
`runtime-verify`. The latter two require a compatible engine; Claude requires `claude.sdk`. A session's `runtime` object
that does not name `claudeSdk` keeps the machine's `claude.sdk`; one that does overrides it for that session. An older
SSH host without `runtimeProtocol: 1` refuses the two experimental options. Choices are applied when a session starts or
resumes, not in the middle of a turn. Session values are journaled. Turning off the flags returns to the historical path
on the next open, without erasing the journal. The options change neither the chosen identity nor the rights of the
kernel or engine.

CLI example, after building the bridge:

```sh
bun --cwd apps/desktop run build:sdk
cd harness
cargo build --bin codeharness
CODEHARNESS_CLAUDE_SDK=/absolute/path/codeharness-claude-sdk target/debug/codeharness run /path/to/project \
  "Implement the requested change" --engine claude@codeharness --account cli --data /tmp/runtime-example \
  --flag runtime.context=on --flag runtime.verify=on
```

## Explicit chat messages

Set `kernel.explicit_messages` to `true` in the harness data directory's `flags.json` or launch with
`CODEHARNESS_FLAGS=kernel.explicit_messages=on`. The flag is experimental and defaults to off.

In codeharness mode, `codeharness.say(text)` publishes progress from a Python cell. `codeharness.say(text, final=True)` stages
the answer from a successful cell. The harness publishes the final answer after configured verification and the Git
checkpoint. Provider assistant text is ignored, and Python output appears in the execution activity. If the engine
ends without staging an answer, the harness requests it once and reports an error if it is still missing.

## Programmable review

`ReviewConfig` in `codeharness-core` belongs to the caller, never the model. It is validated then journaled
(`verification.configured`) and read for each candidate, including after reopening. Fields: `trigger` (`always`;
`on_failure`, default; `manual`), `reviewer` (`inherit`, default; `engine` with engine/model/effort; `agent` with
declared name), `instructions`, `checks`, `maxCells` (0..32, default 24: with 8, reviewers ran out before running the work) and `maxCorrections` (0..2, default 2). If
`checks` is absent, previously declared criteria are kept; `[]` clears them. A more recent `set_verification_checks`
replaces them. The review prompt states the reviewer's cells and asks it to spend them on running the work
before reading code. Past `maxCells`, each further cell is refused (`runtime.auxiliary_denied`) with a request for the
report, so the reviewer can still give its verdict; a fourth call past the limit stops the session, and the turn with
it, as does a report that is not the expected JSON. The reviewer's session can continue once after a reasoning cut
and up to four times after other continuable failures. `runtime.auxiliary_continued` records `role`, `error`,
`attempt`, `max` and `cause` (`output_cut` or `failure`). See [engine restarts](engine-restarts.md#continuing-after-a-turn-error-the-session-survives).

Deterministic checks still run even when policy skips review. `on_failure` runs the LLM only if a check fails. `manual`
requires an explicit `request_review`, consumed once and kept across restart; corrections in the same turn are still
reviewed. A skipped review remains `unverified`, even if checks pass. A refused check remains `needs_human`.
`maxCorrections: 0` allows a review without automatic correction.

What the reviewer is asked is codeharness's own (`REVIEW_GUIDANCE`, `review_prompt` in `runtime/verification.rs`), the
caller's `instructions` coming on top: check each explicit requirement of the objective one by one (output files,
formats, paths, numbers, constraints) and run the commands or tests it names; and when a result rests on a choice the
objective leaves open, decide which reading the objective and its materials support, say why and state exactly what
the agent must change, instead of listing alternatives. Found on Terminal-Bench (19/11/2026,
`foodstuff-beta-activity`): a reviewer listed five readings of an unspecified correction formula, the agent kept its
first choice, and the loop stopped on `no_progress` after one correction. The reviewer also looks for the defect
rather than for confirmation: it assumes one remains until its own checks rule it out, re-derives key results by
another route, tries edge cases and the exact formats the objective states, and never counts the agent's own tests
or claims as evidence (Terminal-Bench, 21/11/2026: reviewers asked for no correction on 9 of the 11 reviewed candidates the benchmark
then failed, mostly after re-running the agent's checks). Test: `the_reviewer_checks_each_requirement_and_decides_open_choices`.

`runtime.self_check` (experimental, off) asks the same model to audit its work once, before any independent review.
It applies to turns that ran a tool and either changed a worktree file in a cell or ran a background command.
Pure chat, read-only turns without background commands, goal turns, and native-tool turns skip it. It does not
require `runtime.verify`. The `SELF_CHECK` prompt asks for fresh checks of each stated requirement and its implied
edge cases, in one cell when possible, and limits fixes to failures or omissions those checks uncover.

The journal records `runtime.self_check` when the audit starts and `runtime.self_check.finished` with `changed`
when it completes. The harness keeps the first answer for a no-change audit and publishes the audit answer
after a change. Detection uses the worktree trees from `kernel.files` and compares the worktree at the audit
boundaries, excluding ignored files and caches such as `__pycache__`. If the comparison is inconclusive, the
harness keeps the audit answer and records `changed: true` with `changesKnown: false`.

The audit exchange stays in the live session on the current engines. A local Claude Code 2.1.330 and Agent SDK
0.3.318 probe verified transcript forking and targeted resume initialization. Provider cache reuse remains
unverified. The default Claude session for `runtime.self_check` alone has persistence off. Codex 0.171.0 rejects
ordinary and prediction-mode forks of the harness's ephemeral threads. Its `thread/revert` requires a persistent
paginated thread. The `thread/sample` response supplies text and usage, with no way to run kernel checks.

The reviewer can be `codex-review` or any declared and authorized agent already loaded, or a registry engine with an
explicit model/effort. It uses the machine's agent source (existing identities), without provider fallback. The CLI has
Codex and Claude; the host has the drivers in its registry. Native tools are refused: all inspection goes through a
separate kernel that is genuinely isolated and read-only, Plan mode, without host calls or delegation. Reviewer costs
count against the task budget. Another engine uses its own place, with the main engine lending its place while waiting
to avoid a cross-deadlock.

CLI: `--review-config <fichier.json> --request-review`, with `runtime.verify=on`.
[Example codex-review](../review-codex.example.json). For a Claude actor, keep
`--claude-model claude-opus-5-5 --claude-effort medium`, the SDK flag and selected account. `--codex-home` and
`--effort` choose the Codex identity and effort as in other CLI commands.

Desktop/SSH: existing calls `harness_start`, `harness_resume`, `harness_send` accept `review` and `requestReview`. The
configuration applies to the owning thread before the next turn; it requires experimental verification to be enabled.
The frontend exposes `ReviewConfig`/`ReviewOptions` in `platform/harness.ts` and refuses a host without
`reviewProtocol: 1`. Calls without these fields remain unchanged.

The app exposes **"Réglages → Revues" (Settings → Reviews)** (`#/reviews`, `G E`) and an entry in the session header
(`#/reviews/<session>`). Versioned local preferences contain a default and profiles per task. They are included in the
next start/send/resume only when the experiment is active; an explicit API configuration takes priority. Saving does not
enable anything. The activation button explicitly turns on `runtime-verify` and development mode (the app then names `claudeSdk`
itself, as the loop needs it for Claude). A session
opened without these flags must be reopened. "Lancer une revue maintenant" (run a review now) uses normal message
submission with forced resume and `requestReview`, keeping the identity choices. It is blocked during a turn, a pending
decision or a message queue. Profiles are not synchronized between machines: the journal remains the source for the
configuration actually applied by the harness.

The view shows totals calculated from the published Opus medium campaign and, per session, the latest verdict and
cumulative journal cost only if its price is complete. No counterfactual savings per session are invented. The campaign
does not yet measure conditional reviews or cross-reviews with Codex.

## Claude Agent SDK

Public package `@anthropic-ai/claude-agent-sdk` **0.3.318**, validated Claude Code binary **2.1.319**. The TypeScript
bridge uses `query`, `createSdkMcpServer`, `tool`, control methods and `resume`. Bun compiles it into a standalone
executable. Rust retains the existing policy, tools and journal protocol. Native tools are empty; only tools from the
kernel server declared by Rust are exposed. The permission callback authorizes only these tools, including in the
reviewer's Plan mode; actual authorization remains in Rust. Any announced or called native tool remains an error.
Settings sources are empty, hooks are disabled, no HTTP interception.

The bridge starts the selected official binary and retains the chosen home/account. It does not read, pass or renew any
OAuth token. Cache settings and identities remain those of the existing adapter. The root process and its descendants
are stopped together. The bridge protocol/version is checked at initialization. The SDK version is derived from the only
pin in `claude-sdk/package.json`, embedded in the bridge and Rust at build time; it is not copied into a Rust
constant. `get_usage` still depends on an explicitly experimental SDK method: the contract must be rerun for every update.

`apps/desktop/scripts/build-claude-sdk.ts` produces the desktop payload and Linux musl x64/arm64 server payloads. Tauri signs
and bundles the desktop bridge as an executable sidecar; SSH transfer identifies and installs the server/bridge pair.
The user does not need a Bun installation or package resolution. Packages remain subject to the contracts and Anthropic
rules described in [claude-runtime-context.md](claude-runtime-context.md); this implementation does not constitute
Anthropic's commercial approval.

**Default transport since 12/11/2026.** In codeharness mode Claude goes through the bridge unless `claude.sdk` is turned
off (`flags.json`, `CODEHARNESS_FLAGS=claude.sdk=off`, `--flag claude.sdk=off`, or `codeharness flags set claude.sdk off`),
which returns to `claude -p`. The decision aligns codeharness with T3 Code, Synara and OpenCode, which drive Claude Code
through the same SDK; it is not a measured gain: on 12/11/2026 the two transports were indistinguishable on macOS
(`BENCH.md`, 30/30 and 20/20 runs). Native and bypass sessions, the model catalogue and the account probe still use the
CLI directly. A bridge that is missing or does not start is an error that names the places searched and the way back,
never a silent return to `claude -p`: `codeharness` run from a build tree needs `CODEHARNESS_CLAUDE_SDK`. Not yet run on
Windows, desktop Linux or an SSH machine; an SSH machine whose server predates the change keeps `claude -p`. Under the
SDK no tool-call timeout is set on Claude Code's side (the CLI path passes one in `--mcp-config`): the kernel's cell
timeout and the turn deadline, both in Rust, bound a call on either path.

## History and resume

The masked journal remains the source of truth. `runtime-context/<task>/<hash-identity>.json` is a private, versioned
session index, written atomically; no sensitive identity is copied into it. An invalid state refuses the turn. An
interrupted turn, restore, engine/rules change or divergent state forces reconstruction. Calls without a known result
are explicitly ambiguous and are never replayed automatically. Stable engine notes, especially those of workers, survive
a context change.

Claude SDK can resume its persisted session, with its exact ID and provider root recorded. The native cache is marked
incomplete before actions, then complete after checkpoint. Deleting the task removes its transcripts and subfolders with
that exact ID, then the index; a path outside recognized roots or a symbolic link is refused. Other sessions in the
account are kept. A fork starts from the journal and does not reuse its parent's native ID.

**Documented deviation from the plan for Codex 0.164.0**: `thread/resume` does not accept `experimentalRawEvents`. The
real trial resumed the thread, then refused the first tool for lack of attestation. The driver therefore explicitly says
it does not resume natively: after restart, the harness reconstructs a new ephemeral thread from the journal. The tool
list check remains active. Do not claim native Codex resume until a new contract proves this attestation on a resumed
thread.

## Compaction

At the start of a turn, compaction is triggered at 70% of the last measured prompt or on an explicit bench request. The
journal is never truncated. An auxiliary engine summarizes earlier turns; the two latest complete turns remain attached.
The new portable checkpoint (summary + recent exchanges) is journaled before resetting native context. A later
reconstruction starts from this checkpoint and subsequent events, without reinserting all earlier summaries. Claude
disables its automatic compaction in this configuration.

Current guardrails: summary input and recent exchanges are each limited to 96,000 bytes, the summary to 32,000
characters and 8,000 output tokens **when the engine reports them**. Exceeding a limit refuses the turn, without a silent
fallback. Preflight adds the UTF-8 size of new text to the last measured prompt (including instructions/tools) and refuses
above 80%: a conservative bound, especially after reset. Without a provider measurement, the reserve is explicitly
unmeasured in the journal. Exact preflight counting with a provider tokenizer, mid-turn compaction and chunked compaction
remain to be completed before general activation.

## Turn limits

These limits belong to every turn (`harness/turn/mod.rs`), with or without the experimental loop. The turn-limit note
below was added on 28/11/2026 at the owner's request; it is not part of the frozen loop.

**Tool calls per turn.** `HarnessConfig::max_tool_calls`, 64 by default. A call that runs, a call refused by the policy
or by the engine, and a native permission each count; an approved `run_code` counts once, when its call arrives. No
reason for 64 is written anywhere: it came unmeasured with the extraction of this repository (commit 9e2372e,
11/11/2026). The native-comparison campaigns of 09/11 and 26/11/2026 (`tools/bench/native-comparison/results/*.json`,
126 runs) used at most 12 actions in a whole run. It bounds a model that loops inside one turn, and what that spends:
each call is another provider request that reads the whole context again. The CLI sets it with `--max-tool-calls <n>`;
the machine host (desktop, SSH) has no setting and keeps 64; Terminal-Bench lifts it to 2000
(`tbench/codeharness_agent.py`).

- **Warning.** On the last `TOOL_CALLS_WARNING` (5) calls of a turn, each completed result carries a note in
  English, headed `--- turn limit ---`: how many calls remain and the limit, a request to wrap up and give the final
  answer (with `codeharness.say(text, final=True)` when `kernel.explicit_messages` is on; after the last call it says
  that even `codeharness.say` is a call), and that a call past the limit is not run and stops the turn. The turn loop
  sets it as the field `turnLimit` of the result; `turn_limit_note` (`engine.rs`) gives it to each engine apart from
  the cell's text. Claude Code (direct CLI and SDK bridge) and ACP agents get it as a separate MCP text block after
  the cell's text and images; Codex as a separate `inputText` item of the dynamic tool response. The direct OpenRouter
  engine has one text per tool message: there the note stays text, appended after the cut output
  (`render_result_with_note`). In every case it is still text the model reads, not a structured signal. A line of the
  cell's stdout, value or error that holds the header is rewritten `--- turn limit (printed by the cell) ---`, so
  the output cannot carry a second real header; a cell can still print a sentence starting with `[codeharness]`.
  Earlier results carry nothing, and the instructions do not change: the prompt cache is not affected. A refused call
  carries no note. Five is a margin chosen, not measured: meant to leave room to check the work, give the answer (a
  call of its own in explicit mode) and redo a failed cell.
- **At the limit.** The call past it is not run and not journaled as `tool.requested`. Through `run_code`, the turn
  ends like any other stop: its usage is settled and the worktree gets the same checkpoint as any end of turn
  (`checkpoint.created`); background commands (`kernel.jobs`) outlive it, as at any end of turn
  ([kernel-rlm.md](kernel-rlm.md)). Then `turn.failed` records `reason: tool_call_limit` and a French error that
  says what became of the checkpoint (`LimitCheckpoint`): "Tour arrêté : le modèle a atteint la limite de N appels
  d'outil dans un tour." followed by "Les fichiers écrits jusque-là sont dans le checkpoint du tour.", or, when a
  background command was still running, "Checkpoint du tour fait, mais une commande de fond tournait encore : ce
  qu'elle écrit ensuite n'y est pas.", then "Envoie un message pour qu'il continue." Until 28/11/2026 this path
  returned before the checkpoint. A native permission past the limit still returns at once: the checkpoint waits for
  the engine to confirm its own tools stopped (`execution_confirmed_stopped`), as for any failed native turn, and the
  message says "Aucun checkpoint : l'arrêt des outils du moteur n'est pas confirmé, des fichiers peuvent encore
  changer." when it does not, or "Le checkpoint du tour a échoué : …" when its creation fails. If the ordinary
  checkpoint itself fails, the turn fails with that Git error instead.
- **What each engine receives.** No answer to the call. Claude Code is interrupted and its process stopped as a cap
  (`EngineExit { cap: true }`, which the restart budget does not count); the same session refuses another prompt
  ("session Claude arrêtée"), so the host starts a new Claude Code with the journal's summary in its instructions on
  the next message (`engine-restarts.md`). Codex receives `turn/interrupt` and keeps its thread: the next message is a
  new turn on it. The call left pending is never answered. What a real app-server does with it is an unverified
  assumption: the fake keeps it pending and the test checks no late answer is sent; the 0.172.0 schema has a
  `serverRequest/resolved` notification (which the engine ignores), but no observation shows an interrupt emits it.
- **Next message.** A new turn with its own count.

Sub-agents (`delegate`) have their own bound, `MAX_CELLS` (60, unmeasured, `harness/agents.rs`): past it each call is
refused with a request for the report, and the sub-agent is stopped after five more (`MAX_DENIED_AFTER_LIMIT`). The
reviewer has `maxCells` (above).

**A response cut by the output limit.** codeharness never sees the provider's request; it reads what the engine
reports and continues the same engine session with a new prompt:

| Case | Continuations per turn | Prompt sent | `cause` |
| --- | --- | --- | --- |
| Claude cut while reasoning, before any text or tool call (`output_cut_before_answer`) | 1 (`MAX_CONTINUED_AFTER_CUT`) | `CONTINUE_TASK_AFTER_CUT` | `output_cut` |
| Claude cut after its answer began, including in a tool call's arguments ("exceeded the … output token maximum"), an overloaded API, a stalled stream | 4 (`MAX_CONTINUED`), shared with temporary rate limits and broken connections | `CONTINUE_AFTER_FAILURE` | `failure` (or the refusal's kind) |
| Claude cut while reasoning with `resumable: true` | up to 3 left to Claude Code itself (`MAX_THINKING_RESUMPTIONS`), then as the first row | none | none |
| Codex | none: a failed Codex turn fails | none | none |

The values: 1 since 24/11/2026 (commit d66e0cb): on Terminal-Bench `photonic-waveguide-routing` every repeated cut
was cut again, with no cell; the attempts each took about 20 minutes and 128,000 output tokens
(`engine-restarts.md` records their cost as $2.56). 4 since 22/11/2026
(commit 94728aa, was 2): one turn met five stalled API streams. 3 with d66e0cb, unmeasured (the server flag behind
`resumable` was off). What a continuation costs: one more request that reads the session's whole context again
(mostly from the cache), plus what the model writes. What is lost: a reasoning cut loses the reasoning; Claude Code
drops it and codeharness sends none of it back (a prompt quoting it was refused as `[reasoning_extraction]`). A cut
tool call never reaches the kernel: Claude Code reports the error instead of the call, nothing runs, and the
continuation says so. Whether Claude Code keeps the cut text in its own history is not verified. Each continuation
journals `runtime.turn_continued` (`error`, `attempt`, `max`, `cause`) after the budget and the runtime's room are
checked. When the allowance is spent, the turn fails with the engine's own error and no `reason`; the thread shows the
French notice for a second reasoning cut ([engine restarts](engine-restarts.md#continuing-after-a-turn-error-the-session-survives))
and the engine's error otherwise. The prompt had been accepted, so the turn's stop ends Claude Code as above; the next
message runs on a new session with the summary.

Codex runs its own loop in the app-server; its protocol (0.172.0) has no error code for an output cut, and a dynamic
tool call reaches codeharness only with its complete arguments. A turn Codex reports as failed is not continued; the
next message goes on in the same thread. What Codex does itself with a cut response is not verified. The direct
OpenRouter engine fails the turn on `finish_reason: length`.

Tests: `tests/end_to_end/tool_call_limit.rs` (scripted engine: the note on the last five calls only, the call past the
limit not run, checkpoint before `turn.failed`, the next message); in `codeharness-engine-claude/tests/claude.rs`
(fake Claude Code `FAKE_TURN=tools`, `cut_tool`, `cut_once`, `cut_always`)
`the_tool_call_limit_stops_claude_code_and_the_next_message_runs_on_a_new_session`,
`a_tool_call_cut_in_its_arguments_never_runs_and_the_turn_continues`,
`after_the_continuations_are_spent_the_next_message_runs_on_a_new_session`,
`a_response_cut_by_the_output_limit_continues_in_the_same_turn`, `continuations_stop_after_four_and_the_turn_fails`,
`two_reasoning_cuts_fail_after_one_continuation`; in `codeharness-engine-codex/tests/codex.rs` (fake app-server
`FAKE_TURN=tools`, `fail_once`) `the_tool_call_limit_interrupts_the_codex_turn_and_the_next_message_keeps_the_thread`
and `a_failed_codex_turn_is_not_continued_and_the_next_message_keeps_the_thread`. The end-to-end tests also cover a
background command running at the limit and a native turn with a confirmed and an unconfirmed stop; the engine tests
check that a cell printing a forged note cannot pass for it. The fakes model Claude Code and Codex; no real engine was
run against these paths. The Claude test gives the summary to the new session through `extra_instructions`, the field
the host's `connect_claude` sets, and checks it reaches `--append-system-prompt`; the host's restart chain itself
(`EngineSession::ready`) is tested with the scripted ACP agent (`engine_restart/tests.rs`), not with Claude Code.

### Stopping a turn: known defects (29/11/2026)

A requested stop is not seen at once. `Session::stop_turn` and a revoked system raise a flag that the turn reads
between two steps of its engine: while the engine is silent, the stop waits for its next frame or for a timeout (the
turn's 900 s, or Claude Code's 6 minutes of silence). `Session::close` raises that flag only with plans or RLM on;
otherwise it queues `Close` behind the running turn, so a turn that streams or stays silent keeps a close, and a delete,
waiting. `delegate`, its workers and `wait` watch a flag of their own, not the parent's stop. An ordinary interrupt
stops the cell and lets the turn go on; that part works.

A change that made every engine wait poll the stop each second was tried and withdrawn after five reviews: it was not
merged, in whole or in a reduced form. What stopped it, for whoever tries again: seeing a stop between the dispatch of
a prompt and the first frame that proves the provider took it leaves mail either marked delivered though never sent,
or sent again though received; the shared budget's guard has the same window; and reading an engine's queued frames
during cleanup can book a refusal on a turn the user stopped. A next attempt needs, before any polling, one typed
outcome for a dispatched prompt (not sent, accepted, unknown), kept in the journal and shown to the user, that every
exit of the turn goes through: stop, revocation, budget, timeout.

## Validation and bench

Scripted tests: corrupted private states, actions without results, deletion out of scope, review without criteria, lack
of progress, resume after a complete turn, loss of acknowledgement after a write and reviewer write refusal; real kernels
and real isolation for loop tests. SDK contract without inference: `initialize` check, SDK version, disconnected identity.
The real bench separately tests transport, reviewer permissions, resume and compaction.

Short versioned protocol: [tools/bench/runtime/README.md](../../tools/bench/runtime/README.md). Real results and limitations are
recorded in `BENCH.md`, without turning an invalid check into a score.

Comparison with Claude Code native tools (09/11/2026):
[protocol](../../tools/bench/native-comparison/README.md),
[results](../../tools/bench/native-comparison/results/2026-11-09.md).
The **Opus medium** reference campaign is published separately:
[medium results](../../tools/bench/native-comparison/results/2026-11-09-opus-medium.md).
9/9 successes per configuration, SDK alone −49.4% equivalent API cost,
systematic review +27.1%; acceptance tests are shared. The real Opus medium → `codex-review` test ends `verified`, with
Codex usage recorded and audit without issue. It validates the integration, not a general price advantage.

This first campaign uses **low** effort, not medium. Across three short tasks × three repetitions, the
`claude.sdk=on`, `runtime.context=on`, `runtime.verify=off` profile gets 9/9 successes on final oracles, with 57.7% lower
equivalent API cost than native. With review on every turn, the cost exceeds native by 21.5%, for the same measured
success rate. Review is therefore not a general cost optimization; `runtime.context` and `runtime.verify` remain
experimental, with no change to their defaults or app preferences (`claude.sdk` alone became the default on 12/11/2026). Without review, do not present the produced result as `verified`. The benchmark validates
shared acceptance, not universally higher quality or an OAuth quota gain.
