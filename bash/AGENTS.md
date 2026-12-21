# orcharness-bash working agreements

Follow the [workspace versioning rules](../.claude/rules/versioning.md). Bash inherits the
same version and `v0.0.X` tag as Kernel and orcli.

The repository rules of the root `AGENTS.md` apply here; these add the rules of the minimal harness.

- Goal number one: stay minimal. Every feature added must be justified by the benchmark.
- Code budget: the core (loop + bash tool + skills loading + journal) stays under about 1,500 lines of Rust.
- One tool exposed to the model (`bash`). No new typed tool without a PRD. MCP servers are a command in bash (`src/mcp.rs`),
  held by the client: this harness starts none and never reads their configuration.
- Linux (Bubblewrap) and macOS (Seatbelt) are supported. What differs between platforms stays in `src/os.rs`
  and the sandbox backends (`src/sandbox.rs`, `src/seatbelt.rs`); other modules call them, not `std::os::unix`
  or `/proc`.
- Secrets are never passed to the sandbox process (not in the environment, argv, or mounted files).
- Every turn is journaled (JSONL) with input, output, cache read and cache written tokens.
- Validation, from the workspace root: `cargo fmt --all --check`, `cargo clippy -p orcharness-bash --all-targets -- -D warnings`,
  `cargo test -p orcharness-bash`, and the same two with `--features api`.
- Docs, code and messages are in English, as in the rest of the repository.
