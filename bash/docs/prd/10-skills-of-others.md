# PRD 10: skills somebody else wrote

Asked for by the owner on 30/12/2026, for both harnesses. The design they share is in
[extensions.md](../../../docs/agents/extensions.md); this page holds what is particular to this one.

## Problem

- The Kernel installs extensions: packages of skills, commands and MCP servers that the user read and accepted. A session here
  had only their servers, which come by the relay.
- This harness loaded the skills of any repository it was opened in. A skill is instructions for the model: a repository
  somebody cloned gave its own without a question, where the Kernel asks for the user's trust.

## Decision

- The Kernel beside this harness answers for every skill that is not the user's own: those of a project the user trusts, those
  of the extensions installed for it. This harness has no list, no trust store and no reader of packages. It asks through the
  client, as for servers and notes.
- It copies the files itself. The Kernel names them with a digest each; a file is copied only when it holds what its digest
  says, so nothing can change between the Kernel's look and the turn.
- Without an answer, a session has the user's own skills. A project's stay out, and the thread says so once.
- `/skill:name text` is read by the daemon, for every skill. The bench's `run` does not have it.

## Requirements

- FR-001: ahead of each turn, the daemon asks for the skills of the session's folder (`mcpRequest`, op `skills`), and waits 5 s
  at most. A Kernel that is absent, late, older or that answers something else never stops a turn.
- FR-002: each file is read beneath its folder without following a link, and compared with its digest. One that differs leaves
  nothing of the skill: `extension.suspended` in the journal and the thread.
- FR-003: the copies are readable by the turn's sandbox and by nothing else, and are erased when the turn ends, or at the next
  start of the daemon if it was killed.
- FR-004: a project's skill takes the name of the user's own, as with the Kernel. An extension's never does.
- FR-005: a command and a skill with `disable-model-invocation: true` are in no index. The model reads their text when the user
  types `/skill:name`, and at no other time. The thread keeps what the user typed.
- FR-006: a project that declares skills which are not loaded says so once per session (`skills.untrusted`).
- FR-007: `harness_catalog` lists what a session would have, with `source` (`user`, `project`, `extension`) and `userOnly`.
- FR-008: an offline session has the extensions' skills and none of the project's.

## Limits

- The Kernel asks for trust in `.agents/skills` and `.claude/skills` only. Skills in the `skills/` folder at the root of a
  project, which this harness used to load in a session, are not loaded there any more. `run --skills-dir`, and its default
  `<workdir>/skills`, do not change.
- A client that does not answer `mcpRequest`, such as orcli, has the user's own skills alone here.
- A session gets the folder of a skill, not the extension around it: the Kernel leaves out, with its reason, a skill that names
  another of its files.

## Cost

Two modules, `src/daemon/skills.rs` (about 220 lines) and the part of `src/skills.rs` for what the Kernel gives (about 200). The
prompt grows by one line per skill, and by nothing for a command.

## Checks

- `tests/extensions.rs`: a copy made then erased, a wrong digest, a command only when typed, an older Kernel, a project's skills
  before and after the user's trust, the list.
- `tests/offline.rs`: a trusted project's skill stays out of an offline session.
- `src/skills.rs`: what is copied and under which name, a path that leaves its folder.
