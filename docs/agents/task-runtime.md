Frozen since 12/11/2026 pending the decisive benchmark (`tools/bench/decisive/`): no new behaviour here; bug fixes only.
One exception decided by the owner on 19/11/2026: the reviewer's guidance on open choices ("Programmable review"),
a weakness the benchmark found, fixed here rather than worked around in the bench tooling.
A second exception, granted on 21/11/2026: the goal loop, designed in [goal-loop.md](goal-loop.md).

# Experimental task loop (09/11/2026)

## Scope and ownership

`orcharness-kernel-core/src/harness/runtime/` owns the task loop, around each engine's inference loop.
The kernel runs tools; it does not decide when the task ends or what history is sent to the provider. Claude keeps
its inference loop in the official binary launched by the public SDK. Codex keeps its loop in the app-server.
This is not a direct model API client like the harness described by MiaAI_lab.

```
Console / CLI / orcharness-kernel-server
             |
             v
 orcharness-kernel-core : context -> candidate -> declared tests -> review -> correction (0..2)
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
stops. Cancellation is observed between auxiliary steps and, for a stop or an interruption of the turn, while the
auxiliary engine is silent (every `STOP_POLL`, see [Stopping a turn](#stopping-a-turn)); its start and its requests
remain bounded by their timeouts. Do not present cancellation as instantaneous.

## Options and return to the historical path

`claude.sdk` is on by default since 12/11/2026 (see [Claude Agent SDK](#claude-agent-sdk)); `runtime.context`
and `runtime.verify` are experimental and off by default, with the Settings → Development options `runtime-context` and
`runtime-verify`. The latter two require a compatible engine; Claude requires `claude.sdk`. A session's `runtime` object
that does not name `claudeSdk` keeps the machine's `claude.sdk`; one that does overrides it for that session. An older
SSH host without `runtimeProtocol: 1` refuses the two experimental options. Choices are applied when a session starts or
resumes, not in the middle of a turn. Session values are journaled. Turning off the flags returns to the historical path
on the next open, without erasing the journal. The options change neither the chosen identity nor the rights of the
kernel or engine.

CLI example, after building the bridge:

```sh
(cd kernel/claude-sdk && bun run build)
cargo build --bin orcharness
ORCHARNESS_KERNEL_CLAUDE_SDK=/absolute/path/orcharness-kernel-claude-sdk target/debug/orcharness-kernel run /path/to/project \
  "Implement the requested change" --engine claude@orcharness --account cli --data /tmp/runtime-example \
  --flag runtime.context=on --flag runtime.verify=on
