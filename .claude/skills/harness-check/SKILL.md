---
name: harness-check
description: Verify a Rust change in this harness workspace (rpc, kernel, bash) before calling it done: which commands, which feature checks, and which platform pitfalls. Use after any Rust change, during a refactoring step, or when a harness test fails.
---

# Verify a Rust change

One Cargo workspace (`rpc`, `kernel/*` and `bash`), one `Cargo.lock`. The validation
commands are in `AGENTS.md`; run them from the repository root.

| Files touched | Commands (from the root) |
| --- | --- |
| Any Rust (`rpc/`, `kernel/`, `bash/`) | `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` |
| `orcharness-kernel-sandbox` (features `container`, `host`) or `orcharness-kernel-host` (feature `server`) | add `cargo check -p orcharness-kernel-host --features server --bin orcharness-kernel-server` and `cargo check -p orcharness-kernel --features tbench` |
| `rpc` (wire contract) | `cargo test -p orcharness-rpc`; regenerate `packages/harness-client` with `ORCHARNESS_KERNEL_WRITE_CONTRACT=1 cargo test -p orcharness-rpc typescript` |
| `kernel/claude-sdk` (Claude bridge) | `cd kernel/claude-sdk && bun run check && bun test && bun run build` |
| Documentation links (`README.md`, `AGENTS.md`, `docs/agents`, `tools/bench/**/README.md`, skills) | `cargo test -p orcharness-kernel --test doc_links` |

One crate during development: `cargo test -p orcharness-kernel-git`; one test: `cargo test -p orcharness-kernel-core recap`.
At the very end, run the full workspace line, never only the modified crate.

Consumers take `orcharness-kernel-host`, `orcharness-rpc`, `orcharness-kernel-platform` and the launcher crates as Git dependencies pinned to a
revision: never modify a consumer application to make this workspace compile or pass its tests.

## Pitfalls

- Always pass `--data` with the CLI: `cargo run -q -p orcharness-kernel -- <command> --data <dossier>`. Without it, it writes to the real
  default data directory (`C:\orcharness` on Windows, `~/Library/Application Support/orcharness` on macOS).
- On Windows, test directories go through `tempdir()` (system drive root): under `C:\Users`, git and Node fail in AppContainer.
- Exclude a test from a platform only case by case, with its reason written down.
- A test that cannot run here goes through `orcharness_kernel_sandbox::testing` (`backend_or_skip`, `seatbelt_or_skip`, `skip`) and then
  `return`: one `SKIPPED <test> (<file:line>): <reason>` line in the `cargo test` output, never a silent `return`. libtest still counts
  the test as `ok`: read the `SKIPPED` lines. With `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`, a skip fails the test.
  On Linux, the Landlock backend requires kernel 6.7+ and user namespaces: without them, any test that launches an engine
  or a kernel is skipped. In Docker, launch the container with `--security-opt seccomp=unconfined --security-opt systempaths=unconfined`
  (never `--privileged`), and run tests as a non-root user. Only contracts for missing CLIs are then skipped; on macOS, none are.
- Contract tests (`kernel/engine-*/tests`) launch installed Codex and Claude Code offline: no subscription is used. A Codex or OpenCode that is not the pinned version is skipped (`SKIPPED`); the Claude contract checks the installed version whatever it is and prints a `CONTRACT … not the validated version` line when it is not `CLAUDE_VERSION`. Only `ORCHARNESS_KERNEL_<ENGINE>_CONTRACT_VERSION`, when someone sets it (nightly drift, `validate-engine`), requires an exact version: if a test fails on it, read that variable and `CODEX_VERSION` / `CLAUDE_VERSION` before fixing anything else.
- A `bench` run whose control (`"control": true`) fails is invalid: do not derive a score from it.

## When it fails at runtime

Read the backoffice before rereading the code:

```bash
cargo run -q -- api get "/v1/outcomes?since=24h" --data <dossier>
```

Then use `journal check --task <task> --data <dossier>` for task details.

## Report

State the commands run and their actual result. Say when a test was not run (too long, platform unavailable).
