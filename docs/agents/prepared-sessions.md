# Prepared sessions (`harness_prepare`)

Added on 30/11/2026. A client that knows a session is about to start (its window is open on a folder, an engine is
chosen) says so, and the harness does at once what the first turn otherwise waits for. Code: `kernel/host/src/prepare.rs`
(the book of prepared tasks, their removal), `sessions.rs` (`HarnessHost::prepare`, the claim in `start_with_system`),
`session.rs` (`Session::prepare`, `Session::first_turn`), `Engine::warm` in `orcharness-kernel-core`.

## Why

A first turn pays, after `harness_start`: the task's set-up (worktree, trust, skills, MCP, the engine's connection),
then what the engine starts on its first prompt. Measured on Windows 11, harness 0.2.4, from the journal of real first
turns (seconds after `harness_start` was sent):

| | `turn.started` | first engine event of the turn | `turn.finished` |
| --- | --- | --- | --- |
| Codex, cold (3 runs) | 1.78 to 2.04 | 2.69 to 3.05 (`engine.codex.tools`) | 4.15 to 4.52 |
| Codex, prepared 2 s before (2 runs) | 0.15 | 0.39 to 0.46 | 1.87 to 2.38 |
| Claude, cold (the owner's session, 1 run) | 1.61 | 7.67 (`engine.claude.init`) | 10.29 |

Codex: a throwaway data folder, the machine's Codex login, debug build, one-word answer; the prepare itself took 2.0
to 2.2 s. What is left of a prepared first turn is `harness_start`'s own checks (0.15 s) and the model.

**Claude was not measured prepared**: no Claude account may be signed in on a throwaway folder. What the code does is
known: Claude Code's process was only spawned in the first turn (`ClaudeEngine::ensure_process`, called by
`start_turn`), so its spawn and `initialize` exchange sat between `turn.started` and `engine.claude.init`; `warm` now
runs them during the preparation. Measured apart, signed out and outside the sandbox (bridge and Claude Code 2.1.332,
an empty `CLAUDE_CONFIG_DIR`): spawn and `initialize` 0.55 to 1.5 s, then `system/init` 0.04 s after a user message on
that warm process. How much of the 6 s of a signed-in, sandboxed first turn this removes has to be read in the journal
of a real session on the new build (`turn.started` to `engine.claude.init`).

## Where Claude Code's start went under the AppContainer (01/12/2026)

The journal of the owner's first prepared Claude session (Windows 11, harness 0.2.4+55d95d7, Claude Code 2.1.332,
account signed in, AppContainer, bridge) gave the preparation 7.16 s: 0.13 s to the task and its program, 1.47 s to
`engine.claude.isolation` (the sign-in check, `claude auth status`), 5.56 s from `session.engine_ready` to
`session.prepared` (`Engine::warm`: the process and its `initialize`). The same stages were then timed signed out on a
throwaway data folder with `examples/start_timing.rs` of `orcharness-kernel-engine-claude` (debug build, bridge of
`kernel/claude-sdk/dist`, three runs or more each):

| Stage, signed out | Outside the sandbox | AppContainer, before | AppContainer, after |
| --- | --- | --- | --- |
| `claude auth status` | 0.20 s | 1.46 s | 1.01 s, and not run when `initialize` names the account |
| spawn to the answer of `initialize`, bridge | 0.45 s | 4.93 to 5.00 s | 1.21 s |
| the same with `claude -p` | 0.36 to 0.58 s | 4.68 to 4.89 s | 1.08 to 1.34 s |
| building the commands (ACL grants, launcher) | 0 to 2 ms | 1 to 2 ms | unchanged |

Neither the data folder's place (under `C:SERS` or not), nor the environment `set_home` gives, nor the network (a
dead proxy changes nothing, a plain HTTPS request takes 0.13 s in the container), nor a child process (Claude Code
starts none), nor `fs.watch`, nor the registry explains the difference: the same measurements outside the container
with the container's environment stay at 0.36 to 0.60 s. Claude Code's own startup profile
(`CLAUDE_CODE_PROFILE_STARTUP=1`, `<config dir>/startup-perf/`) names two waits, during which its process uses no CPU:

