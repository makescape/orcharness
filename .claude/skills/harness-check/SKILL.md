---
name: harness-check
description: Verify an escape Rust change (harness/, harness/host, apps/desktop/crates, apps/desktop/src-tauri) before calling it done: which workspace, which commands, and which Windows pitfalls. Use after any Rust change, during a refactoring step, or when a harness test fails.
---

# Verify a Rust change

Two Cargo workspaces, two `Cargo.lock` files. A crate from `harness/crates` or `harness/host` (`escape-host`) is compiled
in both: verify it in both.

| Files touched | Commands (from the root) |
| --- | --- |
| `harness/src`, `harness/crates/*`, `harness/tests` | `cd harness && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` |
| `apps/desktop/crates/*`, `apps/desktop/src-tauri` | `cd apps/desktop && bun run rust:fmt && bun run rust:lint && bun run rust:test` |
| `harness/host/*` (`escape-host`, used by the app) | both lines above |
| A `harness/crates/*` crate used by the app (`escape-api`, `-core`, `-engine-*`, `-kernel`, `-platform`, `-sandbox`, `-store`) | both lines above |
| `escape-sandbox` (features `container`, `host`) or `escape-host` (feature `server`) | add `cd harness && cargo check -p escape-host --features server --bin escape-server` and `cd harness && cargo check --features tbench` |
| A Tauri or RPC command | `cd apps/desktop && bun test tests/tauri-commands.test.ts` |

One crate during development: `cargo test -p escape-git`; one test: `cargo test -p escape-core recap`.
At the very end, run the full workspace line, never only the modified crate.

## Pitfalls

- **Do not touch Rust during an in-app run**: `tauri dev` restarts the app, including turns in progress.
- Always pass `--data` with the CLI: `cargo run -q -- <commande> --data <dossier>`. Without it, it writes to the real `C:\escape`.
- On Windows, test directories go through `tempdir()` (system drive root): under `C:\Users`, git and Node fail in AppContainer.
- Exclude a test from a platform only case by case, with its reason written down.
- A test that cannot run here goes through `escape_sandbox::testing` (`backend_or_skip`, `seatbelt_or_skip`, `skip`) and then
  `return`: one `SAUTÉ <test> (<fichier:ligne>) : <raison>` line in the `cargo test` output, never a silent `return`. libtest still counts
  the test as `ok`: read the `SAUTÉ` lines. With `ESCAPE_CONTRACT_REQUIRED=1`, a skip fails the test.
  On Linux, the Landlock backend requires kernel 6.7+ and user namespaces: without them, any test that launches an engine
  or a kernel is skipped. In Docker, launch the container with `--security-opt seccomp=unconfined --security-opt systempaths=unconfined`
  (never `--privileged`), and run tests as a non-root user. Only contracts for missing CLIs are then skipped; on macOS, none are.
- Contract tests (`escape-engine-*/tests`) launch installed Codex and Claude Code offline: no subscription is used. If they fail on the version, read `CODEX_VERSION` / `CLAUDE_VERSION` before fixing anything else.
- A `bench` run whose control (`"control": true`) fails is invalid: do not derive a score from it.

## When it fails at runtime

Read the backoffice before rereading the code:

```bash
cd harness && cargo run -q -- api get "/v1/outcomes?since=24h" --data C:\escape
```

Then use `journal check --task <task> --data C:\escape` for task details.

## Report

State the commands run and their actual result. Say when a test was not run (too long, platform unavailable).
