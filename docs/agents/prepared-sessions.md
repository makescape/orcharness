# Prepared sessions (`harness_prepare`)

Added on 30/11/2026. A client that knows a session is about to start (its window is open on a folder, an engine is
chosen) says so, and the harness does at once what the first turn otherwise waits for. Code: `host/codeharness-host/src/prepare.rs`
(the book of prepared tasks, their removal), `sessions.rs` (`HarnessHost::prepare`, the claim in `start_with_system`),
`session.rs` (`Session::prepare`, `Session::first_turn`), `Engine::warm` in `codeharness-core`.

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
| Claude Code (bridge or `claude -p`) | task, sign-in check, the process and its `initialize` | the user message |
| ACP agents | task, the agent's process, `initialize`, `session/new` | model and mode of the session, `session/prompt` |
| OpenRouter and OpenAI-compatible instances (API) | task, the key read from the vault, the model catalog | the HTTPS request: there is no process and no session to start, and no request is made with the key before the message |
| OpenCode (native driver) | **nothing: `harness_prepare` is refused** | everything, as before |

OpenCode's native driver is the one engine not prepared. Connecting it creates a session on OpenCode's own server
(the user's, possibly on another machine) and records it for the task (`native-opencode/sessions`); a prepared task
that got no message would leave that session there, which the harness has no tested way to remove, and its tools run
outside the kernel and the sandbox. The refusal says so (« ne se prépare pas d’avance »); `harness_start` then starts
it cold as before. Preparing it would take removing the remote session and its record when a prepared task is
released, verified against a real OpenCode, which this machine does not have.

## The call

`harness_prepare` takes the fields of `harness_start` that make the task, and no message (`Prepare` in
`codeharness-rpc`): `taskId`, `repo`, `engine`, `account`, `instance`, `placement`, `permissionMode`, `workers`,
`system`, `systemDigest`, `runtime`, and the composer's `model`, `effort`, `fast`. It answers the task's view, in state
`starting`; a `status` update says `idle` once it is ready, or `failed` with the reason.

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
answer. With a method of its own, an older harness answers « méthode inconnue » and the client goes on as before;
`harness_status` announces it (`prepareProtocol: 1`), `server_methods` lists it. `PROTOCOL_VERSION` stays 1: an
addition. It starts work (`STARTS_WORK`): refused while a shutdown is reserved.

When to call it: when a session opens, and again when the folder, the engine or the instance changes, each time with a
new `taskId`, after `harness_delete` of the previous one. A change of mode or model needs no new call.

## What it does, and does not

Everything `harness_start` checks is checked first (sandbox required, instance ready, placement confirmed, system
digest, Plan refused where nothing isolates). Then the task's thread runs the usual opening: `task.created`, the
worktree, trust (a project that declares something raises its trust card now rather than at the first message),
skills, MCP, the engine's connection (`session.engine_ready`), then `Engine::warm` and `session.prepared`:

- Claude Code: its process and `initialize` (no message is sent);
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

Run on Windows 11 on 30/11/2026 against `codeharnessd --stdio` on a throwaway data folder with the real Codex: the
timings above; a prepared task deleted unused (no event, no folder left); prepared for Codex then started on another
engine (removed, cold start); prepared on an engine that cannot start (status `failed`, removed by itself); a first
message during the set-up, in another mode (one `task.created`, `task.mode_changed` before `turn.started`); the
daemon killed with a task prepared (removed at the next opening).

Tests: `prepare::tests` (book, listing, sweep, release, the wire's checks), `session::prepared_tests` (who may claim,
expiry). `a_prepared_task_runs_its_first_message_and_an_unused_one_leaves_nothing` in `tests/codeharnessd.rs` runs the
whole path with the scripted Codex on Unix, and `warming_starts_claude_code_without_a_prompt_and_the_first_turn_uses_it`
in `codeharness-engine-claude/tests/claude.rs` checks `warm` against the fake Claude Code; both files are Unix-only:
**these two tests were written on Windows and have not been compiled or run**.

Not verified: Claude prepared with an account (above); an ACP agent or an API engine prepared for real (`warm` of
the ACP engine is `open_session`, the call its first turn made; no test of it was added, its tests are Unix-only); the 15-minute expiry in a real daemon (its critical section is
tested, not the wait); macOS and Linux; a trust card raised by a preparation.
