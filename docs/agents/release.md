# Preparing a release of Orcharness

## Series shared with Inser

One source revision covers Kernel, Bash, orcli, the Claude bridge and the shared Rust RPC crate.
The version lives in `[workspace.package]` in `Cargo.toml`. Inser always carries the same number,
tag and release. The series runs from `0.1.5` through `0.1.999`, with no zero padding: Inser had
already published `0.1.0` to `0.1.4`. A tag such as `v0.1.12` identifies all of those
components. Linux and macOS include both hosts. Windows includes Kernel. Linux x64 also has the
[server package](#the-server-package) of a machine reached over SSH. Never create
a second tag to identify an individual host.

The build ID adds the source revision. The RPC protocol is a separate integer.
A patch release can keep the same protocol. Older packages can legitimately report
different host versions.

### Changing the number

From the repository root, run the following checks before validating a change.

```sh
bun scripts-release.ts check
bun scripts-release.ts bump dev --inser ../inser-native --dry-run
bun test ./scripts-release.test.ts ./.github/scripts/native-release-assemble.test.ts
cargo test --locked -p orcli
```

`bun scripts-release.ts bump dev --inser ../inser-native` updates Cargo and the local members of
the lockfile in both repositories. It refuses to run without Inser or from two different numbers.
In that last case, give the wanted number in place of `dev`: it must be newer than both. The tool verifies every input before writing. It refuses to overwrite
a concurrent edit, attempts to restore its own changes on error and reports recovery failures.
After a machine interruption, inspect both diffs and rerun the checks before packaging.
Inser keeps its own signed distribution channel, under the same number.

### Shipping and recovery

[Native checks](../../clients/orcli/docs/native-release-ci.md) exercise one revision on
all three targets. Each job tests a real staged CLI and host with a simulated Codex.
The Linux job also extracts the staged server package, checks its version and protocol, and calls it through `attach`.
The `SSH server tests` job runs the server's own tests, and the final job waits for it too.
The final job rejects an incomplete matrix, different commits or workflows, local
artifacts, mismatched versions or protocols, and changed files. It produces a single
`SHA256SUMS` covering the platform archives, manifests and installers: 14 files, two of them the server's archive
and manifest. A Linux job without them is rejected.
Keep the per-platform receipts with the combined artifact.

A signed `v0.1.X` tag starts native validation. The workflow never publishes files.
After a successful run on that tag, download the verified aggregate and the three
per-platform artifacts. Check the peeled tag, commit, run, attempt and workflow SHA.
Reassemble with the same checks as CI and compare every file with the aggregate.
Create a GitHub release as a draft against the existing tag, upload the aggregate,
download it again and verify the checksums before publishing. Confirm the published
downloads match. A release must be complete before Inser records its pins and ships
under the same number. If a tag has been published, correct issues in the next patch.

The stable `publish` command refuses this series. The release installer requires an explicit
version. Use an empty `ORCLI_HOME` and keep the previous client and data
together for recovery. The orcli source now lives in `clients/orcli` in this workspace.
Earlier release links are retired. A client with a retired URL needs its existing package,
a saved copy of the exact archive, or a new client with a verified pin.

## Build metadata and earlier releases

The Kernel workspace version is `version` in `[workspace.package]` of the root `Cargo.toml`. Kernel crates take it
(`version.workspace = true`); it is read as `orcharness_kernel_core::VERSION`, journaled in each `task.created`
(`orcharnessVersion`) and returned by `GET /v1/health`. The Claude SDK bridge reads the same field when it is built
(`kernel/claude-sdk/scripts/build.ts`) and writes it as `harnessVersion` in `kernel/claude-sdk/dist/manifest.json`.

A package carries a build id, `<version>+<7-character commit>`, with `.dirty.<UTC time>` appended when there are
uncommitted changes or untracked source files (`scripts-package.ts`). It is baked into `orcharness-kerneld` and
`orcharness-kernel-server` (`ORCHARNESS_KERNEL_BUILD_ID`, read by
`daemon/local.rs`) and written as `version` in the package's `harness.json`, so the manifest and the running daemon
report the same id. `orcharness-kernel-server --version` prints it too; the `--version` of the other programs gives the
workspace version alone.

Packaging remaps the builder's home in Rust source paths, preserving explicit Rust flags from the environment.
On Windows it maps both slash forms, strips the profile prefix from MSVC C and C++ source paths, and records
only the PDB filename in the executable's debug directory. This covers native sources such as AWS-LC, which
passes `__FILE__` to its error library. Cargo diagnostics containing the profile path are withheld on Windows.
On macOS and Linux it also maps the home in C source paths (`-ffile-prefix-map`): `orcharness-bash` embeds QuickJS,
which cc-rs compiles outside rustc's remapping. Every packaged executable is checked for the builder's home before copying. The Windows check also recognizes
case and separator variants and UTF-16LE strings, and reports only the package member on failure.

Historical versions used tags of the form `vX.Y.Z` on the matching source commit (starting with `v0.2.0`, `v0.2.1` and `v0.2.2`, 0.2.3, the first with a Windows package, and 0.2.4, since 30/11/2026; 0.2.5 is cut from `fe5039b` on the branch `release/0.2.5`, apart from the work then on `main`;
0.2.6, 05/12/2026, from `main`, carries the Plan mode fix for Claude Code, DEV-TOAUTH-14; 0.2.7, the same day, lets Auto run clean web calls,
lockfile writes and read-only MCP tools without a card; 0.2.8, the same day, makes the Plan note ask for a complete, grounded plan; 0.2.9, the same day, relays the engines' native questions and plans to the client; 0.2.10, the same day, asks questions before the plan, titles `run_code` cells and streams Claude's plan; 0.2.11, the same day, adds turn undo, compaction on demand, session titles, full approval cards, project rules, steering and a user shell; 0.2.12, 06/12/2026, opens a folder that holds a worktree task's repository by protecting that repository instead of refusing the folder; 0.2.13, the same day, no longer reads the online compatibility manifest of `makescape/termorch-compat` nor its cache, and is the first published to the recreated `makescape/termorch-releases`; 0.2.14, the same day, lets the main Claude instance the window names borrow the Claude Code login while its own folder has none, as Codex does; 0.2.15, the same day, sends the daemon's updates to every client of its socket instead of only the newest, so that several termorcli sessions share one daemon; 0.2.16, the same day, follows a link between the user's own skills folders, as `~/.codex/skills/x -> ~/.claude/skills/x`; 0.2.17, 07/12/2026, lists in `harness_catalog` the user's skills of the engine asked for, not termorch's own folder only; 0.2.18, the same day, accepts a model named `provider/model`, as OpenCode and OpenRouter name theirs; 0.2.19, the same day, lets a client work a repository in place, as Codex and OpenCode do; 0.2.20, the same day, makes `termorch.skill()` the text it prints, so that a slice of it works; 0.2.21, the same day, lets `harness_send` switch the engine of an open session, `engineSwitchProtocol` 1; 0.2.22, 08/12/2026, lets the user's own `mcp.json` run a stdio MCP server outside the sandbox (`"termorch": {"unsandboxed": true}`) and restarts Claude on the CLI's current token after a renewal; 0.2.23, the same day, tells the model that the sandbox may be why a stdio MCP server does not answer, and quotes server errors so they cannot imitate harness text; 0.2.24, the same day, launches local MCP servers the way OpenCode does (no sandbox, the user's environment, the task's folder), with its three timeouts and a Stop that ends a running MCP call, and drops the `unsandboxed` grant of 0.2.22 and the sandbox hint of 0.2.23; 0.2.25, the same day, reads OpenCode's MCP configuration (its global and project files, behind project trust), moves `<data>/mcp.json` to OpenCode's format, applies `cwd` and timeouts per server, and masks then escapes every display of project-written text; 0.2.26, the same day, calls MCP tools as `tools.<server>.<tool>(...)` with OpenCode's permission rules and native tools for `codemode: false`, and adds remote servers with OAuth login, the statuses `connected`, `pending`, `disabled`, `failed`, `needs_auth` in one `mcp.status` event (replacing `mcp.restarted` and `mcp.disabled`) and the `harness_mcp_*` methods to connect, disconnect, sign in and sign out; 0.2.27, the same day, makes `tools` and `tools.<server>` iterable in a cell instead of looping until the cell is killed, and accepts a `Host` header on a remote MCP server; 0.2.28, the same day, gives the engine each MCP server's instructions, reaches MCP resources (`tools.<server>.resources()` and `.read(uri)`) and prompts (`harness_mcp_prompts`, `harness_mcp_prompt`), lists and signs in the agents' own servers outside a task (optional `source`), and masks and bounds a tool call's result as a resource read; 0.2.29, the same day, makes `harness_mcp_connect` connect the server at once between two turns and answer its real status, and sets a server back to `pending` when a Stop interrupts an action on it; 0.2.30, the same day, lets `harness_start` name the MCP servers to leave off (`mcpDisabled`), so a choice made before the first message holds; 0.2.31, 09/12/2026, drops prompt structure that holds back current models: no reasoning script in the orchestration matrix, no audit ritual in the goal continuation, no fixed 60-word cap on a sub-agent prompt, a scoped digit rule; 0.2.32, the same day, tells the model the turn's elapsed time on every kernel result and adds `termorch.report(kind, detail)` to flag an environment problem without stopping the turn; 0.2.33, the same day, turns `termorch.grep` on by default and ranks `tools.search` as OpenCode's code mode; 0.2.34, the same day, lets a Linux task kernel read the home directory read-only, secret stores hidden; 0.2.35, the same day, tells the model to look a fact up before asking the user for it, and runs the context hooks the user lists in `hooks.json` for every engine; 0.2.36, the same day, tells the model the sandbox blocks the local Docker daemon too and that `host_command` is the way to reach it; 0.2.37, the same day, tells the model that asking through `host_command` is not a workaround of a sandbox refusal; 0.2.38, the same day, points a cell's refused socket to `host_command` and returns a host command cut at 45 s or 64 KiB with its output instead of an error; 0.2.39, the same day, gives a token-only Claude Code its login's plan, so that with no model chosen it runs the default its catalog names; 0.2.40, the same day, gives a stopped background command SIGTERM and 3 s before killing its group, leaves no text of a deleted task in the journal's files, and masks the token formats the MCP masking already knew (`ghs_`, `glpat-`, `AIza`, `npm_`, `hf_`...); 0.2.41, the same day, removes at each host start the `<data>.reset-host-<pid>.lock` files of processes that are gone; 0.2.42, the same day, says every harness message in English, as Codex CLI and OpenCode do, and runs the user's `PreToolUse` guards of `hooks.json` before a cell or a host command, as Claude Code does; 0.2.43, the same day, puts one period, not two, after a refusal reason that ends its sentence; 0.2.44, 10/12/2026, masks an MCP server's text before the kernel quotes it and hardens the home a Linux kernel reads (a data directory equal to the home, link chains, hidden FIFOs), for the termorcli open beta; 0.3.0, the same day, is the first of the monorepo `makescape/termorch`: the harness is termorch-kernel (`termorch-kerneld`, `termorch-kernel-claude-sdk`, environment variables `TERMORCH_KERNEL_*`), the model-facing module is `termorch`, stored names change (`.termorch/agents`, `.termorch-attachments`, sessions `claude@termorch`), and the RPC and bridge protocols move to 3, so a termorcli built against protocol 2 refuses it). Bump the workspace
version for every distinct stable build.

This repository defines no data compatibility floor. The floor that refuses a downgrade onto newer data
(`release-floor`) is enforced by Codescape (see its runbook).

## Building the package

The package is what Codescape installs: `bin/orcharness-kerneld`, `bin/orcharness-kernel-claude-sdk` beside it, the `LICENSE`
(Apache-2.0) and `NOTICE` that go with any copy, `LICENSE.models-dev` (the MIT text of the catalog the daemon
embeds), and a `harness.json` manifest that pins each file by SHA-256 and
executable bit, with the build id, the target triple, the launch program, the RPC protocol and the bridge's SDK
version.

macOS and Linux packages also include `bin/orcharness-bash`, the minimal harness, pinned in `harness.json` `files` like the
other binaries (digest and executable bit); a client offers the Bash harness when that file is pinned. `launch.program`
stays `bin/orcharness-kerneld`, and no other manifest field names it: a client starts it itself
(`orcharness-bash --data <its own folder> --stdio`, or the socket without `--stdio`). The Bash crate inherits the workspace version, reported by
`orcharness-bash --version`. Linux packages ship it since 0.4.1, macOS packages since 0.6.0.
The Windows package ships the Kernel only: orcharness-bash has no Windows sandbox yet.

```sh
bun run --cwd kernel/claude-sdk build
bun scripts-package.ts --archive
```

From the repository root, the first command installs the bridge's locked dependencies and builds it for the host.
`scripts-package.ts` refuses a bridge built for another version or target or whose file does not match its manifest.
It then builds `orcharness-kerneld` in release mode (`cargo build --release --locked`) for the host triple reported by
`rustc -vV` and writes the folder `dist/packages/orcharness-<build id>-<target>/` (or under `--out <dir>`). With
`--archive` it also writes the `.tar.gz` beside it and prints its path. `--sdk <dir>` takes the bridge from another
folder. (`packages/harness-client` is something else: the generated TypeScript client of the RPC contract.)

The package is built for the machine that builds it: there is no cross-compilation step.

### The server package

```sh
bun run --cwd kernel/claude-sdk build
bun scripts-package.ts --server --archive
```

On Linux only, `--server` builds what a client installs on a machine it reaches over SSH ([remote hosts](remote-hosts.md)),
in `orcharness-server-<build id>-<target>/` and its `.tar.gz`. The layout, the checks and the manifest format are those
of the package above, with these differences:

| `harness.json` | Desktop package | Server package |
| --- | --- | --- |
| `id` | `orcharness` | `orcharness-server` |
| `launch` | `bin/orcharness-kerneld` | `bin/orcharness-kernel-server` with `args: ["attach"]` |
| `capabilities` | `factory-reset` | none |
| `files` | `orcharness-kerneld`, `orcharness-bash`, the bridge and its `bridge.json`, three licences | the same with `orcharness-kernel-server` in place of `orcharness-kerneld` |

The two packages are built by two Cargo calls. The feature `server` turns on the `host` fallback of the sandbox, Cargo
unifies the features of one call, and an `orcharness-kerneld` built with that backend refuses to start.

## Targets

The [native workflow](../../.github/workflows/native-release.yml) builds on macOS
Apple silicon (`aarch64-apple-darwin`), Windows x64 (`x86_64-pc-windows-msvc`) and
Linux x64 (`x86_64-unknown-linux-gnu`). Build on Ubuntu 22.04 to match the glibc 2.35
minimum of the Inser package; the server package has the same minimum on the machine where it is installed.
Every platform uses the same source commit.

The macOS job runs on `macos-15`, or on the runner named by the `MACOS_RUNNER` variable of the
GitHub repository (`blacksmith-6vcpu-macos-15` once the Blacksmith app covers this repository). Set
it when GitHub cancels the job with "The job was not acquired by Runner": it had no Mac to give, and
nothing ran. Inser has a variable of the same name in its own repository.

## Continuous integration

Run the native workflow on `main` to validate a candidate before tagging. Its installation
test explicitly selects the tag from an offline mirror, checks the installed
versions and exercises a local simulated engine. Only the artifacts of the successful
tag run are eligible for publication. The local checks in `AGENTS.md` still apply.
The separate stable publishing procedure below is for versions outside the shared series.

## Package smoke test

`kernel/host/tests/package_smoke.rs` checks a built archive. Run it after building:

```sh
(cd kernel/claude-sdk && bun install --frozen-lockfile && bun run build)
archive=$(bun scripts-package.ts --archive)
ORCHARNESS_KERNEL_PACKAGE="$archive" ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1 cargo test -p orcharness-kernel-host --test package_smoke
```

`ORCHARNESS_KERNEL_PACKAGE` names the archive or a package folder; without it the test is skipped, and
`ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1` turns any skip (no package, no sandbox, no Python 3) into a failure.
On Linux the test binary confines through `target/debug/orcharness-kernel-sandbox-launch`: in a fresh tree, build it
first (`cargo build -p orcharness-kernel-sandbox --bin orcharness-kernel-sandbox-launch`), otherwise the required run fails
with "launcher orcharness-kernel-sandbox-launch not found".

What runs: the test file is `#![cfg(unix)]`, so on Windows it compiles to zero tests. On macOS or Linux, with a package, it runs four
tests. Three run the Kernel daemon against scripted agents
(`fake_claude.py`, `daemon_codex.py`: no model call, no account), each daemon started as Codescape starts it
(`--orcharness-kerneld --data <folder>`) in a throwaway folder, with `engine.sandbox` and `kernel.python_env` off in its
data (the scripted agents live in the checkout, which the engine profile denies); the kernel stays in the machine's
sandbox. What each asserts:

- **Install**: each file listed in `harness.json` is present with the listed digest, and one marked executable has
  its execute bit. Not checked: a file of the archive that the manifest does not list (an extra file passes), and
  that a file not marked executable lacks the bit.
- **Claude** (`the_packaged_claude_bridge_runs_a_turn_with_run_code`): `server_version` equals the manifest's
  `version`; with `ORCHARNESS_KERNEL_CLAUDE_SDK` removed, a folder task in Auto ends idle with no `error` update, no
  `failed` state and no `turn.failed` in its transcript; the transcript contains `total 8` somewhere (the cell's
  output: this can match the tool result alone, it does not prove an assistant answer); the scripted CLI recorded a
  `run_code` answer that is not an error; and the CLI's recorded parent is `bin/orcharness-kernel-claude-sdk` of the
  installed copy.
- **Codex** (`the_packaged_daemon_runs_a_codex_turn_with_run_code`): the same turn checks, then `hello.txt` written
  by the cell holds `bonjour`.
- **Cycle**: each test has one deadline for its whole cycle (180 s): the socket, every RPC, the turn,
  `server_shutdown`, the daemon's exit and the exit of every process it started. Processes are found by polling `ps`
  every 100 ms from the daemon's process group and parent links: a process that starts and leaves the tree (a
  double fork reparented between two samples) can be missed, and then is neither waited for nor reported.
