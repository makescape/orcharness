<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Permission modes

Protected path matching is conservative about case and Unicode aliases on every platform. A write using another
case or an equivalent Unicode spelling receives the same card or refusal even when that particular directory is
case-sensitive. This avoids a bypass on filesystems such as ext4, where case sensitivity can vary by directory,
including for paths that do not yet exist. Linux and Windows use Unicode normalization and case folding; macOS uses
Core Foundation's nonliteral case-insensitive comparison. The host still refuses links during the actual write.

A session has a mode, chosen at creation and changeable later: `PermissionMode` (`orcharness-kernel-core/src/permissions.rs`),
journaled in `task.created` then `task.mode_changed`, and read on resume. **Plan** (`plan`): read-only kernel
(`read_only`, the worktree changes from `writable` to `readable` in the profile), `tool:run_code` without a card,
and `fs.write` and [web HostCalls](web-access.md) refused. The mode is also sent to the engine (`Engine::set_mode`):
`collaborationMode` on `turn/start` for Codex and `set_permission_mode` for Claude. Codex uses its own Plan mode and
sends the final plan as a completed plan item. Claude with the SDK bridge uses `KernelPlan` (wire mode `default`);
Claude Code's own Plan mode expects a plan file and an `ExitPlanMode` call. The bridge offers `propose_plan` alongside
`run_code` in Plan, with input `{ "plan": "<Markdown>" }`. The Claude SDK Plan prompt is added on every Plan turn,
including after a mode change. It asks the model to read the relevant code and use one `AskUserQuestion` call for
decisions the repository cannot answer before presenting the plan, with up to four questions and two to four options
each, recommended option first. The plan records answers as decisions and unanswered choices as assumptions. It has
no open-questions section. `propose_plan` takes the complete plan starting with its title, without a greeting or
closing remark. After proposing it, the model is told to end the turn with at most one short sentence and to avoid
repeating the plan or its questions. Native Claude Code keeps its own Plan mode. The direct `claude -p` kernel path
uses the generic Plan instructions.
Interactive engine questions can be asked in any permission mode, including Full access, and use the separate
[question RPC](orcharness-kerneld-daemon.md#interactive-questions) without affecting authorization.
**Ask** (`ask`, the default for the harness and CLI): policy as is, sandboxed kernel.
In interactive Linux sessions with a confined kernel, Ask and Auto support
`orcharness.host_command(argv, reason)` for a foreground command that needs the host, including SSH and Docker.
Pass an absolute executable and individual arguments. The card identifies the work directory, arguments and
reason. Each invocation requires its own human decision, even if an earlier cell or command was approved.
The command runs with the host account's rights in the task directory. It can read or change anything that
account can. The kernel stays confined. A refusal returns an error to the cell. Approval returns
`exitCode` and combined `output`, with `timedOut` and `truncated`: a command still running after 45 seconds, or
printing more than 64 KiB, is stopped (its process group killed) and returns what it printed until then, to its last whole line (a value cut in
two would escape masking), with a null `exitCode`. When a line of a cell's output, error or value looks like the
sandbox refusing a socket (`permission denied` or `operation not permitted` with a socket), the result the engine
receives carries a `hostCommand` hint naming this route. For SSH use noninteractive options
such as `-o BatchMode=yes`. Local interruption signals the command's process group. Remote processes
have their own lifecycle. The command receives PATH, HOME, LANG and SSH_AUTH_SOCK only.
The daemon exposes this operation to the primary task in orcharness mode. Plan, static approvals,
orchestration-bound tasks and workers cannot use it. Engine-native execution requests remain disabled.

**Auto** (`auto`): the harness waives its routine `tool:run_code` card and keeps the kernel sandboxed. As in Claude Code's
auto mode, a clean `web.fetch` or `web.search` and a write to `Cargo.lock` or `bun.lock` (`AUTO_WRITTEN`) run without a
card (05/12/2026). A tainted web call keeps its own card ([taint](taint.md)), and an explicit `Deny` rule still
refuses. `.env`, `.github`, the skill folders and `secret.call` keep their card; `.git` stays refused. An `mcp.call`
follows the MCP rules below ([MCP tools](#mcp-tools)).
For `claude@orcharness` with the SDK bridge, `claude.auto_classifier` is experimental and off by default. With a kernel
confined by Seatbelt, AppContainer or Landlock, the bridge uses Claude Code's `default` permission mode and allows
registered kernel tools locally. The harness policy and sandbox are the only filters for `run_code`. The harness still
applies its policy to each HostCall made from the cell.
Enable the flag in the app or with `orcharness-kernel flags set claude.auto_classifier on` to use Claude Code's `auto`
permission mode, which classifies `run_code` and can ask for a human decision. The app applies the setting at the next
harness start. A refusal before the harness receives the call is recorded as `tool.denied` with `source: "engine"`, the
tool ID, name and redacted reason. Before closing the turn, the harness sends one recovery note per refused cell in the
same Claude session. The bridge always uses Claude Code's `auto` permission mode on the `host` backend and in benchmark
containers. With `claude.sdk` off, the direct `claude -p` path uses Claude Code's `auto` permission mode.
**Full access** (`full`): no cards (a `secret.call` keeps its card when the secrets broker is on) and kernel outside the sandbox (`unconfined_command`, same launcher and same job on
Windows), with the user's PATH and HOME, without engine variables (`is_engine_variable`). A mode lifts a card, never a
refusal: `.git` remains forbidden everywhere. Policy protected paths (`protected_paths`: `.env`, `.github`, `Cargo.lock`,
`bun.lock`) are read-only in the kernel profile whether or not they exist (DEV-ESC-30, 07/11/2026):
`Policy::write_protected` gives them to `SandboxProfile.write_denied`, without copying the list. In Ask,
`open()` or a subprocess fails there (`PermissionError`); only `orcharness.write_file` writes them, through the host, after
its card. Auto leaves `Cargo.lock` and `bun.lock` out of the profile, so `cargo` or `bun` in a cell updates them; the
other protected paths stay read-only there. Seatbelt also refuses to rename a folder that leads to a nested protected path. The refusal is not journaled
(no `tool.denied`): the sandbox only reports it to the cell, and `kernel.files` sees no change. Plan was already
read-only; Full access, outside the sandbox, changes nothing here. With `.git` in `denied_paths` (the default,
`Policy::protects_git`), the kernel's profile also guards the worktree's `.git` by fixed names (`git_protected`,
29/11/2026, revised after two reviews); nothing is read from the checkout to make the rule, and objects, refs and the
index stay writable (a cell commits in place as before; it never could in a task's linked worktree, whose index is in
the project's read-only git directory; granting that directory is refused on purpose, as a cell could then plant
settings or move `HEAD` behind the host's git, and since 03/12/2026 the model is told so in its context with what works
instead, `git show HEAD:<path>` to restore a file: `GIT_READ_ONLY_NOTE` of `harness/task.rs`). Commands that write `.git/config` are refused by design: `git config <key> <value>`, `git remote add`, `git branch -u`, `git push -u`, and `git switch` to a branch that exists only on a remote (it creates the branch, prints "could not write config file .git/config" and exits 0 without the upstream); commits, branches, tags, stash, rebase, gc and fetch work. macOS (Seatbelt) holds it whatever exists while the kernel runs: the entry
cannot be created, replaced, renamed or removed, `config`, `config.worktree`, `commondir` and `hooks` beneath it are
never written, and the worktree root and its writable parents are pinned in place; `git init` at the worktree root is
therefore refused in a confined cell (a sub-folder works). Linux holds what exists at launch, while it stays in place:
the launcher binds a `.git` file read-only, or the existing settings of a `.git` directory read-only and the directory
over itself so it cannot move; an entry absent at launch, or replaced by the host while the kernel runs, is writable
until the next launch. Linux without user namespaces (partial confinement, `linux.md`) holds the whole `.git` and
the worktree root read-only instead, every other entry of the root writable: no commit from the kernel, and no new
top-level file. Windows applies none of it (`windows.md`). Not covered on any platform, and the details: see
`SECURITY.md`. Tests: `a_cell_cannot_plant_code_for_git_in_the_worktree` (`tests/seatbelt.rs`, real Seatbelt), and in
`tests/linux.rs` (container, Linux 7.2) `the_worktrees_git_entry_and_settings_stay_read_only_while_commits_work`,
`a_git_entry_the_host_replaces_is_held_again_only_at_the_next_launch` and
`the_launcher_holds_the_git_entry_it_opens_not_the_one_planned`. A session in place in a folder that holds the
repository of a worktree task also gets, in Plan, Ask and Auto, that task's common git dir, its checkout's `.git`
entry and the files its configuration includes in `write_denied` (06/12/2026, replacing the refusal of the folder):
held whole, objects included, as any protected path that exists at launch, on macOS, Linux (with or without
namespaces) and Windows. `orcharness.write_file` refuses them in every mode, a card answered yes included. Full
access holds nothing in the kernel and opens the folder all the same ([session placement](session-placement.md)). **Codex and Claude Code remain confined in every mode while `engine.sandbox` is on under a confining backend**: it only acts through the
kernel, so a sandbox is still required to start it. T3 Code and Synara do not isolate anything and pass the mode to the
engine. Console side: `permission-modes.ts`. "Nouvelle session" (new session) offers the choice, with Auto as the default
(DEV-ESC-89, decision of 08/11/2026, replacing Full access, chosen on 05/11/2026: the kernel stays sandboxed, and a
model without Auto falls back to Ask), and the thread composer lets the user change it. Modes follow the model:
`ModelInfo.modes` comes from the catalog (Auto only if Claude declares `supportsAutoMode`, all Codex models),
`fitMode` falls back to Ask, and `modeName` gives each engine its own name ("Bypass permissions" for Claude). The choice
is sent with every message, like the model (`Turn.permission_mode`, `setSessionMode`), and covers resuming a closed task:
no dedicated host command. `Harness::set_mode` applies between turns and forgets authorizations already given. A kernel
whose rights change (Full access, Plan, and between Ask and Auto, where the lockfiles change side of its profile)
restarts, and its Python state is lost. The engine learns this through a note placed
before the next message, kept in `task.mode_changed` and absent from `turn.started` (`PermissionMode::change_note`: the
mode, then its kernel, "This replaces what you were told of the kernel before."). When a session starts in a mode other
than Ask, `engine_notes` in `orcharness-kernel-host` passes the mode note (`PermissionMode::engine_note`). The Plan note also
asks the model to read the code first and give a complete plan with verification steps. In kernel sessions without a
question tool, including ACP and OpenRouter, it asks for assumptions and open questions at the end of the plan. The
note defers to the engine's workflow and template in engine-native Plan modes such as Codex's.

### What the model reads about its kernel (DEV-ESC-101)

08/11/2026. `INSTRUCTIONS` promised everyone "The network is off and the home directory is unreadable" and "an isolated
Python kernel", false in Full access and on an SSH machine falling back to `host` (`remote-hosts.md`). **Decision**: as
with the Python sentence (DEV-ESC-83), the kernel sentence is based on what actually holds it, the mode and backend, and
promises nothing else. Sole owner: `PermissionMode::kernel_note(Confinement)` (`orcharness-kernel-core/src/permissions.rs`);
`Confinement::current()` reads the process backend: `Sandbox` (Seatbelt, AppContainer, Landlock), `Host`, or `None` in
the bench container, whose prompt (`container_instructions`) says everything and does not change. `INSTRUCTIONS` no
longer says anything about the network or HOME ("runs your code in a Python kernel"). The sentence goes at the start of
the task context (`Task::project_context`, before the Python sentence), which Codex, Claude Code and ACP agents receive,
in the app and CLI, and is rebuilt on each engine restart using the current mode. During a live session, the latest
operator permission-mode note describes the current kernel:

| Mode | Sandbox | `host` |
| --- | --- | --- |
| Ask, Auto | The sandbox blocks direct network connections from `run_code`, including SSH and Docker, remote or through the local daemon's socket. On Linux the kernel reads the user's home directory, except the secret stores, and writes only to the working directory and `$TMPDIR`; on macOS and Windows the sandbox hides the home directory. | The kernel uses the account's rights and the harness imposes no direct network restriction. |
| Plan | The same connection and home rules apply. The sandbox also prevents writes to the working directory: the kernel writes only to `$TMPDIR`. | The server refuses Plan under `host` because it cannot enforce a read-only working directory. |
| Full access | The kernel runs outside the sandbox with the account's rights and the harness imposes no direct network restriction. | Same as Ask under `host`. |

When direct connections are unrestricted by the harness, command availability, destination reachability and
authentication still depend on the machine and account. When available, the [public web helpers](web-access.md)
make requests through the harness under its permission policy. Plan refuses both calls.

A sub-agent (`delegate`, read-only kernel in all modes) reads the Plan sentence (`Task::agent_context`).
The home directory on Linux (issue #179, owner decision of 09/12/2026, as Codex's `workspace-write` sandbox): a
sandboxed kernel of a task, in Ask, Auto and Plan and its sub-agents alike, reads the user's home read-only, so that a
task opened in one project can read the user's other projects. The hidden paths are `taint::SECRET_STORES` and
orcharness's data directory; `HOME` is the real home. Details in [Linux](linux.md#the-users-home). macOS (Seatbelt)
and Windows (AppContainer) keep hiding the home: neither was run with it, and their sentence still says so. Mode notes no
longer mention the kernel (Plan: "`run_code` runs without asking, and writing a file with `orcharness.write_file` is
refused…"; Ask: "`run_code` needs a human's approval."; Auto: "The harness runs routine `run_code` calls, clean web
searches and fetches when available and permitted, and writes to `Cargo.lock` and `bun.lock` without asking. Any other
host call made from a cell still follows the harness permission policy."; Full access:
"Nobody approves your commands: stay within what the request calls for."). Tests:
`the_kernel_is_described_as_it_is_held_sandboxed_on_host_or_in_full_access` (`engine.rs`, all three cases),
`only_full_access_takes_the_kernel_out_of_the_sandbox_and_neither_mode_asks` (real task context in Auto and Full access),
`declared_agents` (sub-agent). Not verified: a real SSH machine under `host` (`Confinement::current()` has not read the
backend there), Windows and Linux.

## Engine sandbox (`engine.sandbox`)

Active by default on macOS, Linux and Windows (DEV-ESC-85, 08/11/2026; it was already active on Windows): in orcharness mode,
codex app-server and Claude Code run under their own profile (`Services::Engine` in `orcharness-kernel-sandbox`, built by
`EngineSandbox::profile`); OpenCode, a kernel engine driven over ACP in the app, the CLI and the bench (01/12/2026), asks for `Services::EngineLoopback` (Linux: a network
namespace of its own, see [Linux](linux.md); refused on Windows). In broad terms the engine writes its account folders (with the Claude CLI account on macOS, also its CLI files) and reads the worktrees, the task folder and its own
program; the exact rights and network limits differ per backend and are the code's: `seatbelt.rs`, `linux/rules.rs` and
`linux/filter.rs` (see [Linux](linux.md)), `appcontainer/` (see [Windows](windows.md)). **Not covered** (checked 01/12/2026): native ACP agents (`agy`, on standby: only in a build with the cargo feature
`agy`, [native ACP agents](acp-native-agents.md#standby-the-cargo-feature-agy)), which `native()` in
`orcharness-kernel-engine-acp/src/native/mod.rs` takes out of the engine sandbox: they run with the rights of the user's
account. OpenCode's former native driver, which started `opencode serve` without any wrapper, is removed (01/12/2026). Previously, on macOS and Linux, the engine was kept on orcharness's tools only by its configuration
(`--tools ""`, `check_init`, OpenCode configuration); the sandbox is the defense in depth. It changes nothing about the
kernel, which keeps its own profile, or the modes: Full access takes the kernel out of the sandbox, never the engine.

- **Where it applies**: `engine_sandboxed` in `orcharness-kernel-core` (`engine.rs`), sole owner, requires the flag and a backend
  that confines. `orcharness-kernel-server` under Landlock is included (DEV-ESC-86, 08/11/2026: active by default, same refusals as
the Linux app, `remote-hosts.md`). Under `host` (`orcharness-kernel-server` without Landlock) and `container` (Terminal-Bench
bench), children run without a wrapper: no profile is applied, `engine_sandbox` returns `None`, and `harness_status`
says `engineSandbox: false`. Without a backend (Linux without Landlock), nothing starts, including the engine. Linux
without user namespaces (neither for the launcher nor through bwrap) confines with Landlock and seccomp alone (partial confinement, `sandboxReason` of
`harness_status`, `linux.md`): the engine sandbox stays on, with the same file and TCP rules, minus what that section
lists. Bench
native modes (`codex@natif`, `claude@natif`, `claude@bypass`) launch their own sandbox, which macOS does not allow to be
nested: the flag still applies only to orcharness mode.
- **Turning it off**: `"engine.sandbox": false` in the data folder's `flags.json` (`orcharness-kernel flags set
  engine.sandbox off`), `ORCHARNESS_KERNEL_FLAGS=engine.sandbox=off`, or `--flag engine.sandbox=off` for a CLI command; the app
  rereads its flags at launch. `task.created.flags` journals the value and its source (`default`, `file`, `env`, `cli`),
  and `harness_status` returns the source (`engineSandboxSource`) for "Réglages → Sandbox" (Settings → Sandbox), which shows the state, where
  it comes from and how to turn it off or back on.
- **Engine programs**: besides the program (or Codex release, `releases/<version>`), the profile reads what a package
  manager installed alongside it (`program_support` in `orcharness-kernel-sandbox`, except Windows): the highest `node_modules`
  folder containing it (Codex's native binary is the neighboring `@openai/codex-<platform>` package; pnpm links it from
  `.pnpm`) and its first-line interpreter (`#!/usr/bin/env node`), searched in the login shell's PATH. Codex keeps that tree for its
  launcher script only: a native Codex reads its package (its `codex-package.json` root) or its own file, never the
  `node_modules` around it (`engine_profile` in `orcharness-kernel-engine-codex`). Codex in orcharness
  mode receives this PATH, as do Claude Code and ACP agents: an app launched from the desktop does not inherit it, and
  `node` was missing for the npm Codex. Measured 08/11/2026 (macOS 26, Seatbelt): without this change, Codex 0.164.0
  installed by `bun add -g` in HOME failed under the sandbox ("Missing optional dependency @openai/codex-darwin-arm64");
  with it, its contract tests pass under the sandbox, as does Claude Code 2.1.319 installed by Bun (`bin` links to the
  platform package's native binary). Standalone-installer Codex (`~/.codex/packages/standalone/releases/…`), native
  Claude Code (`~/.local/share/claude/versions/…`) and OpenCode 2.2.6 (`~/.local/opt/…`, single binary) pass their
  contracts under the sandbox. `/opt/homebrew` and `/usr/local` are not denied roots on macOS: a Homebrew program is
  readable there without a rule. On Linux, Linuxbrew (`/home/linuxbrew`) is under a denied root and is opened only by
  these rules: not measured.
- **pnpm and dependencies outside the tree** (DEV-ESC-97, 08/11/2026): pnpm's `codex` and `claude` are shims, `#!/bin/sh`
  scripts in `$PNPM_HOME/bin` that run `node "$basedir/../global/v11/<hash>/node_modules/…/codex.js"` or execute
  `claude.exe`. pnpm 11 stores each package in its own folder in its global store (`<store>/v11/links/<package>/<version>/
  <hash>/node_modules`) and links its dependencies there: Codex's native binary (`@openai/codex-darwin-arm64`, alias of
  `@openai/codex@<version>-darwin-arm64`) is no longer under the same `node_modules`. `program_support` therefore also
  reads, for a shim (interpreter named `sh`, `bash`, `dash` or `zsh`), the program it runs (`"$basedir/<path>"`, or
  pnpm 11's `# cmd-shim-target=` line) with its tree and interpreter, plus the folders of links traversed along the way
  (Seatbelt checks each link where it is: `$PNPM_HOME/global/v11`, never a denied root or a parent folder); and, for any
  program in `node_modules`, dependencies (`dependencies`, `optionalDependencies`) that Node resolves outside folders
  already read, recursively (at most 512 packages). Codex no longer takes the folder above `bin` for a release when its
  program is a script (`is_script`): for an older pnpm shim (`$PNPM_HOME/codex`), that was the whole `~/Library`.
  Measured: before, Codex and Claude Code installed by pnpm 11.23 (`pnpm add -g`, Claude Code with `--allow-build`,
  without which its `bin/claude.exe` remains a script that fails even outside the sandbox) failed under the sandbox
  ("Cannot find module …/codex.js", "Operation not permitted"); after, they start.
- **Engine environment** (DEV-ESC-97, 08/11/2026): a cmux terminal exports
  `NODE_OPTIONS=--require=/var/folders/…/restore-node-options.cjs --max-old-space-size=4096`. orcharness launched from there
  (CLI, bench, `bun run desktop:dev`) passed it to the engine; under the sandbox this file is unreadable and npm or Bun
  Codex died at startup ("Cannot find module …preload"). Outside the sandbox, the engine would load code belonging
  neither to it nor to orcharness. Rule, sole owner `engine_env` in `orcharness-kernel-core`, applied by each engine crate to all
  processes it starts (Codex, Claude Code, ACP agents, in every mode, sandboxed or not):
  - `NODE_OPTIONS` is passed only if every option is on an allowlist that does not load code or a file (memory:
    `--max-old-space-size`, `--max-semi-space-size`, `--stack-trace-limit`; diagnostics: `--enable-source-maps`,
    `--no-warnings`, `--no-deprecation`, `--trace-warnings`, `--trace-deprecation`, `--trace-uncaught`,
    `--unhandled-rejections`; network and certificates: `--dns-result-order`, `--use-openssl-ca`, `--use-bundled-ca`,
    `--use-system-ca`), in the form `--name` or `--name=value`. Otherwise (`--require`, `-r`, `--import`, `--loader`,
    `--inspect`, `--env-file`, `--openssl-config`, a quoted value…), the entire variable is excluded: cmux's is.
  - Excluded whatever their value: `NODE_PATH`, `NODE_REPL_EXTERNAL_MODULE`, `NODE_ICU_DATA`, `NODE_COMPILE_CACHE`,
    `NODE_V8_COVERAGE`, `NODE_CHANNEL_FD`, `NODE_CHANNEL_SERIALIZATION_MODE`, `NODE_PRESERVE_SYMLINKS`,
    `NODE_REDIRECT_WARNINGS` (module search, loaded data and caches, a parent Node channel); `BUN_OPTIONS` (arguments added
    to every Bun executable, including `--preload`) and `BUN_BE_BUN` (turns an executable compiled by Bun, Claude Code or
    OpenCode, into the Bun CLI); `LD_PRELOAD`, `LD_AUDIT`, `DYLD_INSERT_LIBRARIES`.
  - The Codex and Claude Code engine launchers retain `BUN_INSTALL`, `PNPM_HOME` and `npm_config_*`. These are
    installer settings; `BUN_INSTALL` only changes Codex's `CODEX_MANAGED_BY_BUN` indication.
  - ACP sessions, side commands, interactive login programs and host version and maintenance probes start from an empty environment. The
    shared allowlist in `orcharness-kernel-engine-acp` includes the login shell's PATH, locale and terminal settings,
    platform startup variables, proxies, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `NODE_EXTRA_CA_CERTS`, `CURL_CA_BUNDLE` and safe `NODE_OPTIONS`
    as checked by `engine_env::passes`. Commands add the agent's profile or private probe folders explicitly.
    Login scripts read allowlisted variables, including `TERM`, `COLORTERM`, `LANG`, proxies and CA settings, from the
    environment of the terminal that runs them. They omit `NODE_OPTIONS`, whose value check runs in the Rust launchers.
    The private script remains available for manual login. It stores the names of inherited variables and passes their
    values through an anonymous pipe to a clean shell, which exports them before executing the login program.
  - Journal: `turn.started.engineEnvWithheld` reports names of withheld launcher variables, never values
    (`Engine::withheld_env`). ACP records which tracked host values the prepared session command withheld, including
    `NODE_OPTIONS` when the command excludes it. The field is absent when no tracked variable is excluded.
    A sub-agent (`delegate`) uses the same filter. `agent.started` carries no separate list.
  Tests: offline unit tests (`engine_env`, `program_support` with pnpm 11 layout); real installations, ignored by default
  because they require the network and all three installers (in a temporary folder, never the user's installations):
  `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1 cargo test -p orcharness-kernel-engine-codex --test installers -- --ignored` and
  `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1 cargo test -p orcharness-kernel-engine-claude --test installers -- --ignored`. Measured 08/11/2026
  (macOS, Seatbelt, npm 10.9, pnpm 11.23, Bun 1.4.4): Codex 0.164.0 and Claude Code 2.1.319 installed by each start
  under the sandbox (`initialize` replied, without a model turn), with and without
  `NODE_OPTIONS=--require <file under /var/folders>`; previously, npm and Bun Codex failed with this `NODE_OPTIONS`, and
  pnpm installations always failed. npm and Bun Claude Code is a native binary: it did not already read `NODE_OPTIONS`.
  Those installer measurements were on macOS only.
- **Login and quotas**: `claude auth login`, `claude auth status`, `get_usage` and the catalog (`initialize`) read by the
  app use a configuration without an engine profile, as before: the flag does not change them. The CLI (`status`,
  `usecase`, `bench`) launches its engines with the profile, now by default; `--in-place` adds the task folder to reads,
  as the app does.
- **What the sandbox refuses, reported before the turn**:
  - Claude CLI account (`cli`) on Linux and Windows: `writable_siblings` does not exist there (`~/.claude.json` writes
    to neighboring names that will be created). Since 02/12/2026 it runs in the sandbox anyway, never outside it: in
    orcharness's `claude-cli` with the CLI's current access token alone, renewed by the official CLI on the host
    (`engine-accounts.md`; the former refusal `CLI_UNSANDBOXABLE` is removed). On macOS, the profile opens `~/.claude`,
    `~/.claude.json` and its neighbors (`tests/cli_sandbox.rs`, temporary HOME); the real turn using the CLI login
    (`kernel/cli/tests/cli_login.rs`, ignored by default) was not rerun on 08/11/2026 because it writes to `~/.claude`.
  - OpenCode (a kernel engine over ACP) where `loopback_status` fails: Windows (an AppContainer reaches the
    loopback only through an exemption that needs an administrator and opens every local service), or a Linux kernel
    whose launcher cannot give a network namespace with an ephemeral port (`--probe-loopback`), which includes every
    machine under the partial confinement without user namespaces (`landlock_only::LOOPBACK_REFUSED`: Landlock alone
    cannot keep an ephemeral port to the engine). Its local server requires
    `Services::EngineLoopback`. Decision: refuse at startup through `loopback_unsandboxable` in
    `orcharness-kernel-engine-acp` (before the launcher), which names the missing prerequisite and says to turn off the flag
    to use it, with the kernel remaining isolated; never silently launch outside the sandbox. On Linux it runs in its own
    network namespace since 01/12/2026 (measured with OpenCode 2.2.6, see [Linux](linux.md)). `harness_engines` lists
    OpenCode `enabled: false` with its `unavailable` reason, whatever its own settings say
    (`engines::loopback_refusal`): on Windows, whose refusal no setting lifts, and on Linux while
    `engine.sandbox` is on and the probe fails, saying to turn the flag off.
- Neither the managed Python environment (DEV-ESC-83, owned by the kernel) nor value masking (DEV-ESC-84, on the
  harness side) uses the engine profile.

### MCP tools

Owner decision, 08/12/2026 (issue #137): an `mcp.call`, from the kernel's `tools` or a native tool, is decided as
OpenCode and Codex CLI decide it, by the user's MCP permission rules ([MCP servers](mcp-servers.md#calling-tools-and-permissions))
then the mode, in place of the policy's card (`PermissionMode::apply_mcp`, applied by `Harness::authorize_mcp_call`).
OpenCode lets an MCP tool through in every built-in mode, Plan included (its Plan only denies edits), and Codex CLI's
Plan changes instructions only; Ask is the harness's own "ask for everything", the equivalent of a blanket `ask` rule.

| Mode | No rule matches | `allow` | `ask` | `deny` |
| --- | --- | --- | --- | --- |
| Plan | runs, no card | runs | card | refused |
| Ask | card | runs | card | refused |
| Auto | runs, no card | runs | card | refused |
| Full access | runs, no card | runs | card | refused |

A resource read (`mcp.read`, issue #146) follows the same table, with OpenCode's action `opencode_read_mcp_resource`
and the resource `<server>:<uri>` ([MCP servers](mcp-servers.md#instructions-resources-and-prompts)).
A refusal of the harness's own policy (`host:mcp.call` set to `deny` in `HarnessConfig::policy`) stands over any
rule. A server's annotations (`readOnlyHint`) change no decision, as in OpenCode, and
the server is not reached before the decision. The taint plays no part: an MCP call is no exit any more
([taint](taint.md)). A card's answer for the turn or the task covers the same tool only (grant key
`host:mcp.call:["<server>","<tool>"]`, the exact pair). An action another declared server could also bear takes no `allow`:
its `deny` or `ask` applies, else the mode's default ([MCP servers](mcp-servers.md#calling-tools-and-permissions)). « Pour le projet » on a card covers only what it covered before: an argument-free call to an
unauthenticated HTTPS server (`harness/project_grants.rs`); OpenCode's « always » saves an allow for any MCP tool of the
project, which the harness does not. A card no one can answer is refused, never left waiting: the CLI without `--yes`
and without a terminal refuses it at once ("card refused: no terminal to answer it (run again in a terminal,
or with --yes)", `kernel/cli/src/bin/orcharness-kernel/term/prompt.rs`), as OpenCode rejects an `ask` in a run without a prompt;
the app's card is refused when no one answers within its timeout (`kernel/host/src/approver.rs`). Tests:
`an_mcp_tool_is_decided_by_its_rule_then_by_the_modes_default` (`permissions.rs`),
`with_no_rule_the_mode_decides_an_mcp_tool` and `a_rule_file_decides_in_every_mode_and_the_last_match_wins`
(`harness/mcp_servers/tests.rs`, need the kernel sandbox).
