## Preparing a release of codeharness

This page covers what this repository builds and checks for a release, and its signed catalog. The Codescape app
bundle belongs to the desktop app (`docs/codeharness-release.md` in the Codescape repository).

## Version and tags

There is one version, `version` in `[workspace.package]` of the root `Cargo.toml` (0.2.5 today). Every crate takes it
(`version.workspace = true`); it is read as `codeharness_core::VERSION`, journaled in each `task.created`
(`codeharnessVersion`) and returned by `GET /v1/health`. The Claude SDK bridge reads the same field when it is built
(`claude-sdk/scripts/build.ts`) and writes it as `harnessVersion` in `claude-sdk/dist/manifest.json`.

A package carries a build id, `<version>+<7-character commit>`, with `.dirty.<UTC time>` appended when tracked files
have uncommitted changes (`scripts-package.ts`). It is baked into `codeharnessd` (`CODEHARNESS_BUILD_ID`, read by
`daemon/local.rs`) and written as `version` in the package's `harness.json`, so the manifest and the running daemon
report the same id.

Release tags are `vX.Y.Z` on the source commit of that version (`v0.2.0`, `v0.2.1` and `v0.2.2` exist; 0.2.3, the first with a Windows package, and 0.2.4, since 30/11/2026). 0.2.5 is cut from
`fe5039b` on the branch `release/0.2.5`, apart from the `feat/prepare-session` work then on `main`, to ship the fix that
lets the account of a CLI login the sandbox cannot run sign in as codeharness's own. Bump the workspace version for every
distinct stable build.

This repository defines no data compatibility floor. The floor that refuses a downgrade onto newer data
(`release-floor`) is enforced by Codescape (see its runbook).

## Building the package

The package is what Codescape installs: `bin/codeharnessd`, `bin/codeharness-claude-sdk` beside it, the `LICENSE`
(Apache-2.0) and `NOTICE` that go with any copy, `LICENSE.models-dev` (the MIT text of the catalog the daemon
embeds), and a `harness.json` manifest that pins each file by SHA-256 and
executable bit, with the build id, the target triple, the launch program, the RPC protocol and the bridge's SDK
version.

```sh
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
bun scripts-package.ts --archive
```

`scripts-package.ts` builds `codeharnessd` in release mode (`cargo build --release --locked`) for the host triple
reported by `rustc -vV`, refuses a bridge built for another version or target or whose file does not match its
manifest, and writes the folder `dist/packages/codeharness-<build id>-<target>/` (or under `--out <dir>`). With
`--archive` it also writes the `.tar.gz` beside it and prints its path. `--sdk <dir>` takes the bridge from another
folder. (`packages/harness-client` is something else: the generated TypeScript client of the RPC contract.)

The package is built for the machine that builds it: there is no cross-compilation step.

## Targets

Only macOS on Apple Silicon (`aarch64-apple-darwin`) is packaged today: `.github/workflows/package.yml` runs on
`macos-15`. Linux and Windows have backends in the code (`linux.md`, `windows.md`) but no package and no packaging
job. The Linux workflow job below runs a list of critical tests, not a package.

## Workflows

| Workflow | When | What |
|---|---|---|
| `package.yml` | push to `main` or `develop`, manual | Builds the bridge and the archive on `macos-15`, runs the package smoke test on it, then uploads the archive as a workflow artifact. A red test means no artifact. |
| `harness.yml` | push to `main`, manual; pull requests run only `cargo deny` | On `macos-latest`: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace` with the pinned Claude Code and OpenCode installed. On `ubuntu-latest`: the Linux sandbox and a list of critical-path tests. `cargo deny` (advisories, bans, sources) against `deny.toml`. |
| `contracts.yml` | pull request or push to `main` touching `crates/`, `claude-sdk/`, the compatibility manifest, `Cargo.toml` or `Cargo.lock`; manual | The contract tests of the pinned Codex and Claude Code, and the check that the embedded manifest agrees with the pins. |
| `contract-drift.yml` | nightly, manual | The latest released engines against the contract tests (below). |

The published archive is built by Codescape's release workflow from the tag, not taken from a `package.yml` artifact
(according to Codescape's runbook; that workflow is not in this repository).

## Package smoke test

`.github/workflows/package.yml` builds the installable archive, then runs
`host/codeharness-host/tests/package_smoke.rs` on it before uploading it.
Locally:

```sh
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
archive=$(bun scripts-package.ts --archive)
CODEHARNESS_PACKAGE="$archive" CODEHARNESS_CONTRACT_REQUIRED=1 cargo test -p codeharness-host --test package_smoke
```

`CODEHARNESS_PACKAGE` names the archive or a package folder; without it the test is skipped, and
`CODEHARNESS_CONTRACT_REQUIRED=1` turns any skip (no package, no sandbox, no Python 3) into a failure.

What runs: the test file is `#![cfg(unix)]`, so on Windows it compiles to zero tests; in CI it runs only on the
`macos-15` runner of `package.yml`. On macOS or Linux, with a package, it runs three tests against scripted agents
(`fake_claude.py`, `daemon_codex.py`: no model call, no account), each daemon started as Codescape starts it
(`--codeharnessd --data <folder>`) in a throwaway folder, with `engine.sandbox` and `kernel.python_env` off in its
data (the scripted agents live in the checkout, which the engine profile denies); the kernel stays in the machine's
sandbox. What each asserts:

