# orcharness-bash working agreements

Follow the [workspace versioning rules](../.claude/rules/versioning.md). Bash inherits the
same version and `v0.1.X` tag as Kernel and orcli.

The repository rules of the root `AGENTS.md` apply here; these add the rules of the minimal harness.

- Goal number one: stay minimal. Every feature added must be justified by the benchmark.
- Code budget: the core (loop + bash tool + skills loading + journal) stays under about 1,500 lines of Rust.
- One tool of ours exposed to the model (`bash`). No new typed tool without a PRD. PRD 08 is the exception: in a client's
  sessions, Codex and Claude Code keep their own sub-agents and web search (`--subagents`, `--web-search`). Both are off by
  default, so the bench still measures `bash` alone, and a sub-agent acts only through our `bash`. MCP servers are a command in bash (`src/mcp.rs`),
  held by the client: this harness starts none and never reads their configuration.
  Docker is one too (`src/docker.rs`): the machine's own, outside the sandbox, with the account's rights. In Auto with
  Claude Code, for a client that says a person answers the cards (`attended: true`), its auto mode judges the call
  and no card of ours is shown (D3'). The user's card stays for the other engines, for a client that does not say
  so, and for a Claude account that falls back to Claude Code's `default` mode. Plan, YOLO and unattended runs
  refuse it.
  `put` is the third (`src/folders.rs`, asked for by the owner on 28/12/2026, not by the bench): in a session a client
  opened on several folders, it asks the daemon to write one file outside the project, on a card of its own. Without
  additional folders, neither the command nor its section of the prompt exists.
  `remember` is the fourth (`src/memory.rs`, PRD 09, asked for by the owner on 30/12/2026): it proposes a note to the
  Kernel that keeps them, through the client, without a card. Without such a Kernel it does not exist either.
- A skill the user did not write is loaded only when the Kernel answers for it, file by file (`src/daemon/skills.rs`, PRD 10).
  This harness never decides that a project is trusted, and never reads a package.
- Linux (Bubblewrap) and macOS (Seatbelt) are supported. What differs between platforms stays in `src/os.rs`
  and the sandbox backends (`src/sandbox.rs`, `src/seatbelt.rs`); other modules call them, not `std::os::unix`
  or `/proc`.
- Secrets are never passed to the sandbox process (not in the environment, argv, or mounted files).
- Every turn is journaled (JSONL) with input, output, cache read and cache written tokens.
- Validation, from the workspace root: `cargo fmt --all --check`, `cargo clippy -p orcharness-bash --all-targets -- -D warnings`,
  `cargo test -p orcharness-bash`, and the same two with `--features api`.
- Docs, code and messages are in English, as in the rest of the repository.
