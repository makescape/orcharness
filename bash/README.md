# orcharness-bash

A **minimal** agent harness prototype, in the style of Philipp Schmid (Google DeepMind, "I deleted 90% of my harness"),
built to be compared **on equal terms** with `orcharness-kernel` on Terminal-Bench.

- One tool exposed to the model: `bash`.
- Behavior lives in files: `AGENTS.md` + `skills/<name>/SKILL.md` (loaded on demand).
- Thin loop, JSONL journal, secrets never inside the sandbox (egress proxy).
- Native sign-in through Claude Code, Codex, Grok or OpenCode. Claude also has a direct API fallback.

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
claude auth login   # once: the login stays with Claude Code, orcharness-bash never reads ~/.claude
cargo run --release -p orcharness-bash -- run --task "Create hello.txt" --workdir /path/to/project \
  --max-turns 30 --journal /tmp/run.jsonl
```

The journal is a new file (never overwritten), and must be outside the workdir;
by default `./orcharness-bash-<unix timestamp>-<pid>.jsonl`, or in the temporary folder when the current folder
is inside the workdir. Its path is printed on stderr at startup.

Options: `--backend claude|codex|grok|opencode|api` (see below), `--task-file` (the task read from a file, out of the process list),
`--max-tool-calls` (bash commands run at most; the next one is not run and the run stops, code 3), `--model` (default `claude-opus-5-5`), `--max-tokens`, `--temperature` (api only), `--no-cache`,
`--cache-ttl 5m|1h` (prompt cache lifetime, default `5m`, written in the journal's `start` line),
`--effort <level>` (passed to the native engine, refused with `--backend api`),
`--max-output-bytes` (bash output kept, head + tail), `--timeout` (default `async_after`, in seconds, default 120),
`--max-timeout` (lifetime of a background command, and the cap of `async_after` with `--no-background`, default 600),
`--no-background` (ablation: a command is killed at `async_after` instead of moving to the background),
`--no-keep-outputs` (no full copy of cut outputs), `--no-view-media` (ablation: the model sees only `bash`;
Grok and OpenCode never get `view_media`, their transport carries no image), `--no-meter` (ablation: no meter
line), `--max-turns` (requests to the model, default: no limit),
`--skills-dir` (default `<workdir>/skills`), `--base-url` (api only, default `$ANTHROPIC_BASE_URL`),
`--sandbox bwrap|seatbelt|none|docker:<container>` (default: `bwrap` on Linux, `seatbelt` on macOS), `--secret NAME=host1,host2`, `--allow-host host1,host2` (see below).
Native sessions: `--session-id <uuid>` opens a session and `--resume <uuid>` continues it in a new process,
using the same session journal directory for Codex and Grok.
`--stop-file <path>` (the Stop: when the file appears, the running bash command is stopped with bwrap
or Docker, the turn
interrupted, background commands killed, a `stop` line with its delay journaled and the file removed;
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

`harness_status` gives `dataDir` (the absolute data directory) besides `version`, `rpcProtocol`, `sandbox`
(`bwrap` or `seatbelt`), `available` and `sandboxReason`. Each `harness_engines` entry has `providerName` and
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

In Auto, a `bash.https` card for that exact registry can advertise `input.allowForTurn: true`.
The user can still deny or allow a single connection. An explicit `allow` with scope `turn`
also covers the registry's parallel requests and later connections in this turn. No other
host accepts this scope and no HTTPS card accepts a session-wide grant.

Engine CLIs never reach the daemon or its client: each engine CLI (and each runner) leads a session of its
own, without a terminal, so what it signals to its process group, its session or a terminal stays there; Stop
kills its whole group. It also dies with its runner, even a runner killed outright: Linux's parent-death signal,
and on macOS a sentinel process in the engine's group that kills the group when the runner exits. No engine runs
the user's hooks: Claude Code gets no setting source, Codex has its `hooks` feature off, OpenCode a private
configuration, and Grok its Claude Code and Cursor compatibility off (`GROK_CLAUDE_*_ENABLED=0`,
`GROK_CURSOR_*_ENABLED=0`): by default Grok runs the `SessionEnd` hooks of `~/.claude/settings.json` as a
descendant of the daemon, and a hook that stops its caller's shells took the daemon down.

### macOS

The daemon and `run` work on macOS with the Seatbelt sandbox (`sandbox-exec`, present on every Mac),
the default there. Claude Code keeps its macOS login in the keychain under the account `$USER`: the
harness gives `claude` (and `claude auth status`) the `USER` variable on macOS and nothing more; Codex and
Grok read `~/.codex/auth.json` and `~/.grok/auth.json` as on Linux; OpenCode 2.x keeps its login in
`~/.local/share/opencode/opencode.db` and its configuration in `~/.config/opencode` on macOS too (nothing under
`~/Library`). None of these ever reaches the sandbox (the whole home is denied, and a login folder set outside
it with `XDG_DATA_HOME` or `XDG_CONFIG_HOME` is refused). OpenCode's MCP port on `127.0.0.1` is not reachable
from the sandbox: the relay is its only destination, and the proxy forwards to no loopback host. A graphical
app started from the Finder has a short `PATH`: pass the engines' folder (`/opt/homebrew/bin` for OpenCode)
in `PATH` or `ORCHARNESS_BASH_OPENCODE`.

What the macOS sandbox guarantees, as bwrap does: the project folder is the only writable host path
(read-only in Plan); everything else of the user is unreadable, contents and metadata (`/Users`, so
`$HOME` with `~/.claude`, `~/.codex`, `~/.grok`, `~/.ssh`; the per-user temporary folders; `/private/tmp`;
`/Volumes`; `$HOME` and the account's home wherever they lie), except the project, the skills folder and the
kept outputs (read-only) and two private folders of the run given as `$TMPDIR` and `$HOME`; existing `.env`
files are neither readable nor writable, Git metadata is read-only, and the folders between the project and
them cannot be renamed (no way to carry a `.env` out of its rule); the one network destination is the
egress proxy's relay on `127.0.0.1` (no other TCP or UDP, no Unix socket, no DNS); no keychain, no
preferences daemon, no pasteboard (Mach services are denied but the user database, certificate checks,
notifications and the system log); signals and process inspection reach only the session's own processes
(`ps` cannot read the engine CLI's arguments or environment); background processes outlive their call, and
the Stop or the end of the task kills the running command and the background jobs.

Package managers see the run's private temporary folder as `XDG_RUNTIME_DIR`, so pnpm 12
can create its per-user store locks. The run's private pnpm preferences default to
`node_modules/.pnpm-store` in the project. Later turns can add packages to that same
installation even though the sandbox home changes. Project settings and explicit
store paths take precedence. Bash searches only absolute PATH directories visible
inside Seatbelt. Install the tools in a readable location such as `/opt/homebrew/bin`.
The session does not inherit personal npm credentials or a user-wide package cache.
The package manager still enforces the project's policy for dependency build scripts.

Where Seatbelt differs from bwrap:

- no pid, network or mount namespace: paths are the host's; `/tmp` is not writable (use `$TMPDIR`); there is
  no `/run/lh` (kept outputs are under the run's folder); the system (`/usr`, `/opt`, `/Applications`,
  `/Library`...) is readable as a whole, not only `/usr /bin /sbin /lib* /etc /opt`;
- a denied path fails with `Operation not permitted`, where bwrap shows an empty folder or an empty `.env`;
- a TCP server a command starts cannot be reached, even from the sandbox: there is no private loopback;
- processes are ended through their process groups, killed from the host: a process that leaves its group
  (`setsid`, `setpgid`) outlives the Stop and the end of the task, where bwrap's pid namespace takes it;
- no cgroup limits on CPU, memory or tasks, and no 1 GiB cap on the temporary folder;
- `.env` files and `.git` folders created after the session started are not covered (as with bwrap);
- a setuid program (`/bin/ps`) cannot run; `--editable-context` stays bwrap only.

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

- **Plan** mounts the project read-only and blocks network access.
- **Auto** is the default. Bash can write in the project. Each connection to a public HTTPS
  host on port 443 requires a one-time approval. An unattended `-p` run denies the request.
- **YOLO** allows project writes with the default network block and no approval cards.
  `--mode full` is the equivalent spelling.

Orcli uses a dedicated Bash data directory. It receives command starts and bounded output previews
when they are journaled and can read them again through the transcript after reconnecting. `--placement
worktree` writes into a detached sibling worktree. The diff shows its changes against Git HEAD.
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

- The meter (Freehand's third pillar, on by default on every engine; `--no-meter` is the ablation) adds one line,
  in Freehand's format, to the first tool result of each request:
  `[harness] turn 3 | context 12345 / 272000 tokens | total in 40000 (cached 30000) out 900 | $0.0123 | 1.5 min elapsed`.
  `context` is the prompt of the latest request the engine reported (input, cache read and write), `/ window` the
  engine's context window when it says it (Codex, Grok; Claude Code only at the end of its session, OpenCode never),
  `total in` the run's prompt tokens with the cached part, `out` its output tokens. The cost is the provider's when it
  reports one (Grok, OpenCode), else the benchmark's fixed tariff for the model (Claude models only); a request with
  neither leaves the cost out of the line, never guessed (Codex reports none). An engine that reports a request's usage
  after its tool call (Codex sometimes, OpenCode always) shows the previous request's context on that call. The
  `summary.meter` field gives the same figures at the end, with Claude Code's own cost when its result has one.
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
relative to the workdir) holds no data specific to the run nor to the platform. The first user message of a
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

A daemon session finds its skills as Kernel does: the project's (`.agents/skills`, `.claude/skills`, then `skills`,
from its folder up to the root of its repository), then the user's (`~/.claude/skills` for Claude,
`~/.agents/skills` and `~/.codex/skills` for the other engines, then `~/.config/orcharness/skills`). The first that
takes a name wins. They are copied, without hidden files nor links, into the session's private data before each turn
(`src/skills.rs`): the sandbox reads that copy and never the folders that hold the logins. `harness_catalog` lists them.

A daemon session may have no project (`repo` empty or absent, `noProjectProtocol: 1` in `harness_status`): it works in
its own folder, `<data>/scratch/<id>`, the only part of the data its sandbox opens.

### What a message carries

`composerProtocol: 1` in `harness_status`: `harness_start`, `harness_resume` and `harness_send` take, beside `consigne`,
`model`, `effort` and `permissionMode`:

- `attachments` (`[{name, content}]`, base64 `data:` URLs, 20 files and 64 MiB at most): written in
  `.orcharness-attachments` of the session's folder, which ignores itself, and listed after the text as Kernel does
  (`src/attachments.rs`). The model reads them with bash, and the images with `view_media`.
- `fast`: the model's fast tier for this message, never kept by omission. Claude Code gets its `fastMode` setting, Codex
  its `serviceTier`.
- `account` with `accountHome` (Claude): the client's account and its `CLAUDE_CONFIG_DIR`, which Kernel gives
  (`harness_engine_account_home`). `cli`, or no word of it in a new session, is Claude Code's own login on the machine.
  Claude Code keeps a thread with its login: another account starts a new one from a handoff, as another engine does.

A failed turn is in the journal as `turn.failed`, with its `error`. When a window of the subscription is used up, and only
then, `refusal` says so as Kernel does (`{kind: "quota", limit, resetsAtMs}`, `src/refusal.rs`): the client decides of
another account or engine. The handoff it starts from keeps whole messages, the first one and the latest that fit
(96 KiB, 20 KiB for OpenCode), and says how many it leaves out.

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

A card goes away with the command that waits for it, after ten minutes, or when the turn stops; a call in progress is
then cancelled and never replayed.

### Comparison profile, turn 0 and the engines' own harness

Every journal's `start` line carries `profile`, what a comparison pairs runs on: `prompt_fnv1a64` (FNV-1a
of the harness's own prompt, before the project's `AGENTS.md`, skills and network note), `tools_fnv1a64` (the
tool definitions), `tools` (what the model sees, by the harness's names) and `flags` (meter, view_media,
background, kept outputs, Code Mode, Python rule, cache, output and time limits, `max_turns`, null for none).
Beside it: `system_bytes` and `system_fnv1a64` (the system prompt as built for this project), `environment` (the
environment lines the first message carried, null for a continued session) and `environment_bytes`,
`new_session`, `max_tool_calls`, `sandbox` and `engine_compaction`. Each meter line is journaled too (`meter`, with
its turn). The daemon's runs (inser, orcli) and the
bench's run the same profile (no request cap, meter on, view_media where the engine carries images; test
`the_daemon_runs_the_benchs_profile`); `bench/bench_results.py` refuses a report arm or a `repro` pair that mixes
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
  each `tools/call` goes through the same `bash` as the other backend. Closed by default: if `system/init` lists another
  tool, the session stops before any call (code 1, stop `tool_check`), and a success without `system/init` is also
  `tool_check`; any other permission is refused
  (`denied` line), and any other control request too (`refused` line). `--max-tool-calls` counts the
  `tools/call` (the call over the limit is not run) and `--max-turns` the requests to the model (no limit by default,
  as orcharness-kernel): when set, it is passed to `claude`,
  which stops before the request over the limit (code 3), and orcharness-bash also interrupts the turn if it sees more requests
  (distinct message identifiers) than the limit; `--max-turns 0` does not start `claude`. `--max-tokens` becomes
  `CLAUDE_CODE_MAX_OUTPUT_TOKENS`, `--no-cache` `DISABLE_PROMPT_CACHING=1`, `--cache-ttl` `CLAUDE_CODE_PROMPT_CACHE_TTL` (always set,
  default `5m`), `--effort` `claude --effort`. Authentication: the host's login, or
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
  MCP, web search, sub-agents and the like) interrupts the turn and stops the run (`tool_check`).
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

- Context: short system prompt + the workdir's `AGENTS.md` + skills index (name, description, path).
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
    ``[still running after 120s, in the background: pid <pid>, log <log>. Read it with `tail <log>`, stop it with `kill -- -<pid>`]``;
    at its end, the log ends with `[exit code: <n>]`;
  - its group is killed `--max-timeout` seconds after the start, and its log then ends with
    `[killed after 600s: --max-timeout reached]`;
  - a log is bounded to half of the run's remaining quota (64 MiB, shared with the output copies),
    reserved if the command moves to the background: beyond it, writes fail and the log ends with
    `[log cut at <n> bytes]`. A direct output longer than this bound is cut the same way;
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
  otherwise (code 1). If a command gets no answer within its `async_after` plus 35 s (30 s with `--no-background`), the session is killed and the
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
  secret. Tunnels require an `--allow-host` host, user approval, or the limited npm grant described
  above. Other requests are refused (403), like a token sent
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
`tests/socket.rs` the socket on both). Core budget (AGENTS.md, decision 1 of PRD 07): the loop, the bash tool and context loading,
that is `src/agent.rs`, `src/bash.rs` and `src/context.rs`, tests included, at most 1,500 lines. Out of budget:
`src/main.rs` (options), `src/sandbox.rs`, `src/proxy.rs`, `src/claude.rs`, `src/opencode.rs`, `src/api.rs` and `src/media.rs`.

```sh
wc -l bash/src/agent.rs bash/src/bash.rs bash/src/context.rs
```

Comparison bench with orcharness-kernel on Terminal-Bench (PRD 04, PRD 05): [`bench/README.md`](bench/README.md).

The PRDs are in `docs/prd/`.
Order: 00, 01, 02, 04 (benchmark), 05 (subscription backend); 03 (triggers) is optional for the comparison.
