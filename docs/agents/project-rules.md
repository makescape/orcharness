<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Project rules

Rules are written once and apply to every engine (DEV-ESC-61, 07/11/2026): termorcharness reads `AGENTS.md` or `CLAUDE.md` at the task folder's root (for a repository, its worktree: rules from the starting commit, not an uncommitted project change), then in every folder down to the one where the session was opened, after the user's files: `$XDG_CONFIG_HOME/termorcharness/AGENTS.md` or `~/.config/termorcharness/AGENTS.md` on all systems (as with OpenCode), for every engine, then the one the engine's agent reads natively, for that engine only. All are read on the session machine, outside the sandbox (`user_rules` and `native_user_rules` in `HarnessConfig`, set by `termorcharness-host`; the CLI and bench read none). Sole owner, `harness/rules/` in `termorcharness-core`: task files use `read_beneath`, without following links, and their `@path` includes (outside code) are followed only within this folder, never into `.git` or above it through `..`. The block, in English, is capped at 32 KiB (`RULES_LIMIT`): if truncated, it tells the model and the thread tells the user. `compose_instructions` places it as is between termorcharness instructions and the task note, for Codex (`developerInstructions`), Claude Code (`--append-system-prompt`), and sub-agents; Codex no longer reads its own project docs (`project_doc_max_bytes=0`, verified by `debug prompt-input` in the contract test), and Claude Code already read none (`--setting-sources=`, `--safe-mode`). The bench's native mode stays as is (`Engine::takes_rules` false: neither block nor change note). `task.created.rules` journals files, sha256 fingerprints and truncation; before every message and on resume, termorcharness rereads them: a change is journaled (`task.rules_changed`, notice in the thread) and the new block goes before the next message, like a mode-change note. Codex would still read the `AGENTS.md` file in termorcharness's `CODEX_HOME`: termorcharness writes none there. `ContextMeter` does not show a "rules" portion: Claude Code counts them in its system prompt, Codex gives no breakdown.

### Each engine, the files its agent reads natively (28/11/2026)

Measured on 27/11/2026 (Codescape report `2026-11-26-harness-contre-natif.md`, section 5): native Claude Code read the user's `~/.claude/CLAUDE.md`, but Claude through termorcharness did not. Its tests were thinner on the one case that asks for them. In real use, a user who wrote rules for an agent lost them through termorcharness. Each engine now gets, through termorcharness, what its agent would read natively (`RulesFor::of(engine id)`, `Rules::block(engine)`):

- **The user's file of the agent**, after termorcharness's own: for Claude, `$CLAUDE_CONFIG_DIR/CLAUDE.md`, else `~/.claude/CLAUDE.md`. For Codex, `AGENTS.override.md`, else `AGENTS.md`, in `$CODEX_HOME`, else `~/.codex` (`native_user_rules()`). These are the user's variables, not the isolated account's. Other engines get neither file. As with termorcharness's own user file, no `@path` inclusion is followed in it, and an unreadable file stops the task.
- **A project folder with both files**: Claude reads `CLAUDE.md`, the other engines read `AGENTS.md`. A file alone still serves every engine. Inclusions come with the file that includes them, and each comes once per block.
- **The journal**: `task.created.rules` and `task.rules_changed` list every file read. A file that reaches only some engines carries `"for": "claude" | "codex" | "not_claude"`. `bytes` is that of the largest block, and `truncated` is true when any block was cut. A sub-agent gets the block of its own engine, and a change note is written for the engine of the turn.


### Claude Code's own memory (28/11/2026)

Besides its rule files, native Claude Code loads the index of notes it writes for itself (`MEMORY.md` under
`~/.claude/projects/<key>/memory/`). With the experimental flag `claude.native_memory` (off), termorcharness reads that
index at Claude's turns for the folder the user opened and gives it to Claude only, read-only, with the turn's message
and never with the rules or any instruction. Key (and its collisions), what is not read, limits, journal and taint:
[memory.md](memory.md).
