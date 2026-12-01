# Claude Agent SDK bridge

This package is the source of the executable used by the Rust Claude driver when `claude.sdk` is enabled, which is the
default since 12/11/2026: a harness without this executable beside it, or named by `TERMORCHARNESS_CLAUDE_SDK`, refuses Claude
sessions in termorcharness mode rather than returning to `claude -p` on its own.
`src/main.ts` calls Anthropic's public Agent SDK and forwards host kernel tools over stdio. It launches the selected
official Claude Code executable with its existing identity; it does not read or renew OAuth credentials.

`package.json` and `bun.lock` select the installed dependencies. `SDK_VERSION` in `src/protocol.ts` is derived from
that exact dependency pin and declares it in the handshake. Rust embeds the same manifest at compilation and checks
that the bridge matches its build. No second SDK version string needs updating. `VERSION` is a separate version of
our bridge protocol and changes only when that protocol changes.

```sh
bun install --frozen-lockfile
bun run check
bun test
bun run build
```

The harness owns construction: `bun run build` produces the native executable and `dist/manifest.json`;
`bun run build:server` produces Linux musl payloads in `dist/<target>/`. Each manifest declares its format, harness
version, SDK version, bridge protocol, target triple, executable name and SHA-256. Deliver the executable with its
manifest; never mix files from different builds.

The desktop script `apps/desktop/scripts/build-claude-sdk.ts` only validates and stages these artifacts. It neither
installs SDK dependencies nor compiles bridge sources. From `apps/desktop`, run `bun run build:sdk` for the native
payload, or `bun scripts/build-claude-sdk.ts --server` for server payloads. The default artifact root is
`claude-sdk/dist`; set `TERMORCHARNESS_CLAUDE_SDK_ARTIFACTS` to consume an extracted delivery without bridge sources.
That root contains the native payload and server target subdirectories. Version, platform, protocol or checksum
mismatches fail before staging. Rust additionally checks the exact SDK version during the runtime handshake.

Local `desktop:dev` and release orchestration build harness artifacts explicitly unless an artifact root is supplied.
Direct `tauri build` and `build:server` consume existing artifacts: build native/server harness payloads first.
Tauri continues to sign and bundle the native sidecar. End users need neither Bun nor `node_modules`: dependencies
are bundled in the executable.
`dist/`, `node_modules/`, and Bun's temporary compilation files are generated artifacts.

The Linux musl server payload is dynamically linked: it requires the architecture's musl ELF loader and a
musl-compatible `libstdc++.so.6` on the remote machine. A glibc-only Debian installation may have neither; installing
the musl loader alone does not make its glibc C++ library compatible. If the executable exists but startup reports
`No such file or directory`, inspect its ELF interpreter and runtime libraries. This dependency is distinct from the
bundled JavaScript packages; the current server delivery does not include these system libraries. Bun's upstream
[static executable request](https://github.com/oven-sh/bun/issues/23910) tracks this limitation.

## Updates

The SDK, Zod, and MCP dependencies are updated as part of an application/server release, not downloaded at session
startup. To update a dependency, select an explicit version with Bun, update the lockfile,
then check types, protocol tests, the signed-out SDK contract and real runtime cases. Rebuild every payload.
A protocol change also needs a protocol version change and matching Rust support. The adapter digest includes the
bridge sources, package manifest and lockfile, invalidating stale local contract validations.

Claude Code itself remains a separate installed program. Its native installer and updates belong to the existing
host maintenance subsystem. `CLAUDE_VERSION` denotes the contract-tested CLI version; legacy Claude accepts other
versions with compatibility advice. The SDK route currently shares that selection: strict compatibility gating for
the SDK/CLI pair is not yet implemented. Do not interpret the dependency pin as an automatic update mechanism or a
claim that every future installed CLI works with this SDK.

See [task-runtime.md](../docs/agents/task-runtime.md) for orchestration, persistence, deletion, benchmarks and limits.
