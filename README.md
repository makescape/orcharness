<img src="docs/images/codeharness.svg" alt="Codeharness icon" width="120" height="120">

# Codeharness

[![CI](https://github.com/makescape/codeharness/actions/workflows/harness.yml/badge.svg?branch=main)](https://github.com/makescape/codeharness/actions/workflows/harness.yml)
[![macOS package](https://github.com/makescape/codeharness/actions/workflows/package.yml/badge.svg?branch=main)](https://github.com/makescape/codeharness/actions/workflows/package.yml)

Codeharness is a standalone Rust runtime for coding agents. It runs tasks in isolated workspaces and records their activity. [Codescape](https://github.com/makescape/codescape) installs it as its execution backend on macOS.

## Features

- **Agent tasks** with engine integration, permission checks, and isolated Python kernels.
- **Git workspaces** with dedicated worktrees and checkpoints.
- **Session history** stored in a SQLite event journal.
- **Client integration** through the machine host, the RPC contract, and a generated TypeScript package.

## Getting started

On macOS, building from source requires stable Rust, Git, and Python 3.11 or later. Use Bun for packaging, the Claude bridge, and TypeScript tooling.

### Install in Codescape

1. Open a successful [package build](https://github.com/makescape/codeharness/actions/workflows/package.yml) and download the artifact for Apple Silicon. Downloading requires read access to this repository.
2. In Codescape, open **Réglages → Extensions → Choisir un paquet…** and select the `codeharness-*.tar.gz` from the artifact. [Codescape installation guide](https://github.com/makescape/codescape/blob/main/docs/harness-plugin.md#build-and-install-codeharness)

GitHub Actions builds an archive on pushes to `develop` and `main`. To build one locally, clone the repository and run:

```sh
git clone https://github.com/makescape/codeharness.git
cd codeharness
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
bun scripts-package.ts --archive
```

### Build for Windows

On Windows 11, the same two steps build `codeharnessd.exe` and the Claude bridge with the MSVC toolchain. The daemon has no socket there: a client starts `bin\codeharnessd.exe --stdio --data <directory>` and exchanges JSON lines with it on its standard streams. [Daemon guide](docs/agents/codeharnessd-daemon.md)

```powershell
cd claude-sdk; bun install --frozen-lockfile; bun run build; cd ..
bun scripts-package.ts --archive
```

### Install the standalone CLI

Run these commands from the Codeharness checkout.

```sh
cargo install --path . --bin codeharness --locked --root "$HOME/.local"
"$HOME/.local/bin/codeharness" --version
```

To remove the CLI, run `cargo uninstall --root "$HOME/.local" codeharness`. The install prefix and the harness data directory are independent.

## Development

| Command | Purpose |
| --- | --- |
| `cargo fmt --all --check` | Check Rust formatting. |
| `cargo clippy --workspace --all-targets -- -D warnings` | Lint all Rust targets. |
| `cargo test --workspace` | Run the Rust workspace tests. |
| `(cd claude-sdk && bun run check && bun test && bun run build)` | Type-check, test, and build the Claude bridge. |
| `cargo test -p codeharness-rpc` | Verify the generated TypeScript contract. |
| `CODEHARNESS_WRITE_CONTRACT=1 cargo test -p codeharness-rpc typescript` | Regenerate the TypeScript contract. |

The full workspace suite requires the pinned Claude Code and OpenCode binaries installed by [CI](.github/workflows/harness.yml). Native stream tests use a local fake provider. CLI contract tests that allow skips fail when a required binary is missing if `CODEHARNESS_CONTRACT_REQUIRED=1` is set.

Use an explicit data directory when inspecting a development profile. `cargo run -- status --data <directory>` shows the profile status. `cargo run -- api get "/v1/outcomes?since=24h" --data <directory>` reads recent failures from a running host.

### Feature flags

Use `codeharness flags` to list the flags and their sources. Set a machine default in `flags.json` with
`codeharness flags set <flag> on`, or override it for a run with `CODEHARNESS_FLAGS` or `--flag`.

| Flag | Stage | Default | Purpose |
| --- | --- | --- | --- |
| `web.access` | Beta | On | [Public web fetch and search for codeharness-mode kernels](docs/agents/web-access.md). |

## Client integration

Rust clients pin `codeharness-host`, `codeharness-rpc`, `codeharness-platform`, and the launcher crates to an immutable Git revision and maintain their own Cargo lockfile. Desktop builds leave the host's `server` feature disabled. Install [the generated TypeScript client](packages/harness-client/README.md) with Bun from that same revision.

Codescape pins the repository, version, and revision in [`harness.lock`](https://github.com/makescape/codescape/blob/main/harness.lock). Its `make harness` target builds the pinned revision and installs the package. The native Claude bridge can also be supplied separately as `claude-sdk/dist/codeharness-claude-sdk` with its `manifest.json`. [Bridge packaging](claude-sdk/README.md)

## Repository layout

- Core runtime, engines, kernels, containment, Git, and storage. [crates/](crates/)
- Machine host and versioned RPC contract. [host/codeharness-host/](host/codeharness-host/) · [host/codeharness-rpc/](host/codeharness-rpc/)
- Claude Agent SDK bridge and generated TypeScript client. [claude-sdk/](claude-sdk/) · [packages/harness-client/](packages/harness-client/)
- Standalone CLI and integration tests. [src/](src/) · [tests/](tests/)
- Bundled use cases, benchmark tools, and Terminal-Bench runners. [Case fixtures](crates/codeharness-bench/fixtures/) · [Benchmark tools](tools/bench/) · [Terminal-Bench](tbench/)
- Architecture and maintenance guides. [Architecture](docs/agents/architecture.md) · [Working agreements](AGENTS.md) · [Topic guides](docs/agents/)
