<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Version and release

There is one codeharness version, 0.1.0 on 07/11/2026 (DEV-ESC-66): `version` in `[workspace.package]` in `Cargo.toml` is authoritative, copied into `apps/desktop/Cargo.toml` and
`apps/desktop/package.json`; `tauri.conf.json` has none, Tauri reads it from Cargo. `apps/desktop/tests/version.test.ts` fails on any discrepancy, including `Cargo.lock`. It is read through
`codeharness_core::VERSION`, in `task.created.codeharnessVersion` (absent from an older journal), `version` in `harness_status`
("Réglages → Sandbox" (Settings → Sandbox)) and `GET /v1/health`.
`bun run release:check` checks without building (clean tree, unused tag, versions, `codeharness-sandbox` features of the three deliverables, Codex `PACKAGES`, tools, signature);
`bun run release` then builds `codeharness-server` and the app. Without a certificate, the build is unsigned, says so and records it in its manifest. No tag or publication:
the tag command is displayed. Details and signing variables: skill `release`.

## App and codeharness-server updates

Decisions of 08/11/2026 (DEV-ESC-90). The app updates through **`tauri-plugin-updater`** (2.14), controlled on the Rust side by `apps/desktop/src-tauri/src/updates/`: `policy.rs` (URL, schedule, versions, text), `state.rs` (update status, without Tauri, tested), `mod.rs` (check, download, installation, commands `app_update_status`, `app_update_check`, `app_update_install`). The window never calls the plugin: there is no `updater:` permission in `capabilities/main.json`, only these three commands.

- **Publication**: GitHub Releases in the **public** `makescape/escape-releases` repository (created on 08/11/2026 under `MakFly`, transferred with the code and `escape-compat` to the `makescape` organization on 10/11/2026; the old addresses redirect; those of private `makescape/makescape` (recreated clean on 11/11/2026 after the 10/11 credential theft) cannot be downloaded without an account). The app reads `https://github.com/makescape/escape-releases/releases/latest/download/latest.json` (`PUBLISHED_URL`, also in `plugins.updater.endpoints` in `tauri.conf.json`). `CODEHARNESS_UPDATE_URL` supplies another, or `off` supplies none, as with `CODEHARNESS_COMPAT_URL`; tests never read the published address (`PUBLISHED` is `None` under `cfg(test)`). **HTTPS only**; a debug build also reads `http://127.0.0.1`/`localhost` for a test server, never a release (the plugin also refuses `http` outside debug).
- **Updater key**: Ed25519 (minisign), separate from Developer ID and Authenticode, generated outside the repository on 08/11/2026: `~/.tauri/escape-updater.key` (private, no password, 0600) and `~/.tauri/escape-updater.key.pub`. Only the public key is in the repository (`plugins.updater.pubkey` in `tauri.conf.json`). `requireSignedVersion` is true: the signature must bind the announced version (the `version:` trust comment that the Tauri CLI writes), otherwise a forged response could serve an older signed version. Losing the private key means installed apps can no longer be updated: keep a backup outside the repository. Changing it requires an intermediate version signed by the old key that includes the new one.
- **In the app**: under the `app-updates` dev feature, the window requests a check at startup and then every 30 minutes; Rust checks only six hours after the last successful check, and after a failure waits 15 min, 30 min, 1 h… up to 6 h (`backoff_ms`): never a loop. "Vérifier maintenant" (check now) overrides this. An announced version that is not strictly newer is never offered (`version_comparator`, regardless of `allowDowngrades`). The package downloads in the background (at most 30 min) and its signature is checked by `download` against this build's key; if rejected, nothing is kept and the screen says so in red ("Signature invalide : la mise à jour est refusée et rien n'est installé" (Invalid signature: the update is rejected and nothing is installed)). Once verified, the update waits for a click. **"Mettre à jour et redémarrer"** (update and restart) is refused, with the reason, while a session on This PC has a turn in progress (`has_running_tasks` in the window harness), an engine is being updated (`updating_an_engine`), a session has queued messages (window), or `codeharnessd` has agents working. Once the decision is made, `harness_start`, `harness_resume` and `harness_send` are refused (`refuse_while_installing`) until restart or refusal. `install` checks the signature again, replaces the app (on macOS, the `.app` whose executable is running, reverting to the old one if replacement fails), then `app.restart()`. A failure keeps the current version, reports it, and keeps the package for another manual attempt.
- **`codeharnessd`** (dev `daemon`): before installing, the window sends it `server_shutdown`, which its gate refuses while agents are working there: the update then waits until it is free. Once free, it stops, and the restarted window launches `codeharnessd` from the new build (`local::reach_current`). No agent is interrupted.
- **`codeharness-server`** on an SSH machine: the connection always copies the app build into `~/.codeharness/runtime/<sha256>/`. If another build is running, `connections/links.rs` reads its version (`harness_status`): if newer (deployed by a newer app), it stays and is never downgraded (`server::replaceable`); otherwise `server_shutdown` replaces it if idle, and the connection restarts on the app build. When agents are working, the connection keeps it (before DEV-ESC-90, it failed) and `connection_server` returns `behind` with the reason; "Réglages → Connexions" (Settings → Connections) offers "Mettre à jour codeharness-server vers <version>" (update codeharness-server to <version>) (`connection_update_server`), refused while they are working, after which the window rereads sessions and sandbox as after a reconnection. Ending the replaced link is not a disconnection (`Link::retire`).
- **Release**: `bun run release` with `TAURI_SIGNING_PRIVATE_KEY` (path or content) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (empty for our key) adds `bundle.createUpdaterArtifacts` to `tauri build`, checks the update artifact signature against the public key in `tauri.conf.json` and the version (`scripts/updater.ts`, same check as the app), and writes `escape-<version>-<platform>.latest.json` into `target/release/bundle/`. Artifacts: `macos/escape.app.tar.gz` (macOS arm64), `nsis/*-setup.exe` (Windows x64), `appimage/*.AppImage` (Linux). Without the key, the build says so ("PAS d’artefacts de mise à jour signés" (NO signed update artifacts)) and records it in its manifest (`updater: null`); a key without its password variable is an error. `bun run release:publish --dir <folder> --notes <notes.md>` combines the platform fragments, checks each signature again, refuses a version that is not newer than the published one (read from `latest.json`, use `--offline` to bypass), writes `upload/latest.json` and displays the command `gh release create v<version> --repo makescape/escape-releases … --latest`; only `--publish` runs it. `bun run release` publishes nothing.
- **Local test** (08/11/2026, macOS arm64): see the following section.

