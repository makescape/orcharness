# PRD 08: the engines' own sub-agents and web search

Decision of the owner, 23/12/2026. It replaces, for a client's sessions only, the decision of 14/12/2026 that kept one
tool in every case.

## Problem

Asked in inser to "call 10 subagents" on a web search, a Bash session with Codex had neither sub-agents nor a search:
the harness turned both off. The model looked for other agent programs on the machine and met one card per site. T3 Code,
the reference for inser's thread, lets Codex and Claude Code use what they have.

## Decision

- Codex and Claude Code start their own sub-agents in a session: `--subagents`, 10 at most at once.
- They search the web with their provider: `--web-search`, without a card, in every mode (Plan had none until 23/12/2026).
- Both options are off by default. The bench gives neither, so its profile stays `bash` alone.
- Grok and OpenCode have neither.

## Requirements

- FR-001: a sub-agent acts through our `bash` only. Any other native tool stops the run (`tool_check`).
- FR-002: sub-agents run beside one another, each in its own sandbox with the session's mounts, proxy and rules. Their
  cards are the session's.
- FR-003: no sub-agent outlives its turn. The Stop, an error and the end of the turn stop its commands and write its
  `finished` row.
- FR-004: the journal tells each row's author (`agent`: `batch` and `n`). A sub-agent's requests, tokens and commands count in
  the run's `summary`; its words are never the turn's answer.
- FR-005: the transcript uses the Kernel's blocks (`delegate`, then `agent`), so a client draws both alike. The daemon
  announces it with `subagentsProtocol` 1.
- FR-006: what the engine says between two commands is a message of the transcript, and stays one when the turn is cut.

## Limits

- A session's sub-agents have its rights: unlike the Kernel's, they may write.
- `--max-turns` and `--max-tool-calls` are refused with `--subagents`: their count would mix several agents.
- Codex settles whether a thread has sub-agents when it creates it (`multi_agent_version` in its rollout): a session
  opened before this change keeps none when it is resumed. A new session has them.
- Codex names a sub-agent by a path (`ai_news`), Claude Code by its description.
- A search's query leaves the machine through the provider, as the conversation does.

## Checks

- `tests/engines.rs`: two scripted Codex sub-agents side by side, a native tool refused, nothing without the option.
- `src/claude.rs`, `src/daemon.rs`: whose line it is, the blocks of the transcript, the counts of the turn.
- Real runs of 23/12/2026: Codex 0.179 (`gpt-6.3-astra`), 10 sub-agents, 20 searches, no card, 87 s; Claude Code (`claude-haiku-5-5`),
  3 sub-agents whose 6 s commands ended within 0.8 s of one another.
