<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## `orcharness-kerneld` daemon

Ce PC's harness can run outside the window (DEV-ESC-46, 08/11/2026), behind the `daemon` dev-mode feature, off by default: the old path, harness in the app process, remains the default. Closing the window then leaves agents working, and reopening it rereads state and transcripts. `orcharness-kerneld` is **the app executable itself** launched with `--orcharness-kerneld --data <données>` (`orcharness_kernel_host::daemon::local::run_if_asked`, at the start of `main` after the sandbox launcher): same build, same features, nothing extra to package; the `orcharness-kernel-host` `orcharness-kerneld` bin is the same daemon, for tests and a machine without a window. It keeps **the machine's sandbox** (Seatbelt, Landlock): never built with `host` (`cargo tree -e features -i orcharness-kernel-sandbox` on `orcharness-desktop` and `orcharness-kernel-host` without features: `default` only), and refuses to run if `HOST_BUILD` or `ORCHARNESS_KERNEL_SANDBOX=host`. Plan, `delegate` and ChatGPT login therefore remain allowed ( `refuse_plan` and login check the `host` backend, not whether it is a daemon).

The daemon shares code with `orcharness-kernel-server`, sole owner: `orcharness_kernel_host::daemon` (`gate` reserves shutdown, `outbox` per client, `instance` the lock, `serve` the loop with `server_version`, `subscribe` and `server_shutdown`, `client` JSON lines on the window side, also used by SSH links in `connections/links.rs`, and `STARTS_WORK`). Unix socket `orcharness-kerneld.sock` with mode 0600 in the data folder (already private), lock `termorch-kerneld.lock`, journal `orcharness-kerneld.log`; **no TCP port** (verified with `lsof` in the test and during the real trial). One harness per data folder: the window that opens its own in its process takes `termorch-kerneld.lock` shared (`hold_in_process`), the daemon takes it exclusively; a window without dev mode that finds `orcharness-kerneld` stops it if idle (`take_back`), otherwise its harness remains unavailable and says why. The choice applies at launch: `Local` (in the client app) does not open the window's harness until its first command, and `daemon_connect` is refused once it is open.

