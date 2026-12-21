<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Session context

The last request and the accumulated task budget are separate readings. For the direct Grok,
OpenRouter and OpenAI-compatible drivers, `engine.<id>.usage` carries the selected model ID and
its positive catalog `contextWindow` when available. `usage.totalTokens` keeps its incremental
accounting meaning. When several updates describe one request, `usage.requestTokens` gives the
latest request size if it differs from the increment. A client can also match the same model
in `harness_models` by its exact ID for a restored session. A catalog size is an estimate of
the effective window. A session reading takes precedence.

The Grok subscription route sends the conversation's random, in-memory identifier as
[`x-grok-conv-id`](https://docs.grok.com/developers/advanced-api-usage/prompt-caching/maximizing-cache-hits).
Retries and tool continuations reuse that value. It contains no local identifier and is
never added to requests to a compatible endpoint. The provider can still evict a cache entry.

Grok subscription models use `info.context_window` from the exact entry in the CLI model
cache. On Unix the CLI may create `.grok` with mode 0755 and recreate `models_cache.json`
with mode 0644 or 0664. The catalog holds no secret, so Kernel reads it when only its owner
can write the file and the directory. A private `.grok` directory also allows a group-writable
file. Links, foreign owners and world-writable files are refused. Credentials and locks still
require private files. `context_windows` lists alternatives. Never select its largest entry by default.
Missing or inconsistent metadata leaves the window unknown. No catalog lookup starts a
model turn. OpenRouter uses `context_length` and compatible endpoints use the declared
`contextTokens` when present. These values only affect reporting.

A task-scoped, multi-kind `harness_journal` view can fill the latest Grok report's
missing `contextWindow` from the local model cache. This is a catalog estimate.
The preceding budget entry must match the request's task, turn, engine, token
increment and sole model. This view does not change the stored events, fetch
models or require an active login. The model picker and new requests still
require sign-in.

The Bash session journal exposes the last model request separately from its per-turn
token and cache totals. Codex reports the last request and its window, Claude reports
the model's context limit alongside the last request, and Grok reads its isolated CLI
catalog. A missing limit stays unknown even if the request size is known.

`context-usage.ts` reads the size of the last prompt from the journal, never the cumulative total. Claude: at the
end of every turn, including failures (07/11/2026), the engine requests `get_context_usage` (control protocol, no inference,
the CLI's `/context`) and journals `engine.claude.context`, without `gridRows`; during a turn, `engine.claude.request`
without `parent` gives the total, and the portions remain those of the last reading. This verb depends on `CLAUDE_VERSION`:
recheck it when changing the version. Codex: `tokenUsage.last` and `modelContextWindow` from `engine.codex.usage`, which
does not say what the context consists of, only cache, input, response and reasoning: do not invent a category. An ACP agent:
`used` and `size` from its last `usage_update` (`engine.<id>.context` with `measured: true`), total only. Do not pass only
`kind` to `loadJournal` here: it filters the latest events across all tasks, and an old session would no longer be there;
with `taskId` and `kind` together, `harness_journal` reads all events of that kind for the task (`skills.loaded`).

## Engine compaction

Outside `runtime.context` (where the harness compacts, `runtime.compacted`, see [task runtime](task-runtime.md)), the
engine compacts its own context when it fills. Orcharness does not start or prevent it: it only records what the engine
reports (28/11/2026), as a journal event and a thread notice (`projection/engines.rs`), and the bench counts it apart
(`engineCompactions` in the run's `runtime` block, next to the harness's `compactions`). An auxiliary session
(reviewer, context summary) journals its engine events nested in `runtime.auxiliary_event` (`role`, `kind` without
`engine.`, `payload`): its compactions count too and reach the thread with their role ("Reviewer · …", "Context
summary · …"), its other events stay out of it. `engineCompactions` adds the workers' (`add_worker`); the harness's
`compactions` does not.

- **Claude** (CLI and SDK bridge, which forwards every SDK message): `system` frame `compact_boundary`
  (`SDKCompactBoundaryMessage` in `@anthropic-ai/claude-agent-sdk` 0.3.318, `sdk.d.ts`) journals
  `engine.claude.compacted` with `trigger` (`auto` or `manual`), `preTokens`, and `postTokens` and `durationMs` when
  given (optional in the type). A `system/status` frame with `compact_result: "failed"` journals
  `engine.claude.compaction_failed` with `compact_error`. The start (`status: "compacting"`) is not journaled. The
  persistent session of `runtime.context` turns Claude Code's automatic compaction off (`kernel/claude-sdk/src/main.ts`).
  The frames of the test (`FAKE_TURN=compaction` in `tests/fake_claude.py`) follow those types; no real compaction has
  been recorded yet.
- **Codex**: `item/completed` with a `contextCompaction` item journals `engine.codex.compacted` (`id`, `turnId`). The
  item carries nothing else: no trigger, no size before or after; the next `engine.codex.usage` gives the next prompt,
  not a measured size after. The deprecated `thread/compacted` notification that announces the same compaction is not
  counted again (trace only). Source: the schema of `codex app-server generate-json-schema` from codex-cli 0.172.0
  (`ContextCompactionThreadItem`, `ContextCompactedNotification`); the pinned 0.164.0 was not checked against a real
  compaction (`FAKE_TURN=compaction` in `tests/fake_app_server.py`). With `runtime.context`, the thread starts with
  `model_auto_compact_token_limit` at its maximum.
- **ACP agents** (OpenCode): no compaction signal is read; OpenCode compacts through its hidden `compaction` agent and
  orcharness journals nothing for it.