- **Bash** (`the_packaged_bash_harness_answers_on_its_standard_streams`): once the package is installed and checked as
  above, `bin/orcharness-bash` is marked executable; `--version` starts with `orcharness-bash `, `--harness-id` answers
  `orcharness-bash` and `--rpc-protocol` the manifest's `rpcProtocol`; `--data <new folder> --stdio` answers
  `harness_status` with that `rpcProtocol` and the same version, creates no socket, and exits successfully with its
  stdout closed once its stdin closes, all within 60 s. No engine and no sandboxed command run: `available` (whether
  Seatbelt or Bubblewrap works here) is not asserted. A package that pins no `bin/orcharness-bash` skips it, so
  `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1` fails it.
- **Hang** (`a_bridge_that_hangs_fails_within_the_cycle_and_leaves_no_process`): the installed bridge is replaced by
  a script that never reads and keeps a child. The test passes if the cycle fails in any way within 20 s plus the
  kill wait, both pids were sampled, and neither is alive after. It does not check why the cycle failed: an early,
  unrelated failure after both pids are written passes too.

What it does not prove: the real Claude Code and Codex releases (the contract tests cover
those), a sign-in, a model answer, the engine sandbox, the Python environment download,
a Bash turn or the Bash sandbox, orcli's installer and upgrade path, or any target but the runner's.

