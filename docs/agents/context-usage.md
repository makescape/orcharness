<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Session context

`apps/desktop/src/context-usage.ts` reads the size of the last prompt from the journal, never the cumulative total. Claude: at the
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
engine compacts its own context when it fills. Termorcharness does not start or prevent it: it only records what the engine
reports (28/11/2026), as a journal event and a thread notice (`projection/engines.rs`), and the bench counts it apart
(`engineCompactions` in the run's `runtime` block, next to the harness's `compactions`). An auxiliary session
(reviewer, context summary) journals its engine events nested in `runtime.auxiliary_event` (`role`, `kind` without
`engine.`, `payload`): its compactions count too and reach the thread with their role ("Relecteur · …", "Résumé du
contexte · …"), its other events stay out of it. `engineCompactions` adds the workers' (`add_worker`); the harness's
`compactions` does not.

- **Claude** (CLI and SDK bridge, which forwards every SDK message): `system` frame `compact_boundary`
  (`SDKCompactBoundaryMessage` in `@anthropic-ai/claude-agent-sdk` 0.3.318, `sdk.d.ts`) journals
  `engine.claude.compacted` with `trigger` (`auto` or `manual`), `preTokens`, and `postTokens` and `durationMs` when
  given (optional in the type). A `system/status` frame with `compact_result: "failed"` journals
  `engine.claude.compaction_failed` with `compact_error`. The start (`status: "compacting"`) is not journaled. The
  persistent session of `runtime.context` turns Claude Code's automatic compaction off (`claude-sdk/src/main.ts`).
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
  termorcharness journals nothing for it.