- **`mdm_keychain_await`, 1.16 s, at every start of Claude Code** (`auth status` included). A thread sits in
  `CredReadW` (the Windows Credential Manager, an RPC to LSA) for the whole of it. The reads of several processes of
  one container wait for one another: three `claude auth status` started together end after 1.0, 1.8 and 2.6 s. Not
  reduced: no setting of Claude Code skips that read, and letting the container reach the Credential Manager would
  widen the sandbox. It is what is left of the 1.0 to 1.2 s of a start.
- **`model_catalog`, 3.46 to 3.95 s, at every start of `claude -p`**: the published model catalog
  (`downloads.claude.ai/model-catalog`), whose two wait budgets (1.5 s, then 2 s) both run out in the container, after
  which Claude Code goes on without it. Removed: under an AppContainer `ClaudeConfig::base_command` sets
  `CLAUDE_CODE_MODEL_CATALOG_URL=off`, which Claude Code reads as "not an address, published path off" (its debug
  log says so). `initialize` answers the same five models with and without it. The catalog its API serves to a
  signed-in account is another path, untouched (`CLAUDE_CODE_MODEL_CATALOG=0` and `DISABLE_TELEMETRY=1` remove the
  wait too, and were not chosen because they turn that one off as well). Why the published path waits in the
  container and not outside was not found. `ORCHARNESS_KERNEL_CLAUDE_PUBLISHED_CATALOG` set in the harness's environment
  keeps Claude Code's default, to measure again with another version.

The second start of Claude Code is removed for a prepared session: `Launch::connect` tells the engine the session is
prepared ahead (`Connection::ahead`), and `ClaudeEngine::connect_started` starts the process first and takes the
sign-in from the `account` of its `initialize` answer (a token source other than `none` and an address, as
`engine::probe` already reads the account there), running `claude auth status` only when that answer names no
account (signed out, an API key instance). Running both at once was tried first and dropped: the two credential reads
wait for each other, so it took 1.85 s against 1.0 + 1.2 s in a row.

Expected for a signed-in prepared session, **not measured** (no account may be signed in on a throwaway folder):
0.13 s + one start of about 1.2 s instead of 0.13 + 1.47 + 5.56 s. What only a signed-in run can tell: that
`initialize` names the account with a token source (otherwise `auth status` still runs, 1 s more, as before), and
that the 5.56 s held the same catalog wait as signed out (the journal gives the total only; the signed-out start
took 4.9 to 5.3 s on the same machine). To read it: prepare a Claude session with the new build and read
`session.engine_ready` to `session.prepared` in its journal, or run, with no session open on that folder,
`cargo run -p orcharness-kernel-engine-claude --example start_timing -- <data dir> --prepared` (no prompt is sent).

A preparation refused for want of a sign-in now takes longer to say so (3.2 s against 1.5 s, signed out with the
bridge): the process is started, `auth status` asked, then the bridge given its second to stop.

A cold first turn (`harness_start` without a preparation) keeps `claude auth status` then the process, in a row; it
gains the catalog wait only.

## The default for every engine

Loading at once when a session opens is the intended behaviour for every engine, as Claude Code's own CLI loads when
it is launched. The harness cannot know by itself that a window opened on a folder, so it takes one call, the same
for every engine, with no flag and no option to remember: `harness_prepare`. A client makes it:

- when a session opens (a folder and an engine are known);
- when the folder, the engine or the instance changes (a new task id, after `harness_delete` of the previous one).

Not when the model or the permission mode changes: both come with the first message. Per engine, through
`Engine::warm` (nothing is engine-specific in the host):

| Engine | Set up by the preparation | Left to the first turn |
| --- | --- | --- |
| Codex | task, app-server process, sign-in check, `thread/start` | `turn/start` |
| Claude Code (bridge or `claude -p`) | task, the process and its `initialize`, the sign-in check (read from that answer, else `claude auth status`) | the user message |
| ACP agents | task, the agent's process, `initialize`, `session/new` | model and mode of the session, `session/prompt` |
| OpenRouter and OpenAI-compatible instances (API) | task, the key read from the vault, the model catalog | the HTTPS request: there is no process and no session to start, and no request is made with the key before the message |

