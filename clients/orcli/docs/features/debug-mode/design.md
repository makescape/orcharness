# Debug mode — design

Spec: [spec.md](spec.md). Answers to its open questions: the command is `doctor`, and the trace
is a file only in this version.

## What the investigation found

Tested on Windows with harness `0.2.4+3d0eb48`, one real turn each:

| Turn | Answer of the harness |
| --- | --- |
| Claude, default instance `claude` | refused: no Claude account signed in |
| Claude, instance `claude-cli` (the CLI's login, plan seen, `connected: true`) | refused: the CLI's account is not usable with the engine's sandbox on Windows and Linux |

The second refusal is a rule of the harness (`kernel/engine-claude/src/accounts.rs`,
`CLI_UNSANDBOXABLE`): nothing under the Windows profile is within an AppContainer's reach, and it
never runs unsandboxed instead. Codex differs because its default instance borrows the CLI's
login. So on Windows the only way to Claude is a sign-in of orcli's own (`/login`), and a
client-side fallback to `claude-cli` is not a fix (see *Alternatives*). The diagnosis must say
exactly that.

## Impact analysis

| File | Change |
| --- | --- |
| `src/trace.rs` | **new** — the trace file, its line format, the masking of secrets |
| `src/doctor.rs` | **new** — collects the raw answers, renders the report, gives the verdicts |
| `src/client.rs` | records each line sent and received when a trace is given; keeps the start time of a pending call for its duration |
| `src/daemon.rs` | gives the client the active trace; `log_tail()` reads the last lines of `orcharness-kerneld.log` |
| `src/main.rs` | `--debug`, `ORCLI_DEBUG`, the `doctor` command, the usage in both languages |
| `src/tui/mod.rs` | a screen test of the report dialog |
| `src/tui/dialog.rs` | `/doctor` (`/diagnostic`) in `commands()`; a read-only report dialog |
| `src/tui/app.rs` | `Call::Doctor`, runs the collection on the session's daemon, opens the report |
| `src/tui/view.rs` | draws the report dialog; the home screen names the trace file when it is on |
| `DESIGN.md` | the report dialog and the trace notice, before the code |
| `README.md` | `doctor`, `--debug` |

No change to `orcharness-rpc` or its pin: every call already exists.

## Components

```mermaid
flowchart LR
    main["main.rs: --debug, doctor"]
    tui["tui/app.rs: /doctor"]
    doctor["doctor.rs: collect, render, verdict"]:::new
    trace["trace.rs: debug.log, mask"]:::new
    daemon["daemon.rs: start, call, log_tail"]
    client["client.rs: call, read"]
    harness(["orcharness-kerneld --stdio"])
    file[("<orcli folder>/debug.log")]:::new
    log[("data/orcharness-kerneld.log")]

    main -- "report on a daemon of its own" --> doctor
    tui -- "report on the session's daemon" --> doctor
    doctor -- "read-only calls" --> daemon
    main -- "trace::start" --> trace
    daemon --> client
    client -- "JSON lines" --> harness
    client -- "each line, in and out" --> trace
    trace --> file
    daemon -- "last lines" --> log

    classDef new fill:#d4f8d4,stroke:#2e7d32
```

### `trace.rs`

- `Trace::open(path) -> Result<Trace, String>`: appends; starts each run with a header line
  (orcli version, arguments with the prompt left out). A file over 5 MB is renamed
  `debug.log.1` first, so the trace never grows without bound.
- One JSON line per RPC line: `{"t": <ms since epoch>, "dir": "out"|"in", "ms": <duration, on an
  answer>, "line": <the JSON, or the text when it is not JSON>}`.
- `mask(&mut Value)`: replaces by `"***"` the value of any key named `apiKey`, `key`, `code`,
  `token`, `secret`, `password`, `authorization` (case-insensitive), at any depth, in what is
  sent and in what is received. An email is kept: it is what the diagnosis is about.
- Writing never fails a call: an error of the file turns the trace off, once, with one line on
  standard error.

As built: the trace of a run is one process-wide value (`trace::start`, `trace::active`), set by
`main.rs` before any command. `Daemon::start` reads it instead of taking it as a parameter, so its
callers (`status`, `call`, `doctor`, `-p`, the session and its tests) did not change.

### `client.rs`

`Client::new(input)` stays; `Client::traced(input, Arc<Trace>)` is added. `pending` holds
`(Answer, Instant)` so that an answer is traced with its duration. Events and lines that are not
JSON are traced too (today the latter are dropped silently).

### `doctor.rs`

- `collect(call: &dyn Fn(&str, Value) -> Result<Value, String>) -> Value`: one object,
  `{version, status, engines, instances, accounts: {<engine>: {own, cli: {<instance>: …}}},
  models: {<engine>: …}}`, each entry `{"ok": …}` or `{"error": "…"}` so that one failure never
  hides the rest (AC3). This object is `--json` (AC2) and what the session receives as the
  answer of `Call::Doctor`.
- `verdict(engine, report) -> Verdict`: the first check that fails, in this order: off, not
  signed in and no key, runtime not ready, models refused; else usable. When the engine's own
  account is not signed in while an instance of its CLI is, the verdict says the CLI's sign-in
  is seen but is not what a session runs on, and names `/login`.
- `render(report) -> Vec<String>`: the text of AC1, shared by the command and the dialog.

## Main flow

```mermaid
sequenceDiagram
    actor Dev
    participant main as main.rs
    participant doctor as doctor.rs
    participant daemon as daemon.rs / client.rs
    participant trace as trace.rs
    participant h as orcharness-kerneld

    Dev->>main: orcli doctor --debug
    main->>trace: trace::start(debug.log)
    main->>daemon: Daemon::start(program, data)
    alt data held by another harness (AC4)
        daemon-->>main: connection lost
        main->>daemon: log_tail()
        main-->>Dev: who holds it, last log line, "/doctor in the open session"
    else started
        main->>doctor: collect(call)
        loop version, status, engines, instances, then account and models per engine
            doctor->>daemon: call(method, params)
            daemon->>trace: out line, masked
            daemon->>h: JSON line
            h-->>daemon: answer
            daemon->>trace: in line, masked, with its duration
            daemon-->>doctor: Ok(value) or Err(as received)
        end
        doctor-->>main: report (JSON)
        main->>doctor: render(report), or the JSON with --json
        main-->>Dev: one block per engine, with its verdict
    end
```

In a session, `/doctor` runs the same `collect` in a thread on the session's `Daemon` and comes
back as `Msg::Reply(Call::Doctor, report)`; the dialog shows `render(report)`.

## Alternatives considered

- **Run Claude on the `claude-cli` instance when its own account is not signed in.** Implemented
  and tried: the harness refuses it under the sandbox on Windows and Linux, by design, and its
  own rule is that a session never changes subscription silently. Rejected; reverted.
- **Trace by wrapping the daemon's pipes (a tee).** No change to `Client`, but no pairing of an
  answer with its call, hence no duration. Rejected.
- **A `--verbose` that prints the RPC on standard error.** Unusable under the full-screen
  interface. Rejected for a file.
- **`doctor` as a script over `orcli call`.** Fails while a session holds the data folder,
  which is when it is needed. Rejected for `/doctor` on the live daemon.

## Risks

| Risk | Mitigation |
| --- | --- |
| A secret in the trace | masked by key name in both directions; test with an API key and a sign-in code; the README says the file may hold prompts and file contents |
| A new secret field of a later harness | the list of names is one constant; unknown names under `harness_provider_instance_add` and `harness_login_code` params are masked whole |
| Trace growth | rotation at 5 MB, one generation kept |
| Cost when off | `Option<Arc<Trace>>` checked once per line; nothing else changes (AC7) |
| `/doctor` during a turn | read-only calls, already made by the interface at start |
| The verdict copies a rule of the harness | it only reads what the harness answers (connected, borrowed, state); the reason of a refusal stays the harness's words |

## Tests

Unit tests in each new module (line format, masking, rotation, verdict order, a failed call in a
report, both languages), `client.rs` with a trace, `main.rs` option parsing and usage columns,
`tui/app.rs` for `/doctor` and `/diagnostic`. Manual: `orcli doctor` against the real harness,
alone and beside an open session.
