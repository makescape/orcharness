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
- Grok, OpenCode and the ACP agents have neither.
- Every engine hands work to any other through our `delegate` (`--delegate`), and no engine is named in it: the list is what
  the machine has (`src/engines.rs`). An engine's own sub-agents stay on its provider's models, and T3 Code recommends
  this way of combining engines over a switch.
- An engine is also any agent of the Agent Client Protocol (`--backend acp --agent <id>`, `src/acp.rs`): those of the ACP
  registry whose program answers, and those the user declares (`src/acp_agents.rs`).

## Requirements

- FR-001: a sub-agent acts through our `bash` only. Any other native tool stops the run (`tool_check`); an ACP agent is
  reminded first (FR-012).
- FR-002: sub-agents run beside one another, each in its own sandbox with the session's mounts, proxy and rules. Their
  cards are the session's.
- FR-003: no sub-agent outlives its turn. The Stop, an error and the end of the turn stop its commands and write its
  `finished` row.
- FR-004: the journal tells each row's author (`agent`: `batch` and `n`). A sub-agent's requests, tokens and commands count in
  the run's `summary`; its words are never the turn's answer.
- FR-005: the transcript uses the Kernel's blocks (`delegate`, then `agent`), so a client draws both alike. The daemon
  announces it with `subagentsProtocol` 1.
  The opening block of `delegate` holds the engine, title and model asked for each sub-agent, as the Kernel's does. An
  engine's own sub-agents are not known when the first one starts: theirs stays empty.
- FR-006: what the engine says between two commands is a message of the transcript, and stays one when the turn is cut.

- FR-007: a sub-agent of `delegate` is a whole engine (`agent/delegate.rs`) in the run's sandbox, proxy and journal, with `bash`,
  `view_media` and the search of the run. It has neither sub-agents nor `delegate`. Those of one call work at the same time, and
  the call returns their reports, 60,000 bytes in all.
- FR-008: it asks our cards in Auto: Claude Code's classifier judges the commands of its own run only, so what it lets through
  without a card is suspended during the call.
- FR-009: its requests, tokens and commands count in the run's `summary`, under its own model.
- FR-010: `delegate` offers the engines that are installed and signed in, the leader's own when it has no sub-agents of its
  own (Grok, OpenCode, ACP). `engine` is required; an unknown one, or a model it does not have, is answered with the list.
- FR-011: an ACP agent's process sees neither the project nor the user's home, and writes in its own folder only
  (`<journal dir>/acp-<id>`), where its sign-in alone is linked (with the keychain on macOS). Our tools reach it through an MCP relay
  (`orcharness-bash acp-tools`), which holds nothing: the harness runs the command.
- FR-012: its permission requests are answered here: our tools, a read, a search or a thought pass, the rest is refused. When
  it uses a tool of its own without asking, its prompt is cut and it is told to go on with ours, three times, then the
  run stops (`tool_check`). What it says on a cut prompt is never the turn's answer.

## Limits

- A session's sub-agents have its rights: unlike the Kernel's, they may write.
- `--max-turns` and `--max-tool-calls` are refused with `--subagents`: their count would mix several agents.
- Codex settles whether a thread has sub-agents when it creates it (`multi_agent_version` in its rollout): a session
  opened before this change keeps none when it is resumed. A new session has them.
  `delegate` is the same: a Codex thread keeps the tools it was created with (checked with 0.179).
- `delegate` starts Claude Code on the machine's own login, not on another account of the client, and lets the user stop its
  sub-agents with the turn only. The user cannot answer one: the main agent alone reads its report.
- A background command of a `delegate` sub-agent ends with it.
- An ACP agent has neither `view_media` nor a web search of ours, and its network is open: its provider is not known. What it
  can send is what our tools gave it and its own sign-in.
- An ACP agent that says no tokens counts none (`measured: false`). One that keeps no session gets the conversation again.
- On Linux its process is confined with Bubblewrap; that part is checked by its arguments only, not by a real run.
- Codex names a sub-agent by a path (`ai_news`), Claude Code by its description.
- A search's query leaves the machine through the provider, as the conversation does.

## Checks

- `tests/engines.rs`: two scripted Codex sub-agents side by side, a native tool refused, nothing without the option.
- `src/claude.rs`, `src/daemon.rs`: whose line it is, the blocks of the transcript, the counts of the turn.
- `tests/engines.rs` for `delegate`: both directions, two at once, the Stop, a used-up subscription, Docker's card, no nesting,
  five engines in one call led by an ACP agent.
- `tests/engines.rs` for ACP, with `tests/fake_acp.py`: what the system hides from the agent, its own tools refused, cut, then
  the stop, both ways to go on with a session, a missing sign-in.
- Real runs of 23/12/2026, in inser, with OpenCode and Grok as ACP agents: OpenCode led Claude Code, Codex, Grok, OpenCode and
  Grok ACP in one call, 5 of 5, 37 s; Grok ACP then knew what OpenCode had read; a Stop left no process; Plan wrote nothing.
- Real runs of 23/12/2026 for `delegate`: Claude Code with two Codex, 17 s; Codex with Opus and Haiku, 15 s; a Stop that ended both
  commands and the turn in 0.7 s.
- Real runs of 25/12/2026, in inser, for 0.1.5: OpenCode ACP led five engines, 5 of 5, 36 s; Claude Haiku with 11 of its own
  sub-agents, 194 searches, no card, 160 s. Since Claude Code 2.1.357 a sub-agent hands its report over with a call of its own
  (`SubagentHandback`) and its notification only says so: the report is read there.
- Claude Code is not told the limit of 10 sub-agents, Codex is: a model that starts 11 has 11 at once.
- Real runs of 23/12/2026: Codex 0.179 (`gpt-6.3-astra`), 10 sub-agents, 20 searches, no card, 87 s; Claude Code (`claude-haiku-5-5`),
  3 sub-agents whose 6 s commands ended within 0.8 s of one another.