- **Install**: each file listed in `harness.json` is present with the listed digest, and one marked executable has
  its execute bit. Not checked: a file of the archive that the manifest does not list (an extra file passes), and
  that a file not marked executable lacks the bit.
- **Claude** (`the_packaged_claude_bridge_runs_a_turn_with_run_code`): `server_version` equals the manifest's
  `version`; with `CODEHARNESS_CLAUDE_SDK` removed, a folder task in Auto ends idle with no `error` update, no
  `failed` state and no `turn.failed` in its transcript; the transcript contains `total 8` somewhere (the cell's
  output: this can match the tool result alone, it does not prove an assistant answer); the scripted CLI recorded a
  `run_code` answer that is not an error; and the CLI's recorded parent is `bin/codeharness-claude-sdk` of the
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

What it does not prove: the real Claude Code and Codex releases (the contract tests and
`contract-drift.yml` cover those), a sign-in, a model answer, the engine sandbox, the Python environment download,
Codescape's installer, catalog signature and upgrade path, or any target but the runner's.

A green smoke test, green contracts and green SDK checks are not enough. Before a release, run one real turn per
engine through the candidate package itself, installed in a disposable Codescape profile, as Codescape's runbook
describes. `tools/bench/native-comparison` does not prove a candidate either: it runs the checkout's debug CLI and
bridge.

## Contract drift

`.github/workflows/contract-drift.yml` runs nightly (03:17 UTC) and on `workflow_dispatch`, never on push or PR: on `macos-latest` it installs the latest released Codex, Claude Code and OpenCode and runs each engine's contract tests against it through `CODEHARNESS_<ENGINE>` and `CODEHARNESS_<ENGINE>_CONTRACT_VERSION` with `CODEHARNESS_CONTRACT_REQUIRED=1` (`scripts-contract-drift.ts` resolves versions and writes the job summary). An engine whose latest release is its pinned version is reported and not rerun.
A red job means that release breaks codeharness's contract (or could not be installed): its summary gives the pinned and latest versions, the release date and the failing tests. The pin stays; nothing is changed automatically.
Read the job summary, not the job's colour. A job is green without having tested anything when the latest release is the pinned one (or older) and no candidate was given: every step after the resolution is skipped and the summary says « À jour » or « Non relancé ». A failed resolution, installation or preparatory step turns the job red, and the summary says « Inconnu », « Échec » or « Non exécuté ». Only a summary that says « Réussi » means the contract ran against that version with no test skipped (`CODEHARNESS_CONTRACT_REQUIRED=1`).
Even then it is evidence for that version on macOS only: to adopt it, follow the revalidation order in [engine programs](engine-programs.md) (embedded compatibility manifest first, then the version constant and its package checksums in this repository), then rerun the workflow that runs the pinned version: `contracts.yml` for Codex and Claude Code, `harness.yml` for OpenCode (it installs the pinned `OPENCODE_VERSION` and runs the workspace tests; `contracts.yml` does not touch OpenCode). `contract-drift` takes an explicit candidate for Codex and Claude Code only.

For a reported regression or candidate release, run `contract-drift` manually with an exact
`codex_version` or `claude_version` (or both). An explicit candidate is tested even if the channel
has moved on or it is already pinned. The Claude job runs both the CLI and the bundled SDK bridge
contracts. For a Codex or Claude Code pin change, `contracts.yml` runs on the pull request and verifies that the embedded
manifest agrees with the tested pins. The workflows provide evidence for a release and leave the pins
and the public manifest under the normal release process.

## History

