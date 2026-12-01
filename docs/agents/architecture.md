# Standalone harness architecture

This repository owns execution independently of its consumers. No app checkout or desktop lockfile is required.

- `crates/`: platform, protocol, MCP, containment, journal, Git, kernel, search, orchestration, engines and benchmarks.
- `host/termorcharness-host`: machine host, provider registry, RPC dispatch, local daemon and SSH-server binaries.
- `host/termorcharness-rpc`: serde-only contract and generated TypeScript contract tests.
- `packages/harness-client`: installable TypeScript contract, generated from `termorcharness-rpc`.
- `claude-sdk`: bridge sources and native/musl artifact build, with versioned manifests and checksums.
- `src/`: the CLI facade. `tests/`: end-to-end verification.

Dependencies flow from platform/protocol/MCP through kernel/storage/Git to core, engines and host. Core has no concrete
engine dependency. Tauri never enters this workspace. Only the host uses reqwest.

The Cargo feature `orchestration` of `termorcharness-core` (on by default, forwarded by `termorcharness-host` and the CLI) gates writing
workers (`spawn_task`, `wait`, `result`), orchestration plans (`plan_tasks`) and the auxiliary engines of the experimental
task loop (review, compaction summary). This layer remains experimental; general activation awaits the decisive benchmark. Without the feature the
worker tools are never announced, `runtime.context` and `runtime.verify` are refused, `reviewProtocol` is 0, and past
journal events stay readable; declared agents and `delegate` stay. Core alone: `cargo test -p termorcharness-core --no-default-features`.
Coordinator/worker messaging is separately gated:
`orchestration.mail` gates `send_task` and ordinary delivery; `orchestration.wake` gates completion
mail and idle coordinator wakes, with a separate per-session opt-in. Both default off; see [workers.md](workers.md#messaging).

The security model (trust boundaries, what each mode and platform sandbox prevents, known bypasses, secrets) is
summarized in [SECURITY.md](../../SECURITY.md), which links each guarantee to its topic page.

The Beta flag `web.access` enables [public web HostCalls](web-access.md) by default in termorcharness-mode kernels.
The machine host owns the HTTP transport and fallback engine selection.

The compatibility digest includes this repository's lockfile, core execution environment, containment implementation
and the relevant engine adapter and bridge sources. Removing the former desktop lockfile intentionally invalidates
previous local compatibility validations. The validation runner builds against this repository's own Cargo manifest.

Consumers pin an immutable Git revision and lock their own dependency resolution. The desktop UI and its SQLite workspace
remain in `makescape/makescape`; its adapters depend on host, RPC, platform and launcher crates.

Use `cargo test -p termorcharness-rpc` to verify the generated contract; regenerate with
`TERMORCHARNESS_WRITE_CONTRACT=1 cargo test -p termorcharness-rpc typescript`. TypeScript consumers install `packages/harness-client`.