## Local update test (08/11/2026, macOS arm64)

Without publishing anything or touching the installed app, using a **throwaway** key (`bun x tauri signer generate --ci -p "" -w <tmp>/test.key`), never the one in `~/.tauri`:

- Two debug test builds (`bun x tauri build --debug --bundles app`) with `--config`: identifier `com.aidesignlab.escape.updatetest` (separate webview and SQLite data), `plugins.updater.pubkey` = the throwaway public key; the second with `"version": "0.1.1"` and `bundle.createUpdaterArtifacts`, signed by `TAURI_SIGNING_PRIVATE_KEY=<tmp>/test.key TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""`. CLI 2.12.4 correctly binds the version: trust comment `timestamp:…\tfile:escape.app.tar.gz\tversion:0.1.1`, accepted by `signatureProblem` in `scripts/updater.ts`.
- The 0.1.0 copied to `/private/tmp/…/install/escape.app` (not `/tmp`: Tauri's `current_exe()` refuses a path that goes through a symlink, and verification then fails with this message), launched by mcp-app-desktop with `CODEHARNESS_UPDATE_URL=http://127.0.0.1:8765/<case>/latest.json`, `CODEHARNESS_DATA=<tmp>/data` and `CODEHARNESS_COMPAT_URL=off`; `python3 -m http.server --bind 127.0.0.1` serves four manifests.
- Measured: artifact modified by one byte → "Signature invalide : la mise à jour est refusée et rien n'est installé (The signature verification failed)", next automatic attempt 15 min later; manifest announcing 0.1.2 with the 0.1.1 signature → refused (`SignedVersionMismatch`); manifest 0.0.5 → "à jour" (up to date), nothing downloaded; correct 0.1.1 manifest → downloaded, verified, "prêt à installer" (ready to install), neutral indicator in the status bar. With a turn in progress (scripted ACP agent `fake_acp.py` in `FAKE_TURN=wait` via `CODEHARNESS_OPENCODE`, `engine.sandbox` disabled in the test data `flags.json`, no model), the click returns "Mise à jour refusée : une session travaille sur Ce PC : la mise à jour attend la fin de son tour" (Update refused: a session is working on This PC: the update waits for its turn to finish). With no turn: installation, restart, and the same copy displays "escape 0.1.1 installé · à jour" (codeharness 0.1.1 installed · up to date) (`Info.plist`: 0.1.1).
- `codeharness-server`: `an_older_server_at_work_is_offered_the_app_build_then_restarts_on_it` (`src-tauri/src/connections/server_update_test.rs`, ignored) against a Docker `rust:1` container (user 1000, Docker seccomp profile, so fallback to `host`), reached by a test `ssh` placed first in PATH which runs `docker exec -i -u 1000 … sh -c "<command>"`: never `~/.ssh` or a real machine. An `codeharness-server` 0.0.9 (commit 0f11f8e, version lowered, musl aarch64 built in Docker) with a scripted agent turn: the connection keeps it (`behind`), update is refused, the turn ends, update succeeds, the machine responds with the app build (0.1.0) and its journal retains the completed turn. The container must start from an empty `~/.codeharness` for each attempt.

```
CODEHARNESS_TEST_HOST=esc90 CODEHARNESS_TEST_OLD_SERVER=<ancien codeharness-server> CODEHARNESS_TEST_RELEASE='touch /home/u/agent/release' \
  PATH="<dossier du ssh de test>:$PATH" cargo test -p escape-desktop --lib -- --ignored an_older_server_at_work
```

Not verified: a `release` build signed by Developer ID and notarized (the update then replaces a signed `.app`), Windows (NSIS installer launched by the plugin) and Linux (AppImage), a real release on `makescape/escape-releases`, `codeharnessd` replaced after an actual installation (the refusal by its gate and `reach_current` are the parts already tested), and a real SSH machine.

## Package smoke test

`.github/workflows/package.yml` builds the installable archive, then runs
`host/codeharness-host/tests/package_smoke.rs` on it before uploading it; a red test means no artifact.
Locally:

```sh
(cd claude-sdk && bun install --frozen-lockfile && bun run build)
archive=$(bun scripts-package.ts --archive)
CODEHARNESS_PACKAGE="$archive" CODEHARNESS_CONTRACT_REQUIRED=1 cargo test -p codeharness-host --test package_smoke
```

`CODEHARNESS_PACKAGE` names the archive or a package folder; without it the test is skipped, and
`CODEHARNESS_CONTRACT_REQUIRED=1` turns any skip (no package, no sandbox, no Python 3) into a failure.

What it proves, on the machine that runs it: the archive unpacks into a throwaway folder and every file
matches its `harness.json` digest and executable bit; `launch.program` starts as Codescape starts it
(`--codeharnessd --data <folder>`) and answers `server_version` with the manifest's `version`; with
`CODEHARNESS_CLAUDE_SDK` removed, a Claude session finds the bridge beside the packaged daemon (the
scripted CLI records that its parent is `bin/codeharness-claude-sdk` of the installed copy) and completes a
turn in which `run_code` runs in the sandboxed kernel and its output reaches the answer; a Codex session
completes a turn whose `run_code` writes a file. The agents are the scripted `fake_claude.py` and
`daemon_codex.py`: no model call, no account. Each test has one 180 s deadline for its whole cycle: the
daemon's socket, every RPC (each waits only for what is left, never the client's own 300 s), the turn,
`server_shutdown`, the daemon's exit and the exit of every process it started. A failed turn or an expired
deadline fails the test with the daemon log and the agent log. The daemon runs in its own process group
and a sampler records every descendant (with its start time, so a reused pid is never touched), including
those in another group or left to `launchd`; on any way out the tree is stopped, killed and waited for (at
most 10 s more) before the temporary folder goes, and a clean run fails if one of them outlives the
daemon's exit. It catches the 0.2.0 regression: with the fixed-offset `client_uuid` of 0.2.0 put back,
the Claude turn fails with the bridge's `Invalid input` (checked on 28/11/2026). The 0.2.0 bridge stopped
reading and stayed alive instead; `a_bridge_that_hangs_fails_within_the_cycle_and_leaves_no_process`
replaces the installed bridge by a script that never reads and keeps a child, and checks that the cycle
fails at its deadline (20 s there) and that neither process survives.

