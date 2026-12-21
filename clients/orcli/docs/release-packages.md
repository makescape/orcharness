# Preparing the orcli release packages

Run the [native validation workflow](native-release-ci.md) at the root of
`makescape/orcharness`. One tag identifies the client, Kernel and Bash.
The workflow builds all three from the same revision and tests each platform
before assembling one checksum file. Windows packages contain Kernel only.

For a **client-only** local packaging check, start in `clients/orcli`.

```bash
target=$(rustc -vV | sed -n 's/^host: //p')
bash scripts/package-release.sh --out "dist/matrix/$target"
```

The client-only output is incomplete for distribution. A complete target
also needs the verified host archive, its manifest, the installer and the
smoke receipt described in the [release guide](../../../docs/agents/release.md).

## Tagged prereleases

Each [Orcharness prerelease](https://github.com/makescape/orcharness/releases)
uses a single tag from `v0.0.1` through `v0.0.999`. Supply the tag explicitly
to the [installer](../README.md#install). A new installation uses the release
assets for that tag and reads the matching GitHub release metadata by tag.
It accepts `prerelease: true` for an explicit tag and always excludes drafts.
The CLI and harness must come from the requested version and share a compatible
RPC protocol. Public background checks and automatic upgrades stay disabled.

The installer verifies the CLI archive against `SHA256SUMS`. The candidate CLI
checks the target manifest and archive against the checksums, verifies the
unpacked files against the manifest and probes the daemon's RPC protocol in
a temporary home. Activation switches the CLI and the active harness together,
with rollback if the switch fails. Keep other release series in separate homes.

## Native acceptance before publication

For an offline rehearsal, set `ORCLI_RELEASE_URL` to a `file://` URL for the
assembled assets and `ORCLI_HARNESS_RELEASES` to a `file://` URL for a JSON
release list. Give the candidate its exact `tag_name`, `draft: false` and
`prerelease: true`. Include `name` and `browser_download_url` entries for the
target's manifest, archive and `SHA256SUMS`. Use the actual candidate tag in
place of `v0.0.1` in the commands below. The public installer needs neither
mirror variable.

For `orcli upgrade` and `orcli upgrade --check`, also set `ORCLI_RELEASES_LATEST`
to the client release metadata on that mirror. A combined release list works for
both metadata variables when it includes the client assets. Source builds and
packaged builds in the `0.0.X` series skip public update checks.

Run the following on native macOS arm64 and Linux x86_64 from the assembled assets directory. Use a configured local Codex engine and a fresh working directory for the turn.

```bash
export ORCLI_HOME="$(mktemp -d)"
bash ./install.sh --version v0.0.1 --no-link
cli="$ORCLI_HOME/bin/orcli"
"$cli" --version
"$cli" status
"$cli" --engine codex --json -p 'Reply with exactly ORCLI_RELEASE_SMOKE.'
"$cli" call server_shutdown
```

On a clean Windows x64 machine without Rust or the MSVC build tools, run the equivalent from PowerShell in the assembled assets directory.

```powershell
$env:ORCLI_HOME = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
.\install.cmd -Version v0.0.1 -NoPath
if ($LASTEXITCODE -ne 0) { throw 'Install failed' }
$cli = Join-Path $env:ORCLI_HOME 'bin\orcli.exe'
& $cli --version
& $cli status
& $cli --engine codex --json -p 'Reply with exactly ORCLI_RELEASE_SMOKE.'
```

Confirm the CLI version, effective harness build and RPC protocol from `status`, and `ORCLI_RELEASE_SMOKE` in the turn's JSON `result`. Repeat installation on the same home with the target harness missing or incompatible and confirm that the previous executable and `harness/current` retain their exact contents. Publish and advertise the added targets only after the native acceptance checks pass.
