# Debug mode — spec

## Context

orcli shows what the daemon answers, never how it got there. When an engine cannot be used
(Claude listed as "not signed in" while Codex works), nothing says which answer of the harness
led to that: the announced engines, the account, the runtime of the engine's CLI, the provider
instances, the models. The only tools today are `orcli status` (no engine in it) and
`orcli call <method>`, which needs the method names and fails with "connection lost" while a
session holds the data folder.

Observed on 2026-11-30 with harness `0.2.4+3d0eb48`, on a fresh data folder:

| Question | Codex | Claude |
| --- | --- | --- |
| announced by `harness_engines` | yes | yes |
| `harness_account` → `connected` | `true` (`borrowed: true`) | `false` (`borrowed: false`) |
| `harness_account` → `runtime.state` | `ready` | `ready` |
| `harness_provider_instances` | `codex`, `codex-cli` ready | `claude`, `claude-cli` ready |
| `harness_models` | answers | answers |

So Claude is announced and its runtime is ready; the harness simply does not report an account
for it, where it borrows the one of the Codex CLI. Finding that took five raw calls: the debug
mode makes it one command.

## Users

The developer of orcli and of the harness, and a user asked to send a diagnosis.

## User stories

- **US1**. As a developer, I ask orcli why an engine is or is not usable and get, per engine,
  each check with its raw value, and the first one that fails.
- **US2**. As a developer, I run any orcli command with a trace of every RPC line exchanged
  with the daemon, to see what the interface did with it.
- **US3**. As a developer in a session, I open the same diagnosis without leaving it, on the
  daemon of the session.

## Acceptance criteria

- **AC1**. Given a harness that answers, when I run `orcli doctor`, then it prints the
  installation (orcli, harness, program, data, sandbox, protocol) and one block per announced
  engine with: enabled, account (connected, borrowed, email shown as received), runtime (state,
  expected, found), instances (id, auth, availability), models (count, or the error as received),
  and a verdict line: usable, or the first check that fails with what to do (`/login`, …).
- **AC2**. Given `orcli doctor --json`, then the output is one JSON object holding the raw
  answers of every call, with nothing translated.
- **AC3**. Given one call of the diagnosis fails, then its row shows the error as received and
  the other rows are still printed; the exit code is 0 unless the daemon cannot be reached.
- **AC4**. Given the data folder is held by another harness, when I run `orcli doctor`, then
  it says so, with the last line of `orcharness-kerneld.log`, and names `/doctor` in the open session.
- **AC5**. Given `--debug` (or `ORCLI_DEBUG=1`) on any command, then every line sent to and
  received from the daemon is appended to `<orcli folder>/debug.log` as one JSON line with its
  time, direction, and for an answer its duration; a line that is not JSON is kept as text.
- **AC6**. Given `--debug`, when a call carries a secret (an API key, a sign-in code), then the
  trace holds `"***"` in its place.
- **AC7**. Given no `--debug`, then no trace file is written and nothing changes.
- **AC8**. Given a session, when I type `/doctor` (`/diagnostic` in French), then the same
  report opens over the session, from the session's own daemon, and Esc closes it.
- **AC9**. Given a session started with `--debug`, then the home screen says the trace is on
  and where it goes.
- **AC10** — Every text of the feature exists in English and French; what the daemon says is
  shown as received.

## User flow

```mermaid
flowchart TD
    A["orcli doctor"] --> B{"daemon starts on the data folder?"}
    B -- "no: held by another harness (AC4)" --> C["say who holds it, last log line, point to /doctor"]
    B -- yes --> D["server_version, harness_status, harness_engines, harness_provider_instances"]
    D --> E["per engine: harness_account, harness_models"]
    E --> F{"a call failed?"}
    F -- "yes (AC3)" --> G["row shows the error as received"]
    F -- no --> H["row shows the raw value"]
    G --> I["verdict per engine: first failing check (AC1)"]
    H --> I
    I --> J{"--json?"}
    J -- "yes (AC2)" --> K["one JSON object of raw answers"]
    J -- no --> L["report in the interface language"]
    S["/doctor in a session (AC8)"] --> D
    T["--debug on any command (AC5, AC6)"] --> U["debug.log: one JSON line per RPC line, secrets masked"]
```

## Out of scope

- Fixing why the harness reports no Claude account: that is `makescape/orcharness`.
- Raising the log level of the daemon: it owns its log; orcli only reads its last lines.
- A live RPC panel inside the session: the trace file is read with `tail -f` beside it.
- Sharing one data folder between two harnesses.

## Assumptions

- "Debug dev mode" means both a trace (US2) and a diagnosis (US1, US3); the diagnosis is what
  answers "why not Claude".
- An engine is usable when it is enabled, and either its account is connected or it has a ready
  `api-key` instance, and its models answer.

## Open questions

- **Q1** — Name of the command: `doctor` (as `brew doctor`, `flutter doctor`) or `debug`?
- **Q2** — Should the trace also be readable in the session (a `/trace` panel), or is the file
  enough for a first version?
