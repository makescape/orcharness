# Native release checks

The [workflow](../../../.github/workflows/native-release.yml) runs in `makescape/orcharness`
on a selected internal draft pull request, a manual branch run, or a `v0.0.*` tag.
The [release guide](../../../docs/agents/release.md) covers publication of
verified prereleases under a single workspace tag.

The jobs check out the same full commit for the Rust workspace and its bridge.
Each one checks the version, builds the host and CLI archives, verifies their hashes,
installs the named prerelease from a file URL into a temporary directory, and runs
an offline simulated Codex turn. Each host must answer `--version` and `--rpc-protocol` with the workspace
version and the protocol in the client contract.

| Target | Packaged hosts | Runtime check |
| --- | --- | --- |
| Apple Silicon macOS | Kernel and Bash | Unix socket |
| Linux x86_64 GNU | Kernel and Bash | Unix socket on a kernel with Landlock |
| Windows x64 MSVC | Kernel | Standard input and output |

Each `native-release-<target>-attempt-<n>` artifact contains `release/`,
`smoke.json` and `provenance.json`. The assembly job downloads all three from the
same run, attempt, workflow revision and source commit into `native-matrix/` and creates `verified-native-<n>`.
If a job fails, rerun the entire matrix. A rerun of one target cannot supply the
other two receipts from its attempt.

A local smoke run may use `--local` on `.github/scripts/native-release.ts` for a
dirty build. Its receipts are explicitly local and the assembly step rejects them.
Use `bun test ./.github/scripts/native-release-assemble.test.ts` at the root for
offline checks of missing targets, mismatched versions and modified artifacts.