- 26/11/2026, `v0.2.0`: the contract suite and the SDK checks all passed, yet every Claude turn through the SDK bridge
  hung until its time limit without a single model call (an invalid message uuid). It was never published as a signed release;
  `v0.2.1` holds the fix. The smoke test catches it now: with the 0.2.0 `client_uuid` put back, the Claude turn fails with the
  bridge's `Invalid input` (checked on 28/11/2026). This is why a real turn per engine through the package is required.
- Until 29/11/2026 this page described the updater of a previous desktop app (Tauri, `apps/desktop`). That app and
  its folder are gone; Codescape replaced it.

## Signed release for every target

`scripts-release.ts` prepares a release of `makescape/codeharness-releases` from this repository alone (30/11/2026),
so that every client, Codescape on macOS as inser on Windows, reads one catalog. Build a package per target from the
commit of tag `vX.Y.Z` (one machine per target), then:

```sh
bun scripts-release.ts --key <ed25519.pem> <codeharness-0.2.3+<commit>-x86_64-pc-windows-msvc.tar.gz>...
```

It refuses an archive whose build is not `<version>+<tag commit>`, copies each one as `codeharness-<target>.tar.gz`,
reads the latest published `codeharness-catalog.json` and checks its signature (`--previous-public-key <hex>` when it
was signed by another key, `--previous <file>` for a local copy, `--no-previous` for the first release), refuses a
version already published for one of those targets, keeps the 49 previous entries and adds one per archive, then signs
the exact catalog string in Ed25519. It publishes nothing: it prints the `gh release` commands (draft, check of the
downloaded assets, latest). The catalog's format is Codescape's (`schema` 1, `minCodescape` kept), and Codescape keeps
only its own target before choosing: a Windows entry changes nothing for it. The macOS archives published before 0.2.3
keep their name `codeharness.tar.gz`.

Tried on 30/11/2026 with a throwaway key: the published catalog's signature checked against the production key, the
Windows 0.2.3 entry added before the macOS 0.2.2 and 0.2.1 ones, and inser's reader (`src-tauri/src/harness/package.rs`
in inser) refusing the throwaway key, then, given it, reading the entry, extracting the archive and checking each file.

### Key rotation (30/11/2026)

The former release key lives on the MacBook only. A new Ed25519 key was generated on the Windows PC
(`%USERPROFILE%\.codeharness-release\signing-key.pem`, readable by the user alone; public key
`387bcd0b3cbf0c15d24f96c74dfb3813a14caeadf98558618677c68798c3a6ab`). Back it up outside the PC: a lost key cannot
sign a catalog the clients accept. Codescape builds trust only the former key (`0af18e57…`, in
`CODESCAPE_UPDATE_PUBLIC_KEY` at build time), so v0.2.3 was published with:

```sh
bun scripts-release.ts --key "$USERPROFILE/.codeharness-release/signing-key.pem"   --previous <v0.2.2 codeharness-catalog.json> --previous-public-key 0af18e57…   --catalog-name codeharness-catalog-next.json   --carry <v0.2.2 codeharness-catalog.json> --carry-public-key 0af18e57…   dist/packages/codeharness-0.2.3+8d3e33e-x86_64-pc-windows-msvc.tar.gz
```

`codeharness-catalog-next.json` (new key) lists Windows 0.2.3 and the macOS 0.2.2 and 0.2.1 entries;
`codeharness-catalog.json` is the v0.2.2 catalog byte for byte, so Codescape reads the same feed as before. inser trusts
both keys and reads `-next` first. To finish the rotation: build Codescape with both keys
(`CODESCAPE_UPDATE_PUBLIC_KEY=387bcd0b…,0af18e57…`), ship it, then sign `codeharness-catalog.json` itself with the new
key (`--previous-public-key 387bcd0b…` from then on) and stop publishing `-next`. Until then a macOS release signed on
the MacBook must also be added to `-next` from this PC.
Published on 30/11/2026: [v0.2.3](https://github.com/makescape/codeharness-releases/releases/tag/v0.2.3), draft
assets compared with the local files before it became latest, and both catalogs read back anonymously.
[v0.2.4](https://github.com/makescape/codeharness-releases/releases/tag/v0.2.4) followed the same day, with no
`--previous` flags: the latest published catalog is `-next`, signed with this PC's key, which the script checks by default.
`--carry` again copied the v0.2.2 `codeharness-catalog.json` unchanged. Before publication, a Codex turn and a Claude turn
each answered through the candidate package (inser started with `INSER_HARNESS_PACKAGE`). After it, an inser running 0.2.3
installed 0.2.4 in the background and started it at its next harness restart. GitHub's `latest/download` redirect kept
serving v0.2.3 for a few minutes after the release was marked latest.
