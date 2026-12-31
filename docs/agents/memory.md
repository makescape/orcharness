# Notes the user approved

Facts that help the next sessions of a project, whatever their engine, and that the user has read: written by them, or
proposed by an agent and approved word for word. Flag `memory.notes`, **on by default** since 31/12/2026: the measure that
decides passed with Claude and with Codex ([below](#the-gate)). Who turned it off keeps it off. Both harnesses follow this one
flag, the Kernel's: Bash asks it and has none of its own. A benchmark leaves it off unless it names it, for the prompt its
scores were measured with.

The engines' own memories stay off. Claude Code's: the bridge passes `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`
(`kernel/claude-sdk/src/main.ts`), the account is isolated ([engine-accounts.md](engine-accounts.md)). Codex's: both
harnesses pass `--disable memories`. Grok's (`GROK_HOME/memory-v2`, turned on by its service, in any folder but a temporary
one): the Kernel passes `GROK_MEMORY=0`, Bash `--no-memory`.

```
 user ── harness_memory_add ──────────────┐
                                          v
 agent ── orcharness.remember / remember ─> memory/*.json ── active notes ──> ahead of the user's message
              (proposed, given to nobody)     ^     │
 user ── harness_memory_decide ───────────────┘     └── changed by another hand, moved, 90 days old:
                                                        given to nobody until the user confirms
```

## Files

`<data>/memory/user.json` (every project, 2 KiB of text) and `<data>/memory/projects/<hash of the path>.json` (6 KiB), 0600
in 0700 folders. The Kernel alone writes them, under `memory/memory.lock`. A note is one line of 1,024 bytes at most, no
control or invisible character. Full, the memory refuses with its size: nothing is cut. A file also holds 1,000 notes and
1 MiB at most, those no longer given included: a change that would pass either is refused (`memory_full`), since the next
reader would refuse the whole file. The last 64 KiB take no new note, so that there is always room to suspend the others.

- **A project** is the repository whose `.git` its worktrees share, checked both ways, else the folder
  (`memory/project.rs`). A session without a project has the user's notes only.
- **Its identity** is the folder's inode and birth date, not its volume number, which changes when a disk is plugged in
  again. Another folder at the same path does not inherit the notes. Without a birth date (Windows, some Linux file systems),
  they are to be confirmed at each launch of the harness. A project that moved: `harness_memory_resume`, then confirm.
- **A write** is one change, in one file or several: a note that goes from the user's to a project's, a correction of a note
  kept elsewhere. It makes its files ready beside the old ones (`.part-*`, synced), then commits to the journal, at once, a
  `memory.intent` per file (digests before and after, ids, versions, the file made ready), the notes that leave
  (`memory.forgotten`) and, for a proposal, `memory.proposed`. **That commit decides**: before it nothing happened, after it
  the change is done. The files then take their place, and `memory.confirmed` closes the write.
- **A crash**: whoever next takes the lock finishes the last write from its files made ready, in their order, where a note
  goes before where it was. A file that something else changed since, or one whose replacement is lost, stops there: the
  note may then be in both places, never in none. A call that failed after the commit is finished the same way.
- **A file changed by another hand** suspends its notes: each waits for the user, with a version above any the journal
  ever named for it, so that an earlier file put back does not pass for one already read. A suspension cut short vouches
  for nothing: the file it was about to replace is still not ours. An unreadable file, or one too large to be suspended, is
  reported and never overwritten; its project has no notes until it is repaired or removed.
- **A write of an earlier version** names no file made ready (no `write`, no `part`). Cut short, it leaves the old file or
  the new one, told apart by their digests when they are read.

```
 lock ─> finish the last write ─> read, suspend, follow the corrections
                                    │
                                    v
          files made ready ─> journal commit ─> files moved ─> confirmed ─> unlock
                 │                  │                │
 killed here:    └ nothing changed  └────────────────┴ finished by the next holder of the lock
```

## States

| State | Given | How it leaves |
|---|---|---|
| `proposed` | no | approved, refused, or erased after 14 days |
| `active` | yes | corrected, forgotten, or 90 days without a confirmation |
| `stale` | no | confirmed or forgotten |
| `suspended` (`file`, `folder`, `launch`, `moved`) | no | confirmed or forgotten |

A decision names the version the user read. Any other one is refused (`memory_version`) and saves nothing.

A correction (`replaces`) shows the text it erases, the project's own note or the user's, and erases that one alone: a copy
of it in another project stays. Its version also stands for that note: once the note changed, changed scope or went, the
correction gets another version, and an approval that came from the earlier reading is refused. While the user's file
cannot be read, a correction of one of its notes is refused too (`memory_unreadable`).

A note that left, forgotten, refused or replaced, does not come back when its first request (`key`) is sent again.

## What a turn is given

Ahead of the user's message, never in the instructions: a header that says these are facts, possibly out of date, then one
line per note with its id, scope and date, its text quoted as JSON. The whole list at first, then what changed. A
conversation that was compacted, taken back, restarted or replaced gets the whole list again. Read again at every message:
a note forgotten elsewhere is withdrawn at the next one. The journal holds `memory.given` with ids and versions. A memory
that cannot be read, its folder included, never stops a turn: the thread says so (`memory.unread`) at each message when the
conversation holds notes, else once.

Two programs that set a flag at once do it one after the other, so a memory turned off stays off. An Orcharness from before that
lock does not wait for it: setting another flag at the very same moment, it may put back the file it had read. A limit accepted
as it is.

Without a note, a message leaves as written and no folder is made. The instructions alone are longer, by how to propose a note:
529 characters in the Kernel, 239 beside the short instructions, 684 in Bash. A session opened before the notes were on is told
once that it may propose some, when it is reopened.

Bash asks the Kernel through the client (gateway op `memory`), and journals the same events
([PRD 09](../../bash/docs/prd/09-notes-between-sessions.md)).

## Proposing

`orcharness.remember(text, user=False, replaces=None)` calls `memory.propose`; in Bash, the command `remember`. No card, in
any mode, Plan included: nothing changes for any model until the user decides. At most 3 per turn, counted under the lock
that keeps them, and 10 waiting per scope. Refused:

- a text that holds a known form of token, a value of the project's `.env` files, of the vault or of the providers;
- in the Kernel, any proposal of a session that read a secret ([taint.md](taint.md)): it may hold it under a form no filter
  knows. Bash does not follow this;
- a sub-agent, an offline session, one that leaves nothing behind.

**The central risk** is a note written under the influence of a page, an MCP result or a foreign file, then read as true for
ever. Taint does not see it. So the user approves each note alone, with what the session had received
(`origin.sources`: pages, searches, MCP servers, folders beside the project, those of the sessions it was forked from
included). A file that a cell opened elsewhere is not journaled. `sourcesKnown: false` says that the harness cannot tell:
always from Bash, and in a session that goes on in a conversation of the engine's own CLI.

## Forgetting

The note leaves the file at once, and the answer names the sessions that were given it or wrote it. What it does not do:

- those sessions keep the words in their conversation: they are told at their next message that the note no longer holds;
- a proposal stays in the code of the cell or the command that made it, so in that session's journal and thread, until the
  session is deleted. The memory's own events hold no text, and neither do errors;
- a Kernel session deleted since is no longer named; a Bash one still is, by its id;
- what was sent to a provider stays there, and a backup of the data directory keeps the old file.

## Limits

- In full access, an agent has the user's rights and may write these files. The change is seen, not prevented, and an
  agent that also writes the journal is not seen.
- A secret of no known form, in no file the harness reads, is not recognized. A value too common to be one (`true`, `3000`)
  is not refused.
- Rules ([project-rules.md](project-rules.md)) are instructions and prevail; notes are facts. Skills
  ([skills.md](skills.md)) are procedures.
- Off, nothing is given or added; what is kept can still be read, forgotten and refused.
- `ORCHARNESS_MEMORY_DAYS_AHEAD=<n>` moves the memory's clock forward, for tests: notes age, none gets younger.

## The gate

[`tools/bench/memory`](../../tools/bench/memory/README.md): four cases in two sessions, without notes, with one, and with the
same words in `AGENTS.md`, five times each. The rule was fixed before the first run: without a gain, the flag stayed off.
Played on 31/12/2026 in the Kernel at `d473aed`, 60 runs per provider, none discarded. Verdict: `go` twice.

| | Codex, `gpt-6.1-sol`, medium | Claude, `claude-opus-5-5`, medium |
|---|---|---|
| Two facts in no file: without, note, `AGENTS.md` | 0/10, 10/10, 10/10 | 0/10, 10/10, 10/10 |
| Two facts one can find: without, note, `AGENTS.md` | 10/10, 10/10, 10/10 | 10/10, 10/10, 10/10 |
| Tokens of those (median): without, note, `AGENTS.md` | 63,537, 52,940 (17 % fewer), 52,788 | 32,641, 24,812 (24 % fewer), 24,697 |
| Actions of those (median): without, note, `AGENTS.md` | 4.5, 3.5, 3.5 | 3, 2, 2 |
| Tokens of the campaign | 3.3 M | 1.8 M |

A note does as well as the same words in `AGENTS.md`, not better: it serves what is not in the repository. Not measured: Bash,
which is given the same block, and a memory full of notes that have nothing to do with the task.

## Code

`kernel/core/src/harness/memory/`: `store.rs` (files, lock, versions), `check.rs` (what a note may hold), `project.rs`,
`block.rs` (what is given), `turn.rs`, `propose.rs`. `kernel/host/src/memory.rs`: the calls; `mcp_gateway.rs`: what Bash
asks. `rpc/src/memory.rs`: the contract. `kernel/store/src/transcript/projection/harness.rs`: the two lines of the thread.
