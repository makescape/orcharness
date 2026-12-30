# Long-term memory

Native Claude Code keeps notes it writes for itself and loads their index at the start of every session. Through
orcharness, Claude neither reads nor writes them: the bridge passes `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`
(`kernel/claude-sdk/src/main.ts`), the account is isolated (`CLAUDE_CONFIG_DIR`, [engine-accounts.md](engine-accounts.md)),
and the model has only `run_code`. Codex has memories of its own, off unless the user turns them on; both harnesses
pass `--disable memories`. Grok keeps notes under `GROK_HOME/memory-v2` when its service turns them on, in any folder
but a temporary one: the Kernel passes `GROK_MEMORY=0`, Bash `--no-memory`. pi 1.7.0 and Unharnessed 0.9.8 have no
agent-written memory. This page covers the design of a memory of orcharness's own (not built).

## Design: a memory kept by orcharness (proposal, not built)

**Aim.** Notes that help every engine on a project, which the user has seen and approved, rather than notes one agent
writes unseen. Nothing below exists yet; open questions are marked **Q**.

**A note.** `{ id, text, scope: "project" | "user", origin: { task, engine, model, turn, at }, created, updated,
expires?, sha256, state: "proposed" | "active" | "revoked" }`. Text only, at most 1 KiB per note. Project notes in
`memory/<sha256 of the project path>.json` in the data directory, keyed like project trust (`trust/store.rs`,
`project_of`: the repository whose `.git` the worktrees share, else the folder), written whole and atomically; user
notes in `memory/user.json`. Unreadable: counts as empty, said in the thread, never a stop. **Q:** a project's notes
in its repository (`.orcharness/memory.md`, reviewed like code) instead of, or besides, the data directory.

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
- Given as data with a message, under a header, never as rules; each note with its date
  and origin. The header is indicative only: no structured channel for data exists.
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
card pattern. Skills ([skills.md](skills.md)) are procedures, loaded on demand.

**What changes.** Core: `harness/memory/` (store, block with the turn's message for every engine,
refresh before each message, provenance of external content, journal `memory.proposed`, `memory.decided`, `memory.changed`). Host: Réglages handlers, the card. RPC
(`orcharness-rpc`, generated `packages/harness-client`): list, decide, edit, revoke, export. App: the card and the page.

**Steps.** 1. Store and block, notes written by hand in Réglages only (flag `memory.notes`, off). 2. `memory.propose`
and the card. 3. Provenance marks and taint refusal. 4. Expiry and export. Measured on the bench, with and without
notes, on cases that repeat a project (`tools/bench`): turns and tokens to the same result, and failures a note should
have avoided; plus the share of proposals users accept, and notes revoked as wrong. If notes do not reduce turns or
mistakes, step 2 stops there.

**Not done, and why.** No memory written without approval: it is exactly the unreviewed-content risk above. No
automatic summary of sessions into notes: it would turn every hostile input into a candidate note. No notes from the
model in Claude Code's folder: orcharness never writes the user's native files. No retrieval or embeddings: a few
dozen short notes fit in the instructions.
