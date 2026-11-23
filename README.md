# Execution harness

Standalone Rust execution runtime for coding agents, used by the macOS desktop app in
[makescape/makescape](https://github.com/makescape/makescape).

The runtime owns tasks, engine integration, isolated Python kernels, permissions, Git worktrees, checkpoints and the
SQLite event journal. `escape-host` provides the machine facade and RPC dispatch; `escape-rpc` owns the transport contract.
This workspace builds and tests without a desktop checkout or desktop lockfile.

## Requirements

On macOS: stable Rust, Git and Python 3.11+. Bun is needed only for the Claude bridge and TypeScript tooling.
The full workspace suite requires installed Claude Code and OpenCode programs; CI installs the versions declared in
the engine crates before testing. Native stream tests use a local fake provider, with no paid model call. Other CLI
contracts can skip unavailable programs unless `ESCAPE_CONTRACT_REQUIRED=1` is set.

## Verify

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd claude-sdk
bun run check
bun test
bun run build
```

The native bridge is delivered as `claude-sdk/dist/escape-claude-sdk` and `manifest.json`.
See [bridge packaging](claude-sdk/README.md) for manifests, checksums and the runtime version handshake.

## Consume

Rust consumers use the `escape-host`, `escape-rpc`, `escape-platform` and launcher crates as Git dependencies pinned to an
immutable revision. Each consumer owns its Cargo.lock. Do not enable the host's `server` feature in a desktop build.

The generated TypeScript package is `packages/harness-client`. Install it with Bun from a checkout at the same revision.
Verify it with `cargo test -p escape-rpc`; regenerate with
`ESCAPE_WRITE_CONTRACT=1 cargo test -p escape-rpc typescript`.

The desktop's installer records the repository, package version and exact revision, installs sources in an ignored
dependency directory, and installs the TypeScript package. Bridge artifacts can be supplied separately.

To install the standalone CLI from this checkout, use
`cargo install --path . --bin escape-harness --locked --root <prefix>`.
Run `<prefix>/bin/escape-harness --version` to check it. Remove the CLI with
`cargo uninstall --root <prefix> escape-harness`. The install prefix and
the data directory are independent.

### Install the macOS harness in Codescape

Open a successful [Escape Harness package build](https://github.com/makescape/escape-harness/actions/workflows/package.yml)
and download the `escape-harness-*.tar.gz` artifact for Apple Silicon. In Codescape, open
**Réglages → Extensions → Choisir un paquet…** and select the archive as downloaded.
The source repository is private, so GitHub requires an account with read access.

The workflow builds on pushes to `develop` and `main`. To build the same archive locally,
run `bun run build` in `claude-sdk`, then `bun scripts-package.ts --archive` from this checkout.

## Structure and maintenance

See [architecture](docs/agents/architecture.md), [working agreements](AGENTS.md) and the topic files in `docs/agents/`.
`cargo run -- status --data <directory>` inspects a profile; always use an explicit data directory for development.
`cargo run -- api get "/v1/outcomes?since=24h" --data <directory>` reads recent failures from a running host.

The CLI, host, contract and bridge are versioned here. Update a consumer by changing its pinned revision, reinstalling,
and verifying its integration; do not edit installed dependency sources.
