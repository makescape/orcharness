# PRD 05: Claude backend through OAuth (subscription) via `claude -p`

## Context
orcharness-bash today calls `POST /v1/messages` with `x-api-key` (`src/api.rs`). Kevin wants the
default backend to go through the Claude subscription, like orcharness-kernel: the official `claude -p` CLI
keeps the OAuth login, and orcharness-bash only drives it. Detailed study (paths in orcharness-kernel):
`.work/study-05.md` of the main checkout.

Justification by the bench (AGENTS.md): the orcharness-kernel arm goes through Claude Code; a orcharness-bash
arm on the same transport, the same account and the same Claude Code version compares the harnesses,
not the transports. The reported cost stays an API equivalent computed from the tokens.

## Scope

### 1. A `Backend` trait
- What does not depend on the provider stays shared: running `bash` (sandbox, proxy, truncation),
  context (short prompt, `AGENTS.md`, skills index), journal, secret masking, limits.
- A backend receives the task, the system prompt and a `run_bash(input) -> result` callback, and returns
  the stop (`end_turn`, `max_turns`, `max_tool_calls`, error) while writing its turns to the journal.
- `--backend claude` (default) and `--backend api` (fallback). The `api` backend keeps the current loop and
  goes behind a cargo feature `api` (off by default): the core budget (about 1,500 lines) is
  measured on the default build.

### 2. `claude` backend (default)
- Process: `claude` (variable `ORCHARNESS_BASH_CLAUDE`, else the `PATH`), started on the host, outside the sandbox,
  in the workdir, with:
  `-p --output-format stream-json --verbose --input-format stream-json --no-session-persistence
  --disable-slash-commands --tools "" --strict-mcp-config
  --mcp-config '{"mcpServers":{"lean":{"type":"sdk","name":"lean"}}}' --allowedTools mcp__lean__bash
  --setting-sources= --safe-mode --no-chrome --permission-mode default --permission-prompt-tool stdio
  --system-prompt <orcharness-bash prompt> --model <id>`.
  `--bare` is excluded: it forbids OAuth.
  `--no-session-persistence` stays the default; the only exception is the optional session below.
