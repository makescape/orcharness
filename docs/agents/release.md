## Preparing a release of termorcharness

This page covers what this repository builds and checks for a release. The Codescape app bundle belongs to the
desktop app (`docs/codeharness-release.md` in the Codescape repository).

## Version and tags

There is one version, `version` in `[workspace.package]` of the root `Cargo.toml` (0.2.12 today). Every crate takes it
(`version.workspace = true`); it is read as `termorcharness_core::VERSION`, journaled in each `task.created`
(`termorcharnessVersion`) and returned by `GET /v1/health`. The Claude SDK bridge reads the same field when it is built
(`claude-sdk/scripts/build.ts`) and writes it as `harnessVersion` in `claude-sdk/dist/manifest.json`.

A package carries a build id, `<version>+<7-character commit>`, with `.dirty.<UTC time>` appended when tracked files
have uncommitted changes (`scripts-package.ts`). It is baked into `termorcharnessd` (`TERMORCHARNESS_BUILD_ID`, read by
`daemon/local.rs`) and written as `version` in the package's `harness.json`, so the manifest and the running daemon
report the same id.

Release tags are `vX.Y.Z` on the source commit of that version (`v0.2.0`, `v0.2.1` and `v0.2.2` exist; 0.2.3, the first with a Windows package, and 0.2.4, since 30/11/2026; 0.2.5 is cut from `fe5039b` on the branch `release/0.2.5`, apart from the work then on `main`;
0.2.6, 05/12/2026, from `main`, carries the Plan mode fix for Claude Code, DEV-TOAUTH-14; 0.2.7, the same day, lets Auto run clean web calls,
lockfile writes and read-only MCP tools without a card; 0.2.8, the same day, makes the Plan note ask for a complete, grounded plan; 0.2.9, the same day, relays the engines' native questions and plans to the client; 0.2.10, the same day, asks questions before the plan, titles `run_code` cells and streams Claude's plan; 0.2.11, the same day, adds turn undo, compaction on demand, session titles, full approval cards, project rules, steering and a user shell; 0.2.12, 06/12/2026, opens a folder that holds a worktree task's repository by protecting that repository instead of refusing the folder). Bump the workspace
version for every distinct stable build.

This repository defines no data compatibility floor. The floor that refuses a downgrade onto newer data
(`release-floor`) is enforced by Codescape (see its runbook).

## Building the package

The package is what Codescape installs: `bin/termorcharnessd`, `bin/termorcharness-claude-sdk` beside it, the `LICENSE`
(Apache-2.0) and `NOTICE` that go with any copy, `LICENSE.models-dev` (the MIT text of the catalog the daemon
embeds), and a `harness.json` manifest that pins each file by SHA-256 and
executable bit, with the build id, the target triple, the launch program, the RPC protocol and the bridge's SDK
version.

```sh
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
bun scripts-package.ts --archive
```

`scripts-package.ts` builds `termorcharnessd` in release mode (`cargo build --release --locked`) for the host triple
reported by `rustc -vV`, refuses a bridge built for another version or target or whose file does not match its
manifest, and writes the folder `dist/packages/termorcharness-<build id>-<target>/` (or under `--out <dir>`). With
`--archive` it also writes the `.tar.gz` beside it and prints its path. `--sdk <dir>` takes the bridge from another
folder. (`packages/harness-client` is something else: the generated TypeScript client of the RPC contract.)

The package is built for the machine that builds it: there is no cross-compilation step.

## Targets

macOS on Apple Silicon (`aarch64-apple-darwin`), since 0.2.3 Windows (`x86_64-pc-windows-msvc`), and since 0.2.6 Linux
(`x86_64-unknown-linux-gnu`) are packaged, each built locally on such a machine. The owner's Linux machine builds the
Linux package and runs termorcli on it. It holds no release signing key: a signed catalog entry is made on the machine
that holds the key.

On Linux, termorcli installs a package by hand: copy the package folder to `~/.local/share/termorcli/harness/<build id>`,
check it with `termorcli check-package <folder>`, then write the folder name in `~/.local/share/termorcli/harness/current`.
`termorcli status` then reports the build id. The previous folder stays; writing its name back in `current` returns to
it.

## Continuous integration

There is none: the GitHub Actions workflows were removed on 01/12/2026 (GitHub Actions is refused for this account).
Every check below, and the validation in `AGENTS.md`, runs locally. Nothing publishes the archives any more: the
release repository was deleted on 01/12/2026 (see History).

## Package smoke test

`host/termorcharness-host/tests/package_smoke.rs` checks a built archive. Run it after building:

```sh
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
archive=$(bun scripts-package.ts --archive)
TERMORCHARNESS_PACKAGE="$archive" TERMORCHARNESS_CONTRACT_REQUIRED=1 cargo test -p termorcharness-host --test package_smoke
```

`TERMORCHARNESS_PACKAGE` names the archive or a package folder; without it the test is skipped, and
`TERMORCHARNESS_CONTRACT_REQUIRED=1` turns any skip (no package, no sandbox, no Python 3) into a failure.

What runs: the test file is `#![cfg(unix)]`, so on Windows it compiles to zero tests. On macOS or Linux, with a package, it runs three tests against scripted agents
(`fake_claude.py`, `daemon_codex.py`: no model call, no account), each daemon started as Codescape starts it
(`--termorcharnessd --data <folder>`) in a throwaway folder, with `engine.sandbox` and `kernel.python_env` off in its
data (the scripted agents live in the checkout, which the engine profile denies); the kernel stays in the machine's
sandbox. What each asserts:

- **Install**: each file listed in `harness.json` is present with the listed digest, and one marked executable has
  its execute bit. Not checked: a file of the archive that the manifest does not list (an extra file passes), and
  that a file not marked executable lacks the bit.
- **Claude** (`the_packaged_claude_bridge_runs_a_turn_with_run_code`): `server_version` equals the manifest's
  `version`; with `TERMORCHARNESS_CLAUDE_SDK` removed, a folder task in Auto ends idle with no `error` update, no
  `failed` state and no `turn.failed` in its transcript; the transcript contains `total 8` somewhere (the cell's
  output: this can match the tool result alone, it does not prove an assistant answer); the scripted CLI recorded a
  `run_code` answer that is not an error; and the CLI's recorded parent is `bin/termorcharness-claude-sdk` of the
  installed copy.
- **Codex** (`the_packaged_daemon_runs_a_codex_turn_with_run_code`): the same turn checks, then `hello.txt` written
  by the cell holds `bonjour`.
- **Cycle**: each test has one deadline for its whole cycle (180 s): the socket, every RPC, the turn,
  `server_shutdown`, the daemon's exit and the exit of every process it started. Processes are found by polling `ps`
  every 100 ms from the daemon's process group and parent links: a process that starts and leaves the tree (a
  double fork reparented between two samples) can be missed, and then is neither waited for nor reported.
