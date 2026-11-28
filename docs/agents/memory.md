# Long-term memory

Native Claude Code keeps notes it writes for itself and loads their index at the start of every session
(`<config>/projects/<key>/memory/MEMORY.md`). Through codeharness, Claude neither reads nor writes them: the bridge
passes `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` (`claude-sdk/src/main.ts`; no reason for it was ever written down), the
account is isolated (`CLAUDE_CONFIG_DIR`, [engine-accounts.md](engine-accounts.md)), and the model has only
`run_code`. Codex has memories of its own, off unless the user turns them on; codeharness neither turns them on nor
off. pi 1.7.0 and Unharnessed 0.9.8 have no agent-written memory. Codeharness has none today. This page records a
read-only relay of Claude Code's index that was tried and withdrawn, and the design of a memory of codeharness's own
(not built).

## Relaying Claude Code's index, read-only: tried and withdrawn (28-29/11/2026)

A relay was written behind a flag, off by default: at a turn of Claude in codeharness mode, the host read the index
Claude Code would have loaded for the project and gave it with the turn's message, as data. It was reviewed twice and
not merged; no code of it is in the tree. Whoever tries again starts from what the second review still found:

- **Something the sandbox can write still chose what the host read.** Claude Code's key is the project folder or its
  git root, every character but `[A-Za-z0-9]` replaced by `-`. In a task that works in place, the kernel can create a
  `.git` folder below the repository's root and so switch the key to another index; and a configuration folder below
  a writable parent was reached through links. A key must come from an identity the host pinned when the task was
  created, and the configuration from an anchor no sandboxed process can write.
- **Secrets survived the masking.** A private key with CRLF line ends passed the PEM redaction (fixed since in
  `codeharness-store/src/redact.rs`). And the redaction of known formats runs before the masking of known values
  (`secret_values`): a known value after `Bearer ` loses its start to the first and keeps, unmasked, what follows its
  first `+` or `/`. That order is also the one of `harness/web.rs`, `harness/agents.rs` and `harness/host.rs`: open.
- **Removed notes came back.** With `runtime.context`, a native resume restores the user message that carried the
  notes after the index was deleted or the flag turned off, and the new engine is told nothing.
- **Quoted notes left their channel.** A note the model quotes in its answer is copied by the recap
  (`harness/resume/recap.rs`) into another engine's instructions and into Claude Code's `--append-system-prompt`.
- **A stalled file system stalled the turn** (a network mount): the read was bounded in bytes, not in time.

Two limits were accepted rather than solved, and any relay inherits them: keys collide (`/work/example_a` and
`/work/example-a` share one memory, natively too), and a "data, not rules" header is indicative only, as a message has
no structured channel for data. The notes are written by the agent outside the user's review, which is why the design
below starts from the user's approval instead.

## Design: a memory kept by codeharness (proposal, not built)

**Aim.** Notes that help every engine on a project, which the user has seen and approved, rather than notes one agent
writes unseen. Nothing below exists yet; open questions are marked **Q**.

**A note.** `{ id, text, scope: "project" | "user", origin: { task, engine, model, turn, at }, created, updated,
expires?, sha256, state: "proposed" | "active" | "revoked" }`. Text only, at most 1 KiB per note. Project notes in
`memory/<sha256 of the project path>.json` in the data directory, keyed like project trust (`trust/store.rs`,
`project_of`: the repository whose `.git` the worktrees share, else the folder), written whole and atomically; user
notes in `memory/user.json`. Unreadable: counts as empty, said in the thread, never a stop. **Q:** a project's notes
in its repository (`.codeharness/memory.md`, reviewed like code) instead of, or besides, the data directory.

**Life cycle.** *Propose*: the model calls a host method `memory.propose(text, scope)` from the kernel (a HostCall,
like `skill.load`); the harness journals it and shows a card, `RequestKind::Memory` beside `Trust`
(`permissions.rs`), which the model cannot answer. *Approve*: the user accepts, edits the text or refuses; only an
accepted note is written. *Edit, revoke, export*: a Réglages → Mémoire page lists notes by project with their origin;
revoking is immediate and reaches running sessions at their next message (as `task.rules_changed` does); export is the
JSON file. *Expire*: a note not confirmed for 90 days goes back to `proposed`. **Q:** whether Auto mode may approve
by itself (proposed answer: never, in any mode).

**Guards.**
- Refused in a tainted task (`harness/taint.rs`): the card is not even shown, the refusal tells the model why.
- The text is redacted and masked before the card ([taint.md](taint.md)); a finding refuses the note.
- Caps: 1 KiB per note, 50 active notes per project, 8 KiB given to the model, as `SKILLS_LIMIT` (`skills.md`).
- Given as data with a message, under a header saying so ("data, not rules"), never as rules; each note with its
  date and origin. The header is indicative only: no structured channel for data exists.
- **The central risk**: a note proposed under the influence of hostile content (a web page through `web.fetch`, an
  untrusted repository's files, an MCP result) would be read as true in every later session. Taint does not see this:
  a clean web or MCP result leaves no `task.tainted` ([taint.md](taint.md)), which only follows secrets. So the
  harness keeps a provenance of its own, apart from taint: each turn records the external content its model received
  (`web.fetch`, `web.search`, `mcp.call` results, files read outside the worktree), and a note proposed in a session
  that received any is marked "écrite après un contenu externe" on the card and in the list, with what it was; notes
  are given only in projects the user trusts (`project-trust.md`); one revocation removes it everywhere.
  **Q:** whether such a note may be accepted at all.

**Against what exists.** Rules ([project-rules.md](project-rules.md)) are the user's instructions and prevail; notes
are facts that may be wrong. Project trust ([project-trust.md](project-trust.md)) gives the per-project key and the
card pattern. The per-session JSON state (`codeharness.state`, [kernel-rlm.md](kernel-rlm.md)) is data for one
session's code, not context for the model. Skills ([skills.md](skills.md)) are procedures, loaded on demand. The relay
above was withdrawn; a "copy into codeharness's memory" action, started by the user on a note they chose, could
later turn a Claude Code note into a proposal, the host never reading that folder by itself.

**What changes.** Core: `harness/memory/` (store, block with the turn's message for every engine,
refresh before each message, provenance of external content, journal `memory.proposed`, `memory.decided`, `memory.changed`). Host: Réglages handlers, the card. RPC
(`codeharness-rpc`, generated `packages/harness-client`): list, decide, edit, revoke, export. App: the card and the page.

**Steps.** 1. Store and block, notes written by hand in Réglages only (flag `memory.notes`, off). 2. `memory.propose`
and the card. 3. Provenance marks and taint refusal. 4. Expiry and export. Measured on the bench, with and without
notes, on cases that repeat a project (`tools/bench`): turns and tokens to the same result, and failures a note should
have avoided; plus the share of proposals users accept, and notes revoked as wrong. If notes do not reduce turns or
mistakes, step 2 stops there.

**Not done, and why.** No memory written without approval: it is exactly the unreviewed-content risk above. No
automatic summary of sessions into notes: it would turn every hostile input into a candidate note. No notes from the
model in Claude Code's folder: codeharness never writes the user's native files. No retrieval or embeddings: a few
dozen short notes fit in the instructions.
