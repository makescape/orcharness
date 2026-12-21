# PRD 01: Minimal core

## Scope
- Rust CLI: `orcharness-bash run --task "<task>" --workdir <folder> [--max-turns N]`.
- Loop: Anthropic Messages API call, then if a bash `tool_use`, execution, then the result sent back, until `end_turn` or a limit.
- A single `bash` tool: command, timeout, output truncated (head + tail, configurable maximum size) before it goes back to the model.
- Context: short system prompt + the workdir's `AGENTS.md` + the skills **index** (name + one-line description).
  A skill's content is read only if the model runs `cat skills/<name>/SKILL.md`.
- Stable prefix for the prompt cache (system, tool, AGENTS.md, index), then the history.
- JSONL journal per turn: role, tokens (input, output, cache read/written), duration, command, exit code.

## Out of scope
Sub-agents, multiple engines, UI, durable memory, compaction (except output truncation). The optional Claude Code
session (PRD 05, 03/12/2026) is not a orcharness-bash memory: the transcript stays with Claude Code.
