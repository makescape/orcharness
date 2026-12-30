# orcharness-bash

A **minimal** agent harness prototype, in the style of Philipp Schmid (Google DeepMind, "I deleted 90% of my harness"),
built to be compared **on equal terms** with `orcharness-kernel` on Terminal-Bench.

- One tool exposed to the model: `bash`. A client's sessions (inser, orcli) add the engine's own sub-agents and web
  search with Codex and Claude Code ([PRD 08](docs/prd/08-native-subagents-and-web-search.md)), and `delegate`, by which any
  engine hands work to any other; the bench never does.
- Behavior lives in files: `AGENTS.md` + `skills/<name>/SKILL.md` (loaded on demand).
- Thin loop, JSONL journal, secrets never inside the sandbox (egress proxy).
- Native sign-in through Claude Code, Codex, Grok, OpenCode or any agent of the Agent Client Protocol
  ([ACP agents](#acp-agents)). Claude also has a direct API fallback.

## Code Mode

The Bash crate embeds QuickJS through `rquickjs` and needs a C compiler when compiled from source.
The experimental `--code-mode` option changes the input of the existing `bash` tool to
`code` and `description`. The default remains a shell command. The model supplies the
body of an async JavaScript function. For example, a program can group compiler errors
from an existing log before sending them back to the model.

```js
const log = await bash("cat build.log");
const byFile = Object.create(null);
for (const line of log.output.split("\n")) {
  const hit = /^(.+?):\d+:\d+: (?:fatal )?error\b/i.exec(line);
  if (hit) (byFile[hit[1]] ??= []).push(line);
}
return byFile;
```

Each program gets a fresh QuickJS runtime with no module loader, filesystem or network
API. It can await up to eight sequential `bash(command, seconds?)` calls. Each uses the
session's sandbox, approvals, stop signal, redaction and command budget, and each is
journaled separately. The unisolated `--sandbox none` is refused. JavaScript has a 48 MiB
heap limit, a 256 KiB stack limit and a two-second execution budget excluding command
waits. Source and each command are limited to 32 KiB.

The program sees masked `output` before the display cut, subject to capture limits of
one MiB at each end. Use `exitCode`, `timedOut`, `truncated` and `backgrounded` before
acting on it. A background command returns its `pid` and `log` with a null exit code.
The model gets the selected `result`, limited by `--max-output-bytes`, a
`resultTruncated` indicator and host-reported
`commands` in execution order. An earlier failed command keeps the tool result in error.
Reading a completed build log proves only that the log could be read.

## Usage

```sh
claude auth login   # once: the login stays with Claude Code, orcharness-bash never reads its files
cargo run --release -p orcharness-bash -- run --task "Create hello.txt" --workdir /path/to/project \
  --max-turns 30 --journal /tmp/run.jsonl
```

The journal is a new file (never overwritten), and must be outside the workdir;
by default `./orcharness-bash-<unix timestamp>-<pid>.jsonl`, or in the temporary folder when the current folder
is inside the workdir. Its path is printed on stderr at startup.

Options: `--backend claude|codex|grok|opencode|acp|api` (see below; `acp` with `--agent <id>`), `--task-file` (the task read from a file, out of the process list),
`--max-tool-calls` (bash commands run at most; the next one is not run and the run stops, code 3), `--model` (default `claude-opus-5-5`), `--max-tokens`, `--temperature` (api only), `--no-cache`,
`--cache-ttl 5m|1h` (prompt cache lifetime, default `5m`, written in the journal's `start` line),
`--effort <level>` (passed to the native engine, refused with `--backend api`),
`--max-output-bytes` (bash output kept, head + tail), `--timeout` (default `async_after`, in seconds, default 120),
`--max-timeout` (lifetime of a background command, and the cap of `async_after` with `--no-background`, default 600),
`--no-background` (ablation: a command is killed at `async_after` instead of moving to the background),
`--no-keep-outputs` (no full copy of cut outputs), `--no-view-media` (ablation: the model sees only `bash`;
Grok, OpenCode and ACP agents never get `view_media`, their transport carries no image), `--no-meter` (ablation: no meter
line), `--max-turns` (requests to the model, default: no limit),
`--skills-dir` (default `<workdir>/skills`), `--base-url` (api only, default `$ANTHROPIC_BASE_URL`),
`--sandbox bwrap|seatbelt|none|docker:<container>` (default: `bwrap` on Linux, `seatbelt` on macOS), `--secret NAME=host1,host2`, `--allow-host host1,host2` (see below).
Native sessions: `--session-id <uuid>` opens a session and `--resume <uuid>` continues it in a new process,
using the same session journal directory for Codex and Grok.
`--subagents` (Claude and Codex: the engine starts sub-agents of its own, 10 at most at once, each with our `bash` only;
refused with `--max-turns` and `--max-tool-calls`), `--delegate` (one more tool, `delegate`, for every engine but `api`: it hands
work to any engine of the machine that is installed and signed in, 10 sub-agents a call, on several engines if asked;
same refusals, and no tool when there is none), `--web-search` (Claude and Codex: the provider's own search). All need an isolated sandbox and are off by default.
`--stop-file <path>` (the Stop: when the file appears, the running bash command is stopped with bwrap
or Docker, the turn
interrupted, background commands killed, a `stop` line with its delay journaled and the file removed; Claude Code reads the
interrupt before the result of the stopped command, on which it would ask the model again, and a Stop that comes before
the first message is sent ends the run at once;
with it, a `tool_start` line (command and `description`) precedes each bash call), `--then <text>` (Claude only, a second message after the first turn).
Claude Code keeps its native transcript in `~/.claude/projects/`.
Fallback on refusal (claude only, PRD 05, decision of 03/12/2026): `--refusal-fallback` (off by default)
lets Claude Code resume a refused answer on another model, kept for the session: the variable
`CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK` is not set and `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` is (Claude Code
2.1.336 falls back on its own only for the categories `bio`, `cyber` and `frontier_llm`; a `reasoning_extraction` refusal
falls back only with this default route). Claude Code first retries once on the same model. The journal records each
refusal (`{"role":"refusal","turn":3,"model":"claude-opus-5-5","message_id":"msg_...","category":"reasoning_extraction"}`) and each model
change (`{"role":"model_switch","turn":4,"from":"claude-opus-5-5","to":"claude-opus-5","trigger":"refusal",...}`,
`trigger: observed` when no Claude Code notice announced it); the `summary` carries `models`, the tokens of
each model that answered. With the option, a refusal that no model takes over (the fallback model refuses in
turn) opens a new Claude Code session, at most twice (decision of 04/12/2026): its first message says
that a previous session stopped on a refusal and that its work is in the folder, and its context no longer
holds the text that triggered the refusal unless the model reads it again (harness v2, runs 40 and 42: a
comment of `shopkit/report.py` asks for the system prompt, classified `reasoning_extraction`). The journal marks it
(`{"role":"restart","reason":"refusal","turn":8,"restart":1}`); the requests of every session count toward
`--max-turns`. Without the option, a refusal stops the run on `refusal` (code 1).

Journal analysis fields (added without renaming anything): each line carries `ts_ms` (Unix UTC time in
milliseconds); an `assistant` line carries `duration_ms` (delay until the request's first frame) and
`wall_ms` (real duration until its last usage frame; equal with the api backend); a `tool` line carries
`description` (the model's sentence), `async_after_asked` (value asked by the model, `null` without an argument),
`async_after` (delay applied) and `output_bytes`, plus `backgrounded: true`, `pid` and `log` (path as seen from the sandbox)
for a command moved to the background; the `result` line carries `safety_stops` and `terminal_reason` from Claude Code's `result`
(`null` when it does not give them: the `refusal` line cannot carry that count, known only at the end).
The detailed trace of requests or tool results is optional.
`cargo run -p orcharness-bash -- run` without an argument prints the full help.

### Serve a client: socket or standard streams

`orcharness-bash --data <dir>` serves the local RPC of `orcharness-rpc` (JSON lines: one request,
response or event per line) on the Unix socket `<dir>/orcharness-kerneld.sock`, for any number of clients.
`orcharness-bash --data <dir> --stdio` (or `--stdio --data <dir>`) serves the one client that started it on
its standard streams, with the same lines as `orcharness-kerneld --stdio`: no socket is created, diagnostics
go to stderr, child processes cannot write into stdout, and when stdin closes the running turns are stopped
(as `harness_stop`), then the daemon exits. A desktop client starts it this way on every platform:

```sh
orcharness-bash --data "$HOME/Library/Application Support/dev.inser.app/orcharness-bash" --stdio
```

`<dir>` is a data directory of its own (never the Kernel's), owned by the user, locked by one daemon at a
time, and kept out of what the sandbox reads. `--version`, `--harness-id` and `--rpc-protocol` answer without
opening it. The socket path must fit `sockaddr_un` (103 bytes on macOS, 107 on Linux): a longer one is refused at
start with that advice; use a shorter `<dir>` or `--stdio`. A socket connection carries any number of requests.
A second daemon on a directory in use ends without a word once the first answers on its socket, and otherwise waits
10 s for one that is ending; with `--stdio` it is refused at once.

`harness_status` gives `dataDir` (the absolute data directory) besides `version`, `rpcProtocol`, `sandbox`
(`bwrap` or `seatbelt`), `available` and `sandboxReason`: without Bubblewrap, or where the system refuses its
namespaces, `available` is `false` with the reason, and a turn ends on that error without running anything. In a
package, `buildId` is the `version` of its manifest: it tells two builds of one version apart. Each `harness_engines` entry has `providerName` and
`isolation: "native"` (the model acts through Bash's tool and sandbox, never the Kernel's isolation);
`harness_account` gives `provider` and `runtime` (`state`: `ready`, `missing`, or `outdated` for an OpenCode
below 2.4.5). Every journal event carries `tsMs`, the usage events (`budget.usage`, `tool.requested`,
`engine.claude.context`, `engine.codex.usage`, `engine.grok.usage`, `engine.opencode.context`) the time the
daemon recorded the turn's usage.

With `npmRegistryProtocol: 1` in `harness_status`, a client can request `npmRegistry: true`
on a single `full` turn (`harness_start`, `harness_send` or `harness_resume`). Omission keeps the
network blocked. The request never carries over to another turn and has no effect in Plan or Auto.
The runner's equivalent is `--npm-registry`. It accepts only CONNECT to `registry.npmjs.org:443`
through the public IPv4 check. This grants access to the host, including the ability to send data.
The proxy cannot inspect the encrypted request or restrict it to downloads.

In Auto, seven public package registries need no card: `registry.npmjs.org`, `pypi.org`,
`files.pythonhosted.org`, `index.crates.io`, `static.crates.io`, `proxy.golang.org` and `sum.golang.org`
(`REGISTRIES`, `src/proxy.rs`). These exact names, CONNECT to port 443, a public IPv4 address that the
host resolved and checked, every connection in the journal. No credential goes there, but a command can send
them data without a question, as it can through npm in YOLO.

Any other public host raises a `bash.https` card, unless Claude Code's auto mode judged the command in a turn a
person attends (then none, as in T3 Code). The card comes with `input.allowForTurn: true`: the user denies it, or
allows it with scope `once` (one connection) or `turn`. No HTTPS card accepts a session-wide grant. One card at
a time is open for a host, and the requests made meanwhile wait for it. A refusal holds for the rest
of the turn. A card waits 15 minutes and goes away with its command; that time counts in neither
`async_after` nor `--max-timeout`, and an answer that comes after its command left runs nothing. Programs only say
that the proxy answered 403, and a model that sees nothing come takes a card for a hang: the next `bash` result
gets `[waiting for the user's approval of: https://<host>]`, then the one after it ends, if not the same, how it ended, `[https://<host>: approved]`, `[https://<host>: refused by the user for this turn]` or
`[https://<host>: nobody answered the approval card]` (`proxy::TOLD`). The same lines tell a Docker card. They
follow the result the model reads, masked as its output is (in Code Mode, in the reply's `notifications` field), never
the bytes of a command the harness reads itself (`view_media`, Code Mode's).
A client that ignores `allowForTurn` answers `once`, as before. A refusal may carry a `note`, 1 to 2,000 characters
(`denialNoteProtocol: 1`): the model reads `refused for this turn: <note>` in place of the user's refusal, as when
orcli's print mode refuses because no one is there. `harness_card_payload` gives a card's whole input
(`cardPayloadProtocol: 1`).

Engine CLIs never reach the daemon or its client: each engine CLI (and each runner) leads a session of its
own, without a terminal, so what it signals to its process group, its session or a terminal stays there; Stop
kills its whole group. It also dies with its runner, even a runner killed outright: Linux's parent-death signal,
and on macOS a sentinel process in the engine's group that kills the group when the runner exits. No engine runs
the user's hooks: Claude Code gets no setting source, Codex has its `hooks` feature off, OpenCode a private
configuration, and Grok its Claude Code and Cursor compatibility off (`GROK_CLAUDE_*_ENABLED=0`,
`GROK_CURSOR_*_ENABLED=0`): by default Grok runs the `SessionEnd` hooks of `~/.claude/settings.json` as a
descendant of the daemon, and a hook that stops its caller's shells took the daemon down.

Calls that wait for a turn (`harness_stop`, `harness_interrupt`, `harness_delete`, `harness_steer`, `harness_interrupt_agent`) or
run a program (`harness_models`, `harness_account`, `harness_catalog`, `harness_changes`) are answered when they end, behind
none of the client's other calls. This also applies to the file reads below. The others are answered in their order.

`harness_start` is answered once its session is there. Git may take long to make the worktree of a large repository
(`src/daemon/making.rs`): only what is asked of that session waits meanwhile, a second start of it included, and finds it
there. Its Stop interrupts the first turn then. Two calls do not wait: `harness_changes` answers `state: "starting"`, and
`harness_delete` ends Git, removes what it had made and has the start refused, as the end of the daemon does.
`server_shutdown` is refused as while a turn runs.

**Stop.** At any moment before the engine has its message (the client's MCP servers asked, the sandbox checked, the engine
prepared), the turn ends as interrupted, with no error: nothing was asked of the model. What prepares an engine and does not
end by itself within 3 s is ended.

### Reach a machine over SSH

`orcharness-bash attach --data <dir>` is what a client runs through `ssh`, as `orcharness-kernel-server attach`
([`docs/agents/remote-hosts.md`](../docs/agents/remote-hosts.md)): it joins its standard streams to the socket of the
daemon of `<dir>`, and first starts that daemon when none answers (15 s at most). The lines are those of the socket.

```sh
ssh -T <host> <folder of the package>/bin/orcharness-bash attach --data ~/.orcharness/bash
```

- **One daemon** per directory, however many clients come at once, in a session of its own: neither the end of `attach`
  nor a cut of the link ends it, nor any turn. A client that comes back calls `subscribe`, then `harness_transcript`.
  A daemon runs until it is asked to stop.
- **Private.** The directory is 0700, the socket and the log (`<dir>/orcharness-kerneld.log`) 0600. No port is opened. A
  directory that holds anything else is refused before anything is written there, and a daemon that cannot start has its
  reason on the standard error of `attach`.
- **Engines.** The daemon it starts gets the `PATH` of the account's login shell (`$SHELL -ilc`, 5 s at most) before its
  own: `ssh` runs a command without the profile, where `~/.local/bin` is. `ORCHARNESS_KERNEL_NO_LOGIN_SHELL=1` keeps the
  `PATH` as it is.
- **A slow link** is not cut. The daemon leaves a client that takes nothing for 500 ms, since it writes events under the
  lock of every session; `attach` reads at once and keeps what the link has not taken, up to 64 MiB. Past that, the
  daemon leaves it as any other.
- **End of the client's input.** What it already asked is still answered, for 30 s at most, then `attach` ends.
- **Update.** `attach` reaches the daemon that runs, which may be older than the program. `server_version` answers what
  its `--version` printed, and `harness_status` its `buildId`. `server_shutdown_for_update` (or `server_shutdown`) ends
  it, and the next `attach` starts the new one, even at once; while a turn runs, it is refused (`Bash still has a running
  turn`) and nothing changes.

`--version`, `--rpc-protocol` and `--harness-id` read and write nothing: a client can run them on a file it has just copied.

**A message whose answer was lost.** With `idempotencyProtocol: 1` in `harness_status`, `harness_send` and
`harness_resume` take an `idempotencyKey`, 1 to 256 bytes of the client's choice
([Kernel](../docs/agents/message-queue.md)). The same key with the same request gives the same answer and starts no second
turn, while the turn runs, after it, and after a restart of the daemon: its digest is saved with the session before the turn
starts, on its `turn.started` event, and lives as long as the session. The same key with another request, or another
method, is refused. A refused message keeps no key, and may be sent again. If the daemon died before the engine started,
the message is in the thread with `Bash turn interrupted.`, and its key still starts nothing.

**A message bound to what its client read.** With `sendAdmissionProtocol: 1`, a keyed `harness_send` or `harness_resume`
takes `expectedTurn`, and `harness_send_admission {taskId, idempotencyKey}` says whether the session took the key: the rules
are [the Kernel's](../docs/agents/message-queue.md). Here an admitted message never waits: its key is saved with the start
of its turn, so `state` is always `started`.

**Taking a message back.** With `conversationHistoryProtocol: 1`, eligible Claude Code
sessions support [undo and redo with files kept](../docs/agents/bash-conversation-history.md).
Check the session revision before editing. The next message opens a fresh native conversation
from the remaining messages and requires `expectedConversationRevision`.
When `turnAttachmentsProtocol: 1` is announced, a client can retrieve a turn's verified files
with `harness_turn_attachments({taskId, turn})`. A message with attachments requires
`returnAttachments: true` for both undo and redo. Older clients can still edit text-only turns.

**A start that must happen once.** With `startAdmissionProtocol: 1`, `harness_start` takes an `idempotencyKey` too, for the
session and its first message together, and `harness_start_admission {idempotencyKey}` says what became of it: the names, states
(`starting`, `started`, `failed`, `interrupted`, `deleted`), limits (30 days, 10,000 keys, `knownSinceMs`) and refusals are
[the Kernel's](../docs/agents/start-admissions.md).

```
checks ──> admission on the disk ──> session, worktree ──> engine ──> `sent` on the disk ──> message
   │                  │                      │                │                │
key free         interrupted            interrupted      interrupted        started
```

- The admissions are in `<data>/start-admissions.json`, written and synchronized before anything of the session is there. Keys and
  requests are kept as digests (FNV-1a on 128 bits: they tell a mistake, not a forgery), and a deletion keeps those, the task's
  id, the time and `turnStarted`. A file that cannot be read admits nothing, and the refusal names it.
- `turnStarted` is read in the turn's journal: its process writes `sent` there, synchronized (`--admitted`), just before the
  message goes to the engine. Once it is there the message may have left, whatever happened next.
- A start that a check refuses leaves its key free and nothing of its session, with a key or without. One that the daemon died
  making is removed at the next start of the daemon, its worktree too.
- While Git makes the worktree, the key says `starting`. A session deleted then leaves it `deleted`, a daemon that ends
  `interrupted`, both with `turnStarted: false`. A Git that fails leaves it free.

**A start in a conversation of the CLI.** With `nativeImportProtocol: 1`, a keyed `harness_start` takes `nativeImport` and goes
on in a conversation held in the machine's own Claude Code or Codex, after `harness_native_import_check`. The original is never
written. The fields, refusals and guarantees are [the Kernel's](../docs/agents/native-import.md).

### Speak to a turn that runs

`harness_steer` gives a message to the turn that runs, `harness_interrupt_agent` ends one of its sub-agents. Names,
fields and statuses are the Kernel's (`rpc/src/session.rs`). Neither starts a turn, ends one, nor touches what a client
keeps in its queue.

| Call | Announced by | Answers |
|---|---|---|
| `harness_steer` `{taskId, expectedTurn, text}` | `steerProtocol: 1`, `steeringEngines` | `steered`; `unsupported`: this engine takes none; `unavailable`: that turn is over; `busy`: it could not go within two seconds; `rejected`: the engine refused it; `uncertain`: sent, outcome unknown |
| `harness_interrupt_agent` `{taskId, expectedTurn, agentId}` | `agentInterruptProtocol: 1` | `interrupted`; `not_running`: already over, or another turn; `unsupported`: its engine runs it itself. The last two with a `reason` |

`steeringEngines` holds `claude-bash` and `codex`. A message is text, 16 KiB at most, and goes even while a command or a
sub-agent works: the engine reads it once that call returns.

- Codex: `turn/steer` on the turn, whose answer decides the status.
- Claude Code: one more `user` line on its input, with the fields the Agent SDK writes there (`priority: "next"`,
  `client_composed: true`, a `uuid`). `steered` says that it was handed over. Claude Code reads it before its next request, or
  answers it in a turn of its own right after the first, which stays the same turn here: `queued_turn_count` and
  `user_message_uuids` of its results tell which. One that nothing confirms is said in the thread, and never sent again.
- Grok runs one request a process, OpenCode one message a run, and the Agent Client Protocol has no message for a turn that
  runs: `unsupported`.

The daemon asks the turn's process on a socket of its own (`--control-socket`, `src/agent/control.rs`), out of the sandbox's
reach. The journal of the session gets the Kernel's events (`turn.steer_requested`, `turn.steered`, `turn.steer_confirmed`,
`turn.steer_unconfirmed`, `turn.steer_refused`, `agent.interrupt_requested`). A run without that option, as the bench's, says
to its engine what it said before.

Only a sub-agent of `delegate` stops alone: its command and its background jobs end, its report says that the user stopped
it, and the others go on with the main agent. Those that Codex and Claude Code start themselves belong to their engine: they
end with the turn.

### Sub-agents that write in copies of the repository

By default the sub-agents of `delegate` work in the session's folder, together. One asked with `worktree: true` works in a
copy of its own (`src/copies.rs`): a detached Git worktree, as `--placement worktree` makes for a session, named
`<repository>.worktrees/bash-<session>-<n>`. Neither the project nor the session's folder changes until the main agent
integrates.

```
session's folder ──> commit on no branch ──> copy 1 ──> patch 1 ──┐
(uncommitted work     (HEAD when nothing  └─> copy 2 ──> patch 2 ──┴─> `git apply`, by the main agent,
 included)             is uncommitted)                                 or refused as a whole
```

- **Start.** The common base is the folder as it is when the main agent calls, uncommitted work included: its commands cannot
  commit, so a copy of `HEAD` alone would miss all that the session did. The user's index, branches and files are not touched.
  Not in a copy: what Git ignores (dependencies, build outputs), `.env` files that no commit holds, the repositories inside the
  folder and the content of submodules. Over 512 MiB of uncommitted files, the call is refused.
- **Rights.** Those of the session, no more: the same sandbox, proxy, cards and hidden `.env` files, but the copy is the only
  folder it writes in (the folder that matches the session's, when that lies beneath the repository), beside the run's
  temporary folder and package cache. It has no Docker, which acts in the project and beyond. The user's MCP servers stay under
  the user's rules, as they act outside any sandbox.
- **End.** The main agent gets, after each report, the path of the copy, the files changed there and a patch from the
  common base, which its sandbox reads (`<data>/<id>/copies`, read-only). It integrates with `git apply`: all of the patch or nothing, and
  in a conflict Git names the files. Files that several copies changed are named beforehand. A `.env` that the sub-agent made, or
  a file that Git ignores, is in no patch: it is named, and stays in the copy. Dependency and build folders aside
  (`changes::MADE_AGAIN`). A copy where nothing changed is removed at once.
- **Stop or crash.** The commands end with the turn and the copies stay, each named in the thread when its sub-agent starts. The next
  message gives the main agent what it had not read yet, once.
- **Removal.** `harness_delete` removes the copies whose work the session's folder holds (their patch comes off there as a whole),
  and so does the next call that asks for copies. Any other copy stays, and is told ([below](#what-a-deleted-session-leaves)).
- **The session's own engine.** Codex and Claude Code start sub-agents of their own, which work in the session's folder.
  `delegate` takes that engine too, for a copy alone (`worktree: true`), where the folder is in a Git repository. Claude Code's own tool has an
  `isolation` that would make a worktree and a branch in the user's project (`.claude/worktrees`), or work on another machine: a
  `PreToolUse` hook refuses it, answered while a command runs too, and sends the model to `delegate`. Codex 0.179's
  `spawn_agent` has nothing of the kind.
- **Refused**, before any sub-agent starts: Plan, which writes nothing; a folder in no Git repository (none is made) or in one
  without a commit; a repository that the session made itself, whose settings name programs that Git would run outside the sandbox.

### What a deleted session leaves

With `keptCopiesProtocol: 1` in `harness_status`, `harness_delete {taskId}` answers `null` when nothing stays, else what does:

```json
{"keptCopy": {"path": "/p.worktrees/bash-<session>-2", "code": "files", "files": ["app.py"],
              "reason": "the session's folder does not have its changes as they were made: app.py"},
 "keptCopies": [{"kind": "agent", "path": "/p.worktrees/bash-<session>-2", "code": "files", "files": ["app.py"], "reason": "…"},
                {"kind": "session", "path": "/p.worktrees/bash-<session>", "code": "files", "files": ["notes.txt", ".env"],
                 "reason": "it has uncommitted files: notes.txt; files that Git ignores: .env"}]}
```

`agent` is a sub-agent's copy, `session` the worktree the session worked in. `keptCopy` is the first one, in the form that the
Kernel gives for a variant (`orcharness_rpc::kept_copies`). `code` is `files`, `commits` (on no branch) or `unknown` (Git did not
say). What counts, for both: a file changed or added, one that Git ignores, a submodule with anything in its folder. Not what a
package manager or a build makes again: an ignored path with a folder of `changes::MADE_AGAIN` in it (`node_modules`,
`target`, `.venv`, `dist`…, the Kernel's list), or a `.DS_Store`. So a `.env` or a local database keeps the worktree, and
`node_modules/` alone does not. Files are named, 100 at most and 5 in the reason, and none is read. Two options, each for what its name says, remove them whatever they hold: `discardCopies: true`
and `discardWorktree: true`. They go with the session, or later: the same call on a session already deleted removes them,
and without an option gives the same answer again. `harness_kept_copies` lists what every deleted session left
(the same fields, with `taskId`, `project` and `deletedAtMs`), after a restart too; a copy that the user removed is no longer
there. The list (`<data>/kept`) holds paths, names of files and reasons, nothing of the conversation. Only a worktree that Bash made for that
session is ever removed.

### Browsing session files

With `taskFilesProtocol: 1` on macOS and Linux, a client can use
`harness_list_dir({taskId, path, forIndex?})` and `harness_read_file({taskId, path})`.
Use a relative path, or `""` for the root listing. This does not start an engine or add a tool.
Only the session's active folder is read, including its private scratch folder or worktree.
New sessions record its filesystem identity at creation. Replaced or missing folders, older
sessions without this record and filesystems without a folder creation time cannot be browsed.
A read never recreates a folder or falls back to the original checkout.

A listing returns up to 2,000 entries. Local `.gitignore` files set `ignored` (256 KiB each,
1 MiB total per request). No global Git configuration is loaded. Automatic discovery
(`forIndex: true`) leaves nested repositories unopened. Their names remain visible in the parent.
Links are listed but never followed. Files with multiple hard links, private environment files,
`.git` and the attachment store are excluded. Text previews stop at 1 MiB and tell the client
when truncated. Binary previews return no content.

With `verifiedSessionFolderProtocol: 1`, a desktop client that launched this daemon locally
can ask `harness_session_folder({taskId, verified: true})` before a manual terminal launch.
The reply gives the task ID, project origin, exact session folder, creation event sequence
and timestamp (`created`, `createdMs`), and the original directory identity
(`identity`, device:inode:birthNanoseconds). The client must match the creation event and
check the directory again locally without following links. Scratch sessions and unverified
folders are refused. An ordinary call still returns a path string, never a proof.
The RPC starts no process and grants no model or script permission.

### What a session changed

`harness_changes` tells what differs from the commit the session started from (`base`): the one its worktree was made at, or
`HEAD` at its first message for a session in the folder, noted in its record (`start`). So what it commits stays in view, after
a restart of the daemon too. The fields are the Kernel's; Bash has no checkpoint. The paths start from `repo`, the session's folder.
In a folder of the repository, what changed around it is not told, as for a Kernel session in place. An empty `base` is a repository without a
commit, or an empty folder, at the start: every file is new.

The folder is the user's too, and `HEAD` moves for other reasons than the session's commits. Git's own log of these moves (its
reflog) tells the commits made in this folder since the start from those that came from elsewhere, and the base is the last of
the latter below `HEAD` (`src/changes/base.rs`):

| Since the start | `base` | `truncated` |
| --- | --- | --- |
| Commits, amended or reverted, on this branch or on one merged back | the start | no |
| `git pull`, by a fast-forward, a merge or a rebase | the last commit pulled: the work of others is not shown | no |
| The start amended, or squashed with what came before it | the start | no |
| The branch rebased on the work of others | the new copy of the start | if that copy differs |
| Another branch checked out | its tip when it was, or the start once back | no |
| A pull that brings the session's own commits back (its pull request merged) | the last commit pulled | yes |
| A merge of a branch that left the project before the session began | `HEAD` | yes |
| The start gone (`git gc` after an amend), no reflog, a program that writes words of its own there | `HEAD` | yes |
| A repository made since, in a folder that had files | `HEAD` | yes |

`truncated: true` says that the list is not whole: with `HEAD` as the base, it holds what is not committed, as it did before
Bash kept the start. A session older than that keeps this form, unless it has a worktree, whose commit was kept. Commits that
the user, or another session, makes in the same folder are not told apart from the session's, as their uncommitted files are not.
A commit that was squashed or picked from someone else's is one made here.

Git reads these files on the host. A task may write the settings of a repository that it makes, in the folder or in that of a
submodule, and those name programs. To check them and then run Git would leave a task that writes them again and again the time
to win: they are read once, what names no program is kept in a private folder of the daemon's data (`git/`) while Git runs, and
`GIT_COMMON_DIR` leads Git there (`changes::settings`). Submodules are compared by their commit and never entered, hooks, external
diffs and text conversions are off, and a missing object is not fetched. The filters of the user's own settings run as usual,
and so do git-lfs and git-crypt, by their name, which set themselves up in a repository. Any other one set in the repository
alone does not: its files may show as changed.

### Comparing an individual Bash turn

A local Bash client can ask for `measureTurnChanges: true` on a start, send or resume when the daemon
advertises `turnChangesProtocol: 1`. The daemon compares the visible files of the verified session
folder immediately before and after the turn. Other writes to that folder during the turn count too.
Later edits stay out. This is a read-only comparison. It cannot restore files or create a copy.

For a session with a project, `harness_changes` can include `turnChanges`. Its `available` list names
visible physical turn numbers in ascending order. Its `latest` names the last visible finished turn,
even if that turn has no measurement. Pass the session's `taskId`, the reported `created` and
`createdMs`, and an available `turn` to `harness_turn_changes`. The daemon rechecks the session, the
folder identity and the turn's visibility. Undo hides a measurement. Redo can reveal it while it lasts.

At most four measurements can run together. Each observation has a 750 ms budget, including Git
reads and, at the end of a turn, the comparison. A timeout releases the turn, stops the active Git
read and discards late results. A filesystem read that has yet to return still occupies its slot.

The inventory is limited to 4,096 paths and 1 MiB of names. Under the same settings as the session
diff, Git supplies tracked and unignored names. The initial inventory also records ignored names,
collapsing whole directories. The reader skips private names, attachments and nested repositories.
It refuses to follow links and reads at most 8 MiB of file contents. A file that merely becomes
visible after an ignore rule changes does not count as a new file. Its prior contents are unknown.

An incomplete inventory, a refused or interrupted turn, or an oversized reply can leave the turn
without a measurement. The reply carries at most 200 files and 20,000 lines in 2 MiB. `omitted`
counts paths that could not be compared or shown. These paths may be unchanged.

Measurements stay in memory until eviction, session deletion or daemon shutdown. The daemon keeps
up to 20 per session and 96 in total, within a 16 MiB budget for reports. It never substitutes a
different turn or the current working tree for a missing measurement.

### macOS

The daemon and `run` work on macOS with the Seatbelt sandbox (`sandbox-exec`, present on every Mac),
the default there. Claude Code keeps its macOS login in the keychain under the account `$USER`: the
harness gives `claude` (and `claude auth status`) the `USER` variable on macOS and nothing more; Codex and
Grok read and renew `~/.codex/auth.json` (through a link) and `~/.grok/auth.json` (`GROK_AUTH_PATH`) as on Linux; OpenCode 2.x keeps its login in
`~/.local/share/opencode/opencode.db` and its configuration in `~/.config/opencode` on macOS too (nothing under
`~/Library`). None of these ever reaches the sandbox (the whole home is denied, and a login folder set outside
it with `XDG_DATA_HOME` or `XDG_CONFIG_HOME` is refused). OpenCode's MCP port on `127.0.0.1` is not reachable
from the sandbox of its run, which refuses it by name, and the proxy forwards to no loopback host. A graphical
app started from the Finder has a short `PATH`: pass the engines' folder (`/opt/homebrew/bin` for OpenCode)
in `PATH` or `ORCHARNESS_BASH_OPENCODE`.

What the macOS sandbox guarantees, as bwrap does: the project folder is the only writable host path, with a daemon
session's package cache (`<data>/<id>/cache`, `--cache`) (read-only in Plan, which has no cache); everything else of the user is unreadable, contents and metadata (`/Users`, so
`$HOME` with `~/.claude`, `~/.codex`, `~/.grok`, `~/.ssh`; the per-user temporary folders; `/private/tmp`;
`/Volumes`; `$HOME` and the account's home wherever they lie), except the project, the skills folder and the
kept outputs and, for a linked Git worktree, the `.git` of its repository (read-only) and two private folders of the run given as `$TMPDIR` and `$HOME`; existing `.env`
files are neither readable nor writable, Git metadata is read-only, and the folders between the project and
them cannot be renamed (no way to carry a `.env` out of its rule); the network is the egress proxy's
relay on `127.0.0.1` and, except in Plan, the session's own servers (see below): no other TCP, no UDP,
no DNS; no keychain, no
preferences daemon, no pasteboard (Mach services are denied but the user database, certificate checks,
notifications, the system log and file events, which never tell of a folder that cannot be read); signals and process inspection reach only the session's own processes
(`ps` cannot read the engine CLI's arguments or environment); background processes outlive their call, and
the Stop or the end of the task kills the running command and the background jobs.

A command can start servers and reach them, from the same command or a later one of the turn: TCP on
this Mac's addresses (Seatbelt has no private loopback), and Unix sockets beneath the project, `$TMPDIR` and
`$HOME`. Plan has neither. Closed to it, on every address of the Mac:

- the TCP ports that programs listened on when the session opened: the user's databases and
  servers, other harnesses, engines. To reach one fails with `Operation not permitted`, to listen on one with
  `Address already in use`. The daemon reads them once per session (`netstat`), keeps them with it
  and gives them to each turn, so that a container started by the agent stays reachable in the next turns;
  `run` alone reads them at its start. The journal's `start` line lists them (`loopback.taken_ports`);
- every host Unix socket, Docker's included, and those that a host service holds in the project when the
  turn starts. A socket file that nobody holds any more can be used again.

Nothing documents how Seatbelt weighs a refused port against the rule that opens the others, and only one pair of
forms held in the measurements (`src/seatbelt.rs`, `loopback`). So `sandbox-init` tries every closed port
before the first command. If one can be reached, or the list cannot be read, the session has no localhost
at all, and the system prompt and the `start` line (`loopback.closed`) say why.

`localhost`, `127.0.0.1` and `::1` are in `NO_PROXY`, unless `--secret` or `--allow-host` names one of them: the
proxy then serves them. `NODE_USE_ENV_PROXY=1` makes Node's own `fetch` follow the proxy; it is set for Node 24 and
newer, since older ones print a warning at every start.

Scripts in a folder of the run come first in the PATH (`sandbox::install`): this binary's `mcp` and
`docker` when the session has them, and under Seatbelt two more. `nohup`: the system's asks to leave the login
session, which the sandbox refuses, and then runs nothing. `git` starts Xcode's own when it would be
`/usr/bin/git`, which otherwise spends a second asking Xcode where Git is, in each turn, and prints two lines of noise.

Package managers see the run's private temporary folder as `XDG_RUNTIME_DIR`, so pnpm 12
can create its per-user store locks. The run's private pnpm preferences default to
`node_modules/.pnpm-store` in the project. Later turns can add packages to that same
installation even though the sandbox home changes. Project settings and explicit
store paths take precedence. Bash searches only absolute PATH directories visible
inside Seatbelt. Install the tools in a readable location such as `/opt/homebrew/bin`.
The session does not inherit personal npm credentials or a user-wide package cache. A daemon session keeps
its own, `cache` in its private data (`--cache`): npm, pnpm's metadata, Bun and pip find there what an
earlier turn downloaded. It is checked as the other folders the sandbox gets (never the home, a login, nor in or
above the project), and Plan, which writes nothing, gets none. It is removed when the session closes and when the
daemon starts. `NPM_CONFIG_UPDATE_NOTIFIER`
is `false`: npm would announce its new version in each turn, whose home is new.
The package manager still enforces the project's policy for dependency build scripts.

Where Seatbelt differs from bwrap:

- no pid, network or mount namespace: paths are the host's; `/tmp` is not writable (use `$TMPDIR`); there is
  no `/run/lh` (kept outputs are under the run's folder); the system (`/usr`, `/opt`, `/Applications`,
  `/Library`...) is readable as a whole, not only `/usr /bin /sbin /lib* /etc /opt`;
- a denied path fails with `Operation not permitted`, where bwrap shows an empty folder or an empty `.env`;
- the loopback is the Mac's. Its other programs can reach a server that a command starts and, when it
  listens on every address (`0.0.0.0`, Node's default), so can the machines of the local network, as with a
  plain shell. A service that the user starts after the session opened can be reached by its commands. An
  IPv4 address written as IPv6 (`::ffff:127.0.0.1`, the JVM's habit) is refused;
- processes are ended through their process groups, killed from the host: a process that leaves its group
  (`setsid`, `setpgid`) outlives the Stop and the end of the task, where bwrap's pid namespace takes it;
- no cgroup limits on CPU, memory or tasks, and no 1 GiB cap on the temporary folder;
- in Plan, a here-document fails unless the command first enters `$TMPDIR`: Apple's bash writes it in the
  current folder when `/tmp` is closed;
- a setuid program (`/bin/ps`) cannot run; `--editable-context` stays bwrap only.

### What a task made is its own

The `.env` files and Git metadata that are in the project when a session opens are kept from its task: masked, and
read-only. What appears while a turn runs is the task's (`src/guards.rs`): the next turns read and change its `.env`,
commit in the repository it made, move or delete its folder. The daemon passes every run of the session the same file,
`created.json` in the session's private data, which the run reads when it starts and rewrites when it ends.

- A `.env` of the task whose content is not what the last turn left is protected from then on: the user may have put
  real keys in it. So is a `.git` that is no longer the same folder, and a `.env` over 1 MiB, never read to compare.
- A file that anyone creates while a turn runs counts as the task's: nothing tells who wrote it. Not in Plan, which
  writes nothing: a Plan turn keeps only what the task owned, unchanged.
- A runner killed before it could write the list leaves the files of that turn protected.
- A run started without the daemon has no such list: everything there at its start is protected.

### Use the Bash harness in orcli on Linux

Point `ORCLI_BASH_HARNESS` at a local executable and choose `--harness bash`.
The comparison uses the installed engine's existing sign-in. Commands stay inside Bubblewrap.

```sh
export ORCLI_BASH_HARNESS=/absolute/path/to/orcharness-bash
orcli --harness bash --mode plan -p "Inspect this project and propose a plan"
orcli --harness bash --mode auto
orcli --harness bash --yolo
orcli --harness bash --engine codex --mode auto
orcli --harness bash --engine grok --mode auto
orcli --harness bash doctor
```

- **Plan** mounts the project read-only and blocks the network of commands.
- **Auto** is the default. Bash can write in the project and reach the public package registries.
  Any other public HTTPS host on port 443 requires an approval, except when Claude Code's auto mode judged the
  command in a turn a person attends: it then connects without a card, as in T3 Code. An unattended `-p` run denies
  the request.
- **YOLO** allows project writes with the default network block and no approval cards.
  `--mode full` is the equivalent spelling.

Orcli uses a dedicated Bash data directory. It receives command starts and bounded output previews
when they are journaled and can read them again through the transcript after reconnecting. `--placement
worktree` writes into a detached sibling worktree. The diff shows [what the session changed](#what-a-session-changed), its commits included.
With Codex and Claude Code, a session may start sub-agents (`--subagents`, `subagentsProtocol` 1), and with every engine
some on any other (`--delegate`): the transcript tells each one in `agent` blocks (`started`, `message`, `cell`, `output`, `finished`) under a `delegate` call, as the Kernel does.
Each has the session's rights, in a sandbox of its own (and [a copy of the repository](#sub-agents-that-write-in-copies-of-the-repository) when asked), and asks its cards in the session; all of them end with the turn, on its Stop too, and
their requests and commands count in it. The provider's web search needs no card, unlike a host reached by a command, and works in every mode, Plan included.
A session started with `offline: true` (`offlineSessionProtocol` 1) has neither, no `delegate`, no MCP server and no skill of the project: see [offline sessions](../docs/agents/offline-sessions.md).

On a machine whose administrator set rules, the daemon refuses what they do not allow before it keeps a message, and each `run` checks its own command line. Under rules that ask for an audit log, a `run` by hand needs `--audit <dir>`: see [rules of an organization](../docs/agents/org-policy.md).
Its commands read the repository that the worktree belongs to, so `git status`, `diff` and `log` work there. That
repository stays read-only, as `.git` is in folder mode, and is opened only if it names the worktree back.
`harness_delete` (`deleteProtocol`) stops a session's turn, then removes its record, the folder or worktree made for
it, its sub-agents' copies and what Claude Code kept of its conversation. Since `deleteProtocol` 2, a worktree with uncommitted files or with
commits on no branch stays, and so does a copy whose work the session's folder does not hold: [the answer says which](#what-a-deleted-session-leaves). The project is never touched. OpenCode keeps its own sessions, which stay.
In folder mode a directory outside Git has an empty diff. A missing folder and a repository
with unreadable or damaged Git metadata still report their respective errors.
Bubblewrap masks existing `.env` files and mounts existing Git metadata read-only. Where the Linux user
manager is available, a scope caps CPU, memory and tasks, and the sandbox's `/tmp` is capped at 1 GiB.
For a comparison, use
separate directories with identical starting files, prompts, models and effort.
The [comparison bench](bench/README.md) defines the verifier and usage measurements.

After replacing the local binary, use `orcli --harness bash call server_shutdown`
between turns to load the new binary on the next launch.

### Measurement and context options

- The meter (Freehand's third pillar, on by default on every engine; `--no-meter` is the ablation; off in a daemon's
  sessions, whose user reads the usage from the journal and never from this line, which pushed the model to do less) adds one line,
  in Freehand's format, to the first tool result of each request:
  `[harness] turn 3 | context 12345 / 272000 tokens | total in 40000 (cached 30000) out 900 | $0.0123 | 1.5 min elapsed`.
  `context` is the prompt of the latest request the engine reported (input, cache read and write), `/ window` the
  engine's context window when it says it (Codex, Grok; Claude Code only at the end of its session, OpenCode never),
  `total in` the run's prompt tokens with the cached part, `out` its output tokens. The cost is the provider's when it
  reports one (Grok, OpenCode), else the benchmark's fixed tariff for the model (Claude models only); a request with
  neither leaves the cost out of the line, never guessed (Codex reports none). An engine that reports a request's usage
  after its tool call (Codex sometimes, OpenCode always) shows the previous request's context on that call. The
  `summary.meter` field gives the same figures at the end, with Claude Code's own cost when its result has one.
- For disposable profiles, start the daemon with `ORCHARNESS_MASK_HOST=1`.
  The existing tool and journal masker also removes literal and JSON-escaped
  host values from the environment (`HOME`, `USERPROFILE`, `USER`, `LOGNAME`,
  `USERNAME`, `NAME`, `EMAIL`, Git author and committer names and emails).
  This includes the owner in a detailed file listing. It cannot recognize
  identities absent from the environment or arbitrary transformations.
  Keep prompts, project paths and file contents synthetic.
  The optional boolean `harness_status.hostIdentityMasked` reports the
  running host’s setting. Inser enables it when starting a new process
  unless the host explicitly sets `ORCHARNESS_MASK_HOST=0`. Standalone
  invocations keep their existing default. Attaching to a running service
  does not change its environment. A short login can also match part of
  an unrelated word.
- By default (PRD 07), a masked copy of truncated outputs is kept in the run's temporary folder,
  up to 64 MiB in total; `--no-keep-outputs` removes it. The result gives the path of the copy when it is reachable. Bash can read it
  under `/run/lh/outputs` with bwrap (read only) and change it with Docker or under `--backend api --sandbox none`.
  The capture keeps up to 2 MiB of raw bytes (head and tail). The copy states the bytes lost
  and flags an interrupted capture. In Docker, the masked bytes go through stdin to a folder
  under `/tmp` created in the container. Cleanup targets the identified copies and removes the folder
  when it is empty. On a forced stop, the folder or the partial copy can remain until the
  container is removed.
- `--editable-context` (API and bwrap) exposes the exchanges already finished in `/run/lh/context.json`.
  Writing to the same file removes a complete successful pair or summarizes the text of a successful
  result. Identifiers, errors, refusals, the current turn, the initial task and the system stay
  intact. An invalid edit keeps the previous history, reports the rejection in the result and publishes
  a valid file again for the next turn. Beyond 16 MiB, the file holds `null`.
- `--trace` writes the masked API request as one `request_trace` line per turn. To
  rebuild it, keep the first `keep` messages of the previous request, add `append` and
  put the whole in `frame.messages`. With Claude Code, `sdk_tool_result` holds the masked tool result
  sent to the CLI, which handles its own requests to the model and the persistence of the session.
- `--cache-history` (API, cache on) puts a cache point on the last three eligible user messages,
  tool results included, besides the system. The cache keeps the lifetime set by `--cache-ttl`.
- `--no-python-rule` removes the Python instruction on integers of more than 4,300 digits from the system prompt.
  The benchmark can then isolate the effect of that rule alone.

Stable prefix (PRD 06): the system prompt (instructions, `AGENTS.md`, skills index with paths
relative to the workdir) holds no data specific to the run. Its last section, on the network, depends on the
mode and has one more line under Seatbelt. The first user message of a
new session, the same on every engine, opens with Freehand's environment lines, then the task:

```
<environment>
cwd: /path/to/project
os: macOS 26.6 (aarch64)
shell: bash (each command runs in a fresh bash -c)
date: 2026-12-14 (UTC)
git repository: /path/to/project
skills directory: /path/to/skills
</environment>

<task>
```

`os` is the host's system (its version read from the system, never assumed; with `docker`, the
container's kernel), `git repository` the nearest folder at or above the workdir holding `.git`, and
`skills directory` appears only when it is outside the workdir. A session the engine continues
(`--resume`, a Codex thread, an OpenCode session, a Grok history) gets the task alone. Two runs on two
workdirs with the same content therefore share the cache from the first turn. Api backend: `cache_control` carries `"ttl": "1h"` only
with `--cache-ttl 1h`, and a `start` line (`backend`, `model`, `cache_ttl`) opens the journal.

A daemon session has the user's own skills (`~/.claude/skills` for Claude, `~/.agents/skills` and `~/.codex/skills` for
the other engines, then `~/.config/orcharness/skills`; the first that takes a name wins). They are copied, without hidden
files nor links, into the session's private data before each turn (`src/skills.rs`): the sandbox reads that copy and never
the folders that hold the logins.

Those somebody else wrote come through the Kernel beside this harness, which says what the user agreed to: the skills of a
project they trust (`.agents/skills`, `.claude/skills`), which take a name before theirs, and those of the
[extensions](../docs/agents/extensions.md), which never do. The daemon asks for them ahead of each turn (`mcpRequest`, op
`skills`), copies each file whose digest is right, and erases them when the turn ends. Without that answer, a project's skills
are not loaded, and the thread says so. `/skill:name text` gives the model a skill or a command with the message; one marked
`disable-model-invocation: true` is in no index. `harness_catalog` lists them all. See
[PRD 10](docs/prd/10-skills-of-others.md).

A daemon session also gives the model the instructions its user wrote, with Kernel's precedence
([project rules](../docs/agents/project-rules.md), `src/rules.rs`), as `--user-rules` does for a single run:

- the user's file, first: `$CLAUDE_CONFIG_DIR/CLAUDE.md` (else `~/.claude/CLAUDE.md`) for Claude,
  `AGENTS.override.md`, else `AGENTS.md`, of `$CODEX_HOME` (else `~/.codex`) for Codex; without it, and for the other
  engines, `$XDG_CONFIG_HOME/orcharness/AGENTS.md` (else `~/.config/orcharness/AGENTS.md`). One that is there but does
  not read refuses the message, with its path. These files are read on the host, never in the sandbox; the logins
  beside them are never read;
- then the project's: Claude reads `CLAUDE.md` and `CLAUDE.local.md` in place of `AGENTS.md`, unless they include it
  (`@AGENTS.md`, `@./AGENTS.md`, as Kernel reads an include: outside code); Codex reads `AGENTS.override.md` in place
  of `AGENTS.md`; a file that is alone serves every engine.

Each is cut at 32 KiB, and says so, but `AGENTS.md`, given whole as before. Unlike Kernel, only the session's folder is
read, not its parents, and no other `@path` is followed: the model can read those of the project with `cat`. Without
the flag, as on the bench, the system prompt holds the workdir's `AGENTS.md` alone, the same to the byte. `rules_bytes`
on the journal's `start` line is what this part adds.

With the flag the prompt is a session's: it does not ask for as few calls as possible (a model asked so put a whole
project in two calls of 70k and 30k characters, a quarter of T3 Code's code for the same request). In Auto, localhost
is not mentioned: it works, and only a Seatbelt session where it does not says so, with the reason; a sandbox without
approvals says it has no network beyond localhost. Seatbelt also says that `/tmp` is not writable and that `ps` sees no
process. Without
it, the bench's prompt is a161c85's to the byte, on every sandbox (test `a_bench_prompt_is_a161c85_s_to_the_byte`).

For an attended session whose first turn uses Claude Code, the daemon asks that CLI and login for a
short title with `claude-haiku-5-5` in parallel with the turn. The title is optional in `session.json`
and appears as `title` in `subscribe` task views. Once saved, the daemon journals `task.title_set` and
sends `sessionMetadataChanged` with `taskId`, `seq`, and `title`. Failures journal
`task.title_generation_failed` without changing the displayed title or the turn's status. Reported
usage contributes to the session total without updating the last-request context. The title request
has a 30-second limit and is cancelled on Stop or daemon shutdown.

A daemon session may have no project (`repo` empty or absent, `noProjectProtocol: 1` in `harness_status`): it works in
its own folder, `<data>/scratch/<id>`. With its package cache (`<data>/<id>/cache`, except in Plan), that is all of the
data its sandbox opens.

### What a message carries

`composerProtocol: 1` in `harness_status`: `harness_start`, `harness_resume` and `harness_send` take, beside `consigne`,
`model`, `effort` and `permissionMode`:

- `attachments` (`[{name, content}]`, base64 `data:` URLs, 20 files and 64 MiB at most): written in
  `.orcharness-attachments` of the session's folder, which ignores itself, and listed after the text as Kernel does
  (`src/attachments.rs`). The model reads them with bash, and the images with `view_media`.
- `fast`: the model's fast tier for this message, never kept by omission. Claude Code gets its `fastMode` setting, Codex
  its `serviceTier`.
- `account` with `accountHome` (Claude, Codex, Grok): the client's account and its folder (`CLAUDE_CONFIG_DIR`,
  `CODEX_HOME`, `GROK_HOME`), which Kernel gives (`harness_engine_account_home`): the CLI reads and renews its login
  there, the harness never does. `cli`, or no word of it in a new session, is the CLI's own login on the machine. An engine
  keeps a thread with its login: another account starts a new one from a handoff, as another engine does. Codex keeps its
  conversations beside the login; those of a session go when it is deleted, its database and its logs stay in the session's folder.

A failed turn is in the journal as `turn.failed`, with its `error`. When a window of the subscription is used up, and only
then, `refusal` says so as Kernel does (`{kind: "quota", limit, resetsAtMs}`, `src/refusal.rs`): the client decides of
another account or engine. The handoff it starts from keeps whole messages, the first one and the latest that fit
(96 KiB, 20 KiB for OpenCode), and says how many it leaves out. The new engine sees the
records as earlier turns of the same conversation. Historical tool results are untrusted
observations. They can answer a question about a previous step without rerunning it.

The session keeps its mode, model, effort, tier and account: the journal tells them (`task.created`,
`task.model_selected`), so that a client that starts again shows them.

Each Codex journal records the requested `service_tier` on `start` and any reported tier on
`assistant`. A missing tier is `null`. Unrecognized values are recorded as `unknown`.
The request's `input_tokens` exclude both `cache_read_tokens` and `cache_write_tokens`.
Codex does not report a write duration. Reasoning is already part of `output_tokens`.

### MCP servers

As in Freehand, MCP servers are reached from bash, by a command and not by a tool of the schema: `mcp list [server]`,
`mcp help <server> <tool>`, `mcp call <server> <tool> ['<json>' | -]` (`src/mcp.rs`). It exists only when the client
that started the daemon holds servers (`harness_mcp_serve`; `mcpProtocol: 1` in `harness_status`) and has some for the
session; the system prompt then names them, one paragraph.

The daemon starts no server and knows no configuration. The command asks the run's proxy, with its per-run credential;
the proxy journals the request and hands it to the daemon's socket, outside the sandbox; the daemon sends the client an
`mcpRequest` event (`id`, `request`), answered by `harness_mcp_reply` (`id`, `result` or `error`). `request` is the
parameters of Kernel's `harness_mcp_gateway`, which keeps the servers, their logins, the project's trust and the user's
permission rules. Servers run outside the sandbox, so each call is decided first, with the arguments that are sent:

| Mode | A rule `deny` | A rule `allow` | Otherwise |
|---|---|---|---|
| Auto | refused | called | a card (`bash.mcp`): once, for the turn or for the session |
| Plan | refused | called if the server marks the tool read-only | the same card, read-only tools only |
| YOLO | refused | called | called |

An image of a result is written to the run's own temporary folder and printed as `[image: <path>]`, which `view_media` opens.

A server that can run the project's code starts only once the user allowed that start (`bash.mcp.start`, once, YOLO asks
nothing): see [mcp-servers.md](../docs/agents/mcp-servers.md#the-start-of-a-server-that-can-run-the-projects-code).

A card goes away with the command that waits for it, after 15 minutes, or when the turn stops; a call in progress is
then cancelled and never replayed. The wait for the user is not the command's time.

### Additional folders

A session may read other folders than its project (`extraDirectories` with `rootAttribution: 1` of `harness_start`,
`run --folder <path>`, once each). Every command reads them, less their `.env` files, and none writes there. To change a
file, the agent types `<command> | put <path>`: the daemon shows a card that names the folder and the change, and writes
that one file if the user agrees and if it is still the one shown (`src/daemon/roots.rs`). `put` reads the whole new
content first, so `sed s/a/b/ f | put f` is safe; it refuses an empty input unless told `--empty`, a link, a file that may
hold a secret and anything of a Git directory. Such a session has no Docker, which would write there without a card. A
session without additional folders has neither the command nor a word about it in its prompt, so the bench measures the
same harness. The contract is in [session-placement.md](../docs/agents/session-placement.md#rights-folder-by-folder).

### Notes between sessions

The Kernel beside this harness may keep notes that the user approved. The daemon asks for them ahead of each turn, through
the client (`mcpRequest`, op `memory`), and gives them with the message; it keeps their ids only. In such a session the agent
may type `remember '<text>'` to propose one, which the user approves or refuses later: no card, nobody waited for. Without
such a Kernel, which is the default, there is neither the command nor a word about it. See
[PRD 09](docs/prd/09-notes-between-sessions.md) and [memory.md](../docs/agents/memory.md).

### Docker

An agent types `docker` as in any shell, anywhere in a command: `docker run -d ... && docker exec pg pg_isready`,
`docker build -t shop . | tail -5`, `docker compose up -d --wait`, `cat x.sql | docker exec -i pg psql`. The socket of
Docker stays closed to the sandbox. A `docker` command first in its PATH goes the way of `mcp`, by the run's proxy, to
the runner, which runs the machine's own Docker outside the sandbox (`src/docker.rs`): in the command's folder, with its
standard input, its output as it comes and its exit code. It exists when the machine has a `docker` in the PATH of the
harness. Programs that open the socket themselves (Testcontainers, `/usr/local/bin/docker` typed in full) stay refused.

**Docker gives this account's rights.** `docker run -v /Users/me:/h` reads and writes the whole home: Docker runs
outside the sandbox, as the account. `$HOME` in a command is expanded by the sandbox's shell first, so on macOS it names
the run's private folder, not the account's home.

In Auto with Claude Code, as in T3 Code, there is no card of ours when the client says that a person answers its cards
(`attended: true` in `harness_start`, `harness_send` or `harness_resume`, as orcli's window sends; `--attended` for a
run): Claude Code's own `auto` mode judges each `bash` call (`--permission-mode auto`, `bash` left out of
`--allowedTools`, as Kernel's bridge does for `run_code`), the one that runs Docker among them. A client that does not
say so, an older one included, keeps Docker's card. **So the agent can use Docker, and this account's rights, without the user being
asked, when that classifier allows the call.** When it asks, the user gets a `bash.command` card (`input`: `command`,
`folder`, `reason`; `once` or deny); when it refuses, the model reads why and the journal has `role: denied`, `source:
engine`. An account without that mode gets Claude Code's `default` mode (journaled as `permission_mode`): every call
runs as before, and Docker asks as with the other engines. A turn that nobody answers (`unattended: true` in
`harness_start`, `harness_send` or `harness_resume`, as orcli's print mode sends; `--unattended` for a run) refuses
Docker at once, whatever the classifier says.

With the other engines, the first `docker` command of a turn asks (`bash.docker`, `input`: `command`, `folder`,
`warning`, `allowForTurn`). The scope `once` is for that command, `turn` for all those of the turn; no answer lasts
longer. A refusal holds for the turn. The card goes away with its command, when the turn stops, or after 15 minutes: the
model then reads that nobody answered, not that the user refused. An answer that comes after its command left starts
nothing. Plan, YOLO and runs without a daemon have nobody to ask and refuse at once. `docker --version`, `docker
compose version` and `docker buildx version` alone ask nothing, from the same program as the rest.

What the answer covers is one program, on the user's own configuration:

- the `docker` found when the turn starts, never in a folder the task can write, and refused if it changed since;
- a clean environment: the user's home, Docker's own variables of the harness (`DOCKER_HOST`...), a PATH without the
  project's folders. The variables of the command's shell come too (Compose reads them: `PORT=4000 docker compose up`),
  but those that choose a program, a library or a destination (`src/docker.rs`, `passes`);
- `--config`, `--context`, `--host`, the TLS options and the variables that do the same are refused;
- the folder is the project's or beneath it.

Docker itself reads with the user's rights what the command names: a protected `.env` given to `--env-file` or loaded by
Compose, a build context. It lives as long as its command: the Stop or the end of the turn sends it `SIGTERM`, then
its group too (a plugin, a credential helper that outlives it), then `SIGKILL` to that group after three seconds.
What a Docker that exited by itself left in its group holding its output ends the same way, at the Stop or two
seconds after.
Only Docker's own options are read where Docker reads them: in `docker exec "$id" grep -i error log`, `-i` is grep's,
and the shell keeps its standard input. The command's standard input goes to Docker in these common forms only:
`-i` or `--interactive` (alone or among one-letter flags, `-it`), `--password-stdin`, `-f -` or `--file -`
(Compose, build), a `-` operand of `build`, `cp` and `import`, and `load`, `attach`, `login`, `prune`, `compose exec`,
`compose run` and `compose rm`. The options' arity is known for the common ones (build's `--pull` takes nothing,
run's `-a` takes a stream); this reading is best effort, not Docker's whole CLI, and another form gets no input. `--max-timeout` waits while a `docker` command of the call still runs, a first build or
pull for instance (its script marks it `$ORCHARNESS_JOB.docker.<pid>` before this binary starts, which can take seconds on a
busy machine). Its card is asked as an HTTPS host's
(`proxy::ask`), on the same socket, and the time it waits is not the command's. A container that runs detached stays, as after any shell. Each command is
in the run's journal before it starts (`role: proxy`, host `docker.orcharness.internal`, the command as `reason`).

### ACP agents

`--backend acp --agent <id>` (`src/acp.rs`) runs any agent of the [Agent Client Protocol](https://agentclientprotocol.com),
as an engine like the others: sessions, `delegate`, cards, Stop, Plan. The daemon lists those of the machine beside its own
engines (`src/engines.rs`, `src/acp_agents.rs`): the agents of the ACP registry whose program is in `PATH` and answers
`--version`, and those the user declares in `~/.config/orcharness/acp-agents.json` (`$XDG_CONFIG_HOME/orcharness/`), which
the Kernel reads too:

```json
{"agents": {"my-agent": {"name": "My agent", "command": "my-agent", "args": ["acp"],
  "env": {"MY_AGENT_TELEMETRY": "0"}, "inherit": ["MY_AGENT_API_KEY"], "login": [".my-agent/auth.json"]}}}
```

Only `command` is required. `inherit` names variables of the user's environment to pass on, `login` the files or folders of
the home that hold the sign-in. A mistake in one entry drops that entry, with its reason on stderr.

- What it sees: a home of its own under `<journal dir>/acp-<id>`, where `login` alone is linked (and on macOS
  `Library/Keychains`, where many of these programs keep their sign-in), and an empty working folder.
  Seatbelt or Bubblewrap hides the project and the user's home from its process. Its network is open.
- What it has: our `bash` (and `delegate`), through an MCP server on standard streams that relays to the harness.
- Its own tools are refused when it asks, cut when it does not, and it is told to go on with ours, three times, then the run
  stops (`tool_check`).
- Sessions: `session/load` when it announces it, else the conversation is given again with the next message.

### Comparison profile, turn 0 and the engines' own harness

Every journal's `start` line carries `profile`, what a comparison pairs runs on: `prompt_fnv1a64` (FNV-1a
of the harness's own prompt, before the project's `AGENTS.md`, skills and network note), `tools_fnv1a64` (the
tool definitions), `tools` (what the model sees, by the harness's names) and `flags` (meter, view_media,
background, kept outputs, Code Mode, Python rule, cache, output and time limits, `max_turns`, null for none).
Beside it: `system_bytes` and `system_fnv1a64` (the system prompt as built for this project), `environment` (the
environment lines the first message carried, null for a continued session) and `environment_bytes`,
`new_session`, `max_tool_calls`, `sandbox` and `engine_compaction`. Each meter line is journaled too (`meter`, with
its turn). The daemon's runs (inser, orcli) and the
bench's run the same profile (no request cap, view_media where the engine carries images; test
`the_daemon_runs_the_benchs_profile`) but a session's prompt words and its meter, off (21/12/2026); `bench/bench_results.py` refuses a report arm or a `repro` pair that mixes
profiles. The `summary` gives `first_request_input_tokens`, the prompt of the run's first request as the engine
counted it: the turn-0 size when `new_session` is true (otherwise it includes the session's history).

What each engine adds around the harness's prompt, and its automatic compaction (Freehand has none):

| Engine | Around the harness's prompt | Automatic compaction |
| --- | --- | --- |
| `claude` | replaced by `--system-prompt-file`; what Claude Code adds is not readable, only the turn-0 tokens | off (`DISABLE_AUTO_COMPACT=1`); a `compact_boundary` is journaled (`engine_compaction`) |
| `codex` | the model's own base instructions stay (their size: `engine_instructions_bytes` on `start`, from Codex's catalog); the harness's prompt goes as developer instructions | off (`model_auto_compact_token_limit` at its maximum, as orcharness-kernel's Codex engine); a `contextCompaction` item is journaled |
| `grok` | replaced by `--system-prompt-file`, plus the one-line agent profile and the answer schema | none: one request per process, the harness keeps the history |
| `opencode` | the agent's `system` replaces OpenCode's prompt; OpenCode adds its environment lines (not readable), and on OpenCode Zen the refused `read` definition | off (`compaction.auto` and `compaction.background` false); a compaction event is journaled |
| `api` | nothing | none |

### Backends (PRD 05)

A `Backend` trait (`src/agent.rs`) separates what depends on the provider from what is shared: running `bash`
(sandbox, proxy, truncation, limits), context, journal, secret masking.

- `claude` (default, `src/claude.rs`): orcharness-bash starts `claude` (`$ORCHARNESS_BASH_CLAUDE`, else the one on the `PATH`,
  made absolute from orcharness-bash's current folder: `claude` starts in the workdir, where a relative path
  would name another program, which would receive the token) on the host, in stream-json both ways, without any native tool (`--tools ""`), without settings, plugins, hooks,
  skills or Claude Code commands (`--setting-sources= --safe-mode --disable-slash-commands --strict-mcp-config`),
  with orcharness-bash's system prompt (`--system-prompt-file`, a file in the run's private folder: an
  `AGENTS.md` over 128 KiB would not fit in an argument). Never `--bare`, which forbids OAuth. The model sees one
  tool, `bash` (`mcp__lean__bash`), served by orcharness-bash as an MCP server of type `sdk` on the same stdio:
  each `tools/call` goes through the same `bash` as the other backend. `--subagents` and `--web-search` open `Agent` and
  `WebSearch` alone (`--tools`): a line with a `parent_tool_use_id` belongs to a sub-agent, whose `bash` calls run beside the
  others, and `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1` keeps them in the turn. Closed by default: if `system/init` lists another
  tool, the session stops before any call (code 1, stop `tool_check`), and a success without `system/init` is also
  `tool_check`; any other permission is refused
  (`denied` line), and any other control request too (`refused` line). `--max-tool-calls` counts the
  `tools/call` (the call over the limit is not run) and `--max-turns` the requests to the model (no limit by default,
  as orcharness-kernel): when set, it is passed to `claude`,
  which stops before the request over the limit (code 3), and orcharness-bash also interrupts the turn if it sees more requests
  (distinct message identifiers) than the limit; `--max-turns 0` does not start `claude`. `--max-tokens` becomes
  `CLAUDE_CODE_MAX_OUTPUT_TOKENS`, `--no-cache` `DISABLE_PROMPT_CACHING=1`, `--cache-ttl` `CLAUDE_CODE_PROMPT_CACHE_TTL` (always set,
  default `5m`; `1h` for a daemon session from the first message that comes more than five minutes after its last turn: that pause
  lost the cache whatever its life, a write costs 8 $/M instead of 5, and the next pauses no longer write the whole context
  again; on 586 real sessions, 3,231 $ against 4,284 $ at `5m` and 3,283 $ at `1h`), `--effort` `claude --effort`. Authentication: the host's login, or
  the token of `claude setup-token` in `CLAUDE_CODE_OAUTH_TOKEN`, passed to `claude` only (never in argv nor in the
  journal, masked everywhere). The environment of `claude` is emptied, then limited to `PATH HOME LANG TERM TMPDIR`,
  `DISABLE_AUTOUPDATER=1`, `CLAUDE_CODE_PROMPT_CACHE_TTL` and `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` (no fallback to another model after a
  refusal: the run stays on `--model`, like orcharness-kernel's Claude engine by default; except with
  `--refusal-fallback`, which sets `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` instead): no inherited
  `CLAUDE*` or `ANTHROPIC*` variable. `--sandbox none` is refused with this
  backend (bash would read `~/.claude`). If `claude` does not start, or makes no progress for 120 s before
  `system/init` then 30 min between two messages (a `keep_alive` is not progress; the delay restarts after
  each bash command), the session stops on `claude_error` (an `error` line with the phase, then `summary`).
  Writes to `claude` go through a separate thread: a `claude` that no longer reads its input does not block this
  delay. A `result` in error is `claude_error` only
  on a sign of a failure of the login, the account, the network or the service (`error` of an assistant message among
  `authentication_failed`, `billing_error`, `rate_limit`, `overloaded`, `server_error`; `api_error_status` 401,
  403, 429 or 5xx; text `API Error: 5..`, `Connection error`, `/login`); otherwise it is a model failure
  (`model_error`, an exceeded output limit for example), code 1. The line of a request is written as soon as its
  `message_start` arrives (`--include-partial-messages`: input and cache known before the first block, an attempt killed
  afterwards keeps the billed request), then rewritten (`assistant`, `message_delta`), with the same `message_id`, at
  each frame that changes its usage, before each of its commands if its text changed, and at its end: the
  last line of a `message_id` is authoritative, and the totals count it once.
- `api` (fallback, cargo feature `api`: `cargo build -p orcharness-bash --features api`): `POST /v1/messages` with
  `ANTHROPIC_API_KEY` (`x-api-key`). The client follows no redirect and accepts an `http://` base only toward the
  local loopback.

- `codex` uses the native app-server with the installed CLI's ChatGPT sign-in. Its dynamic tools (`bash`, and
  `view_media`, whose image goes back as an `inputImage`) run in the harness, and its session directory stores
  the native thread. Each model request is journaled once, from `thread/tokenUsage/updated`: Codex sends the
  thread's running `total`, so a request is the difference with the previous total (a repeated notification adds
  nothing; the total is kept next to the thread, so a resumed thread's first request is not charged with the earlier
  turns; a thread resumed without it falls back to Codex's `last`). `--max-turns` counts these requests and
  interrupts the turn past it. The turn has no overall deadline: Codex silent for 30 min ends it (the delay restarts
  at each message and after each tool call). Codex starting one of its own tools (`commandExecution`, `fileChange`,
  MCP, web search, sub-agents and the like) interrupts the turn and stops the run (`tool_check`). `--web-search` lets
  its search through, and `--subagents` its sub-agents: they need `multi_agent_v2_dynamic_tools` in `codex features list`
  (0.179 has it) and a model that runs them, which hands our `bash` to each. A sub-agent's native tool still stops the run.
- `grok` uses the installed Grok CLI's OAuth sign-in and a structured response that selects either one
  Bash action or a final answer. The harness keeps the conversation in its session directory. Each
  inference uses a profile with no native tools, so an engine resume cannot rediscover them.
- `opencode` (`src/opencode.rs`) runs `opencode run --standalone --format json --archived` per turn
  (`$ORCHARNESS_BASH_OPENCODE`, else `opencode` in an absolute `PATH` entry; OpenCode 2.4.5 or newer,
  validated on 2.4.5 (macOS) and 2.5.1 (Linux), an older version is refused). OpenCode drives the model with its own login and
  providers: `--model provider/model`, `--effort` becomes its variant (`provider/model#high`, sent as the
  provider's reasoning effort). The model's only tool is `bash` (`lean_bash`), which orcharness-bash serves
  as a Streamable HTTP MCP server on `127.0.0.1` with a bearer token of the run. `OPENCODE_CONFIG_CONTENT`
  denies every tool but `lean_bash` (a tool whose last matching rule denies `*` is not sent to the model),
  disables OpenCode's other agents and its title requests, and replaces OpenCode's system prompt with the
  harness's. OpenCode keeps its login and sessions in `$XDG_DATA_HOME/opencode` (default
  `~/.local/share/opencode`, sessions archived); its `HOME`, `TMPDIR`, configuration, state, cache and working
  folder are private to the Bash session (`<journal dir>/opencode`), so neither the user's OpenCode
  configuration (plugins, MCP servers, agents) nor the project's is read, and OpenCode never writes in the
  project. A call of another tool, refused or not, stops the run (`tool_check`). OpenCode names the session on
  the first turn and the next turns continue it (`--session`, kept in `<journal dir>/opencode/session`). Each
  step is one journaled request:
  input, output plus reasoning, cache read and written tokens, and its cost; OpenCode reports no context
  window. `harness_account` lists OpenCode's connections (`auth list`), `harness_models` its
  `provider/model` ids, OpenCode Zen's free `opencode/*` models included without a sign-in. Zen answers
  `provider.free-limit` (HTTP 429) to a request without a `read` tool definition, and to a session whose id
  OpenCode did not mint (measured on 2.4.5): for `opencode/*` models only, the rules keep `read` defined but
  allowed on a path that never exists (`/nonexistent-orcharness-bash-never/*`), so the model sees `read` and
  `lean_bash`, any `read` call is refused by OpenCode and stops the run, and the start line of the journal
  says `defined_tools: ["lean_bash","read"]`. That definition costs the first request about 200 tokens (an
  estimate from its size; Zen refuses the request without it, so it cannot be measured there): runs on Zen are
  transport-dependent. Other providers keep `lean_bash` alone. Sign in with `opencode auth login` (or
  `orcharness-bash login opencode`) for the other providers. Bubblewrap mounts none of OpenCode's folders, and
  a workdir containing them is refused.

### Use a local model with OpenCode

The optional file `$XDG_DATA_HOME/opencode/orcharness-local.json` (by default
`~/.local/share/opencode/orcharness-local.json`) selects one OpenAI-compatible service on
`http://127.0.0.1:<port>/v1`. Its settings are the only fields Bash forwards to its private
OpenCode profile. A minimal file for a local model looks like this.

```json
{"port":19279,"model":"qwen3-06b","context":8192,"output":512}
```

1. Start a trusted service on loopback. Reserve the port for that service. In your own OpenCode
   profile, configure the provider ID `orcharness-local` with that endpoint and model, using
   `aisdk:@ai-sdk/openai-compatible`. Connect it with `opencode auth login orcharness-local --standalone`.
   Use a credential dedicated to that local service. OpenCode keeps it in its login database.
2. Write the four fields above in the data directory of the same account. The file must have mode
   `0600` and a single link, and its directory must be owned by this user and writable only by them.
   The path must contain no symlinks. The port must be in 1024–65535 and the output limit below the
   context limit. Do not put keys, addresses or plugin settings in this file.
3. Select OpenCode. With no model named, Bash selects the declared model. You can also explicitly
   request `orcharness-local/qwen3-06b` or name a different provider. A missing login or invalid
   declaration stops a local request. To return to the ordinary OpenCode default, remove the opt-in
   file before starting a new session.

`--sandbox docker:[<user>@]<container>` (bench): each command becomes
`docker exec -i -e ORCHARNESS_BASH_EXEC=1 [-u <user>] -w <workdir> <container> timeout -s KILL <s> bash -c <command>`;
a model command goes there through the background wrapper described below (its log is in the container);
`--workdir` is a container path, as is `--skills-dir` (a relative path starts from the container's workdir),
and `AGENTS.md` and the skills index are read there by the same executor.
The container receives only the commands and the `ORCHARNESS_BASH_EXEC=1` marker (which lets the bench find and
stop a running command): no other variable, no proxy, no token, no binary. `--secret` and `--allow-host`
are refused there.

With `--sandbox bwrap`, a `--workdir` or a `--skills-dir` that is `$HOME`, contains it, lies inside
`~/.claude`, or contains `~/.claude` or one of its `.credentials*` files (after resolving links) is refused:
it would be mounted after the empty `$HOME` and would expose Claude Code's login. The same goes when `~/.claude` or a
`.credentials*` file leads, outside `$HOME`, under a system folder that bwrap always mounts (`/opt`, `/etc`...).
The check covers `$HOME` and the account's home directory (`getent passwd <uid>`, which Claude Code takes without
`$HOME`); if neither resolves, bwrap is refused (code 2).

- Context: short system prompt + the workdir's `AGENTS.md` (in a daemon session, the user's instructions too) + skills
  index (name, description, path).
  The system prompt asks to report a prompt injection seen in a tool result before
  continuing (a sentence taken from Claude Code's prompt); it only forbids narrating the current work.
  The body of a skill enters the context only if the model reads it with `cat`. These files are read on the
  host side, outside the sandbox: only when they are regular files that stay under the workdir (or under the
  skills folder) once symbolic links are resolved; an `AGENTS.md` linked to a host file is ignored.
- Prompt cache: cache points on the system block (tool + system) and on the last message.
- Default `bash` tool (PRD 07): `command` and `description` (a short sentence, journaled, never passed to the shell)
  are required; a call without one of them is refused. `async_after` (seconds, default `--timeout`, bounded
  between 1 and `--timeout`: the model can ask for less, not more; between 1 and `--max-timeout` with
  `--no-background`) replaces `timeout`.
- Execution: `bash -c` in the workdir, environment emptied except `PATH HOME USER LANG LC_ALL TERM TMPDIR`,
  output bounded during execution. A shell wrapper, inside the sandbox, starts the command in its own
  process group, output to a log under `$TMPDIR/lh-bg-<uid>/`:
  - finished before `async_after`: its log is returned then erased, and the result is that of a direct command
    (output, exit code);
  - still running: it goes on in the background and the call returns the output received so far, then
    ``[still running after 120s, in the background: pid <pid>, log <log>. Read it with `cat <log>.status; tail -c 4000 <log>`, stop it with `kill -- -<pid>`]``;
    `<log>.status`, a file of its own that no later writer of the log (a server the command started) pushes out,
    says `[still running]`, then `[exit code: <n>]`, or `[stopped by a signal]` once its group is gone without a
    status (the notice's `kill -- -<pid>`); a first cut of the log after the command ended, by such a writer, adds
    `[log cut at <n> bytes]` there. Code Mode returns it as `statusFile`, beside `log`;
  - its group is killed `--max-timeout` seconds after the start, unless one of its `docker` commands still
    runs, and its status is then `[killed after 600s: --max-timeout reached]` (only when that watcher killed it: the
    time the user takes to answer a card is not the command's);
  - a log is bounded to half of the run's remaining quota (64 MiB, shared with the output copies),
    reserved if the command moves to the background, and ends with `[log cut at <n> bytes]` in the 512 bytes left past
    the bound. What a command shows when it returns is never under 4 KiB, even once the quota is spent, and is not kept
    (the log is kept shorter only once that output is read); the read its notice gives fits within it, and in Code
    Mode a cut sets `truncated`. A direct output
    longer than this bound is cut the same way. The files that the command writes have no limit of their
    own. Each log is cut back twenty times a second, and after its command ends while a process it left
    (`server &` without a redirection) still writes there: by the sandbox's init in bwrap and Seatbelt (a
    runaway output reached 158 MiB between two cuts under load), elsewhere (`none`, Docker) by a loop in a
    process group of its own, which ends with the command's group and then erases the log of a finished command;
  - the groups left by a command (background, or `server &` of a finished command) are killed at the end
    of the task and at the Stop, and their logs erased at the end of the task (`none` and Docker through a `kill` in the
    sandbox; bwrap with the session).
  With `--no-background`, the process group is killed at the delay and the model reads it after the truncated output,
  with the maximum it can ask for (``[timed out after 120s: rerun with a larger `async_after`, up to 600s]``).
- Sandbox (PRD 02, `--sandbox bwrap`, default on Linux; macOS: `seatbelt`, see above): one bubblewrap session per run, with new
  user, mount, pid, net, ipc and uts namespaces. The root is an empty tmpfs: only `/usr /bin /sbin /lib*
  /etc /opt` come from the host, read only (no `/home`, `/srv`, `/var` or `/mnt`). The host's Unix sockets
  found under these mounts, under the workdir and under the skills folder when the sandbox is created are
  covered with `/dev/null`. Before each command, a socket bound later by the host (its network namespace, read
  in `/proc/self/net/unix`) under the workdir or the skills restarts the session, which covers it (background
  processes are lost); a socket created by the sandbox stays usable. Not covered: a socket bound later
  under a system folder, from another network namespace (a container), through a relative path, holding a
  space or going through a symbolic link; and between its appearance and the next command, it stays reachable.
  `/tmp` and `$HOME` are empty tmpfs (`TMPDIR=/tmp`); only the workdir is mounted writable (and the skills
  folder read only, when it lies elsewhere). A workdir equal to `$HOME` is refused in bwrap mode. **Limit**: a
  tool installed outside these folders (`~/.cargo/bin`, `/snap/bin`, `/nix/store`) cannot be found in the sandbox;
  install it in the workdir or under `/usr` / `/opt`. The binary runs inside the sandbox as `sandbox-init`: it runs the commands
  one by one and relays the sandbox's `127.0.0.1` port to the proxy's Unix socket (`http_proxy`, `https_proxy`,
  with a random identifier per run that the proxy requires). No other network egress. `bwrap` must be
  installed and user namespaces allowed: the harness checks it before the first API call and stops
  otherwise (code 1). If a command gets no answer within its `async_after` plus 35 s (30 s with `--no-background`, the user's answers
  to cards not counted), the session is killed and the
  next one starts a new session (background processes are lost). `--sandbox none` runs bash on the host, with the same proxy and the same tokens, but **without
  isolation** (for a harness already inside the task's container): bash runs as the same user and can
  read the environment of the process that started the harness, so no secret must be exported there.
- Secrets (PRD 02): `--secret GH_TOKEN=api.github.com` reads the value from `$GH_TOKEN`. At startup, the harness
  restarts itself without the API key or the secrets in its environment (values passed through a pipe, via a short
  relay process that avoids any blocking whatever their size). Inside the sandbox,
  `GH_TOKEN=LEAN_SECRET_GH_TOKEN`. The egress proxy (host side) replaces this token with the real value only
  in identification headers (`Authorization` and those whose name contains `key`, `token` or `secret`;
  never the URL, the body or other headers, which an API could store then send back under another encoding)
  of an `http://` request toward a host declared for that secret. It sends it over HTTPS (HTTP only toward a
  local loopback address), then puts the token back in place of the value in the response; a response compressed
  other than with gzip is refused (502), as is a response that holds a value in another form
  (case, reversed, hex, base64, URL or JSON escapes: `\/`, `\u` for `<>&` or for non-ASCII): the request went out, the journal records it `allowed`
  then `withheld`, and the sandbox receives only a 502. A secret value must be at least 8 bytes long (otherwise
  stop at startup, code 2): shorter, its encoded forms would blend with ordinary text. A partial
  copy of the value (a few characters) or another transformation is not detected. A body shorter
  than its `Content-Length` is refused (400) without being forwarded; `Expect: 100-continue` receives `100 Continue` once
  the headers are accepted. The proxy handles at most 64 connections at once (503 beyond, open tunnels
  included) and counts at most 512 MiB of bodies received across all connections (503 or 502 beyond); the copies
  made to put the tokens back can double or triple this peak.
  Toward a local loopback address, the proxy and the API client ignore `HTTP_PROXY`, `ALL_PROXY`, etc.: this
  cleartext traffic never goes through an external proxy. Two secret names where one is a prefix of the other are refused. The model therefore calls
  `http://api.github.com/...`; the system prompt tells it so. An HTTPS tunnel (`CONNECT`) cannot carry a
  secret. Tunnels require an `--allow-host` host, a registry of Auto, user approval, or the limited npm grant
  described above. Other requests are refused (403), like a token sent
  toward a host not declared for it. The API key stays on the host side: the loop calls the API, never the sandbox. The
  values are also masked (`[REDACTED]`) in outputs and in the journal, as defense in depth.
- JSONL journal: one `assistant` line per request to the model (input, output, cache read and written tokens, duration, stop
  reason; with `claude`, the usage of `message.usage` deduplicated by `message.id`, maximum field by field, one more
  line per `message_id` when it grows after the first, the last being authoritative, plus
  `cache_write_5m_tokens` / `cache_write_1h_tokens` when Claude Code gives them). With `claude`, a `start` line
  (backend, Claude Code version, model, identity type `apiKeySource`, tools of `system/init`, `cache_ttl`, `effort`) and a
  `result` line (usage, `modelUsage`, `num_turns`, `total_cost_usd`); the requests seen are raised, model by
  model, to `modelUsage` when it counts more, then, with a single model, to `usage` (the totals that
  `bench/bench_results.py` prices); a gap with the requests seen gives a `reconcile` line, and the
  `summary` keeps, field by field, the larger of the two totals. With `api`, the writes the API does not
  break down go to `cache_write_5m_tokens` or `cache_write_1h_tokens` depending on `--cache-ttl`, and the turn is opened
  before sending: a failed request is turn 1 of its `error` line as of the `summary`. An empty
  final answer uses a turn and counts its tokens. The same request can be sent again without running a
  tool again, up to three empty answers in a row (`empty_response`).
  Then
  one `tool` line per command (command, `description`, exit code, `async_after`, duration; `is_error` true if the delay
  was exceeded or the code differs from 0; a command moved to the background is not an error), one `proxy` line per proxy decision (method, host, port, `allowed` or `denied`, reason, names
  of the substituted secrets; never the path nor a value), written and flushed to the file before the request
  is sent (if that write fails, the request is not forwarded: 503), then a second
  `withheld` or `failed` line if the response is refused or in error (absent if the run ended
  in between); after the end of the run, the proxy accepts no more requests (503), only tunnels already
  open toward an `--allow-host` host go on until the process stops. A final `summary` line (with `proxy_denied`),
  also printed on stdout.
- Exit codes: 0 normal end, 3 turn or tool call limit reached, 2 invalid usage, 1 any other stop (API or Claude Code error, model failure `model_error`, model refusal without fallback `refusal`, `tool_check`, `max_tokens`, I/O error).

Checks (from the workspace root):

```sh
cargo fmt --all --check && cargo clippy -p orcharness-bash --all-targets -- -D warnings && cargo test -p orcharness-bash
cargo clippy -p orcharness-bash --all-targets --features api -- -D warnings && cargo test -p orcharness-bash --features api
```

To verify a real installation on macOS or Linux, put pnpm and Node 22 or newer on the
sandbox's PATH and sign in to Claude Code. The following **paid** test makes two real model
calls and installs Hono, then Zod, in a disposable project. It checks the proxy journal, model usage,
command result, lockfile and installed package.

```sh
cargo test -p orcharness-bash --test npm_registry -- --ignored
```

By default the tests do not call a real model. The `claude` backend is tested against `tests/fake_claude.py`, a fake
`claude -p` that replays stream-json (`tests/claude.rs`), and the `api` backend against a local HTTP server that imitates
the API (`tests/e2e.rs`, with `--features api`). The `opencode` backend is tested against `tests/fake_opencode.py`, a
fake `opencode run` that calls the harness's MCP server (`src/opencode/tests.rs`, platform-independent, `--sandbox none`
inside the test only); `ORCHARNESS_BASH_OPENCODE_REAL=<opencode>` also runs the real program against a local fake
model provider, with a private data home. The tests require the platform's sandbox, like the default
mode: `bwrap` and user namespaces on Linux, `sandbox-exec` on macOS (`tests/seatbelt.rs` checks its refusals;
`tests/stdio.rs` drives the `--stdio` transport on both, with fake Claude, Grok and OpenCode CLIs;
`tests/session.rs` what a session asks and keeps from one turn to the next, with a fake Docker;
`tests/socket.rs` the socket on both; `tests/attach.rs` the client that comes over SSH and `tests/starts.rs` the starts under a key, with a daemon killed at each
step, on both). Core budget (AGENTS.md, decision 1 of PRD 07): the loop, the bash tool and context loading,
that is `src/agent.rs`, `src/bash.rs` and `src/context.rs`, tests included, at most 1,500 lines. Out of budget:
`src/main.rs` (options), `src/sandbox.rs`, `src/proxy.rs`, `src/claude.rs`, `src/opencode.rs`, `src/api.rs` and `src/media.rs`.

```sh
wc -l bash/src/agent.rs bash/src/bash.rs bash/src/context.rs
```

Comparison bench with orcharness-kernel on Terminal-Bench (PRD 04, PRD 05): [`bench/README.md`](bench/README.md).

The PRDs are in `docs/prd/`.
Order: 00, 01, 02, 04 (benchmark), 05 (subscription backend); 03 (triggers) is optional for the comparison.