- Optional session (owner's decision, 03/12/2026, for the two-turn cases of the pilot bench):
  `--session-id <uuid>` opens a session that Claude Code keeps, `--resume <uuid>` resumes it in a new
  process (the two exclude each other; without them, nothing changes). The transcript is Claude Code's, in
  its own folder (`~/.claude/projects/`): orcharness-bash stores no memory. `--stop-file <path>` is the
  Stop: when the file appears, the running bash command is stopped (bwrap), the existing `interrupt` is
  sent, a `stop` line (with its delay) is journaled and the file is removed; with this
  file, a `tool_start` line precedes each bash call so that a bench sees an action start. `--then <text>` sends a second user
  message in the same process once the first turn is over.
- Single model by default: `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` is set, a model refusal does not
  fall back to another model and the run stays on `--model`; it stops on `refusal` (code 1).
  Optional fallback on refusal, decision of 03/12/2026 (a real attempt on `claude-opus-5-5` stopped by a
  refusal after 119 s, delivering nothing): `--refusal-fallback` (`claude` backend only, off by
  default) does not set this variable and sets `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1`; Claude Code then resumes
  the refused answer on another model and keeps it for the session. Without this default route,
  Claude Code 2.1.336 falls back only for the refusal categories of its table (`claude-opus-5-5`: `bio` and
  `frontier_llm` to `claude-opus-5`, `cyber` to `claude-opus-4-8`): the `reasoning_extraction` refusal of
  the attempt ended on `model_refusal_no_fallback` (attempt `lean-4`). With it, attempt `lean-11` fell back
  to `claude-opus-5` after the second refusal (Claude Code retries once on the same model). A bench must say which model produced the result: the journal carries a
  `refusal` line and a `model_switch` line, and the `summary` the `models` list (see Journal).
- A single tool, without a separate MCP process (orcharness-kernel's approach, `engine/mcp.rs`): the `initialize`
  control request declares `sdkMcpServers: ["lean"]`; orcharness-bash itself answers the MCP messages
  relayed as `control_request` of subtype `mcp_message` (`initialize`, `tools/list` with the single tool
  `bash` and its current schema, `ping`, `tools/call`). `tools/call` goes through the same `run_bash` as
  the API: bubblewrap sandbox, egress proxy, journal.
- Closed by default: the `system/init` event must list exactly `mcp__lean__bash`, otherwise stop
  before any call. Every `can_use_tool` is refused except for `mcp__lean__bash`; a `tools/call` toward
  another tool receives `isError`. Any other control request receives an error, journaled.
- Prompt: `--system-prompt` replaces Claude Code's with orcharness-bash's (the repository's thesis:
  minimal context); the task is sent as the first stream-json user message.
- Option mapping:
  `--max-tool-calls` counted on `tools/call`; the call over the limit is not run (an `isError` result),
  then interruption (`control_request` `interrupt`) and exit code 3.
  `--max-turns` counted in requests to the model (distinct `message.id` identifiers); beyond it,
  interruption and code 3.
  `--max-tokens` becomes `CLAUDE_CODE_MAX_OUTPUT_TOKENS`; `--no-cache` becomes `DISABLE_PROMPT_CACHING=1`;
  `--temperature` is refused with this backend (Claude Code does not expose it).
- Skills on demand: unchanged. The index (name + description) is in the prompt, the model reads
  `SKILL.md` with `bash`; `--disable-slash-commands` and `--setting-sources=` turn off the skills, plugins,
  hooks and `CLAUDE.md` of Claude Code itself.

### 3. Authentication and secrets
- Default: the host's login (`claude auth login`), read by Claude Code alone; orcharness-bash never reads
  `~/.claude/.credentials.json` nor the keyring.
- Option: `CLAUDE_CODE_OAUTH_TOKEN` (a `claude setup-token` token, run by Kevin); read at startup
  by the existing re-exec (`read_secrets`) and passed to `claude` only. Never in argv, never in the
  journal, masked by the `Redactor`.
- Environment of `claude`: emptied, then an allow list (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`) plus
  `DISABLE_AUTOUPDATER=1` and `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` (with `--refusal-fallback`:
  `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` instead); every inherited `CLAUDE*` or `ANTHROPIC*` variable is removed (a single
  identity, like orcharness-kernel's `inherited_identity`).
- Sandbox: nothing changes for `bash` (environment on an allow list, `$HOME` on tmpfs). `--sandbox none` is
  refused with the `claude` backend on the host: `bash` would read `~/.claude`. Only the `docker` executor
  (bench, below) replaces bubblewrap.

### 4. Journal
- One line per request to the model, from the `assistant` events: `message.usage` deduplicated by
  `message.id` (Claude Code repeats the same request over several frames), with `input_tokens`,
  `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens` (and the 5 min /
  1 h split when it is given). Same fields as today, `bench/bench_results.py` does not have to change.
  `--include-partial-messages`: the request is journaled as soon as its `message_start` arrives (input and cache),
  then merged with its frames and its `message_delta` under the same identifier.
- Reconciliation with the `result` event (`usage`, `modelUsage`, `num_turns`, `total_cost_usd`): a
  gap is journaled, and the `result` total is authoritative (per model for `modelUsage`, like the bench's cost).
- Refusal and fallback: a `refusal` line (turn, refusing model, `message_id`, `category`) when a request ends on
  `stop_reason: refusal`, or on the `system/model_refusal_no_fallback` notice; a `model_switch` line (turn,
  `from`, `to`, `trigger`) on the `system/model_refusal_fallback` or `system/model_fallback` notice, or when a
  request comes from another model than the previous one without a notice (`trigger: observed`); a notice that repeats the
  switch already seen adds no line. The `summary` carries `models`: per model that answered, its tokens
  (input, output, cache read and written), from the `result`'s `modelUsage` or from the requests seen when they count more.
- Analysis: each line carries `ts_ms` (Unix UTC time in milliseconds); a request carries `duration_ms`
  (until its first frame) and `wall_ms` (until its last usage frame, its real duration); a
  `tool` line carries `timeout_asked`, `timeout_s` and `output_bytes`; the `result` line carries `safety_stops` and
  `terminal_reason` from Claude Code's `result`. Fields are only added, none renamed.
- Start line: backend, Claude Code version (`claude_code_version` of `system/init`), model,
  identity type (`apiKeySource`, never a value), list of tools seen in `system/init`.

### 5. `api` backend (fallback)
- Unchanged (`x-api-key`, `ANTHROPIC_API_KEY`), cargo feature `api`. As the bench's key relay no longer
  has a use, `--allow-plain-http` and `bench/key_relay.py` are removed (no compatibility kept).

### 6. Codex
- Not implemented in this PRD: it is not simple. orcharness-kernel drives `codex app-server` with a
  dynamic tool and an attestation of the tool list (`experimentalRawEvents`), about 4,950 lines. The
  `Backend` trait must be able to host it; a PRD 06 will do it if the bench justifies it.

### 7. Bench: both arms on OAuth, token on the host
- Contract (`bench/contract.env`): `AUTH=oauth`, `LEAN_BACKEND=claude`, `CLAUDE_VERSION` (moves from the
  launch to the contract: the same Claude Code version for both arms). `compare.sh` requires
  `CLAUDE_CODE_OAUTH_TOKEN` (a `claude setup-token` token, one account for both arms) and checks
  the host's `claude --version` against `CLAUDE_VERSION`.
- orcharness-bash arm (`bench/orcharness_bash_agent.py`): an external Harbor agent (not *installed*), which starts
  orcharness-bash **on the host** with `--backend claude --sandbox docker:<user>@<container>` and the journal
  written straight into the attempt's log folder. New executor `docker:[<user>@]<container>`:
  each command becomes `docker exec -i -e ORCHARNESS_BASH_EXEC=1 [-u <user>] -w <workdir> <container>
  timeout -s KILL <s> bash -c <cmd>` (stopping a `docker exec` client does not kill the container's process,
  hence `timeout` inside, and the marker that lets the adapter stop it when Harbor cancels the attempt);
  `AGENTS.md` and the skills index are read by this same executor. The container sees only the commands and
  the marker: no token, no relay, no orcharness-bash binary. The token does not enter Harbor's
  environment (passed on to `docker compose`): the adapter reads it from a private file (`ORCHARNESS_BASH_TOKEN_FILE`).
  The container is the `main` service of the attempt's Compose project, proven by a random file read back. Gone: the binary upload, the ptrace and ancestor guards,
  the gateway, `--allow-plain-http`, the cleaning of the token in the logs.
- orcharness-kernel arm: `compare.sh` finally runs it. The pinned adapter (`fad3b739`, mode
  `claude_auth=oauth` already present) runs Claude Code in the container; it is not modified.
  New `bench/orcharness_oauth_agent.py` (a subclass of `OrcharnessAgent`): the container receives a
  fake token in the `sk-ant-oat01-<random>` format (it passes the prefix check), `HTTPS_PROXY` toward
  the gateway and `NODE_EXTRA_CA_CERTS` toward an uploaded session CA; orcharness-kernel does not remove
  these two variables (`engine_env.rs`). New `bench/oauth_relay.py` (replaces `key_relay.py`) on
  the host: an ephemeral CA and certificate generated by `openssl` at startup, TLS terminated for
  `api.anthropic.com` only, `Authorization: Bearer <fake>` replaced by the real token (an uncompressed body
  required for masking), every other host tunneled (`CONNECT`) without being read, toward a public address
  only; no header or body journaled.
- Step 0, before anything else: a manual attempt on one task shows that Claude Code (the contract's version)
  accepts this proxy and this fake token. On failure, the orcharness-kernel arm stays collected separately
  as in PRD 04, and the report says so.
- `bench_results.py check` expects `agent.kwargs.claude_auth=oauth` and the new agent.
- Known limit, the same as the current relay: from the orcharness-kernel container, the fake token
  allows calls to the model on the subscription, for the duration of the launch; the real token never enters it.

## Out of scope
Codex backend, ACP, TypeScript Agent SDK bridge (orcharness-kernel has one, `claude -p` is enough here), session
resumption by orcharness-bash itself (recap, its own memory; only the optional Claude Code session
above is allowed, since 03/12/2026), compaction, confinement of the `claude` process itself (it has no
tool).

## Success criteria
- Without `ANTHROPIC_API_KEY`, `orcharness-bash run` solves a simple task on the host's login; the journal
  has the input, output, cache read and cache written tokens of each request, consistent with `result`.
- A contract test without a model (a fake `claude` in Python, like orcharness-kernel's `tests/fake_claude.py`)
  proves: the flags above, the stop if `system/init` shows another tool, the refusal
  of foreign `can_use_tool`, the `--max-tool-calls` and `--max-turns` limits, the deduplication by
  `message.id`.
- A test proves that neither `CLAUDE_CODE_OAUTH_TOKEN` nor the content of `~/.claude` appears in
  the environment, the argv, the sandbox files, the journal or the model's context.
- `--backend api` passes the existing tests with `--features api`.
- `bench/compare.sh --dry-run` shows both arms on OAuth; a real launch runs both arms without
  intervention, and no log file or container environment holds the real token.
- Core under about 1,500 lines on the default build; `cargo fmt --check`, `cargo clippy -- -D warnings`,
  `cargo test` (with and without `--features api`) and `python3 -m pytest bench` pass.

## Open questions
- Harbor is no longer installed on the machine: the container name (compose project, service) and whether
  `--ae` is applied to the environment of the `exec` calls remain to be checked on the version used.
- Core budget: counting it without the `api` feature is this PRD's proposal; to be confirmed in
  `AGENTS.md`.
