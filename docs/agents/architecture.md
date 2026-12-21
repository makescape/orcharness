# Repository architecture

This repository holds two harnesses and the contract they share. It owns execution independently of its consumers: no
client checkout is required to build or test it.

- `rpc/` (`orcharness-rpc`): the serde-only wire contract, its version, and the test that keeps the generated TypeScript
  contract current ([rpc/README.md](../../rpc/README.md)).
- `packages/harness-client`: the installable TypeScript contract, generated from `orcharness-rpc`.
- `kernel/`: orcharness-kernel, the full harness ([kernel/README.md](../../kernel/README.md) maps its crates):
  platform, frames, MCP, containment, journal, Git, Python kernel, search and orchestration (`kernel/<crate>`), the engines,
  `kernel/host` (machine host, provider registry, RPC dispatch, local daemon and SSH-server binaries), `kernel/cli` (the
  CLI facade and the end-to-end tests) and `kernel/claude-sdk` (the bridge sources and its native/musl build, with
  versioned manifests and checksums).
- `bash/`: orcharness-bash, the minimal harness with a single `bash` tool, and the bench that compares both
  ([bash/README.md](../../bash/README.md)). It may depend on no crate of `kernel/` but `orcharness-rpc`
  (`bash/tests/workspace_guard.rs`).
- `tbench/`, `tools/bench/`: Terminal-Bench runners and the local benches.

Dependencies flow from platform/protocol/MCP through kernel/storage/Git to core, engines and host. Core has no concrete
engine dependency. No desktop UI code enters this workspace. Only the host uses reqwest.

The Cargo feature `orchestration` of `orcharness-kernel-core` (on by default, forwarded by `orcharness-kernel-host` and the CLI) gates writing
workers (`spawn_task`, `wait`, `result`), orchestration plans (`plan_tasks`) and the auxiliary engines of the experimental
task loop (review, compaction summary). This layer remains experimental; general activation awaits the decisive benchmark. Without the feature the
worker tools are never announced, `runtime.context` and `runtime.verify` are refused, `reviewProtocol` is 0, and past
journal events stay readable; declared agents and `delegate` stay. Core alone: `cargo test -p orcharness-kernel-core --no-default-features`.
Workers exchange no messages with their coordinator; the wakes of `kernel.jobs` keep a per-session opt-out
([workers.md](workers.md#wakes-and-queued-turns)).

The security model (trust boundaries, what each mode and platform sandbox prevents, known bypasses, secrets) is
summarized in [SECURITY.md](../../SECURITY.md), which links each guarantee to its topic page.

The Beta flag `web.access` enables [public web HostCalls](web-access.md) by default in orcharness-mode kernels.
The machine host owns the HTTP transport and fallback engine selection.

The compatibility digest includes this repository's lockfile, core execution environment, containment implementation
and the relevant engine adapter and bridge sources. Removing the former desktop lockfile intentionally invalidates
previous local compatibility validations. The validation runner builds against this repository's own Cargo manifest.

Consumers pin an immutable Git revision and lock their own dependency resolution. The desktop UI and its SQLite workspace
remained in the desktop app Codescape (archived on 10/12/2026); a client's adapters depend on host, RPC, platform and launcher crates.

Use `cargo test -p orcharness-rpc` to verify the generated contract; regenerate with
`ORCHARNESS_KERNEL_WRITE_CONTRACT=1 cargo test -p orcharness-rpc typescript`. TypeScript consumers install `packages/harness-client`.