OpenCode is prepared as an ACP agent since 01/12/2026. Its former native driver, which opened its session on
OpenCode's own server and was refused here (« ne se prépare pas d’avance »), is removed.

## The call

`harness_prepare` takes the fields of `harness_start` that make the task, and no message (`Prepare` in
`orcharness-rpc`): `taskId`, `repo`, `engine`, `account`, `instance`, `placement`, `permissionMode`, `workers`,
`system`, `systemDigest`, `runtime`, and the composer's `model`, `effort`, `fast` and optional `modelContext`. It answers the task's view, in state
`starting`; a `status` update says `idle` once it is ready, or `failed` with the reason.

Only send `modelContext` for a model whose `harness_models` row offers controls.
The same object travels with prepare, start, resume and send. For example,
`{"window":500000,"autoCompact":{"percent":80}}` requests a listed nominal
window in tokens and compaction at 80% of usable context. Omit the window to
keep the model default. The other policies are `"auto"`, `"off"` where supported
and `{"tokens":200000}`. The pending turn and the confirmed model selection
carry the limits. Older clients omit the object and retain engine defaults.

The `contextWindows` list names selectable sizes. `autoCompact` names the control.

- `thread` uses Codex thread configuration. Apply any reserved percentage before
  deriving a token threshold. A changed window or threshold opens a new thread
  with a bounded journal recap in the same task and kernel. Keep the old engine
  until the replacement starts. A change to effort alone keeps the thread.
- `sdk` uses Claude Code's session settings for automatic, off or a compaction
  window of 100000 to 1000000 tokens. It does not change model capacity.
- `history` uses the selected Grok window as a local budget. The driver sends
  `reasoning_effort` only for an explicitly selected catalog level. At the start
  of the next turn it reduces completed history at 70% by default, using the
  last request's token count. It retains instructions and recent excerpts of
  user messages and final answers, omitting whole tool exchanges. No extra
  inference is issued. An overflow can still trigger emergency recovery.

With `runtime.context`, the runtime alone decides when to compact Claude or
Codex history. Manual compaction stays separate from the automatic threshold.

Then `harness_start` with the same `taskId` and its message, exactly as before. The harness decides by itself:

- the same folder, engine, instance, placement, `workers`, system and `runtime`: the prepared task runs the message
  (answered in state `running`, or `starting` if the set-up is not over: the message waits for it, never longer than a
  cold start);
- another `permissionMode`: the prepared task is kept and the mode comes with the message (`task.mode_changed`
  before `turn.started`), as with any later message;
- a `model`: set for the turn, whatever the engine started on. A message without a model on a task prepared with one
  starts cold, so that it finds the engine's own choice;
- anything else, or a prepared task that failed, expired or was removed: the prepared task is removed and the task
  starts cold under that id. A client never has to know whether its preparation was used.

A new method, not an optional message on `harness_start`: an older harness would read a `harness_start` without
`consigne` as an invalid call or, worse, a newer client could not tell a prepared task from a started one in the
answer. With a method of its own, an older harness answers "unknown method" and the client goes on as before;
`harness_status` announces it (`prepareProtocol: 1`), `server_methods` lists it. No `PROTOCOL_VERSION` bump: an
addition. It starts work (`STARTS_WORK`): refused while a shutdown is reserved.

When to call it: when a session opens, and again when the folder, the engine or the instance changes, each time with a
new `taskId`, after `harness_delete` of the previous one. A change of mode or model needs no new call.

## What it does, and does not

Everything `harness_start` checks is checked first (sandbox required, instance ready, placement confirmed, system
digest, Plan refused where nothing isolates). Then the task's thread runs the usual opening: `task.created`, the
worktree, trust (a project that declares something raises its trust card now rather than at the first message),
skills, MCP, the engine's connection (`session.engine_ready`), then `Engine::warm` and `session.prepared`:

- Claude Code: its process and `initialize` (no message is sent), started by the connection itself
  (`ClaudeEngine::connect_started`), so `warm` finds it running. The model the composer shows is then set on the
  running process (`set_model`, `apply_flag_settings`), as for any later message, instead of on its command line;