A green smoke test, green contracts and green SDK checks are not enough. Before a release, run one real turn per
engine through the candidate package itself, installed for orcli and run on a disposable data folder
(`orcli --data "$(mktemp -d)/data" -p ...`). `tools/bench/native-comparison` does not prove a candidate either: it runs the checkout's debug CLI and
bridge.

## Publishing outside the shared series

For `0.1.X`, follow [Shipping and recovery](#shipping-and-recovery) above. The `publish` command below refuses the shared series: it uploads neither orcli nor the installers.

Each version's packages are the assets of its GitHub release `vX.Y.Z` on `makescape/orcharness`, where orcli
downloads them (`orcli harness update`, and orcli's `install.sh`). Per target:

| Asset | What it is |
| --- | --- |
| `orcharness-kernel-<target>.tar.gz` | the package (`scripts-package.ts --archive`) |
| `orcharness-kernel-<target>.json` | its `harness.json`, so a client reads the RPC protocol before the archive |
| `orcharness-server-<target>.tar.gz` | on Linux x64, the [server package](#the-server-package) |
| `orcharness-server-<target>.json` | its `harness.json` |
| `SHA256SUMS` | the SHA-256 of every asset above, all targets of the release |

orcli takes the newest stable release whose manifest speaks its RPC protocol, checks the archive against
`SHA256SUMS` and every file against `harness.json`, then switches `harness/current`. Integrity rests on GitHub and
HTTPS: there is no signature (owner decision of 10/12/2026; SHA-256 stays sound against quantum attacks).

With a local tag and archives from the native builders, stage the installer assets without building, starting the
daemon or contacting GitHub. Give `prepare` a new output directory and one archive per target.

```sh
bun scripts-release.ts prepare vX.Y.Z --out dist/release/prepared path/to/macos.tar.gz path/to/windows.tar.gz
```

The command checks the tag's build ID and RPC protocol, the launch configuration, the archive members and their
SHA-256 digests before writing the release filenames above. The Windows manifest names the `.exe` binaries and
launches the daemon with `--stdio`; a Windows archive that ships `orcharness-bash` is refused. The macOS manifest
names the Unix binaries. A macOS or Linux archive may pin `bin/orcharness-bash` (executable, its digest checked like
the others) or, from an older tag, not ship it at all; a member the manifest does not pin is refused. Linux archives
can be included in the same invocation and keep their existing filenames and layout. A server archive is recognized by
its manifest `id`, takes the `orcharness-server-` names, and goes beside the desktop archive of the same target. It
must run on Linux, launch `attach` and ship `bin/orcharness-bash`.

The two native archives must be produced on an Apple Silicon Mac and an x64 Windows machine, respectively. Before
advertising either one, use the matching orcli package on a clean installation of that OS. Verify both installers'
checksums, `orcli --version`, `orcli status` with the matching harness, and a real local turn. The preparation step
checks the artifacts without running their binaries.

```sh
bun scripts-release.ts publish [vX.Y.Z] [--add <archive>]... [--dry-run]
```

- It takes the most recent `vX.Y.Z` tag by default, which must be pushed to `origin`. It builds the host target's
  package from a temporary git worktree of the tag (bridge, then `scripts-package.ts --archive`; a `.dirty` build id is
  refused), runs the package smoke test on it with `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`, and adds each `--add` archive
  built elsewhere once its `harness.json` carries the tag's build id (checked before any build).
- It creates the release (a draft first) or completes it, uploads the assets, downloads them back to compare their
  SHA-256, merges `SHA256SUMS` with the one the release already has (a target published from another machine stays),
  publishes the release, and checks each public URL. Only the newest tag is marked as GitHub's latest release.
- `--dry-run` builds and checks, writes the assets under `dist/release/vX.Y.Z/`, and changes nothing on GitHub.

Run it on each machine that builds a target, one after the other: Linux (`x86_64-unknown-linux-gnu`), macOS
(`aarch64-apple-darwin`), Windows (`x86_64-pc-windows-msvc`, where the smoke test compiles to zero tests). An archive
built elsewhere can also be added with `--add`.

`bun test ./scripts-release.test.ts` checks the rules (`SHA256SUMS` merge, asset names, versions, notes), that an
archive of another build is refused before any build, and the package layouts `prepare` accepts: Bash on macOS and
Linux or (older tags) not, never on Windows, a tampered, missing, unpinned or non-executable Bash binary refused, and
the server package beside the desktop package of its target.

## Contract drift

To check a newer Codex, Claude Code or OpenCode release against the contract, install it and run its engine's
contract tests with `ORCHARNESS_KERNEL_<ENGINE>` pointing at the program, `ORCHARNESS_KERNEL_<ENGINE>_CONTRACT_VERSION` set to
its exact version and `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`:

```sh
cargo test -p orcharness-kernel-engine-codex --test contract
ORCHARNESS_KERNEL_CLAUDE_SDK="$PWD/kernel/claude-sdk/dist/orcharness-kernel-claude-sdk" \
  cargo test -p orcharness-kernel-engine-claude --test contract --test sdk_contract
cargo test -p orcharness-kernel-engine-acp --test opencode
```

Build the bridge first. A checkout's test executable is under `target/debug/deps`,
so it cannot discover the bridge in `kernel/claude-sdk/dist` beside itself.
The tests are `#![cfg(unix)]`. A pass is evidence for that version on that platform only: to adopt it, follow the
revalidation order in [engine programs](engine-programs.md) (embedded compatibility manifest first, then the version
constant and its package checksums in this repository), then rerun the contract tests at the new pin. Nothing changes
a pin automatically.

## History

These entries describe the retired release series. Its references are in the offline backup. Use the signed tags on the current repository for new builds.

- 26/11/2026, `v0.2.0`: the contract suite and the SDK checks all passed, yet every Claude turn through the SDK bridge
  hung until its time limit without a single model call (an invalid message uuid). It was never published as a signed release;
  `v0.2.1` holds the fix. The smoke test catches it now: with the 0.2.0 `client_uuid` put back, the Claude turn fails with the
  bridge's `Invalid input` (checked on 28/11/2026). This is why a real turn per engine through the package is required.
- Until 29/11/2026 this page described the updater of a previous desktop app. That app is gone; Codescape replaced
  it.
- 01/12/2026: the signed release repository (`makescape/codeharness-releases`) and `scripts-release.ts` were deleted; no
  signed catalog is published any more, so Codescape and inser no longer receive harness updates from it.
- 06/12/2026: the release repository was recreated as `makescape/termorch-releases`, with a latest and a stable
  channel written by a new `scripts-release.ts` (`publish`, `promote`) and read by inser from `main`. The public
  `makescape/termorch-compat` repository was removed: its compatibility manifest never differed from the embedded
  one, and from 0.2.13 the daemon no longer reads it nor its cache (see [engine programs](engine-programs.md)).
- 10/12/2026, from 0.3.0: the packages are published on the releases of `makescape/termorch` itself, for termorcli;
  the signed catalogs and `makescape/termorch-releases` (read only by the archived Codescape) were deleted.
- From 0.4.0, Orcharness packages use the new names and RPC 4. orcli pins the matching contract.
- 13/12/2026, `v0.5.4`: the macOS packages of 0.4.0 to 0.5.3 refused every kernel cell on a machine that never had a
  former install (`path not found: ~/.local/share/termorcli/data`), while the native workflow was green: its Codex
  fixture answers without running a cell. Run the package smoke test (`run_code`) on macOS too before publishing.
  0.5.1 to 0.5.3 were never published: Windows did not compile, and Linux refused kernels started over SSH
  ([kernel limits](kernel-limits.md)).
- 14/12/2026, `v0.6.0`: orcharness-bash 0.2.0 runs on macOS (Seatbelt sandbox) as well as Linux, serves one client on
  `--stdio`, adds the `opencode` engine and follows Microsoft Freehand's model on every engine (true first message,
  meter on by default, cumulative Codex accounting, one profile for the daemon and the bench). macOS packages ship
  it. Before these changes Codex usage counted only the last request of a turn: Bash numbers of earlier versions are
  not comparable.
- 14/12/2026, `v0.6.1`: the Kernel test suite is green on macOS. Two product fixes came out of it: a mission worker
  was refused whenever the data folder was reached through a link (`/tmp` and `/var` on macOS), and a remote MCP
  exchange that ran out of time was retried as a transport error. `cargo test --workspace` had never passed on a Mac
  before; run it there too before a release.
- 14/12/2026, `v0.6.2`: `harness_account` reads the usage limit of a Grok plan.
- 14/12/2026, `v0.6.3`: Grok's model settings without its CLI; Bash 0.3.0, sessions without a project and skills.
- 14/12/2026, `v0.6.4`: Bash 0.4.0 reaches the MCP servers of the client that started it, through Kernel's `harness_mcp_gateway`.
- 14/12/2026, `v0.6.5`: Bash 0.4.1 reads a skill's description over several lines.
- 14/12/2026, `v0.6.6`: Bash 0.5.0 takes attachments, the fast tier and a Claude account, and remembers a session's mode.
- 14/12/2026, `v0.6.7`: Bash 0.5.1 tells a used-up subscription in `turn.failed`, and hands over a long conversation.
- 14/12/2026, `v0.6.8`: both harnesses ask for the images made for the user in the reply, and for diagrams in SVG; `kernel.image` says where the image is kept.