Window: `daemon_connect` (starts `orcharness-kerneld` outside the app's process group if it is not responding, `local::reach_current`), `daemon_call` and `daemon_stop` (in the client app). On the console side, `localDaemon()` in `platform/harness.ts` is read once per load: `onHost(null, …)` then uses `daemon_call`, with the same names as local calls, after the pending connection; `signIn` and `installCodex` take the machine path there (link read by `harness_login_url`, no progress; on Linux ChatGPT signs in by device code, whose code only `harness_login_device_code` gives: a client that does not call it cannot finish that sign-in, and none does yet). `local-daemon.ts` maintains the connection: one unexpected loss is retried (which restarts `orcharness-kerneld`), then `reattachTasks` rereads the threads, as `attachHost` does. A pending card remains pending between windows, refused at the usual timeout. Réglages → Développement shows the build and socket, and "Arrêter le daemon" (Stop the daemon), refused while a session is working or an engine is updating in the background (`server_shutdown`). Versions: a window from another build (`local::build_id`: version, size and executable date) replaces an idle `orcharness-kerneld`; otherwise it uses it and reports that (`older`). A daemon whose environment names a process (`ORCHARNESS_KERNELD_WATCH_PID`) exits with it: the daemon tests name theirs, so a daemon they start, directly or as a window does (`local::start`, outside their process group), never outlives a killed test, on macOS too. Killing `orcharness-kerneld` kills its kernels (end of their fd 3, then `killpg` of their group) and engines (end of their stdin; on Linux, PID namespace and launcher `PDEATHSIG`): `tests/orcharness-kerneld.rs` in `orcharness-kernel-host` verifies this with the scripted ACP agent, as well as a turn continuing without a window and a card waiting for the next window. For an app update (DEV-ESC-90) the window sends `server_shutdown_for_update`: refused while agents are working, while an engine updates, and while managed Python startup preparation or a session-triggered rebuild runs; a plain `server_shutdown` cancels that preparation and waits for it to stop instead. Once the daemon stops, the restarted window launches the new build. **The socket is refused on Windows** (`local::UNSUPPORTED`): it would need a named pipe restricted to the user, like the one in `orcharness-kernel-api`. Windows uses the standard streams instead (next section). Measured on 08/11/2026 outside a turn: `codex app-server` 0.164.0 and Claude Code 2.1.319 (`-p --input-format stream-json`) exit when their stdin closes, without a remaining process. Not yet: start with the user session (launchd, systemd), same measurement during a turn (a model request in progress).

## `orcharness-kerneld --rpc-protocol`

`orcharness-kerneld --rpc-protocol` (02/12/2026) prints the RPC protocol the binary speaks
(`orcharness_rpc::PROTOCOL_VERSION`, the `rpcProtocol` of `harness_status`) on stdout and exits 0, before
any work: no data folder, lock, log or network. The flag counts in any position (`local::rpc_protocol_asked`), in
`orcharness-kerneld` and in `local::run`, which the app's `--orcharness-kerneld` entry (`run_if_asked`) also takes; only
the sandbox launcher's own arguments, handled first, never are the daemon's. orcli's `check-package` asks it of a candidate package's
daemon before the package becomes the active one; a daemon older than the flag fails as on any unknown argument.
Tested by `tests/rpc_protocol_flag.rs` (alone, after `--orcharness-kerneld`, after `--stdio --data`, and through
`local::run`: the constant, nothing created).

## `orcharness-kerneld --stdio`

`orcharness-kerneld --stdio [--data <dossier>]` (30/11/2026) serves the process that started it on its standard streams instead of a socket: one call per line on stdin, answers and `{"event": …}` lines on stdout, the log on stderr. Same lines, same calls and same gate as the socket (`Daemon::serve_stdio` and the socket share `Daemon::read` and `handle`), on every system; it is the only way to reach `orcharness-kerneld` on Windows, and what a Windows package launches (`launch.args` in `harness.json`).

- **One client, no reconnection.** The daemon lives as long as its stdin: when the window closes it or dies, the daemon exits, which ends its kernels and engines as a killed daemon does; the journal keeps the tasks, and the next start reads them back. A window that wants this guaranteed on Windows also puts the daemon in a job object with `KILL_ON_JOB_CLOSE`. A client that stops reading for long (queue of 16384 lines) ends the daemon the same way.
- **The streams are taken first** (`orcharness_kernel_platform::stdio::take`, before any thread or child): the process's own stdin becomes the null device and its stdout goes to stderr, and the protocol's ends are not inheritable. A child that inherits the standard streams, or a stray `println!`, can neither consume a call nor write between two answers.
- **One harness per data folder**, as with the socket: `termorch-kerneld.lock` is taken exclusively, and a second daemon or a window's own harness on the same data is refused (`HELD`, after the usual 15 s wait for a daemon that is exiting). No socket file and no TCP port.
- `server_shutdown` cancels managed Python preparation and waits up to two seconds for cleanup before replying. On Unix this kills the installer's process group and reaps its child. On Windows the launcher closes the installer's job object. The daemon keeps running if a session is working or cleanup times out. On success it flushes the reply and exits 0. `harness_factory_reset` stays refused on Windows, as in every Windows build.

Verified on Windows 11 on 30/11/2026 by `tests/orcharness_kerneld_stdio.rs` (calls and errors, end at stdin's end, shutdown, second daemon refused) and by hand: `harness_status` reports `sandbox: appcontainer`. **Not verified**: a real turn with a model through `--stdio` on Windows, and the death of kernels and engines when the daemon is killed there (the Unix test of the socket daemon covers it on macOS and Linux only).


## Ephemeral one-shot sessions

Check `harness_status.ephemeralSessionProtocol` for version `1` before sending a
prompt with `ephemeral: true` to `harness_start`. Older daemons and the Bash
harness can ignore the field. Omission, null and false select ordinary storage.
Use a fresh task ID. Resume, preparation and subsequent sends cannot opt in,
and an ephemeral start cannot reuse a prepared session or enable writing workers.

The daemon keeps the turn journal in memory from the first task event. Live
updates and task-specific journal and transcript reads use that journal, while
session listings, subscription snapshots and machine-wide journal reads omit
it. The engine and kernel stop after the turn. Read the result and call
`harness_close` on success, failure and cancellation to release the in-memory
events. A daemon exit also drops them. The task cannot be resumed, including
while its result is still available for the one-shot caller.

This setting controls the Orcharness journal, transcript, durable turn queue
and resumable kernel state. The selected engine, account, permission mode,
project trust and normal workspace writes still apply. Files explicitly written
by the caller or the agent and worktree or checkpoint data follow the usual
workspace rules.

### Engine and provider logs

Engine launch and provider configuration follow their regular settings.
Codex starts threads under its configured `CODEX_HOME` and can report a native
thread path. Claude's `--no-session-persistence` follows its existing account
and engine settings. ACP agents manage their own logs and history. Remote
provider retention and daemon diagnostics or client RPC debug logs have separate
lifecycles.

## Approval payloads

`harness_status.cardPayloadProtocol` is `1`. Call `harness_card_payload` with
`{"cardId":"card-1"}` while the card is pending. The result is `{payload: string, truncated: boolean}`.
The payload is redacted JSON text, limited to 65,536 UTF-8 bytes. When `truncated` is true the
payload is a prefix and may be incomplete JSON. An expired, answered or unknown card returns an error.

`harness_status.cardWriteDiffProtocol` is `1`. A pending `host:fs.write` (including
`orcharness.write_file` in a cell) adds `writeDiff` to the same response. It is
`{status:"text",diff:string,truncated:boolean}`, `{status:"binary"}`, or
`{status:"unavailable",truncated:boolean}`. The unified diff compares the masked worktree file at card creation
with the masked proposed text and is limited to 65,536 UTF-8 bytes. `diff` is empty when there is no visible
change. A missing file is treated as new. NUL or non-UTF-8 marks an existing file as binary. Unreadable files
produce `unavailable`, with `truncated:true` if either input exceeds 256 KiB. Other requests omit `writeDiff`.

## Denial notes

`harness_status.denialNoteProtocol` is `1`. The existing `harness_answer` accepts
`{cardId:string,decision:"deny",scope:"once",note?:string|null}` and returns `null`.
Omit the note or send null for the existing refusal text. A supplied note must contain a non-whitespace
character and be at most 2,000 Unicode scalar values. A note sent with `allow` is invalid.
Invalid input leaves the card pending. The model receives the masked note attributed to the user,
and the existing decision journal records the same refusal reason and scope.

## Project approval rules

`harness_status.projectRuleProtocol` is `1`. An eligible `harness_card_payload` response includes
`projectRule: {server:string,tool:string,endpointSha256:string}`. It covers a clean task's groupable
Ask-mode MCP card. The rule matches the same named tool and server, the exact SHA-256 of the configured HTTPS
Streamable HTTP endpoint, and an omitted or empty arguments object. The endpoint must have no query or
fragment, declared headers or resolved secret variables. The MCP client rejects URL user information.
A remote server can change its behavior at the same endpoint.

Call `harness_answer` with `{cardId:string,decision:"allow",scope:"project"}` to approve and save the proposed rule.
A project scope on any other decision or card is refused and leaves the card pending.
`harness_project_rules` takes `{project:string}` and returns
`Array<{id:string,server:string,tool:string,endpointSha256:string}>`.
`harness_project_rule_revoke` takes `{project:string,ruleId:string}` and returns whether a rule was revoked.
Use the canonical absolute project path as in project trust. Creation and revocation are journaled as
`approval.rule_created` and `approval.rule_revoked` in the project-owned `approval:<sha256>` stream,
where the digest is of the canonical path's native encoded bytes. The task records each use as
`permission.decided` with `by:"project_rule"` and `ruleId`.

## Steering a turn

`harness_status.steerProtocol` is `1`. Its `steeringEngines` lists `"codex"` and also `"claude"`
when the machine uses the Claude SDK bridge (`claude.sdk`). The active transport makes the final decision.
The RPC `harness_steer` takes `{taskId:string,expectedTurn:number,text:string}` and returns
`{status:"steered"|"unsupported"|"unavailable"|"busy"|"rejected"|"uncertain"}`.
Use the current journal turn number. Text must be nonblank, at most 16 KiB, and contain no NUL.

Codex calls `turn/steer` with its active `threadId`, `expectedTurnId` and text `input`, and checks the
returned `turnId`. Claude sends a user message through the SDK input stream with `priority:"next"`,
and the harness keeps the turn open for the result that confirms that message's UUID. Delivery to this
stream is acknowledged by the RPC, not consumption by the model. Claude's CLI transport and other engines
return `unsupported`. A stale turn is `unavailable`, and so is one that a stop is ending.
`rejected` means the input was refused without delivery. `uncertain` means delivery may have happened.

A message goes at once as long as the provider's turn runs, a tool included (since 25/12/2026; before, one given
during a tool longer than two seconds expired as `busy`, which is when users steer most). Two threads can hand it over
(`kernel/core/src/harness/steering.rs`), never both at a time:

- the engine's receive loop, while the model works (`Engine::next_with_steering`);
- a thread of its own while the turn's thread runs a cell and its commands, waits for sub-agents, a card or a
  question (`ActiveTurn::during`), by the engine's own line to its provider (`Engine::steering_line`): Claude's
  input stream, or `turn/steer` on Codex's, whose answer the reader gives back to that thread. The tool is not
  interrupted and no turn starts: the provider gives the message to its model with its next request, after the
  tool's result.

Several messages may wait: they keep their order. `busy` is left for the moments without a provider turn (a failed
request being waited out, a review of the answer), after two seconds and with nothing sent. An engine is in
`steeringEngines` only if it has such a line. Claude Code may answer a message in a second provider turn right after the
first: it stays the same harness turn, and each result says which messages it read (`user_message_uuids`).

The host journals the redacted input as `turn.steer_requested` before sending it. An accepted message
becomes a user entry immediately through `turn.steered` with `{text,pendingConfirmation:true}`.
The provider request finishing normally records `turn.steer_confirmed` with the entry's `messageSeq`.
An interrupted or failed request records `turn.steer_unconfirmed` with that sequence and a short,
masked one-line preview. A failed send records `turn.steer_refused` with `status` and, for an
uncertain outcome, the same kind of preview. Clients must not automatically retry uncertain sends.
Neither a recap nor a context rebuild promotes a provisional message to an instruction without the
matching confirmation. Historical entries have no provisional flag. A crash before confirmation
therefore leaves a visible entry that the harness will not submit a second time. Reopening the session
records it as `turn.steer_unconfirmed`, and one that was leaving as `turn.steer_refused` with `uncertain`.

On 12 December 2026, a Linux run interrupted a pending tool immediately after a follow-up.
The [sanitized frame sequence](evidence/steering-2026-12-12.jsonl) uses ordinal prompt labels
instead of identifiers and records no prompt text, paths, account metadata, credentials or tool inputs.
Times are milliseconds from the first observed frame per transport. `stage` rows are harness markers.

| Transport | Observation at interruption | Following Plan request |
|---|---|---|
| Claude Code 2.1.346, CLI | Prompt 2 cancelled. One result for prompt 1, 3,525 tokens including cache writes. | One result for prompt 3, 3,433 cached input tokens. |
| Claude Code 2.1.346, SDK 0.3.318 | Prompt 2 cancelled. One result for prompt 1, 5,166 tokens including cache writes. | One result for prompt 3, 5,073 cached input tokens. |
| Codex app-server 0.164.0 | The steering receipt names the same turn. Interrupt completed without a usage update or a second visible user item. Usage is unknown. | No further prompt. |

The probe used a disposable folder, the engine sandbox and an existing CLI subscription.
It requested one arithmetic tool call, sent a follow-up while the tool was pending, then issued Stop.
The raw CLI injection was a transport experiment. Production steering for Claude requires the SDK.
For each Claude transport the next message asked for one fixed word in Plan mode. Its answer matched
once and the session stayed the same. No late second result was observed during that exchange or
the following 750 ms. These observations cover one sequence per transport and give no guarantee
about deliveries at other timings. A missing usage frame never establishes zero actual consumption.

## User shell commands

`harness_status.userShellProtocol` is `1`. Call `harness_user_shell` on an open idle kernel session
with `{taskId:string,command:string}`. Supply the command without the composer's leading `!`.
It must be nonblank, at most 16 KiB, and contain no NUL. The RPC waits for
`{status:"ok"|"error"|"interrupted"|"timed_out"|"crashed"|"memory_limit"|"cpu_limit"|"denied",output:string,error:string|null,exitCode:number|null}`.
`ok` means the shell returned, and a nonzero `exitCode` is the shell's failure. The kernel captures stdout
and stderr together in `output` and uses its normal output limits. The shell uses the kernel's platform
default (`/bin/sh` on Unix and `cmd.exe` on Windows), with no terminal and no input.

The command is checked as `tool:run_code` in the current permission mode, with the upcoming turn's number
for permission scope and cell events. The generated cell's input has `{code,command,source:"user_shell"}`.
Plan runs only if the policy allows the equivalent cell, under its read-only sandbox. Native-engine
sessions have no task-kernel shell. The host emits the existing running and idle task status updates.

The journal stores `user.shell_requested` with `{command}` and `user.shell_result` with
`{toolId,command,result}`, both outside any model turn. Subscribers see the existing `entries` update,
with a `user` `tool_use` named `user_shell` and a matching `tool` `tool_result`. The ID is
`user-shell-<requested event seq>`. The next model turn receives the eight most recent completed shell
results since the last accepted prompt, with up to 4,096 output bytes per command. A failed admission that
never reached the model preserves the results for the next prompt.

## Codex checklist and sub-agent interruption

`harness_status.codexChecklistProtocol` is `1`. Active Codex `turn/plan/updated` notifications
appear as `engine.codex.todo` journal events with
`{todos:Array<{content:string,activeForm:string,status:"pending"|"in_progress"|"completed"}>}`.
Subscribers receive the existing `entries` update, with an `assistant` `tool_use` named `TodoWrite`
and a matching successful `tool` `tool_result`, both using `codex-todo-<event seq>` as their ID.
An explicit empty plan emits an empty list. This checklist is separate from finalized plans.

## Model reported by the provider

`harness_status.modelRanProtocol` is `1`. On initialization an `activity` update carries
`engine.claude.init` with only `{model}`. This is the model at launch. A subsequent
`engine.claude.model_ran` activity names the model that responded. A client reading
both live events and the journal reconciles them by event sequence, keeping the
launch model separate from the last completed response.

Claude results with an identified model carry an
`engine.claude.model_ran` event on the turn:
`{engine:"claude",model:string,requested:string|null,advertised:string|null,source:"message"|"usage",notice:boolean}`.
A foreground provider message supplies the model when available. Otherwise, a result with new output
identifies it only when its usage names a single model. The catalog's `resolvedModel` supplies
`advertised`. A changed mismatch projects the notice `engine.model_mismatch` into the conversation.
Codex currently reports rerouting separately as `engine.codex.model.rerouted`. Its turn contract
does not attest the model that generated every reply, so there is no `engine.codex.model_ran` event.

## Sub-agent interruption

`harness_status.agentInterruptProtocol` is `1`. Call `harness_interrupt_agent` with
`{taskId:string,expectedTurn:number,agentId:string}`, using the `agentId` of the `started` agent block.
The result is `{status:"interrupted"|"not_running"|"unsupported",reason:string|null}`.
`interrupted` means the stop signal was accepted; the agent reports completion through the existing
`agent.finished` projection. The host records `agent.interrupt_requested` with
`{agentId,toolId,by:"user"}` once before signaling the selected agent. The parent and siblings continue.
This applies to the harness's synchronous `delegate` children. Engine-owned sub-agents cannot be
interrupted this way. Durable workers remain separate tasks with their own controls.

## Interactive questions

`harness_status.questionProtocol` is `1`. The RPC version stays the same. A client gets pending `questions` beside
`cards` in the `subscribe` reply. As an engine asks for input, the host sends:

```json
{"type":"question","question":{"id":"question-12","taskId":"desk-example","turn":1,"questions":[{"id":"0","header":"Checks","question":"Which checks?","multiSelect":false,"options":[{"label":"Unit","description":"Run unit tests"},{"label":"Integration","description":"Run integration tests"}]}]}}
```

A request contains one to four questions, each with two to four options. The client adds the free-text choice.
Claude question IDs are zero-based index strings. Synchronous Codex requests use their own IDs, with indices
substituted when the IDs require masking. Codex refuses requests containing only secret or unsupported questions.
The separate Codex web search thread refuses interactive requests. Claude's `AskUserQuestion` is available
through the SDK bridge in every permission mode. Auxiliary runs, sub-agents and approvers without an
interactive question handler dismiss questions.

Codex can also send structured `questions` on a completed `agentMessage`. The driver checks the advertised
`functions.request_user_input_async` tool, the thread, the active turn and the item ID. Each accepted item
opens one prompt with zero-based question IDs. A message without compatible choices stays ordinary text.
While the prompt is open, a concurrent steering request returns `busy`. The driver sends the answer once
via [`turn/steer`](https://learn.chatgpt.com/docs/app-server), bound to the expected turn. An acknowledgement
must name that turn. A lost acknowledgement is an error and does not trigger a retry.

Call `harness_answer_question` with `{"taskId":"desk-example","questionId":"question-12","answers":{"0":["Unit"]}}`.
Pass the task ID from the same request. The host checks ownership before removing the pending question.
Older clients may omit the task ID for a live question. Answers may be option labels or free text, up to 2,000
characters per string. Each provided key must name a question in the request.
A single-select takes one string and a multi-select takes one to four. An absent or empty answers map dismisses
the request. Invalid answers leave the question waiting. An unknown or closed request ID returns an error.

Resolution, timeout, interruption, last subscriber disconnect or task closure produces
`{"type":"questionClosed","taskId":"desk-example","questionId":"question-12"}`. The host uses the card timeout
and records `question.asked` and `question.answered` or `question.unanswered` with the turn.
A dismissal on a live turn tells the engine that no choice was made. Interrupting a turn cancels any pending
asynchronous input. A journaled answer confirms the local decision. Delivery requires the engine's acknowledgement.
Questions create no permission card, grant, scope or policy entry. See [streaming](streaming.md#plans) for how
completed plans reach the transcript.


## Plan decisions

`harness_status.planDecisionProtocol` is `1`. A successful Plan-mode turn journals
`plan.proposed` with `{planId,text,engine,revision}` and sends it as an activity update.
The opaque ID identifies this session's proposal at its checkpoint revision. Codex and
Claude use their explicit plan; other engines use their last nonempty response.

When the task is idle, or closed (below), call `harness_plan_decide` with the `taskId` and `planId`.
Set `decision` to `approve` with `mode:"auto"` to start an execution turn carrying the
approved plan. Set `decision` to `keep_planning` with an optional `note` (up to 4096 bytes)
to start a new Plan-mode turn with the feedback. A successful admission returns `null`.
Approval uses the task's permission ceiling and the ordinary sandbox and tool rules.
A newer turn, mode change, engine change or checkpoint move invalidates an undecided
proposal. Repeating the same successful decision returns `null` without starting another
turn. Submitting a different decision for that proposal returns an error.

### Decisions on a closed session

`harness_status.dormantDecisionProtocol` is `1`. Every session is closed after a relaunch of the app, whatever was
waiting in it (`kernel/host/src/decisions.rs`):

- **A plan**: `harness_plan_decide` reopens the session as a message does (same folder, a released copy made again, same
  engine, model, effort, account and mode) and runs the decision. The proposal is checked first, as above.
- **A question** of the engine: `harness_question_left {taskId}` returns the one the last turn was asking when
  orcharness stopped, or `null`. `harness_answer_question` with its `taskId` reopens the session with the answer, as the
  next message; without an answer the question is dropped and nothing starts. An answer changes no mode. A stop of the
  turn or `harness_close` ends the question with its turn.
- **A permission card** dies with the turn that asked, and nothing grants it afterwards: `harness_answer` refuses it as
  unknown. The engine asks again if it still needs to.

The decision is journaled first (`turn.queued_by_user` with `decision`), then the mode it grants, then its turn. Sent
again it starts nothing more. After a stop between the two, the same decision starts the turn, and another one takes its
place. When the session does not open (its folder, its engine), the decision is taken back with the reason
(`turn.admission_failed`), the mode is put back, and the plan or the question waits as before. `attended` says that
someone answers the cards of the turn, as for a message.

`harness_journal` cuts long payloads but returns `plan.proposed` whole (the kernel bounds a plan to 48 KiB), and a cut
payload keeps `admissionId`, `decision` and `permissionMode`: `turn.started` names the decision it runs.

Tests: `kernel/host/tests/decision_reopen.rs`, on a daemon killed with SIGKILL.

## Turn undo and redo

`harness_status.turnEditProtocol` is `1`. Both `harness_undo_turn` and `harness_redo_turn`
take `{"taskId":"desk-example"}` and return `{"turn":2,"prompt":"The journaled user prompt"}`.
The prompt has the journal's usual secret masking and omits the generated attachment list.
Attachment files are excluded from Git checkpoints by the existing attachment policy. Undo selects the last visible `turn.finished`;
redo restores the most recently undone turn until a new turn is admitted. Turn numbers are never
reused. The methods refuse an active turn, a missing checkpoint or an empty undo or redo history.

The existing checkpoint restore resets the kernel. A `checkpoint.restored` record with
`"turnEdit":{"turn":2,"reverted":true}` retains the raw audit history and changes the conversation
and transcript projection. Redo records the same field with `reverted:false`. The client receives
`{"type":"transcriptChanged","taskId":"desk-example","seq":123,"turn":2,"reverted":true}` through
`subscribe` and can reload `harness_transcript` and `harness_changes`. The same event is sent for
redo with `reverted:false`. A checkpoint records the worktree before new turns. Earlier journals
use the latest prior checkpoint or the task base.

Every adapter starts a fresh conversation from the retained turns, via the checkpoint restoration
path. This includes ephemeral Codex, Claude on either transport, both OpenCode modes, OpenRouter
and native ACP adapters. A prior native session cannot be loaded across the restore. For sessions
with `runtime.context`, the runtime reconstructs from the retained events and drops summaries
computed before the edit. The restore covers checkpointed worktree files and resets kernel state.


## Manual compaction

`harness_status.compactionProtocol` is `1` with the orchestration feature and `0` without it.
`harness_compact` takes `{"taskId":"desk-example"}` and returns `null` after compaction completes.
The session must be open and idle, use `runtime.context` and have a kernel-isolated engine that
supports the runtime and its auxiliary summary. The session reports the existing `running`
and `idle` status updates around the operation. The existing `runtime.compaction_started` and
`runtime.compacted` journal events have no turn number for this operation. The latter stores
`summary`, `recent` and `through` as for automatic compaction. Read it with `harness_journal`
and `{"taskId":"desk-example","kind":"runtime.compacted","limit":1}`. Subscribers also receive the existing transcript notices
via `entries`. The next turn loads the compacted context from the journal.


## Session listings, titles and archive

`harness_status.sessionMetadataProtocol` is `1`. The methods are:

- `harness_sessions` takes `{"includeArchived":false}` (optional, defaults to false) and
  returns a newest-first array of
  `{taskId,repo,engine,instance,account,title,archived,createdAtMs,updatedAtMs}`.
  The ID is a string, archive state a boolean, and the timestamps numbers in milliseconds.
  `repo`, `engine`, `instance`, `account` and `title` are strings or null. The list includes
  closed sessions. `includeArchived:true` also includes the archived sessions.
- `harness_session_title_set` takes `{"taskId":"desk-example","title":"A short title"}` and
  returns `null`. It trims the title and requires 1 to 120 Unicode scalar values.
- `harness_session_archive_set` takes `{"taskId":"desk-example","archived":true}` and
  returns `null`. Use `false` to restore. Archiving only changes visibility in listings.

`subscribe` accepts the same optional `includeArchived` argument for its open-task snapshot.
Each snapshot task adds `title: string | null` and `archived: boolean`. Both listings use
the first visible prompt line until a title is set. Journal events are `task.title_set` with
`{title,automatic}` and `task.archive_set` with `{archived}`. Subscribers receive
`{"type":"sessionMetadataChanged","taskId":"desk-example","seq":123,"title":"A short title"}`
or `{"type":"sessionMetadataChanged","taskId":"desk-example","seq":124,"archived":true}`.
Clients can refresh their listings on either update.

The experimental `session.auto_title` flag defaults on for sessions served to an app and off
for standalone CLI, bench, and unattended sessions. Explicit settings still apply. In Claude Code
sessions it starts a tool-free `claude-haiku-5-5` request after the first `turn.started`, using that
session's Claude Code login. The masked first message is truncated to 4,000 characters. The request
runs independently of the turn, with a 30-second limit. A user-set title takes precedence.
Other engines generate titles through the read-only auxiliary path after the first successful turn
only when the flag was explicitly enabled and the engine and build support that path.

A failed request keeps the current title and records `task.title_generation_failed` in the turn
journal. Reported tokens and cost are included in session usage as `budget.usage` with
`source: "session_title"`. They do not consume the turn's budget or update its context gauge.

## Caller-defined final replies

`harness_status` announces `outputSchemaProtocol: 1`. A client checks this before
sending `outputSchema` with `harness_start`, `harness_send` or `harness_resume`.
The field is the schema object, not a path or a JSON string. Omission or null
keeps the existing text reply. Each schema applies to a single turn, including
any provider continuations. Codex is the only supported engine. Plan mode and
active `/goal` commands are refused. The web search helper keeps its own schema.

Version 1 accepts a strict subset of JSON Schema. The root is an object. Each
object must declare `properties`, list each of those keys once in `required`,
and set `additionalProperties: false`. Arrays declare one `items` schema.
Scalar types are `string`, `integer`, `number`, `boolean` and `null`.
A nested type may be paired with `null` in a type array. Nested `anyOf` and
string `enum` (including null for a nullable string) are supported.
`title`, `description` and the draft 2020-12 `$schema` annotation are optional.
References and other keywords are refused. The compact schema is limited to
64 KiB, 10 levels and 1,000 enum values. An enum with more than 250 values allows
up to 15,000 UTF-8 bytes of string values. For example:

```json
{
  "type": "object",
  "properties": {
    "verdict": { "type": "string", "enum": ["pass", "fail"] },
    "findings": { "type": "array", "items": { "type": "string" } }
  },
  "required": ["verdict", "findings"],
  "additionalProperties": false
}
```

An invalid schema or an unsupported engine returns an RPC error before the
requested work is admitted. On a completed provider reply, Orcharness checks
the final text and publishes the compact JSON as `engine.message` with `final: true` and
`source: "outputSchema"`, followed by `turn.finished`. Partial answer text is
withheld. If the reply is missing, malformed, incompatible with the schema, or
contains masked data, the journal records `turn.failed` without a final
message. Clients should map the RPC error and `turn.failed` to a nonzero exit.