- Codex: `thread/start` (its app-server already runs since the connection; no `turn/start`);
- an ACP agent: `session/new` (its process already runs since the connection; no `session/prompt`);
- an API engine: nothing more than the connection, which starts no process;
- with `runtime.context`, nothing: the first turn sets the engine up itself.

No turn exists before the message: no prompt is sent, no model is asked, nothing is charged, no kernel cell runs. The
task is created in the mode the client names and its journal is that of a task started cold, with `session.prepared`
(no turn) between the opening and the first `turn.started`. A failure of `warm` is only logged: the first turn starts
the engine as before.

## A prepared task that is not used

It is a real task (journal, worktree, engine process) until its first message, so the harness makes sure it leaves
nothing and shows nowhere:

- **hidden**: the journal read without a task id (how a client lists the sessions to resume) and a window's
  `subscribe` snapshot leave it out; a read that names it sees it. It does not keep a daemon from shutting down.
  Its end is not announced as a `closed` status. `harness_send` on it is refused: its first message is `harness_start`'s;
- **removed whole** (session, engine process, worktree, session folder, journal events) by `harness_delete`; by itself
  after 15 minutes without a message (`UNUSED_AFTER`), when its set-up fails, and for the oldest beyond 3
  (`MAX_PREPARED`); and when `harness_start` asks for something else under its id;
- **after a kill**: a marker file per prepared task (`prepared/<task id>` in the data directory) outlives the process;
  the next harness that opens removes those tasks before anything lists them. A task whose journal has a turn is
  never removed for its marker.

Unused, the feature costs nothing: no call, no thread, an empty book. Used and abandoned, it costs one idle engine
process and one worktree for at most 15 minutes.

## Verified, and not

Run on Windows 11 on 30/11/2026 against `orcharness-kerneld --stdio` on a throwaway data folder with the real Codex: the
timings above; a prepared task deleted unused (no event, no folder left); prepared for Codex then started on another
engine (removed, cold start); prepared on an engine that cannot start (status `failed`, removed by itself); a first
message during the set-up, in another mode (one `task.created`, `task.mode_changed` before `turn.started`); the
daemon killed with a task prepared (removed at the next opening).

The same opening removes a folder of `sessions/` that no journaled task owns, that has not changed for 24 hours and that is empty (removed with `remove_dir`, which keeps a folder a client
wrote into meanwhile)
(`sweep_orphan_session_folders`, 06/12/2026): `harness_session_folder` makes it before its task, which may never come,
and no marker of a prepared task names it. A recent one is left for a client that may still start its task, and one with
anything in it is a draft in use (a folder's time does not change when a file deep in it does).

Tests: `prepare::tests` (book, listing, sweep, release, the wire's checks), `session::prepared_tests` (who may claim,
expiry). `a_prepared_task_runs_its_first_message_and_an_unused_one_leaves_nothing` in `tests/orcharness-kerneld.rs` runs the
whole path with the scripted Codex on Unix, and `warming_starts_claude_code_without_a_prompt_and_the_first_turn_uses_it`
in `orcharness-kernel-engine-claude/tests/claude.rs` checks `warm` against the fake Claude Code; both files are Unix-only:
**these two tests were written on Windows and have not been compiled or run**.

Run on Windows 11 on 01/12/2026: the stage timings above, signed out;
`the_published_catalog_gets_no_address_under_an_appcontainer_only` and
`only_an_account_named_with_its_token_source_spares_the_sign_in_check` (unit tests of `orcharness-kernel-engine-claude`).
`a_prepared_connection_starts_claude_code_while_its_sign_in_is_checked` in `tests/claude.rs` is Unix-only: **written
on Windows, not compiled or run**; its fake Claude Code names no account in `initialize`, so it covers the
`auth status` branch only.

Not verified: Claude prepared with an account (above); an ACP agent or an API engine prepared for real (`warm` of
the ACP engine is `open_session`, the call its first turn made; no test of it was added, its tests are Unix-only); the 15-minute expiry in a real daemon (its critical section is
tested, not the wait); macOS and Linux; a trust card raised by a preparation.
