<p align="center">
  <img src="docs/images/orcharness.svg" alt="Orcharness icon" width="120" height="120">
</p>

<h1 align="center">Orcharness</h1>

<p align="center">
  Two agent harnesses that share one RPC contract: orcharness-kernel, the full sandboxed harness, and orcharness-bash, the minimal one-tool harness it is measured against.
</p>

<p align="center">
  <a href="https://github.com/makescape/orcharness/releases"><img alt="Version" src="https://img.shields.io/github/v/tag/makescape/orcharness?label=version"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
  <img alt="Rust" src="https://img.shields.io/badge/rust-stable-orange">
  <a href=".github/workflows/native-release.yml">Native release checks</a>
</p>

> [!NOTE]
> The terminal client [orcli](clients/orcli/) lives in this workspace alongside Kernel, Bash and RPC.
> One tag covers the four components, and [Inser](https://github.com/makescape/inser-native) carries the same
> number. The [shared series](docs/agents/release.md#series-shared-with-inser) runs from `0.1.5` to `0.1.999`. Use a separate profile to try it alongside an existing installation.

## Contents

- [The two harnesses](#the-two-harnesses)
- [Platforms](#platforms)
- [Requirements](#requirements)
- [Getting started](#getting-started)
- [Development](#development)
- [Client integration](#client-integration)
- [Security](#security)
- [Repository layout](#repository-layout)
- [Documentation](#documentation)
- [Licence](#licence)

## The two harnesses

| | orcharness-kernel ([`kernel/`](kernel/)) | orcharness-bash ([`bash/`](bash/)) |
| --- | --- | --- |
| Model's tools | `run_code` in a sandboxed Python kernel (plus delegation and workers where on) | one `bash` tool, plus `view_media` |
| Experimental Code Mode (opt-in) | [Select job diagnostics in Python](docs/agents/kernel-jobs.md#code-mode) | [Filter sandboxed command results in QuickJS](bash/README.md#code-mode) |
| Engines | Claude Code, Codex, Grok subscriptions, ACP agents (OpenCode), OpenRouter | Claude Code, Codex and Grok through their CLIs, plus the optional Anthropic API |
| [Extensions](docs/agents/extensions.md) (opt-in) | skills, commands and MCP servers of a repository or a folder, once the user has read them | the same, given by the Kernel beside it |
| Safety | permission modes and cards, journal, taint, kernel and engine sandboxes | bubblewrap sandbox, egress proxy that keeps secrets out |
| Binaries | `orcharness-kerneld` (daemon), `orcharness-kernel` (CLI), `orcharness-kernel-server` (SSH) | `orcharness-bash` |
| Purpose | the product: what orcli runs | the minimal control of the bench ([`bash/bench/`](bash/bench/README.md)) |

Both speak the RPC contract of [`rpc/`](rpc/README.md), versioned by `PROTOCOL_VERSION`; a client such as orcli
refuses a harness of another version. `bash/` may depend on no crate of `kernel/` (`bash/tests/workspace_guard.rs`),
so the bench never compares a harness with itself. The rest of this page is about orcharness-kernel; orcharness-bash has its own
[README](bash/README.md).

orcharness-kernel is a Rust harness that drives coding engines (Claude Code, the Codex CLI, Grok subscriptions, Agent Client Protocol agents such as OpenCode, and OpenRouter models) through one task loop. A task in a Git repository with a commit gets its own worktree; a plain folder is worked in place, and a folder once worked in place stays so even after it becomes a repository with a commit ([session placement](docs/agents/session-placement.md)). In a kernel session (the default, `<engine>@orcharness`) the model runs code through one tool, `run_code` (beside it, delegation and worker tools where those are on), and what it writes runs in a Python kernel. Where a confining backend exists (Seatbelt, Landlock, AppContainer), that kernel is confined in the Plan and Auto permission modes and not in Full access; on an SSH host that falls back to the `host` backend there is no confinement in any mode. A native session (an engine's own tools: the native ACP agent `agy`, on trial and on standby, built only with the cargo feature `agy`: [native ACP agents](docs/agents/acp-native-agents.md#standby-the-cargo-feature-agy)) does not go through that kernel: its tools act outside the kernel, under what the engine itself enforces ([SECURITY.md](SECURITY.md) says what is and is not covered there). The task's events are recorded in a SQLite journal (live text deltas are shown while the model writes and are not journaled: [streaming](docs/agents/streaming.md)). It is the execution backend of orcli (and was that of the desktop app Codescape, now archived); part of it can be run on its own through the `orcharness-kernel` CLI.

## Platforms

- **macOS on Apple Silicon**: packaged (`scripts-package.ts`), sandboxed with Seatbelt.
- **Linux**: packaged for x86_64 (the package orcli installs); its sandbox (Landlock and user namespaces) has its own tests (`kernel/sandbox/tests/linux.rs`, `kernel/sandbox/tests/linux_fallback.rs`). The kernel must have Landlock ABI 4 (Linux 6.7). Where the launcher may not make unprivileged user namespaces (Ubuntu 23.10 and later by default) but `/usr/bin/bwrap` may (an AppArmor profile for bwrap, as Flatpak, Codex CLI and Claude Code ask for), it confines fully the same way through bubblewrap. Where both are refused, it starts with no root step under a partial confinement, Landlock and seccomp alone, which needs Landlock ABI 6 (Linux 6.12) and reports what it loses; see [Linux](docs/agents/linux.md) for the requirements, bubblewrap, the partial confinement and what to do when the sandbox cannot start.
- **Windows**: there is a backend (AppContainer), but it has not been verified on a Windows machine ([Windows](docs/agents/windows.md)).

## Requirements

- The program of each engine you want to drive: Claude Code (`claude`), the Codex CLI (`codex`), Grok (`grok`) or OpenCode (`opencode`). Which program is picked and which versions are known to work: [engine programs](docs/agents/engine-programs.md); how accounts are signed in: [engine accounts](docs/agents/engine-accounts.md).
- For a Grok subscription, the official Grok program (`grok`), in Kernel as in Bash. Sign in through it or choose a device code in orcli: each managed account has its own private folder, where that program keeps the login. See [account ownership and renewal](docs/agents/engine-accounts.md).
- For Claude with orcharness's kernel (`claude@orcharness`), the Claude SDK bridge as well: the `claude.sdk` flag is on by default and routes those turns through `orcharness-kernel-claude-sdk`. A package carries it beside `orcharness-kerneld`; a source checkout builds it with `(cd kernel/claude-sdk && bun run build)` into `kernel/claude-sdk/dist/`, and the standalone CLI finds it through `ORCHARNESS_KERNEL_CLAUDE_SDK`, `runtime/claude-sdk/` in the data directory, or beside its own executable. Without it such a turn fails with an error naming where it looked; `claude.sdk=off` goes back to driving `claude -p` directly (`kernel/engine-claude/src/sdk.rs`).
- OpenRouter models need an OpenRouter key and go through the host (`orcharness-kerneld`, as orcli drives it); the standalone CLI has no OpenRouter engine and rejects any engine name outside its list (`orcharness-kernel --help`).
- Platform limits under the engine sandbox (on by default): on Linux and Windows, the logins of the machine's own Claude Code, Codex and Grok CLIs start nothing (sign in once to an account of the app), and on Linux OpenCode runs in a network namespace of its own, refused where the kernel cannot give it one ([Linux](docs/agents/linux.md)); on macOS OpenCode gets the machine's loopback; on Windows OpenCode is refused. `agy` runs outside the engine sandbox, with the user's rights. Which engines start on Windows has not been verified on a Windows machine.
- Python 3.11 or later for the kernel.
- To build from source: stable Rust, Git, and [Bun](https://bun.sh) for the Claude bridge, the package script and the TypeScript tooling.

## Getting started

### Build a package

A package is the folder or archive orcli installs: `harness.json` (version, `rpcProtocol`, the SHA-256 of each file),
`bin/orcharness-kerneld` and the Claude bridge beside it, and on macOS and Linux `bin/orcharness-bash` (the Windows
package ships the Kernel only). [GitHub prereleases](https://github.com/makescape/orcharness/releases)
contain the native packages, installers and a common checksum file. For a terminal installation,
follow [orcli setup](clients/orcli/README.md#install). To build from source, clone the
repository and run the following commands.

```sh
git clone https://github.com/makescape/orcharness.git
cd orcharness
(cd kernel/claude-sdk && bun install --frozen-lockfile && bun run build)
bun scripts-package.ts --archive
```

### Build for Windows

On Windows 11, the same two steps build `orcharness-kerneld.exe` and the Claude bridge with the MSVC toolchain. The daemon has no socket there: a client starts `bin\orcharness-kerneld.exe --stdio --data <directory>` and exchanges JSON lines with it on its standard streams. [Daemon guide](docs/agents/orcharness-kerneld-daemon.md)

```powershell
cd kernel/claude-sdk; bun install --frozen-lockfile; bun run build; cd ../..
bun scripts-package.ts --archive
```

### Install the standalone CLI

Run these commands from the Orcharness checkout.

```sh
cargo install --path kernel/cli --bin orcharness-kernel --locked --root "$HOME/.local"
"$HOME/.local/bin/orcharness-kernel" --version
```

To remove the CLI, run `cargo uninstall --root "$HOME/.local" orcharness-kernel`. The install prefix and the harness data directory are independent.

The data directory holds the journal, worktrees, logins and `flags.json`.
Linux uses `$XDG_DATA_HOME/orcharness` when the variable is absolute and
`~/.local/share/orcharness` otherwise. macOS uses `~/Library/Application Support/orcharness`.
The CLI accepts `--data <directory>`, the host and `orcharness-kerneld` accept `ORCHARNESS_KERNEL_DATA`.
Linux leaves existing files in place. To reopen the previous directory, run
`orcharness-kernel status --data "$HOME/Library/Application Support/orcharness"`.
orcli supplies its own data directory separately.

## Development

| Command | Purpose |
| --- | --- |
| `cargo fmt --all --check` | Check Rust formatting. |
| `cargo clippy --workspace --all-targets -- -D warnings` | Lint all Rust targets. |
| `cargo test --workspace` | Run the Rust workspace tests. |
| `(cd kernel/claude-sdk && bun run check && bun test && bun run build)` | Type-check, test, and build the Claude bridge. |
| `cargo test -p orcharness-rpc` | Verify the generated TypeScript contract. |
| `ORCHARNESS_KERNEL_WRITE_CONTRACT=1 cargo test -p orcharness-rpc typescript` | Regenerate the TypeScript contract. |
| `cargo test -p orcharness-bash --features api` | Run orcharness-bash's tests, the `api` backend included. |
| `python3 -I -B -m unittest discover -s bash/bench -t bash/bench` | Test the comparison bench without a model (`cargo build -p orcharness-bash` first). |

The full workspace suite requires the pinned Claude Code and OpenCode binaries listed in [engine programs](docs/agents/engine-programs.md). OpenCode's contract tests use a local fake provider. CLI contract tests that allow skips fail when a required binary is missing if `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1` is set.

Use an explicit data directory when inspecting a development profile. `cargo run -p orcharness-kernel -- status --data <directory>` shows the profile status. `cargo run -p orcharness-kernel -- api get "/v1/outcomes?since=24h" --data <directory>` reads recent failures from a running host.

### Feature flags

[`kernel/core/src/flags.rs`](kernel/core/src/flags.rs) defines 22 flags, each with a short description. All are Experimental (16) or Beta (6); five are on by default: `claude.sdk`, `engine.sandbox`, `kernel.jobs`, `kernel.python_env` and `web.access`. A flag never switches off the sandbox's floor, the permission policy or the tool checks.

Each value comes from the last of these that sets it: the default, then `flags.json` in the data directory, then `ORCHARNESS_KERNEL_FLAGS` (comma-separated, `name=on`, `name=off`, or a bare `name` for on), then `--flag name=on` on the CLI. An unknown name or value is an error. The name of a deleted flag (`RETIRED_FLAGS`) in `flags.json` or `ORCHARNESS_KERNEL_FLAGS` is ignored with one log line and dropped at the next write of the file; on the CLI, or required by an orchestration package, it is refused ("retired flag"). `orcharness-kernel flags` lists every flag with its value and source; `orcharness-kernel flags set <flag> on|off|default` writes or removes it in `flags.json`.

## Client integration

Rust clients pin `orcharness-kernel-host`, `orcharness-rpc`, `orcharness-kernel-platform`, and the launcher crates to an immutable Git revision and maintain their own Cargo lockfile. Desktop builds leave the host's `server` feature disabled. Install [the generated TypeScript client](packages/harness-client/README.md) with Bun from that same revision.

orcli uses the workspace’s `orcharness-rpc` crate and installs the package from the same release. It refuses a package or daemon with a different `rpcProtocol`. The native Claude bridge can also be supplied separately as `kernel/claude-sdk/dist/orcharness-kernel-claude-sdk` with its `manifest.json`. [Bridge packaging](kernel/claude-sdk/README.md)

## Security

[Security model](SECURITY.md) states what is protected, what is not, and links each guarantee to its detail page. In short, under a confining backend: the kernel is confined in Plan and Auto, and runs outside the sandbox in Full access; Codex, Claude Code and OpenCode run under their own sandbox profile unless `engine.sandbox` is turned off (OpenCode is refused on Windows); the native agent `agy` does not, nor do stdio MCP servers, which run as plain processes with the user's rights (owner decision, 08/12/2026). On an SSH machine without a sandbox backend, `orcharness-kernel-server` falls back to `host`, where the kernel in every mode, the other children and the engine run with the account's rights. `cargo deny check advisories bans sources` audits dependencies against [`deny.toml`](deny.toml).

## Repository layout

- Terminal client, installers and update checks. [clients/orcli/](clients/orcli/)
- RPC contract shared by the two harnesses, and its generated TypeScript client. [rpc/](rpc/) · [packages/harness-client/](packages/harness-client/)
- orcharness-kernel, the full harness: core runtime, engines, Python kernel, containment, Git and storage. [kernel/](kernel/)
- Its machine host (`orcharness-kerneld`, `orcharness-kernel-server`), its CLI with the integration tests, and its Claude Agent SDK bridge. [kernel/host/](kernel/host/) · [kernel/cli/](kernel/cli/) · [kernel/claude-sdk/](kernel/claude-sdk/)
- orcharness-bash, the minimal harness with a single `bash` tool. [bash/](bash/)
- Bundled use cases, benchmark tools, and Terminal-Bench runners. [Case fixtures](kernel/bench/fixtures/) · [Benchmark tools](tools/bench/) · [Terminal-Bench](tbench/)

## Documentation

Each part has its own entry point: [rpc/README.md](rpc/README.md) (the contract), [kernel/README.md](kernel/README.md) (the crates of orcharness-kernel and how they depend on each other), [bash/README.md](bash/README.md) (orcharness-bash) and [bash/bench/README.md](bash/bench/README.md) (the comparison bench). Topic guides are in [docs/agents/](docs/agents/), starting with [the architecture](docs/agents/architecture.md); the working agreements for contributors are in [AGENTS.md](AGENTS.md). Benchmark tools and their protocols are in [tools/bench/](tools/bench/). How a release is prepared: [release](docs/agents/release.md).

## Licence

Orcharness is under the [Apache License, Version 2.0](LICENSE); [NOTICE](NOTICE) names what it bundles under another licence.
