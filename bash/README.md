# orcharness-bash

A **minimal** agent harness prototype, in the style of Philipp Schmid (Google DeepMind, "I deleted 90% of my harness"),
built to be compared **on equal terms** with `orcharness-kernel` on Terminal-Bench.

- One tool exposed to the model: `bash`.
- Behavior lives in files: `AGENTS.md` + `skills/<name>/SKILL.md` (loaded on demand).
- Thin loop, JSONL journal, secrets never inside the sandbox (egress proxy).
- Native sign-in through Claude Code, Codex or Grok. Claude also has a direct API fallback.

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

Options: `--backend claude|codex|grok|api` (see below), `--task-file` (the task read from a file, out of the process list),
`--max-tool-calls` (bash commands run at most; the next one is not run and the run stops, code 3), `--model` (default `claude-opus-5-5`), `--max-tokens`, `--temperature` (api only), `--no-cache`,
`--cache-ttl 5m|1h` (prompt cache lifetime, default `5m`, written in the journal's `start` line),
`--effort <level>` (passed to the native engine, refused with `--backend api`),
`--max-output-bytes` (bash output kept, head + tail), `--timeout` (default `async_after`, in seconds, default 120),
`--max-timeout` (lifetime of a background command, and the cap of `async_after` with `--no-background`, default 600),
`--no-background` (ablation: a command is killed at `async_after` instead of moving to the background),
`--no-keep-outputs` (no full copy of cut outputs), `--no-view-media` (ablation: the model sees only `bash`),
`--skills-dir` (default `<workdir>/skills`), `--base-url` (api only, default `$ANTHROPIC_BASE_URL`),
`--sandbox bwrap|none|docker:<container>`, `--secret NAME=host1,host2`, `--allow-host host1,host2` (see below).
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
Bubblewrap masks existing `.env` files and mounts existing Git metadata read-only. Where the Linux user
manager is available, a scope caps CPU, memory and tasks, and the sandbox's `/tmp` is capped at 1 GiB.
For a comparison, use
separate directories with identical starting files, prompts, models and effort.
The [comparison bench](bench/README.md) defines the verifier and usage measurements.

After replacing the local binary, use `orcli --harness bash call server_shutdown`
between turns to load the new binary on the next launch.

### Measurement and context options

- `--meter` adds to one bash result per request the last measured input tokens (cache included),
  the share of the prompt read back from the cache, the four cumulative counters and the elapsed time. The dollar estimate applies the
  benchmark's fixed price to the observed requests. A model without a price gives an unknown cost. The `summary.meter` field
  also gives the context window and the cost of Claude Code's last result when those data are available.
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
relative to the workdir) holds no data specific to the run; the workdir path opens the first
user message (`Working directory: <path>`, then the task). Two runs on two workdirs with the same
content therefore share the cache from the first turn. Api backend: `cache_control` carries `"ttl": "1h"` only
with `--cache-ttl 1h`, and a `start` line (`backend`, `model`, `cache_ttl`) opens the journal.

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
  `tools/call` (the call over the limit is not run) and `--max-turns` the requests to the model: it is passed to `claude`,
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

- `codex` uses the native app-server with the installed CLI's ChatGPT sign-in. Its dynamic Bash tool
  runs in the harness, and its session directory stores the native thread.
- `grok` uses the installed Grok CLI's OAuth sign-in and a structured response that selects either one
  Bash action or a final answer. The harness keeps the conversation in its session directory. Each
  inference uses a profile with no native tools, so an engine resume cannot rediscover them.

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
- Sandbox (PRD 02, `--sandbox bwrap`, default): one bubblewrap session per run, with new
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
  secret: it is allowed only toward an `--allow-host` host. Everything else is refused (403), like a token sent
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

The tests never call a real model: the `claude` backend is tested against `tests/fake_claude.py`, a fake
`claude -p` that replays stream-json (`tests/claude.rs`), and the `api` backend against a local HTTP server that imitates
the API (`tests/e2e.rs`, with `--features api`). The tests require `bwrap` and user namespaces, like the default
mode. Core budget (AGENTS.md, decision 1 of PRD 07): the loop, the bash tool and context loading,
that is `src/agent.rs`, `src/bash.rs` and `src/context.rs`, tests included, at most 1,500 lines. Out of budget:
`src/main.rs` (options), `src/sandbox.rs`, `src/proxy.rs`, `src/claude.rs`, `src/api.rs` and `src/media.rs`.

```sh
wc -l bash/src/agent.rs bash/src/bash.rs bash/src/context.rs
```

Comparison bench with orcharness-kernel on Terminal-Bench (PRD 04, PRD 05): [`bench/README.md`](bench/README.md).

The PRDs are in `docs/prd/`.
Order: 00, 01, 02, 04 (benchmark), 05 (subscription backend); 03 (triggers) is optional for the comparison.