```

## Editable tool output, meter and trace

The elapsed-time note is not a flag. Each experiment below defaults to off. Enable them per machine or per CLI run with the usual flag sources.

- `runtime.editable_context` works with `runtime.context` on compatible kernel engines that can rebuild from the
  harness journal, including Codex in orcharness mode. The kernel's `$HOME/orcharness-context.json` lists recent
  journaled tool stdout, indexed by result sequence. Shorten a string in `outputs` to summarize it or replace it
  with `""` to remove that stdout from future context. The next user turn validates the draft and rebuilds the
  model's context from the journal with the accepted changes. Job wakes and automatic goal continuations leave the
  draft to the next user message and defer automatic compaction. Reopening retains accepted edits. The original tool
  events, tool IDs and inputs, user messages, project rules and permission mode are authoritative. Rebuilding sends
  historical data and does not execute its tools. Compacted history stays in the existing checkpoint. A stale,
  malformed, oversized or expanding draft is rejected and the previous history stays in use. Claude SDK and other
  native session resume paths keep their session identity and do not receive the editable view.
- Elapsed time (always on, DEV-TOAUTH-48, 09/12/2026): every turn's completed kernel tool results carry
  `[orcharness] Turn elapsed: <n>s.`, so the model paces itself on a real signal. It shows no invented budget
  or countdown: a real limit appears only through the budget and calls-left notes below, when they apply.
- `runtime.meter` replaces that line with a fuller note: the latest measured context and cache reads, cumulative
  task usage and estimated cost, and the elapsed turn time (still said once). Missing figures are `unknown`.
  Both notes (`Meter`, `harness/turn/meter.rs`) follow one rule: a response ID or distinct usage counter gates the
  note to one result per recognized model reply. Direct API engines identify replies even when `runtime.meter` is off.
  When an adapter supplies neither identifier, the note accompanies each completed result. The note lives in
  `turnLimit` and is removed from reconstructed history. Sub-agents (`delegate`) run their own loop without
  `turnLimit` and get neither note; workers are tasks and get it like any turn.
- `runtime.trace` journals a sanitized `runtime.tool_result_handoff` for results passed to a kernel engine adapter
  when the call to the adapter returns a step. It records text fields and an image count. Direct API engines also
  record changes between API requests in `engine.<id>.request_trace`. The Claude SDK provides the adapter handoff, while its
  provider requests remain internal to the SDK.
- `kernel.generic_prompt` removes the Python large-integer advice from the kernel instructions in both local and
  container runs. Set `ORCHARNESS_KERNEL_FLAGS=kernel.generic_prompt=on` to measure a run without that hint.

## Explicit chat messages

Set `kernel.explicit_messages` to `true` in the harness data directory's `flags.json` or launch with
`ORCHARNESS_KERNEL_FLAGS=kernel.explicit_messages=on`. The flag is experimental and defaults to off.

In orcharness mode, `orcharness.say(text)` publishes progress from a Python cell. `orcharness.say(text, final=True)` stages
the answer from a successful cell. The harness publishes the final answer after configured verification and the Git
checkpoint. Provider assistant text is ignored, and Python output appears in the execution activity. If the engine
ends without staging an answer, the harness requests it once and reports an error if it is still missing.

## Programmable review

`ReviewConfig` in `orcharness-kernel-core` belongs to the caller, never the model. It is validated then journaled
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

What the reviewer is asked is orcharness's own (`REVIEW_GUIDANCE`, `review_prompt` in `runtime/verification.rs`), the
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

The bridge starts the selected official binary and retains the chosen home/account. It does not read or renew any OAuth
token and opens no credentials file. It hands Claude Code the environment orcharness built for it (`env:
{ ...process.env }` in `kernel/claude-sdk/src/main.ts`): for the CLI account under the engine sandbox on Linux and Windows, that
environment carries the CLI login's current access token (`CLAUDE_CODE_OAUTH_TOKEN`, `engine-accounts.md`). Cache settings and identities remain those of the existing adapter. The root process and its descendants
are stopped together. The bridge protocol/version is checked at initialization. The SDK version is derived from the only
pin in `kernel/claude-sdk/package.json`, embedded in the bridge and Rust at build time; it is not copied into a Rust
constant. `get_usage` still depends on an explicitly experimental SDK method: the contract must be rerun for every update.

`bun run build` and `bun run build:server` in `kernel/claude-sdk/` produce the native payload and Linux musl x64/arm64 server
payloads ([kernel/claude-sdk/README.md](../../kernel/claude-sdk/README.md)); SSH transfer identifies and installs the server/bridge pair.
The user does not need a Bun installation or package resolution. Packages remain subject to the contracts and Anthropic
rules described in [claude-runtime-context.md](claude-runtime-context.md); this implementation does not constitute
Anthropic's commercial approval.

**Default transport since 12/11/2026.** In orcharness mode Claude goes through the bridge unless `claude.sdk` is turned
off (`flags.json`, `ORCHARNESS_KERNEL_FLAGS=claude.sdk=off`, `--flag claude.sdk=off`, or `orcharness-kernel flags set claude.sdk off`),
which returns to `claude -p`. The decision aligns orcharness with T3 Code, Synara and OpenCode, which drive Claude Code
through the same SDK; it is not a measured gain: on 12/11/2026 the two transports were indistinguishable on macOS
(`BENCH.md` (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), 30/30 and 20/20 runs). Native and bypass sessions, the model catalogue and the account probe still use the
CLI directly. A bridge that is missing or does not start is an error that names the places searched and the way back,
never a silent return to `claude -p`: `orcharness` run from a build tree needs `ORCHARNESS_KERNEL_CLAUDE_SDK`. Not yet run on
Windows, desktop Linux or an SSH machine; an SSH machine whose server predates the change keeps `claude -p`. Under the
SDK no tool-call timeout is set on Claude Code's side (the CLI path passes one in `--mcp-config`): the kernel's cell
timeout and the turn deadline, both in Rust, bound a call on either path, except the time a cell waits on a host call
(the cell's clock is paused): an MCP `tools/call` is bounded by its own 12 h, and by a stop. A stopped turn is drained on both paths the
same way, until its own `result`, before the next prompt ([Stopping a turn](#stopping-a-turn)).

## History and resume

The masked journal remains the source of truth. `runtime-context/<task>/<hash-identity>.json` is a private, versioned
session index, written atomically; no sensitive identity is copied into it. An invalid state refuses the turn. An
interrupted turn, restore, engine/rules change or divergent state forces reconstruction. Calls without a known result
are explicitly ambiguous and are never replayed automatically. Stable engine notes, especially those of workers, survive
a context change. A reopened task names what removed features left behind (coordination mail never delivered, by kind,
id and sender only; Python data saved with `rlm.state_save`): in its recap, or with `runtime.context` in the engine notes
that replace it. Its kernel is new, but the variables the last turn left in it come back when it starts, and the first
cell's result says which and which did not (`kernel-python.md`, "Variables kept across a restart").

A keyed message stays in the durable queue through turn preparation, including model and mode negotiation. The
harness commits `turn.admission_dispatched` immediately before sending it. A crash before this marker leaves
the request and its staged inputs available for recovery, and omits the unsent attempt from engine history. A crash
after the marker leaves delivery uncertain, so the queue does not send the message again. A preparation failure that
the host reports to the user consumes the admission explicitly.

A turn that names a model journals it (`task.model_selected`, with its engine, effort and fast tier) once the engine
accepts it. In a session reopened on the same engine, the last one journaled is the model of every turn that names none,
messages recovered from the durable queue included, so workers that inherit it get it too; a turn that names its own
runs on it. `LiveEngine` in `engine_restart.rs` decides this alone, and a turn is sent once, never retried. A choice the
engine refuses (a model gone from its catalog, an effort it does not expose) never stays the session's: the engine and
the session go back to the defaults for model and effort, even after the engine accepted one of them, and
`engine.<id>.model_not_restored` journals what was refused and what is kept (`kept`), which a reopened session reads as
no choice. Refused when it is set, the journaled choice lets the turn run on the defaults, and a named one fails its
turn. Refused when the turn starts (`Engine::model_refused`, an ACP agent's model option), it fails that turn, which
says to choose another model; the next message without a model runs on the defaults. An ACP session already open keeps
the default its agent reported at session creation and restores it explicitly. An ACP reply delayed beyond the model
request timeout is settled before another prompt is sent, and is not a refusal. A named ACP choice becomes durable
only after the agent accepted the prompt, with the active model the agent confirmed. Unsupported effort and tier
fields stay empty. Another engine starts on its defaults.

A cold Claude Agent SDK session can refuse the requested effort or fast mode during initialization. In that case the
bridge reports a model selection refusal before the first prompt. Claude choices become durable after the prompt
is accepted, using the foreground model the session reports and any effort or tier that its initialization frame
confirms for that model.

Codex reads the active thread's model and effort once the app-server acknowledges that the turn started. This records
the app-server configuration alongside the service tier accepted with the request. An API provider's selection is
confirmed by the model reported in its response stream.

A task's Claude Code keeps its sessions by default since 01/12/2026 (parity gap 2), on both transports: the host sets
`ClaudeConfig::persist_session` for a task's engine (`engines.rs`, `Connection::sessions`), so no
`--no-session-persistence`, except on the CLI account, whose folder is the machine's `~/.claude`. Sub-agents, auxiliary
sessions and web searches keep none, and the CLI account never does, whatever asks (`runtime.context` included:
`ClaudeConfig::keeps_sessions`). The session id is chosen before Claude Code starts (`--session-id`, the bridge's
`--orcharness-sdk-session`), journaled as `engine.claude.session` with the notes of its instructions and the folder of
its transcripts (`caches`: `<CLAUDE_CONFIG_DIR>/projects`, in orcharness's data folder). A reopened task or a
restarted engine loads it back once, in the same task folder (`--resume`, the bridge's `--orcharness-sdk-resume`),
with those notes so its system prompt is the same and its cache still holds; the first prompt starts with
`RESUMED_NOTE`, never a recap. Claude Code's `total_cost_usd` goes on from the earlier turns of a resumed session
(measured on Claude Code 2.1.334 against a local mock API: 0.0041, then 0.0082 after `--resume`), so the journaled
`sessionCostUsd` is where the next turn's cost counts from (`Engine::set_session_cost`). A session it no longer has makes
Claude Code end at once ("No conversation found with session ID", `startup_failure_reason: resume_target_not_found`,
same measurement): `restore_session` starts it and sees that, journals `engine.claude.resume` with `loaded: false`, and
the engine goes on in a new session with the recap. Keeping a session no longer turns off Claude Code's own compaction:
only `runtime.context`, which compacts itself, does (`--orcharness-sdk-harness-compaction`). A resumed session gets
that setting before Claude Code starts on it (`enable_runtime` before `restore_session`). The bridge speaks protocol 2
since. Its build writes `bridge.json` beside it (`kernel/claude-sdk/scripts/build.ts`: `executable`, `protocolVersion`,
`sdkVersion`, and `sha256`, the binary's, which binds the metadata to that very build). The package reads it once,
refuses a bridge whose protocol differs from `PROTOCOL_VERSION` in `sdk.rs`, or whose `manifest.json` (which pins the
binary by hash) says another protocol or hash, checks the copied binary against that hash, and ships the metadata it
checked as `bin/bridge.json` (`scripts-package.ts`, `kernel/claude-sdk/scripts/bridge-metadata.ts`). The host reads that file,
never running a bridge to choose it, and takes the first bridge found that it may execute (on Unix, `faccessat` for
its own ids) and whose metadata names it, gives its sha256 and says protocol 2 (`sdk::choose`): an older bridge left in
`runtime/claude-sdk`, without metadata, of another protocol, beside another build's metadata, or that the daemon may not
execute, is passed over for the one shipped with the application. On Unix the digest is read once per size, device,
inode, modification time and `ctime` of the file (which every write moves and `touch` cannot set back); on Windows at
every choice. The bridge is chosen by its path, and the sandbox launches it by that path: right before each launch it
is checked again (`sdk::still_speaks`), and a bridge replaced since, that answers another protocol at `initialize`, or
that ends before it answers (its output closes, or its input is closed when the request is written: `EPIPE`; an
older build refusing an argument it does not know), makes that launch fall back once to the shipped bridge
(`sdk::shipped`), with a log line that names the kind of refusal only, never the bridge's stderr (a key may be there); never when
`ORCHARNESS_KERNEL_CLAUDE_SDK` names the bridge. Whatever installs a bridge in `runtime/claude-sdk` must copy its
`bridge.json` with it.

What ends every native session of the task before it (`native_session`, `ENDS_SESSIONS`): a checkpoint restored, a
rebase, a change of permission mode, a change of engine or account. A session journaled before one of them is never
loaded again, even journaled anew after it. On an open task a restore or a rebase also ends the running engine
(`LiveEngine::end_conversation`, every engine): its conversation holds turns whose files are gone or moved, so the next
turn starts a new engine, in a new session, from `renewed_recap`, which says the folder was restored or rebased. A mode
change only ends native resume: the reopened task starts from the recap, with the notes of its current mode. A task
reopened by `harness_resume` with another `permissionMode` than the journal's changes mode before its engine starts
(`Spec::reopen_mode`), so the launch that reopens it already starts from the recap with the new mode's notes. That
holds with a message admitted before the daemon stopped and recovered ahead of the request: the mode the request names
applies before the engine starts, so the old mode's session is never loaded for it, and the recovered message still
runs in its own mode (never wider), set when it starts, before the request runs in its mode. **Known limit:** a
request replayed after a second stop (the same idempotency key) never runs wider than any mode journaled after its
admission (`session/queue.rs`, `recover_under`: each `task.mode_changed` after it narrows it to that change's mode, so
Plan then Full keeps it in Plan), so a Full resume whose
recovered Plan message already started runs in Plan: ask again in Full. An older request never overrides a newer, narrower
choice. The cost
baseline is journaled with the session id (`sessionUsd` of `engine.<id>.session`, `Engine::session_cost`), so a resume
finds it even when the engine ended before its next usage. Under `runtime.context`, the runtime loop restores only the
session `native_session` chooses: an indexed session it rejects (a secret, a restore, a rebase, a mode or engine
change) is rebuilt, never loaded, and a rebase also ends the index's coherence. An engine already on another session
than the indexed one (Claude Code after a refused load) gets its context rebuilt, as an ACP agent does. The session id
is journaled before the first prompt leaves (`start_runtime_turn`): Claude Code's id before its process starts, an
engine's session opened without a prompt (`Engine::warm`, an ACP agent's `session/new`) before `session/prompt`, so a
crash right after the send still names what the engine kept.

**Secrets.** Claude Code keeps a user's message as written in its transcript, where the journal masks a known value or
a token format. A task one of whose messages held such a value (`secretInMessage` in `turn.started`), or that is tainted
(`task.tainted`), never resumes natively (`native_resume_barred`): it reopens from the recap, and its transcripts are
removed when it closes (`Harness::forget_barred_sessions` in `close_task`), or when it reopens if the app quit before
its close ended. Cell outputs are masked before they reach the engine, as before.

Deleting the task removes, for every journaled `engine.<id>.session` with `caches`, that session's transcript and
subfolder under that root (`delete_native_sessions`, the checks of `runtime-context` caches below); a factory reset
removes the whole account folders. With `runtime.context`, the Claude SDK also records its persisted session, with its
exact ID and provider root, in the runtime index. The native cache is marked incomplete before actions, then complete
after checkpoint. Deleting the task removes its transcripts and subfolders with that exact ID, then the index; a path
outside recognized roots or a symbolic link is refused. Other sessions in the account are kept. A fork starts from the
journal and does not reuse its parent's native ID.

**Documented deviation from the plan for Codex 0.164.0**: `thread/resume` does not accept `experimentalRawEvents`. The
real trial resumed the thread, then refused the first tool for lack of attestation. The driver therefore explicitly says
it does not resume natively: after restart, the harness reconstructs a new ephemeral thread from the journal. The tool
list check remains active. Do not claim native Codex resume until a new contract proves this attestation on a resumed
thread. Checked again on 01/12/2026 with Codex 0.171.0 against a local mock Responses API (no model): `thread/resume`
of a non-ephemeral thread restores its history, developer instructions, dynamic tools and `prompt_cache_key`, but its
turn emits no `rawResponseItem/completed` at all, and `ThreadResumeParams` still has no `experimentalRawEvents`;
`tokenUsage.total` goes on from the earlier turns (12, then 24). Codex threads therefore stay `ephemeral`.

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
(`tbench/orcharness_kernel_agent.py`).

- **Warning.** On the last `TOOL_CALLS_WARNING` (5) calls of a turn, each completed result carries a note in
  English, headed `--- turn limit ---`: how many calls remain and the limit, a request to wrap up and give the final
  answer (with `orcharness.say(text, final=True)` when `kernel.explicit_messages` is on; after the last call it says
  that even `orcharness.say` is a call), and that a call past the limit is not run and stops the turn. The turn loop
  sets it as the field `turnLimit` of the result; `turn_limit_note` (`engine.rs`) gives it to each engine apart from
  the cell's text. Claude Code (direct CLI and SDK bridge) and ACP agents get it as a separate MCP text block after
  the cell's text and images; Codex as a separate `inputText` item of the dynamic tool response. The direct OpenRouter
  engine has one text per tool message: there the note stays text, appended after the cut output
  (`render_result_with_note`). In every case it is still text the model reads, not a structured signal. A line of the
  cell's stdout, value or error that holds the header is rewritten `--- turn limit (printed by the cell) ---`, so
  the output cannot carry a second real header; a cell can still print a sentence starting with `[orcharness]`.
  Earlier results carry no warning (only the elapsed-time note), and the instructions do not change: the prompt cache is not affected. A refused call
  carries no note. Five is a margin chosen, not measured: meant to leave room to check the work, give the answer (a
  call of its own in explicit mode) and redo a failed cell.
- **Budget note** (29/11/2026). A task with a budget whose limit is at 80% or more gets a note of the same kind on
  the next completed result, once per limit and turn (`budget_note`, details in
  [budgets-and-places.md](budgets-and-places.md), "Model note"). It travels in the same `turnLimit` field, under the
  one header: the elapsed-time (or meter) note first, then the budget note, the calls left last, each its own
  `[orcharness]` paragraph. A task without a budget never sees it.
- **Rebuilt context.** With `runtime.context` on, the result is journaled with its `turnLimit` (`tool.result`), but
  the context rebuilt from the journal leaves the field out (`project_range`, `harness/runtime/context.rs`): a note
  on calls left or on the budget speaks of the turn as it was, and a later turn must not read it as current.
- **At the limit.** The call past it is not run and not journaled as `tool.requested`. Through `run_code`, the turn
  ends like any other stop: its usage is settled and the worktree gets the same checkpoint as any end of turn
  (`checkpoint.created`); background commands (`kernel.jobs`) outlive it, as at any end of turn
  ([kernel-jobs.md](kernel-jobs.md)). Then `turn.failed` records `reason: tool_call_limit` and an error that
  says what became of the checkpoint (`LimitCheckpoint`): "Turn stopped: the model reached the limit of N tool
  calls in a turn." followed by "The files written so far are in the turn's checkpoint.", or, when a
  background command was still running, "Turn checkpoint made, but a background command was still running: what
  it writes next is not in it.", then "Send a message for it to go on." Until 28/11/2026 this path
  returned before the checkpoint. A native permission past the limit still returns at once: the checkpoint waits for
  the engine to confirm its own tools stopped (`execution_confirmed_stopped`), as for any failed native turn, and the
  message says "No checkpoint: the stop of the engine's tools is not confirmed, files may still
  change." when it does not, or "The turn checkpoint failed: …" when its creation fails. If the ordinary
  checkpoint itself fails, the turn fails with that Git error instead.
- **What each engine receives.** Claude Code gets an error result for the call (`isError`, "Operation aborted", the
  text it gets for any call open during an interrupt), then an interrupt. Once the interrupted request's result
  confirms it, the process and its session stay: the next message goes on in the same conversation, the turn's tool
  results included. Not confirmed within the request timeout, the process is stopped as a cap
  (`EngineExit { cap: true }`, which the restart budget does not count) and the host starts a new Claude Code with
  the journal's summary on the next message (`engine-restarts.md`). Codex receives `turn/interrupt` and keeps its thread: the next message is a
  new turn on it. Once Codex confirms the interrupted turn (`turn/completed`, waited up to 3 s), the call left pending,
  and any `run_code` call that arrived during that wait, is answered with a failed result, "Operation aborted" (the
  text pi gives such a call), never before: an answer
  earlier would let the model go on. Without that confirmation it stays unanswered. What a real app-server does with
  the late answer is unverified: the fake logs it (`late_answer`), and the 0.172.0 schema has a
  `serverRequest/resolved` notification (which the engine ignores), but no observation shows an interrupt emits it.
- **Next message.** A new turn with its own count.

Sub-agents (`delegate`) have their own bound, `MAX_CELLS` (60, unmeasured, `harness/agents.rs`): past it each call is
refused with a request for the report, and the sub-agent is stopped after five more (`MAX_DENIED_AFTER_LIMIT`). The
reviewer has `maxCells` (above).

**A response cut by the output limit.** orcharness never sees the provider's request; it reads what the engine
reports and continues the same engine session with a new prompt:

| Case | Continuations per turn | Prompt sent | `cause` |
| --- | --- | --- | --- |
| Claude cut while reasoning, before any text or tool call (`output_cut_before_answer`) | 1 (`MAX_CONTINUED_AFTER_CUT`) | `CONTINUE_TASK_AFTER_CUT` | `output_cut` |
| Claude cut after its answer began, including in a tool call's arguments ("exceeded the … output token maximum"), an overloaded API, a stalled stream | 4 (`MAX_CONTINUED`), shared with temporary rate limits and broken connections | `CONTINUE_AFTER_FAILURE` | `failure` (or the refusal's kind) |
| Claude cut while reasoning with `resumable: true` | up to 3 left to Claude Code itself (`MAX_THINKING_RESUMPTIONS`), then as the first row | none | none |
| Codex | none: a failed Codex turn fails, except a temporary refusal (a 429, an overloaded or failing server, a broken stream), continued like Claude's after its wait | `CONTINUE_AFTER_FAILURE` after a temporary refusal | the refusal's kind |

The values: 1 since 24/11/2026 (commit d66e0cb): on Terminal-Bench `photonic-waveguide-routing` every repeated cut
was cut again, with no cell; the attempts each took about 20 minutes and 128,000 output tokens
(`engine-restarts.md` records their cost as $2.56). 4 since 22/11/2026
(commit 94728aa, was 2): one turn met five stalled API streams. 3 with d66e0cb, unmeasured (the server flag behind
`resumable` was off). What a continuation costs: one more request that reads the session's whole context again
(mostly from the cache), plus what the model writes. What is lost: a reasoning cut loses the reasoning; Claude Code
drops it and orcharness sends none of it back (a prompt quoting it was refused as `[reasoning_extraction]`). A cut
tool call never reaches the kernel: Claude Code reports the error instead of the call, nothing runs, and the
continuation says so. Whether Claude Code keeps the cut text in its own history is not verified. Each continuation
journals `runtime.turn_continued` (`error`, `attempt`, `max`, `cause`) after the budget and the runtime's room are
checked. When the allowance is spent, the turn fails with the engine's own error and no `reason`; the thread shows the
French notice for a second reasoning cut ([engine restarts](engine-restarts.md#continuing-after-a-turn-error-the-session-survives))
and the engine's error otherwise. Claude Code had already ended that request, so nothing is interrupted: the next
message goes on in the same session.

Codex runs its own loop in the app-server; its protocol (0.172.0) has no error code for an output cut, and a dynamic
tool call reaches orcharness only with its complete arguments. A turn Codex reports as failed is not continued unless its
refusal is temporary (above); the next message goes on in the same thread. What Codex does itself with a cut response is not verified. The direct
OpenRouter engine fails the turn on `finish_reason: length`.

Tests: `kernel/cli/tests/end_to_end/tool_call_limit.rs` (scripted engine: the note on the last five calls only, the call past the
limit not run, checkpoint before `turn.failed`, the next message); in `orcharness-kernel-engine-claude/tests/claude.rs`
(fake Claude Code `FAKE_TURN=tools`, `cut_tool`, `cut_once`, `cut_always`)
`the_tool_call_limit_interrupts_claude_code_and_the_next_message_keeps_its_session`,
`a_tool_call_cut_in_its_arguments_never_runs_and_the_turn_continues`,
`after_the_continuations_are_spent_the_next_message_goes_on_in_the_same_session`,
`a_response_cut_by_the_output_limit_continues_in_the_same_turn`, `continuations_stop_after_four_and_the_turn_fails`,
`two_reasoning_cuts_fail_after_one_continuation`; in `orcharness-kernel-engine-codex/tests/codex.rs` (fake app-server
`FAKE_TURN=tools`, `fail_once`) `the_tool_call_limit_interrupts_the_codex_turn_and_the_next_message_keeps_the_thread`
and `a_failed_codex_turn_is_not_continued_and_the_next_message_keeps_the_thread`. The end-to-end tests also cover a
background command running at the limit and a native turn with a confirmed and an unconfirmed stop; the engine tests
check that a cell printing a forged note cannot pass for it. The fakes model Claude Code and Codex; no real engine was
run against these paths. The host's restart chain after an unconfirmed interrupt (`EngineSession::ready`) is tested
with the scripted ACP agent (`engine_restart/tests.rs`), not with Claude Code.

## Stopping a turn

The section below was added on 29/11/2026 at the owner's request; it is not part of the frozen loop. It says what each
command of the user does to a running turn, as the code does it.

**Three signals.** `TurnControl` (`harness/task.rs`) carries an *interruption* (`interrupt`, forgotten when the next turn
starts), a *stop* (`stop(reason)`, for good: the session that receives it is meant to be closed by its caller), and a
*stop of the admitted turn* (`stop_admitted(reason)`, the user's Stop, below), which holds for one turn only. The
stop for good is read as before, everywhere (`TurnControl::stopped`). The admitted turn's stop is read by two places
only (`TurnControl::turn_stopped`, the stop for good first): the turn loop and the engine's receive loop. A
background command (`rlm/jobs.rs`) and the kernel's cancellation of a running cell (`TurnHandler::cancelled`, which
kills the kernel process and its variables) therefore never see it.
`Task::agents_stop` is the interruption as sub-agents, `wait` and a place in line read it. The kernel's `Interrupter`
sends the running cell a real SIGINT (`message-queue.md`).

**Where a stop is seen.** Before 29/11/2026, only between two steps of the turn loop: while an engine sent nothing, the
loop waited in `Engine::next` until the next frame or the engine's own timeout (900 s, or the 6 minutes, now 300 s, of
Claude's stall watchdog). The turn now arms `Engine::watch_stop` before it starts. During a silent wait, the engine
checks for a stop at least every `STOP_POLL` (1 s, `engine.rs`). Codex begins after the answer to `turn/start`,
Kernel ACP after sending `session/prompt`, and Claude Code during initialization. On seeing a stop, the
engine returns an error holding the stop's reason, before any further frame is read and before a pending tool's result
is sent. The probe it asks (`StopProbe::check`) keeps the reason it handed out, and the turn loop reads that kept reason
(`StopProbe::take_seen`) after each step, whatever the step returned: the decision never compares the error's text with
the stop requested now, which a second stop can replace (a worker's engine returns on its coordinator's stop, then the
session's close writes its own reason). Only `check` keeps a reason, and every engine returns its error at once. The
turn then ends **by the path that already existed for a stop seen between two steps**, without looking at a revocation
first, as behind a stop seen at the top of the loop: `stopped = Some(HarnessError::Stopped(reason))`, then `finish_runtime_turn`. That path settles the
usage (`settle_stopped_usage`, the engine's own `stop_with_usage`) and makes the checkpoint, then `turn.failed` with
`reason: interrupted`. The engine is ended as for that stop: Claude Code gets an error for its open call ("Operation
aborted") and is interrupted, its process and session kept once the interrupted request's result confirms it (stopped
as a cap otherwise); its usage is settled after that interrupt, from the interrupted request's own result when it
came (test `a_stopped_turn_is_charged_what_its_final_result_counts`: a budget it crosses refuses the next message),
else from what its requests announced. The rule is sequential: after the interrupt the engine reads Claude Code's
frames until the interrupted request's own `result` (Claude Code ends every interrupted request with one), even when
the interrupt itself is answered with an error (the bridge's `session.interrupt()` can throw while the request ends on
its own: `a_failed_interrupt_still_drains_the_stopped_turn_until_its_result`), answering
any request among them as during an interrupt, and only then can the next prompt be sent; every frame after that
result is the next prompt's, even without `system/init` or the prompt's echo (a resumed session's first answer). That
result's usage is charged once, also when the request was cut before any frame of the model: tokens in it mark the
prompt as taken, so the harness settles them (`a_turn_cut_before_its_first_frame_is_charged_what_its_result_counts`). When it does not come within the request timeout (30 s), Claude Code is stopped as a
cap, as before sessions were kept, and the host starts a new one from a summary at the next message. Tests:
`a_stopped_turn_is_drained_until_its_own_result_and_the_next_prompt_follows` (the last answer and the result 1.5 s
after the interrupt's receipt, the next prompt sent after it, its first answer without echo nor `system/init` kept),
`..._through_the_sdk_bridge` (the same through the bridge, skipped where the bridge is not built) and
`a_stopped_turn_without_its_result_stops_claude_code_within_the_request_timeout`. Codex `turn/interrupt` and its 3 s drain, an ACP agent cancelled then stopped as a cap. For a
stopped engine `exited()` reports the capped stop, and the session's status says the same.

**Before that acceptance**, Claude Code watches the stop too (since 01/12/2026), from its start: a cold `initialize`,
its `set_permission_mode` and its request before any frame of the model (a slow start, the API's own retries) can keep
it mute for minutes. Seen during the start (`ClaudeProcess::control_watched`, every `STOP_POLL`), the prompt is never
sent and the turn ends as one stopped before it began (`reason: interrupted`; a process whose `initialize` was cut is
dropped and started again at the next message; test `a_stop_during_a_cold_start_ends_the_turn_before_its_prompt`).
The stop is looked at once more right before the prompt is written, so an answer that arrives in the same slice as
the stop never lets the prompt go (`a_stop_answered_by_a_late_initialize_still_sends_no_prompt`). A stop that cuts
the wait for `set_permission_mode` leaves the mode Claude Code runs in unknown, since it applies a mode before it
confirms it: the next prompt sends its mode again, whatever the engine had applied before
(`a_stop_during_set_permission_mode_makes_the_next_turn_send_its_mode_again`).
Once the prompt is sent, Claude Code interrupts the request itself and keeps its session as above.

**Kernel ACP before the first reply** (DEV-INS-278). The driver polls for a stop while it waits for the first
provider frame, including an OpenCode inference that has sent no output. Sending the prompt alone proves no
acceptance. A stop at this point leaves `prompt_accepted` false and cannot confirm the selected model or
acknowledge mail. The main turn still goes through `finish_runtime_turn`, which settles the interrupted inference,
attempts `session/cancel` for the pending session and stops the agent before checkpointing. Without final metering,
`budget.inference_settled` reports `complete: false`. The provider may already have processed or charged the request.
The stop keeps the recorded session identity for normal recovery and never resends the prompt. A terminal reply
already read by the driver keeps its own result and any usage. The separate native ACP driver is unchanged.

Sub-agents (`delegate`) see the parent's stop and interruption in their engine's waits, under the same rule, decided
the same way on the reason their probe kept. They also
see them between their steps, as they saw the interruption, and before their engine connects and before their prompt
is sent. Their cells are killed and their teardown cut. A stopped sub-agent's report keeps its last complete message (its last `Say` step) and
says the rest is lost: text an ACP agent already streamed but not yet completed as a `Say` step is lost with it. `wait` and a turn in line for its engine's
place (`turn.queued`) see the stop too. The turn in line has not sent its prompt yet: it ends as a turn stopped before it
began (`reason: interrupted`), only sooner. A native engine (its own tools) is finalized once, by the
native failure path. Its worktree is checkpointed only if the engine confirms its tools stopped; otherwise
`engine.execution_unconfirmed` is journaled and no checkpoint is made, as at the tool-call limit.

**What is measured.**
- With the harness's scripted engines, which accept at once, a silent turn ends less than 1.7 s after its stop,
  checkpoint included (`kernel/cli/tests/end_to_end/stop.rs`); `wait` ends less than 2 s after it.
- With the real Claude Code adapter and its fake process, a stop after acceptance, or before any frame of the model,
  ends the turn less than 2.5 s after the stop.
- With the fake ACP agent and Codex, a stop 300 ms into a silent turn that has started answering ends it within 2.8 s
  of its start.
Nothing else is measured.

**What the cleanup can take after detection** (the existing stop path's bounds, read in the code, not measured; they
add up):
- Claude Code: one deadline, the request timeout (30 s), for everything: the error answer to its open call, its
  interrupt's receipt and its result; when the result did not come, reading how a bridge ended, a second interrupt
  and a bridge's close get only what is left of it, then the kill. A control request is written without blocking past
  its own timeout on Unix (a line left half written closes the stream); on Windows the write may still block
  (`stop_until`, `ClaudeProcess::send_until`, `exit_within`; tests
  `a_control_request_to_a_child_that_never_reads_ends_at_its_timeout`,
  `a_bridge_that_closed_its_output_is_settled_within_the_time_left`, and
  `the_wait_after_a_stop_is_bounded_by_the_request_timeout_when_claude_never_answers`, a Claude Code that answers
  nothing, 2 s of request timeout, the turn ended less than 4 s after the Stop).
- Codex: `turn/interrupt` (2 s) and a drain to 3 s in all.
- ACP: `session/cancel`, then the kill.
- A `delegate`: each sub-agent's engine cleanup, then the parent's own.
- The checkpoint: a synchronous Git commit, not bounded.

| Command | What it raises | Claude Code | Codex | ACP agent | The tool call in progress | Next message |
| --- | --- | --- | --- | --- | --- | --- |
| Interrupt (`harness_interrupt`) | interruption, cards refused, questions dismissed, `agents_stop`, SIGINT to the cell, workers stopped | nothing: the turn goes on | nothing | nothing | the cell's result, `status: interrupted` (the error the kernel gives, no further note); a sub-agent's cell is killed | waits for the turn's end, then runs on the same engine |
| Stop (`harness_stop`, since 29/11/2026) | the stop of the admitted turn (`stopped by the user`), then everything Interrupt raises, through `harness_interrupt`'s own code; on a native session (`agy`), the interruption only | interrupted, session kept once confirmed (else stopped as a cap) | `turn/interrupt`, thread kept (with `runtime.context` on, the context is rebuilt in a new thread, as after any failed turn) | `session/cancel`, then stopped as a cap | never its result: Claude Code gets "Operation aborted", the others no answer; the turn ends after its checkpoint | the session stays open: runs as a normal turn, on Codex in the kept thread (or the rebuilt context), on Claude Code in the kept session, on an ACP agent (and a Claude Code whose interrupt was not confirmed) on an engine the host starts again from a summary |
| Stop the turn (`Session::stop_turn`: a revoked system or trust, a stopped plan, a worker whose coordinator stopped, a reset) | the stop, with an interruption and a close by every caller except a stopped plan | interrupted, session kept once confirmed (else stopped as a cap) | `turn/interrupt`, thread kept | `session/cancel`, then stopped as a cap | no answer: the turn ends after its checkpoint | the session is closed; the task reopened starts its engine again from a summary |
| Close (`harness_close`) | interruption, cards refused, questions dismissed; `Close` queued behind the turn | as an interruption | | | | reopened (`harness_resume`), a new engine in its own session (Claude Code, an ACP agent that loads sessions), else from a summary |
| Delete (`harness_delete`) | the close, workers stopped, then the interruption and a look at the session's state every 100 ms, up to 20 s (`STOP_TIMEOUT`) counted after the close and the workers' stop | as a close | | | | none: the task is removed once its session's state is terminal; past 20 s without it the delete refuses with "the session is finishing its turn: try again in a moment". Unchanged by this work: see the known defects |
| Revoke a system (`harness_system_revoke`) | the stop, the interruption, cards refused, the close of every bound session | as a stop | as a stop | as a stop | as a stop | the task cannot run under the revoked system |
| A message sent during a turn | refused by the host (`harness_send`: `the task is already working`) until the turn has ended, its post-Stop cleanup above included, except a replay of a key already admitted, which gets its earlier success without a new turn; the console keeps it in its own queue (`message-queue.md`) and sends it once the turn ends, unless an interrupt or a Stop paused that queue (`stopped`); never injected into it | | | | | runs after the turn, as its own turn |

**The user's Stop (`harness_stop`).** `{ "taskId": string }`, answered `true` when a turn was admitted (and is now
asked to stop) or the interruption reached something (a cell, an OpenCode turn), `false` otherwise, as
`harness_interrupt` answers; an unknown task is the same error as for `harness_interrupt`. Declared in `METHODS` as a
call that starts no work, so it passes a reserved shutdown. The turn then ends by the stopped path above, unchanged: `turn.failed` with `reason: interrupted` and the error
`turn stopped before its end: stopped by the user`, which tells a user's Stop from another stop when the turn loop
or the engine's wait saw it; no event changes shape. Where the interruption ends the turn first, the error is that
path's own, as with `harness_interrupt`: a turn in line for its engine's place records the queue's interruption,
without the stopped path's checkpoint. The transcript shows that error as the turn's notice (tested with Codex); for an ACP agent, and a Claude Code whose
interrupt was not confirmed, it hides the capped exit whose reason repeats it, as for any stop (read in the code).

*How.* The session's thread opens an admission (`TurnControl::admit`, an `AdmittedTurn` guard) when it takes a turn,
before its preparation (an engine started again, a model set), and drops it once the turn's result is known, before
the goal loop is asked. `Host::stop` raises the admitted turn's stop (`stop_admitted`, kept only while that admission is
open and dropped with it), then interrupts the cell under the session lock that guards taking the next turn.
The turn loop, the engine's receive loop (`stop_probe`) and the cell dispatcher read `TurnControl::turn_stopped`.
The dispatcher publishes its interrupt target and checks for a stop under the frame writer lock. A stop during
preparation skips that cell. A later interrupt follows the exec frame and names its exact ID. Python remembers
it if the cell is still queued, or delivers SIGINT if the cell is running. An interrupt for a finished cell
does nothing. The kernel and its variables stay for the next turn.
Everything else still reads the stop for good alone (`TurnControl::stopped`, as before): a cell's host calls, the
kernel's cancellation, sub-agents, `wait`, the line for an engine's place, web, plans, workers and background
commands behave under a user's Stop exactly as under the interruption that comes with it on `hotfix/QoL`; the turn
then ends at the loop's next step. On a native session (`Isolation::Native`, the task's view) no stop is
raised: Stop is the interruption, unchanged. The rule was made for OpenCode's native driver (removed 01/12/2026), whose
remote abort already ended the turn and whose stopped path would have sent a second abort; it stays as it is for `agy`,
not examined again for it (agy is on standby, built only with the cargo feature `agy`).

*Promised.*
- `harness_stop` ends the turn that is admitted in its task when the host handles the call, by the existing stopped
  path, and leaves the session open; the next message runs. Stop means "what runs in this task now": the call names a
  task, not a turn, so one delayed in the host (it waits for the sessions' lock, as `harness_interrupt` does, which
  another task's start can hold) ends the turn admitted by then, the next queued one if the first has ended. The
  desktop app holds its own queue before it calls.
- The stop is scoped to that admission: it cannot end a later turn; with no admission open it keeps nothing.
- A cell it skips or interrupts gets no reply in that turn: the engine is not given its result,
  so the model cannot go on from it. The kernel with its variables stays. The journal keeps the result
  (`status: interrupted`): a context rebuilt from the journal (`runtime.context`) shows it in the next turn as
  recorded and not to be replayed, as it shows any interrupted cell.
- Background commands of earlier turns are not ended by it.

The first reason holds: a second Stop of the same turn does not change it. Each call repeats the interruption,
though: a second SIGINT can reach a cell still unwinding from the first and cut its cleanup short. The stop for good of the present callers is
untouched, and is not lifted by an admission.

*Known limits of the interruption that comes with a stop.*
- The sweep of cards and workers follows the interruption outside the session's admission lock. If the stopped
  turn ends and a queued turn starts in between, that next turn's pending card can be refused and its workers
  stopped. The desktop app holds its own queue on Stop, so this needs a turn queued in the host.
- A permission card registered just after the sweep stays up until answered or its 15 minutes; the turn ends then.
- A Stop during the preparation of a turn ends that turn, but its interruption flags are reset as the turn starts, as
  today: what reads them afterwards goes on.
- With no turn admitted, `harness_stop` is `harness_interrupt` (cards refused, questions dismissed, workers stopped), nothing more.
- A cell that does not yield to the SIGINT (blocked in native code) runs to its own limit (60 s, then the kernel's
  2 s of grace before it is killed as for any cell past its limit), then the turn ends; the stop itself does not
  escalate to a kill.
- A background command's completion notice that was riding on the stopped cell's result is lost with that reply
  (`kernel.jobs_noticed` is journaled before the reply is withheld): the command's status still shows its end when
  the model asks.
- What is not the turn loop or the engine's receive loop does not hear of the stop, only of the interruption: a
  coordinator in `wait`, a sub-agent, a web fetch, an MCP call (`mcp.call`, `mcp.tools`, since 08/12/2026), a turn
  in line for its engine's place end or go on as `harness_interrupt` makes them today; the turn ends by the stopped path, with its checkpoint,
  at the loop's next step after them.
- The checkpoint is the stopped path's, which a turn reaches once its engine was asked. A turn stopped before that
  (in line for its engine's place, or while its engine is started again) ends as a turn that never began, as it does
  for a stop for good: `turn.failed` with `reason: interrupted`, no checkpoint of its own. What a
  background command wrote meanwhile is in the next checkpoint.
- A stop during startup still waits for the kernel's startup and the cell's preparation to return.
- What a withheld reply carried and the journal had already acknowledged is not given again: a background command's
  completion notice (above).

*Other limits of the stop itself.*
- A stop that arrives while an engine prepares its prompt (an ACP agent's model-setting request before
  `session/prompt`) does not hold the prompt back: it is sent, then the turn loop sees the stop at its next step and
  cancels, which may be before the agent's acceptance was read.
- A completion that arrives in the same instant as the stop has no promised outcome: the turn may finish
  (`turn.finished`) or end as stopped (`turn.failed`, for instance in explicit mode, where the stop is looked at
  again after the completion). The stop is looked at before two of the prompts that continue a turn (a refusal's
  guidance, the request for a final message), not at the send itself: a stop raised between that
  look and the send (a Git snapshot and a journal write stand between them) lets that one prompt go, and the loop's
  next step ends the turn. The correction a failed verification sends (`runtime.verify`) and a review's are not
  preceded by that look.
- A stop that arrives during the turn's final checkpoint lets the turn finish (`turn.finished`): what follows is what
  follows `harness_interrupt` at that instant on `hotfix/QoL`, an active goal loop included.

*After the stopped turn.* The session is not closed. Codex keeps its thread (`exited()` is `None`) and runs the next
message in it, except with `runtime.context` on: there every `turn.failed` is a boundary of the saved context
(`runtime/context.rs`), so the next message drops the thread (`reset_context`) and rebuilds the context from the
journal in a new one, as after any failed turn, with that path's own limits (a journal projection over 96,000 bytes
is refused before compaction can run, for a stop as for any other failed turn). Claude Code keeps its session once its
interrupt is confirmed (`exited()` is `None`) and runs the next message in it. An ACP agent, and a Claude Code whose
interrupt was not confirmed, were stopped as a cap: at the next message `LiveEngine::ready` sees the
exit, journals it and starts a new engine from the journal's summary, the restart that already followed a cap, which
does not count in the restart budget. A turn stopped while its engine was started again or its model set does not cut
that wait: the turn then ends before its prompt is sent (`turn.failed`, `reason: interrupted`). If
that restart or the setting of the model itself fails (a timeout of Claude Code's `set_model`), the turn ends as that
failure, not as interrupted, and the stop goes with its admission: what follows a failed turn follows (an active goal loop, behind its flag, may ask again), as after
`harness_interrupt` there.
What was queued behind it:
- a message the host already holds (`Command::Turn`: a recovered turn of the durable queue, a mail wake) runs after
  it, as its own turn; a user's message sent meanwhile was refused (`the task is already working`) and stays in the
  console's queue, which the Stop's interrupt paused (`stopped`, `message-queue.md`) until the user resumes it;
- the goal loop pauses on a turn failed as `interrupted` (`turn interrupted`), as after any stopped turn;
- background commands, of this turn or an earlier one, keep running: they read the stop for good only; with job wakes
  on, their end can start a turn by itself (known limit below).

**The tool call in progress.** An interruption answers it: the cell ends, and its result, `status: interrupted`, reaches
the model. A stop never gives it the cell's result: running the interrupted cell again is what a stop must prevent.
Claude Code gets an error result for the call ("Operation aborted", as Pi answers an aborted call), then the interrupt,
and keeps its session. An ACP agent, and a Claude Code whose interrupt was not confirmed, are stopped: the call dies
with the process, and the next session starts from the journal's summary, in which a call without a result stays
ambiguous and is never replayed ([History and resume](#history-and-resume)). Codex
keeps its thread: the dynamic tool call is answered "Operation aborted" once `turn/completed` confirms the interrupt,
as at the tool-call limit. What a real app-server records for it is not verified. pi and Unharnessed own their history, so they close such a call at the next
request: pi gives every call not yet run an "Operation aborted" result and repairs calls left without one with "No
result provided" (`agent-loop.ts`, `transform-messages.ts`). Unharnessed stops the batch and runs the same repair
(`agent_loop/tools.rs`, `transform_messages.rs`).

**Known defects, not fixed.**
- Close does not raise the stop: it queues `Close` behind the running turn: a turn that keeps
  streaming, or stays silent, keeps the session open until it ends. A silent turn ends at the turn timeout; since
  29/11/2026 a turn whose model still writes goes on past it, up to four turn timeouts
  ([engine-restarts.md](engine-restarts.md#a-turn-timeout-that-activity-extends)).
- Codex reuses its thread after `turn/interrupt` even when `turn/completed` never came within its 3 s drain. It also
  reuses it after a `turn/start` whose answer timed out. Closing or retiring its server kills only its direct child:
  behind the npm launcher, the native server can outlive it.
- "Plan Stop" (`stop_turn("the plan was stopped")`) leaves a permanent stop on a session it does not close: the next
  message fails at once, and resume refuses the session still open. Unchanged by `harness_stop`, which does not use that
  stop (`a_stop_for_good_outlives_the_admitted_turn`).
- `harness_stop`, besides the limits of its interruption above (read in the code, not tested unless named):
  - a Kernel ACP prompt already sent can be stopped before its first reply. A stop during ACP setup can still
    wait for the control request in progress;
  - a Stop raised after a message was accepted but before the session's thread admits it finds no turn: that turn then
    runs. The window is usually milliseconds; it is longer while the thread finishes something between two turns (a
    goal check, the collection of background commands). The stop of a running turn never
    reaches a message queued behind it;
  - a turn stopped while its engine was started again or its model set does not cut that wait;
  - the direct OpenRouter engine does not watch the stop in its wait: it ends at its next step; on a native session
    (`agy`), Stop is the interruption, unchanged (above);
  - background commands are not cancelled; with job wakes on, their end can start a turn by itself
    after the user pressed Stop, as after an interruption;
  - the reviewer and the compaction summary are cut by it no more than by any stop (below).
- A revoked system leaves the turn through an error path that makes no checkpoint (a user's Stop is not read there: it goes on as an interruption). The revocation's `turn.failed` also has no `reason`.
- A stop seen in the engine's wait reads nothing more: a usage frame already queued behind the last one read is lost
  with the engine, as for a stop seen between two steps. The usage is then settled as that path does: when the engine
  has no complete measurement, the turn is recorded as unmeasured.
- The reviewer and the compaction summary are not cut by a stop while their engine waits: as before, they only see
  the interruption that comes with it (`agents_stop`), between their steps.
- A review stopped while it runs can count the parent's completed inference again: the reviewer reset the shared usage
  watermark.
- A `delegate` call resets the interruption flag after it checks its input: an interruption landing in between is
  forgotten.
- A metered sub-agent whose stop was seen, in its engine's wait or between two steps, settles its
  usage after it (`Run::run`, `stop_with_usage("delegate stopped")`, as before this work). If what that settlement
  reports crosses the budget, `budget des sous-agents épuisé` replaces the stopped report and its reason, and
  the budget stop is kept for the parent (`meter.stopped`); the fifth review of this work traced the parent then
  recording `reason: budget`, so a closed worker can read as finished. Read in the code, the same on `hotfix/QoL` for a
  stop seen between two steps; not tested.
- Delete (`Sessions::delete`, left as it was): it removes once the session's state is terminal, not once its thread
  ended. Observed (29/11/2026, with a test withdrawn with the change of the delete) on a session already `Failed`
  whose thread ran 500 ms more: the delete went on in under 400 ms, while that thread still ran. Read in the code, not measured:
  its 20 s count only after the close and the workers' stop; the interruption, the sessions' lock, and the project's,
  history's and mail's locks of `Harness::delete_task` are waited for without that bound, so a delete can start removing
  after 20 s; a turn that does not end within 20 s makes it refuse.

**Waits a stop does not cut yet** (each has its own bound, or none):
- Claude Code's recovery of a request cut by the output limit or the stall watchdog, after acceptance too
  (`recover_request`: the interrupt's receipt, then the result, up to the request timeout, 30 s, within the turn's
  deadline);
- ACP initialization, session creation or loading, model or mode selection, and the native ACP driver's wait
  for its first provider frame;
- a synchronous write to a child that stopped reading its stdin (a tool result to Claude Code or an ACP agent; none);
- Codex's requests (`thread/start`, `turn/start`: 30 s each) and its login refresh;
- the engine's start by the host before the first turn, and its restart at a later message (`LiveEngine::start` and
  `ready`: an update wait up to `UPDATE_TIMEOUT`, then each request within 30 s);
- the model chosen for a fresh engine before the turn arms its stop (`set_model`, 30 s per control);
- a sub-agent's engine connection, before its stop is armed (the host's connect, 30 s per request);
- the kernel's start handshake (15 s); a reviewer's and the compaction summary's waits on their engine (their requests,
  30 s each, their receive loops until the turn timeout, which their model's activity extends) and a reviewer's cell
  (the cell timeout, 60 s);
- calls nested in a cell: the secret broker's service (30 s); an MCP call, by contrast, ends within 50 ms of the
  interruption, its writes and the answers it posts to a server included ([MCP servers](mcp-servers.md));
- Claude Code's web search start (its request timeout);
- the direct API engine's stream, which can stay in `next` while frames come that make no step.

Tests (fakes with a lifetime of their own, 20 to 30 s, so a missed stop fails instead of hanging):
- `kernel/cli/tests/end_to_end/stop.rs`: a silent engine, a silent sub-agent, a sub-agent whose parent stopped while it
  connected, a turn in line for its place, a stopped native turn without a checkpoint, and a second stop of another
  reason landing after the engine saw the first, for a turn and for a sub-agent;
- `plans::a_stop_of_the_turn_ends_wait_at_once`;
- in the engines: `a_stop_reaches_a_silent_agent_and_the_next_message_runs_on_a_new_one`,
  `a_stop_reaches_a_silent_codex_turn_and_a_confirmed_thread_takes_the_next_message`;
- nothing in the host for the delete, left as it was;
- the user's Stop: in `kernel/cli/tests/end_to_end/stop.rs`, `a_user_stop_ends_the_turn_and_the_same_task_runs_the_next_one`
  (a silent engine, within the bound above, checkpoint, `turn.failed` as `interrupted` with the user's reason, a second
  Stop harmless, the same task's next turn to its end), `a_user_stop_between_two_turns_does_not_reach_the_next_one`,
  `a_stop_for_good_outlives_the_admitted_turn` and `a_user_stop_during_a_cell_ends_the_turn_without_its_result` (and
  an interruption alone giving it); in the engines, with the same task never closed,
  `a_user_stop_during_a_tool_call_keeps_claude_code_and_its_session_for_the_next_message` (fake Claude Code
  `tools`: the open call answered "Operation aborted", the same process and session take the next message) and
  `a_stop_before_the_first_frame_is_seen_at_once_and_keeps_the_session` (`stall_once`),
  `..._on_a_new_agent` (fake ACP agent) and `..._in_the_kept_thread` (fake Codex `hang_once`); in the host,
  through `orcharness-kerneld` and the scripted Codex (`tests/orcharness-kerneld.rs`),
  `harness_stop_ends_a_silent_turn_and_the_session_takes_the_next_message` (`server_methods` lists it; ended within
  3 s of the Stop; a second Stop and a Stop with no turn harmless; the next two messages run to their end in the same
  thread, the message sent at once after an idle Stop gets its cell's whole result),
  `harness_stop_ends_a_running_cell_without_its_result_and_interrupt_lets_the_turn_go_on` (the fake app-server in its
  strict mode: one id per turn and request, the withheld call dropped by `turn/interrupt`, no turn accepted while a
  request waits) and `after_harness_stop_with_runtime_context_the_next_message_rebuilds_its_context`. The host's
  restart of an ACP agent (or a Claude Code whose interrupt was not confirmed) after the Stop is the existing one (`engine_restart/tests.rs`), not run again
  with `harness_stop`;
- the reviews of `harness_stop`: `a_user_stop_leaves_a_background_command_of_an_earlier_turn_running` and
  `a_user_stop_during_a_cell_keeps_the_kernel_and_its_state` (a cell that unwinds for a second after its SIGINT: the
  next turn's cell runs in the same process and reads a variable of turn 1; one `kernel.started`; the stopped cell's
  result not given) in `kernel/cli/tests/end_to_end/stop.rs`;
  `session::tests::a_user_stop_raises_no_turn_stop_on_native_opencode` (the decision only, on
  `Isolation::Native`; no native turn was stopped through `harness_stop`: read in the code). The
  `orcharness-kerneld` cell test also checks that no reply ever reached the withheld call, and the `runtime.context` one that
  the next prompt went to a new thread (the fake gives each thread its own id).

The SDK bridge path of Claude Code was not run (bridge not built here), and no real engine was stopped.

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

### Journal records for Python cells

An engine's `run_code` source is recorded in `tool.requested.input.code`. Its
`kernel.exec` and `permission.card` records carry the same `toolId` and the
`requestSeq` of that request. Older journals carry the code inline. Synthetic
cells without a matching source in `tool.requested` keep their execution source
in `kernel.exec.code`. Live approval cards still display the sanitized preview.
Approval of a Python cell grants no authority to a background command it
constructs. An `rlm.job_start` call is evaluated separately and any required
approval applies to that command alone. The older Ask mode prompted for each
uncovered job. Auto allows confined jobs unless a rule explicitly refuses
them. A refusal of the job still applies when the cell itself is allowed.
