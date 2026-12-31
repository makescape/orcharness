# PRD 09: notes between sessions

Asked for by the owner on 30/12/2026, for both harnesses. The design they share is in
[memory.md](../../../docs/agents/memory.md); this page holds what is particular to this one.

## Problem

A session starts without what an earlier one learnt: the command that runs the tests, a convention that no file states, a
trap. The user says it again, or the agent finds it again. `AGENTS.md` can hold such facts, but it is the repository's:
it is committed, shared, and says nothing of the user's other projects.

## Decision

- The Kernel beside this harness keeps the notes, once: two stores would disagree, and the user would approve twice. This
  harness has no store, no lock and no list. It asks through the client, as it does for MCP servers.
- What it gives a turn is text ahead of the user's message, the same words the Kernel gives its own sessions: the Kernel
  composes the block and bounds it (2 KiB for the user, 6 KiB for the project, each note counted as the line the model
  reads), this harness writes it as it came. It costs the model no tool.
- An agent proposes a note with `remember`, a fourth command in `bash`: no typed tool. The user decides later, in the
  client. Nothing waits, and no card is shown.
- The Kernel's flag `memory.notes`, on by default since 31/12/2026, is the only one: this harness has no default of its own.
- Without a Kernel that keeps notes (none runs, an older one, its flag turned off), there is neither
  the command, nor its section of the prompt, nor any other trace. The bench measures `bash` alone, as before.

## Requirements

- FR-001: ahead of each turn, the daemon asks for the notes of the session's folder (`mcpRequest`, op `memory`). It says
  which ones the engine's conversation holds, by id and version, and gets the whole list or what changed.
- FR-002: the journal of the session keeps the ids and versions given (`memory.given`), never a text. A conversation that
  was compacted, restarted, or whose turn failed before its end is given the whole list again (`memory.reset`).
- FR-003: a Kernel that does not answer never stops a turn. When the conversation holds notes, the thread says that they
  were not read again (`memory.unread`), a Kernel from before the notes included. Otherwise it says so once, when the Kernel
  answers that it cannot read the memory; of a Kernel that is absent, late or from before the notes there is nothing to say.
- FR-004: `remember [--user] [--replaces <id>] '<text>'` proposes one line, 1024 bytes at most (op `memoryPropose`). The
  Kernel refuses a secret it recognizes, a fourth proposal of a turn, and an eleventh that waits. The command prints the
  id or the refusal, whose words never repeat the text.
- FR-005: the thread names the proposal by its id (`memory.proposed`). The client reads its text from the Kernel.
- FR-006: a sub-agent that works in its own copy proposes none, as it has no `put` and no Docker: its lead does.
- FR-007: an offline session is given notes, and proposes none.

## Limits

- This harness does not record what its commands read. A note from here always says so (`sourcesKnown: false`), and the user
  decides knowing it.
- Nor does it know that a session read a secret: unlike the Kernel's, such a session may propose. Its text is still
  compared with the known forms of tokens and with the values of the project's `.env` files.
- The text of a proposal stays in the command the model wrote, so in the journal and the thread. Forgetting a note does not
  rewrite them.
- A client that does not answer `mcpRequest`, such as orcli, has no notes here.
- In YOLO, a command has the user's rights and may write the Kernel's file. The file is then no longer the one the Kernel
  wrote, and its notes wait for the user again.

## Cost

About 390 lines for the two modules (`src/memory.rs`, `src/daemon/memory.rs`), their unit tests included, and 85 more
elsewhere. The prompt grows by one section of about 170 tokens when notes are kept, and by nothing otherwise.

## Measure

`tools/bench/memory` compares sessions without notes, with one, and with the same words in `AGENTS.md`; its rule was fixed
before any run. Played in the Kernel on 31/12/2026 with Codex and with Claude, it said `go` twice
([figures](../../../docs/agents/memory.md#the-gate)), which turned the flag on for both harnesses. Played here with Claude the
same day, 80 runs: `go`, 39 % fewer tokens on the facts one can find. A memory filled to its limits with unrelated notes does
no harm: 3 % fewer tokens than no memory, in 40 more runs, once each note lost its date and its scope.

## Checks

- `tests/memory.rs`: what a turn is given, what changed, a compaction, a failed turn, a Kernel that is absent, older or late;
  `remember` in each mode, its refusals, no card, the text in no other place than the command, nothing without notes or
  offline.
- `tests/agents.rs`: `a_sub_agent_cannot_propose`.
- `src/memory.rs`, `src/daemon/memory.rs`: the arguments, what a conversation holds.