What it does not prove: the real Claude Code and Codex releases (the contract tests and
`contract-drift.yml` cover those), a sign-in, a model answer, the engine sandbox (off, as in
`codeharnessd.rs`, because the scripted agents live in the checkout), the Python environment download,
Codescape's installer, catalog signature and upgrade path, or any target but the runner's. It does not
replace the real turn per engine through the candidate package in a disposable Codescape profile, required
before a release (Codescape `docs/codeharness-release.md`).

## Contract drift

`.github/workflows/contract-drift.yml` runs nightly (03:17 UTC) and on `workflow_dispatch`, never on push or PR: on `macos-latest` it installs the latest released Codex, Claude Code and OpenCode and runs each engine's contract tests against it through `CODEHARNESS_<ENGINE>` and `CODEHARNESS_<ENGINE>_CONTRACT_VERSION` with `CODEHARNESS_CONTRACT_REQUIRED=1` (`scripts-contract-drift.ts` resolves versions and writes the job summary). An engine whose latest release is its pinned version is reported and not rerun.
A red job means that release breaks codeharness's contract (or could not be installed): its summary gives the pinned and latest versions, the release date and the failing tests. The pin stays; nothing is changed automatically.
A green job is only evidence for that version on macOS: to adopt it, follow the revalidation order in [engine programs](engine-programs.md) (embedded compatibility manifest first, then the version constant and its package checksums in this repository), and rerun `contracts.yml`.

For a reported regression or candidate release, run `contract-drift` manually with an exact
`codex_version` or `claude_version` (or both). An explicit candidate is tested even if the channel
has moved on or it is already pinned. The Claude job runs both the CLI and the bundled SDK bridge
contracts. For a pin change, `contracts.yml` runs on the pull request and verifies that the embedded
manifest agrees with the tested pins. The workflows provide evidence for a release and leave the pins
and the public manifest under the normal release process.
