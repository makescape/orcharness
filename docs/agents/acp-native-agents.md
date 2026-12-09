<!-- Accepted 01/12/2026. Short rule: AGENTS.md. -->

# Native ACP agents

Status: **accepted** 01/12/2026, with the isolation exception granted by the user that day; milestone 1 in progress.
**On standby** since 01/12/2026: the owner has no Antigravity account yet, so agy is built only with the cargo
feature `agy` ([below](#standby-the-cargo-feature-agy)).
This driver stands on its own: it neither builds on nor changes OpenCode's integration. OpenCode is a kernel engine
(01/12/2026: its ACP agent on termorcharness kernel tools only, `run_code` and `delegate` when the task delegates,
under the engine sandbox, [acp-agents.md](acp-agents.md)); its former native
driver is removed and was never this one.

## Standby: the cargo feature `agy`

The native driver and its only agent exist only in a build with the feature `agy`, off by default. The root
package forwards it to `termorcharness-host`, which forwards it to `termorcharness-engine-acp`. Without it, the
shipped binary has no native ACP module (`native/`), no registry entry, descriptor, contract, maintenance or update
row, provider instance, place or activity row for agy. Every call that names `agy` gets the unknown engine refusal
(`engine agy is not plugged into the harness`), and no `agy` program is ever run, not even for its version. There is no
runtime flag: `flags.json` has nothing to turn on.

A task that ran on agy (an `engine.agy.*` event, or an engine change from or to it) is not reopened by a build
without the feature, whatever engine the window names, nor restored, rebased or answered from a stored idempotent
resume: the refusal says Antigravity is on standby and asks for a new session. The host lists it in
`engines::STANDBY`, given to the core as `HarnessConfig::standby_engines`, and every reopen path calls
`Harness::refuse_standby` before it journals anything. A saved agy provider instance stays in `providers.json`,
unlisted.

To test it locally:

- `cargo test --workspace --features agy --no-fail-fast` runs the native contract (`tests/acp_native.rs`, fake
  agent) and the host's agy tests; `cargo clippy --workspace --all-targets --features agy -- -D warnings` checks it.
  Both builds are needed: the default one skips `acp_native` (`required-features`), the feature one skips
  `agy_unbuilt`.
- The default build's guarantee is `host/termorcharness-host/tests/agy_unbuilt.rs` (a fake `agy` on `PATH` that
  must never run, found on the login `PATH` and then named by `TERMORCHARNESS_AGY`, on every platform) and the
  registry tests, run by the plain `cargo test --workspace`.
- `validate-engine agy` (a build with the feature, Unix only: elsewhere it refuses at once, as for every engine,
  `compat/validation/runner.rs`) runs `acp_native` with `--features agy` (`Contract::features`).
  Its only test of the candidate program is `the_candidate_answers_initialize_as_agy`: `initialize` answers as
  Antigravity in the version found, no account needed. The rest of the suite drives the fake agent: a recorded
  result says the driver and that identity hold, not that a real turn ran.
- With a signed-in `agy` (run it once in your own terminal), a daemon built with the feature runs it in dev mode:
  `cargo run -p termorcharness-host --features agy --bin termorcharnessd -- --data <folder>`, with `TERMORCHARNESS_AGY`
  naming the program when it is not on `PATH`. An application takes it by enabling the feature `agy` of
  `termorcharness-host` in its own build.

## Goal

One driver that runs any CLI agent speaking the Agent Client Protocol (v1, JSON-RPC over stdio) as a termorcharness
engine **with its own tools**, the way T3 Code's `acpRegistry` driver does. Each agent is a descriptor plus a contract
test, never driver code of its own. First agent: Google Antigravity CLI (`agy acp`). Candidates afterwards: Cursor
agent, any other ACP agent whose terms allow it. Gemini CLI is out of scope (01/12/2026): Google stopped serving
consumer subscriptions on it on 18/06/2026 and points users to Antigravity CLI.

Why native and not the kernel driver: the kernel driver needs the agent to (a) accept our `kernel` MCP server over
stdio in `session/new` and (b) let us remove every built-in tool. Neither is documented for `agy`, and removing all of
an agent's tools to keep only its model comes close to the "raw model proxy" Antigravity's terms forbid. The kernel
driver is also refused on Windows (`bridge/mod.rs:106`), the main development machine.

## Non-goals

- OpenCode, in any form: it is not an agent of this driver; it stays a kernel engine of the ACP driver.
- Replacing the kernel-mode ACP driver: an agent whose tools can be removed and replaced by `run_code` should keep
  using it.
- Reading, copying or refreshing an agent's credentials (OS keyring, OAuth tokens, token files), for any purpose,
  including quota display.
- Delegation, workers and orchestration plans started *on* a native ACP engine in the first milestones.

## The isolation exception (granted 01/12/2026)

AGENTS.md requires isolated kernels. A native ACP agent is an explicit exception to that rule, allowed only under
these conditions:

- The registry entry is `native: true`, so `Isolation::Native` everywhere (`engines/isolation.rs`); the engine
  returns `uses_native_tools() == true`, and the launch check that compares both stays mandatory.
- The entry is `trial: true`: the window offers it under dev mode only, and says before launch that its tools act
  outside the isolated kernel (`isolation: native`).
- A kernel session never starts it (`EngineChoice::agent_engines` already guarantees this).
- Like the other native engines, it runs outside the engine sandbox, on its user's own profile and login: its OS
  keyring login could not be reached from an engine sandbox profile anyway. Whether it can run under the sandbox
  is measured later (below).

## Shape

```
termorcharness-engine-acp
  rpc.rs, catalog::session_models, check::check_initialize   shared
  native/mod.rs        NativeAcpEngine: Engine, no bridge, no fs/terminal, no Tracker stop
  native/turn.rs       what the agent sends during a turn
  native/permission.rs request_permission -> harness card; allow_once or reject only
  native/tree.rs       the agent's process tree: group on Unix, Job Object on Windows
  native/agy.rs        the agy descriptor
termorcharness-host
  engines/acp_native.rs  registry entry (Driver::Native), connect, models
```

A native agent is described by the same `AcpAgent` as a kernel one (id, program, arguments, `agentInfo.name`,
validated version, environment), listed in `NATIVE_AGENTS`, never in `AGENTS`: the kernel driver never starts it.
Native launches use the same environment allowlist as the [kernel driver](acp-agents.md#acp-agents).
The `agy` descriptor adds the profile directory variables and, on Linux, the session bus and runtime directory
for its existing login and OS keyring.
`AcpEngine::connect` starts the FIFO bridge unconditionally (`engine/mod.rs:106`) and `client.rs` turns `fs/*` and
`terminal/*` into `run_code` cells: the native engine shares neither.

## Instructions

The engine does not take termorcharness's kernel instructions or the project rules (`takes_rules() == false`): its tools
are its own and it reads the project's files itself. The first prompt carries only the operator note (the recap of a
reopened task), without the permission mode notes, which describe the kernel.

## Turn and permissions

Initialize advertises **no** client capabilities: no `fs`, no `terminal`; any such request is answered "method not
found". `session/new` passes the task folder as `cwd` and `mcpServers: []`.

`session/request_permission` becomes `EngineStep::NativePermission`, which the harness turns into a card for the
task's mode:

| Mode | Behavior |
| ---- | -------- |
| Plan | Refused ("Plan n'est pas encore pris en charge pour cet agent."). Later: only with the agent's own plan mode **and** a measured guarantee that it writes nothing. |
| Ask  | Every request is a card. Milestone 1. |
| Auto | Refused in milestone 1. Milestone 2: read-only kinds answered without a card once the contract test proved the kind mapping. |
| Full | Refused in milestone 1. Milestone 3: no card, every exit journaled (`nativeExit`). |

The catalog offers Ask alone, and `set_mode` refuses the others.

Rules:

- An answer is the request's `allow_once` option or one of its reject options, never `allow_always`: no rule persists
  in the agent's settings.
- A request outside a running turn, for another session, without a `toolCallId`, without an `allow_once` option or
  without a reject option is refused (the reject option when there is one, otherwise a JSON-RPC error).
- `execute`, `fetch`, `other` and any unknown kind are potential exits for taint (`exit: true`); `read`, `edit`,
  `delete`, `move`, `search` and `think` are local.

What a card cannot cover: an action the agent runs without asking. Each `tool_call` / `tool_call_update` becomes
`EngineStep::NativeTool` (`paths` from its `locations`, `texts` from its title and raw input) for the journal and
taint (`harness/turn/native.rs`). In milestone 1, an `edit`, `delete`, `move`, `execute` or `fetch` call that
reports `completed` without a card having allowed it stops the session ("session arrêtée"): after the fact, so the
real-binary run must show the agent asks first. Unasked `read` and `search` calls are journaled and taint the task,
but do not stop it.

## Profile, login and accounts

- The agent keeps its own login and profile; termorcharness has no account for it (`AuthMethod::AgentProviders`). It
  never reads the keyring or credential files.
  Sessions add the profile variables explicitly to the [ACP environment allowlist](permission-modes.md#engine-sandbox-enginesandbox).
  On Linux this includes `DBUS_SESSION_BUS_ADDRESS` and `XDG_RUNTIME_DIR` when set, so agy can reach the user's keyring.
  Host program discovery applies the same allowlist with a private home and XDG folders.
- Milestone 1 login: the user signs in once by running `agy` in their own terminal; an agent that answers that it is
  not signed in fails the turn with that hint in French. An in-app login script (`agy acp --login`, 0700, no secret)
  comes later.
- The agent's own settings (`~/.gemini/antigravity-cli/settings.json` for agy) are its user's and are not rewritten:
  its own rules and hooks also apply.
- One machine user, one subscription: no pooling across termorcharness users or remote clients of a shared server.

## Usage and quota

Per-turn token usage from the `session/prompt` result (`TokenReport::PerTurn`, `engine.<id>.usage`). Remaining quota
is unknown. An official machine-readable quota command, if one ever appears, may be run as a side command; reading
the agent's credentials to call a quota endpoint ourselves is forbidden.

## Process lifecycle

The kernel driver's `AgentProcess::drop` kills only the child (`rpc.rs:216`). The native engine owns the whole tree:
its own process group on Unix (killed with `killpg`), a Job Object with kill-on-close on Windows (the agent is
assigned to it right after it starts). A stop sends `session/cancel` when a prompt runs, waits up to 2 s for the
prompt's answer, then kills the tree; `execution_confirmed_stopped` is true only once the tree is killed. Agents start
one at a time until `initialize`, as in the kernel driver.

## Sessions and resume

Milestone 1: every engine opens a new ACP session (no `restore_session`); reopening a task starts a
new one with the recap. Resume (`session/load`) comes later and binds session id, task, folder, agent version and
profile; a mismatch starts a new session, never another task's.

## Terms (Antigravity, section 6, read 01/12/2026)

Allowed: running the unmodified `agy` through its supported interfaces (ACP, headless, as a sub-agent) and its
extension points (MCP servers, skills, rules, hooks, plugins). Forbidden: using its credentials or entitlements in
third-party software, modifying or bypassing its runtime, using it as a raw model proxy, sharing a subscription
across users. Consequences for this driver: official binary only, no arguments that bypass its runtime, no credential
access, no removal of all its tools to use only its model, single user. A violation suspends Antigravity access only.
Re-read the terms when adding another agent; each agent records its terms check in its descriptor's doc comment.

## Milestones

1. **agy, Ask only.** Dev mode (`trial`), new sessions, no MCP, no client capabilities, Plan, Auto and Full refused.
   Windows, macOS, Linux.
2. **Auto and Plan** once the kind mapping and the agent's plan mode are measured; in-app login.
3. **Full, resume, MCP servers** (our `kernel` server over stdio would also open the kernel route for agy).
4. **Second agent**, through a descriptor and contract only.

## Contract tests

- `termorcharness-engine-acp/tests/acp_native.rs` with a cross-platform fake ACP agent (`tests/fake_native_acp.py`)
  that waits for the card answer before acting: allow once, reject, a request without reject option, `allow_always`
  never chosen, an edit completed without a request (session stopped), native tool facts (paths, exit), a request
  for `fs/*` refused, cancel (tree killed, no orphan), wrong `agentInfo.name` or version (refused), modes other than
  Ask refused.
- Real binary (`TERMORCHARNESS_AGY`, `TERMORCHARNESS_CONTRACT_REQUIRED=1`): initialize identity and version, model list,
  one turn in Ask where a file write produces a card **before** the file exists, a rejected write leaves no file.
  This run needs a signed-in account and is manual; until it passes, `AGY_VERSION` is unvalidated and the entry
  stays in dev mode.

## To measure on the real binary

- `agy acp` capabilities in `initialize`: `fs/*`, `terminal/*`, `mcpServers` transports, `systemPrompt`; whether its
  `agentInfo.version` matches what `agy --version` prints (the app accepts the machine's version, read that way;
  `AGY_VERSION` in `native/agy.rs` is only the reference version).
- Whether every built-in action kind asks through `session/request_permission` with default settings, and what the
  user's `permissions.allow` rules bypass.
- Model selection: `configOptions` (category `model`) or `session/set_model`; thinking level option.
- Per-launch settings or profile directory (flag or `HOME`/`USERPROFILE` override) and its effect on keyring login.
- Behavior under the engine sandbox (AppContainer, Landlock, Seatbelt) and child processes it spawns.
- `session/cancel` handling and exit codes; `session/load`.
