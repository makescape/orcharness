# Harness working agreements

Read and follow the [versioning rules](.claude/rules/versioning.md) for every version, package
and release change. On `main`, use one shared tag `v0.1.X` for Kernel, Bash and orcli, from
`v0.1.5` to `v0.1.999` without leading zeros. Inser always carries the same number, tag and release.

This repository (`makescape/orcharness`) holds the terminal client `clients/orcli/`, two harnesses and their shared contract: `rpc/` (`orcharness-rpc`, the
wire contract), `kernel/` (orcharness-kernel: the full Rust harness, machine host and Claude bridge) and `bash/`
(orcharness-bash: the minimal harness with one `bash` tool, compared with the kernel on the bench). `bash/` has its own
rules in `bash/AGENTS.md` and may depend on no crate of this repository but `orcharness-rpc`
(`bash/tests/workspace_guard.rs`). Each crate has a module doc (`//!`); `rpc/` and `kernel/frames` deny missing docs.
Read `docs/agents/architecture.md` and the relevant topic documentation before changing behavior.
Use Bun for TypeScript. Keep code, comments and documentation in English; user-visible messages are English (owner decision of 09/12/2026, #213: as Codex CLI and OpenCode, the harness speaks English only; orcli shows its texts as received).
Use isolated kernels for agent execution. Preserve permission, journal and platform guarantees.
Native ACP agents (`agy` first) are an explicit exception granted 01/12/2026: `native`, dev mode only, their own
tools behind harness cards. agy is on standby (the owner has no account yet): compiled only with the cargo feature
`agy` (`cargo test --workspace --features agy`), absent from the default build. See `docs/agents/acp-native-agents.md`.
An orchestration package is declarative, bound by digest and trusted per project. It can only narrow
permissions, and revocation stops bound execution. See `docs/agents/orchestration-systems.md`.
Never modify a consumer application to make this workspace compile or pass its tests.
Once the validation below passes, commit, push and merge each finished change without asking (owner's standing
request, 05/12/2026: they test right after from orcli). A change orcli runs then gets a version bump, a
shared `v0.1.X` tag and its package installed in an isolated orcli profile (`docs/agents/release.md`). Keep unrelated changes intact.

Validation: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
then `cargo test --workspace`. For the bridge: `cd kernel/claude-sdk && bun run check && bun test && bun run build`.
The generated TypeScript contract belongs to `packages/harness-client`; its freshness test runs in `orcharness-rpc`.
Once a branch is merged, `git worktree remove` its worktree so its `target/` goes with it. A review run builds in the
reviewed worktree's `target/`, never in a per-run `CARGO_TARGET_DIR` under `/tmp`.
