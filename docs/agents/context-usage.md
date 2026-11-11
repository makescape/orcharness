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