- **Hang** (`a_bridge_that_hangs_fails_within_the_cycle_and_leaves_no_process`): the installed bridge is replaced by
  a script that never reads and keeps a child. The test passes if the cycle fails in any way within 20 s plus the
  kill wait, both pids were sampled, and neither is alive after. It does not check why the cycle failed: an early,
  unrelated failure after both pids are written passes too.

What it does not prove: the real Claude Code and Codex releases (the contract tests cover
those), a sign-in, a model answer, the engine sandbox, the Python environment download,
Codescape's installer, catalog signature and upgrade path, or any target but the runner's.

A green smoke test, green contracts and green SDK checks are not enough. Before a release, run one real turn per
engine through the candidate package itself, installed in a disposable Codescape profile, as Codescape's runbook
describes. `tools/bench/native-comparison` does not prove a candidate either: it runs the checkout's debug CLI and
bridge.

## Contract drift

To check a newer Codex, Claude Code or OpenCode release against the contract, install it and run its engine's
contract tests with `TERMORCHARNESS_<ENGINE>` pointing at the program, `TERMORCHARNESS_<ENGINE>_CONTRACT_VERSION` set to
its exact version and `TERMORCHARNESS_CONTRACT_REQUIRED=1`:

```sh
cargo test -p termorcharness-engine-codex --test contract
cargo test -p termorcharness-engine-claude --test contract --test sdk_contract   # bridge built first
cargo test -p termorcharness-engine-acp --test opencode
```

The tests are `#![cfg(unix)]`. A pass is evidence for that version on that platform only: to adopt it, follow the
revalidation order in [engine programs](engine-programs.md) (embedded compatibility manifest first, then the version
constant and its package checksums in this repository), then rerun the contract tests at the new pin. Nothing changes
a pin automatically.

## History

- 26/11/2026, `v0.2.0`: the contract suite and the SDK checks all passed, yet every Claude turn through the SDK bridge
  hung until its time limit without a single model call (an invalid message uuid). It was never published as a signed release;
  `v0.2.1` holds the fix. The smoke test catches it now: with the 0.2.0 `client_uuid` put back, the Claude turn fails with the
  bridge's `Invalid input` (checked on 28/11/2026). This is why a real turn per engine through the package is required.
- Until 29/11/2026 this page described the updater of a previous desktop app. That app is gone; Codescape replaced
  it.
- 01/12/2026: the signed release repository (`makescape/codeharness-releases`) and `scripts-release.ts` were deleted; no
  signed catalog is published any more, so Codescape and inser no longer receive harness updates from it.
