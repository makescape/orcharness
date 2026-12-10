# PRD 07: bring the harness up to Philipp Schmid's single tool

## Context
Reference: Philipp Schmid (Google DeepMind), "I deleted 90% of my harness (And It Got Better)", AI Engineer
Code Summit, published on 07/12/2026 (https://www.youtube.com/watch?v=AnUH-wLTizU). Transcript and slide
text: `.work/video-schmid-harness.md` (local, not versioned).

- His tool (slide 11): `bash` with `command`, `description` (required) and `async_after_ms` (default
  120,000). A command still running after 120 s moves to the background: the call returns its pid and the path of
  its log, the model reads it with `tail` and stops it with `kill`. The full output is saved to a file.
- His only other tool is `view_media`: `cat screenshot.png` returns binary data the model does not see.
- His bench (slide 16, Gemini 4 Argon, more than 350 tasks, one pass per task):

  | harness | score | tokens / task | cache read | $ / task |
  |---|---|---|---|---|
  | bash + view_media | 72.7 % | 3.82M | 89 % | 2.33 |
  | bash only | 74.9 % | 5.30M | 72 % | 5.33 |
  | 8 file tools | 69.4 % | 5.19M | 76 % | 4.68 |
  | 7 file tools | 72.7 % | 5.01M | 84 % | 3.01 |

- He tracks the commands chained per bash call (2.2 to 3.7 for Gemini 4 Carbon, 1.3 to 1.8 for Gemini 3.5
  Flash, slide 19) and the tokens per successful task (slide 22). His prefix at turn 0 is 574 tokens (slide 13).

State of orcharness-bash at commit 7f7dac7:
- Tool schema: `command` and `timeout` only (`src/agent.rs:179-193`); default 120 s, maximum 600 s
  (`src/main.rs:229-230`).
- At the delay, the process group is killed (`src/bash.rs:144`, `src/sandbox.rs:518`) and the model reads
  "rerun with a larger `timeout`" (`src/agent.rs:387-393`). The background exists only if the model redirects
  by itself (`src/agent.rs:172`).
- Output kept: 16,000 bytes, head and tail (`src/main.rs:228`). Full copy only with
  `--keep-outputs`, off by default (`src/main.rs:241`, `src/main.rs:256`, `src/agent.rs:320-347`).
- No image. The `lean` MCP server lists only `bash` (`src/claude.rs:269-273`) and the session stops if
  `system/init` lists anything other than `mcp__lean__bash` (`src/claude.rs:711`). The api backend returns a text
  result (`src/api.rs:344`).
- The sandbox never holds a secret: it sees only `LEAN_SECRET_<NAME>` tokens that the proxy replaces
  on the host side (`src/proxy.rs:1-7`).
- The bench measures turns, tokens and cost per task (`.work/compare-big.md`); neither commands per call nor the
  prefix size.

## User stories

### US1: a long command moves to the background (P1)
The model starts a build, a server or long tests; past a delay, the command goes on and the model
receives what it needs to follow it, instead of seeing it killed and starting it again.

Why this priority: a run that restarts a long command pays its time and its tokens twice; it is
the only change that removes a failure (delay exceeded) instead of making it cheaper.
Independent test: a task whose script lasts 150 s succeeds without the model asking for a larger delay.

Acceptance scenarios:
1. Given `async_after` = 2, when the command `sleep 5; echo end` is started, then the call returns before
   5 s a text holding the pid, the path of a log readable from the sandbox and the instruction to read this log
   with `tail` and to stop it with `kill`; 5 s later the log holds `end`.
2. Given a command that ends before `async_after`, when it is started, then the result is
   identical to today's (output, exit code).
3. Given a background command, when the task ends or the Stop is triggered, then its
   process no longer exists.
4. Given a command in the background for `--max-timeout` seconds, then it is killed and its log
   ends with a line that says so.

### US2: the model sees an image (P2)
The model must read a screenshot, a chart or a page rendered as an image; it calls `view_media` and sees
the image instead of receiving binary data.

Why this priority: it is the only gap Schmid priced ($2.33 against $5.33 per task), but it
helps only the tasks that hold images.
Independent test: a task whose answer can only be read on a PNG succeeds with `view_media`.

Acceptance scenarios:
1. Given a valid 100 KB PNG in the workdir, when the model calls `view_media` with its path,
   then the result is an image block on the `claude` backend as on the `api` backend.
2. Given a file over 3,750,000 bytes, or over 3,000 px on its longest side, or that
   is neither PNG, JPEG, GIF nor WebP, then the call is an error that names the limit or the type.
3. Given a path outside the sandbox's view, then the call is an error, like a `cat` of the same path.
4. Given `--no-view-media`, then the model sees only the `bash` tool (bench ablation).

### US3: the full output stays readable (P3)
When an output is cut, the model receives the path of a full copy and looks there for what is missing instead
of running the command again.

Why this priority: the measured median of outputs is under 3.2 kB (PRD 06), cutting is rare.
Independent test: a command that writes 100,000 bytes returns a cut text followed by a readable path.

Acceptance scenarios:
1. Given the default options, when an output exceeds `--max-output-bytes`, then the result ends
   with the path of a full copy readable from the sandbox.
2. Given `--no-keep-outputs`, then no copy is made.

### US4: each command says what it does (P4)
Each bash call carries a short sentence, written to the journal, to follow a run without decoding its scripts.

Why this priority: useful for reading, with no measured effect on success or cost.
Independent test: an end-to-end run has a non-empty `description` on each `tool` line of the journal.

Acceptance scenarios:
1. Given a call without `description`, then it is refused with a message that asks for it, like a
   missing `command`.
2. Given a call with `description`, then it appears in the journal's `tool` (and `tool_start`) line
   and is never passed to the shell.

### US5: the bench measures what Schmid measures (P5)
The local bench's report gives Schmid's metrics and the ablations that justify US1 and US2.

Why this priority: without it, US1 and US2 cannot be kept (AGENTS.md: every feature
is justified by the benchmark), but it changes nothing for the model.
Independent test: `bench/local/run.py report` on an existing results folder shows the new
columns.

Acceptance scenarios:
1. Given a results folder, then the report gives per arm: tokens per successful task, share of
   cache read, commands per bash call, prefix size at turn 0.
2. Given the new image and long tasks, then each has `setup.sh`, `verify.sh` and `ref.sh`, and
   `ref.sh` followed by `verify.sh` prints `PASS`.
3. Given the ablation arms, then the bench plays bash only against bash + `view_media`, and stop at the delay
   against background, with the same contract as `.work/compare-big.md`.

## Edge cases
- A background command that writes without end: the log is bounded (at most 64 MiB per run, like the output
  copies, `src/agent.rs:321`) then cut with a line that says so.
- Several background commands: each has its own log.
- `docker:<container>` backend: the log and the full copy are in the container, at a path the model can read.
- `view_media` on a symbolic link that leaves the sandbox's view: error.
- Editable context of the api backend (`--editable-context`, `src/api.rs:229`): an image in the history stays an
  image block, never base64 in `context.json`.

## Functional requirements
- FR-001: the `bash` tool MUST take `command` and `description` (required) and `async_after` (seconds,
  default 120, bounded between 1 and this default; between 1 and `--max-timeout` with `--no-background`), instead of
  `timeout`.
- FR-002: a command still running after `async_after` MUST go on in the background; the call MUST return the
  output received so far, the pid, the path of a log readable from the sandbox, and the `tail` / `kill` instruction.
- FR-003: a background command MUST be killed at the end of the task, by the Stop, and after
  `--max-timeout` seconds from its start.
- FR-004: `--no-background` MUST restore today's stop at the delay (ablation).
- FR-005: a second tool `view_media` MUST take `path` and return an image block (PNG, JPEG, GIF, WebP) on the
  `claude` and `api` backends, the file being read through the sandbox.
- FR-006: `view_media` MUST refuse more than 3,750,000 bytes, more than 3,000 px on the longest side, or a type
  not recognized from its bytes, with a message that names the limit.
- FR-007: `--no-view-media` MUST remove `view_media` (the model sees only `bash`).
- FR-008: the full copy of a cut output MUST be made by default; `--no-keep-outputs` turns it off.
- FR-009: the journal MUST carry `description`, and for a background command `backgrounded`, `pid` and
  the log path; for `view_media`, the path, the type and the size, never the bytes.
- FR-010: the journal's `start` line MUST carry the size in bytes of the system prompt and of the tool
  definitions sent.
- FR-011: the local bench's report MUST give tokens per successful task, share of cache read, commands per bash
  call and prefix size, per arm.
- FR-012: the local bench MUST hold two image tasks and two tasks with a command over 120 s, and ablation
  arms for FR-004 and FR-007.

## Success criteria
- SC-001: success on t10 to t23 at least equal to `.work/compare-big.md` (28/28).
- SC-002: cost per run on t10 to t23 at most 5 % above $0.124 (`.work/compare-big.md`).
- SC-003: image tasks: bash + `view_media` solves more tasks than bash only, or as many for fewer tokens.
- SC-004: long tasks: zero run lost to an exceeded delay with the background, against the
  `--no-background` arm.
- SC-005: `src/agent.rs`, `src/bash.rs` and `src/context.rs` total at most 1,500 lines.
- SC-006: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (with and without
  `--features api`) pass, without a call to the real API.

## Assumptions
- `async_after` is in seconds, to keep the unit of `timeout` and `--max-timeout`.
- The background log is written in the sandbox, which holds no secret (`src/proxy.rs:1-7`): it is
  not masked by the `Redactor`; what comes back from it to the model through a bash call is, like any output.
- The image limits follow orcharness-kernel's (`docs/agents/images.md`, orcharness-kernel repository);
  whether they hold on the `claude` backend will be seen at the first real run.

## Out of scope
- Sub-agents by self-call (Schmid, slide 12): it would need the binary and a Claude login in the sandbox, which
  the secrets rule forbids (AGENTS.md).
- Typed code mode and MCP (slide 23): orcharness-kernel's ground, not this prototype's.
- 400 lines of head and tail instead of 16,000 bytes: measured median under 3.2 kB (PRD 06).

## Decisions (10/12/2026)
1. Line budget: the core counted by AGENTS.md is the loop, the bash tool and context loading
   (`src/agent.rs`, `src/bash.rs`, `src/context.rs`), without `src/main.rs` (options), `src/sandbox.rs`,
   `src/proxy.rs` or `src/claude.rs`. These three files total 1,384 lines at commit 7f7dac7.
2. A background command keeps `--max-timeout` as a hard cap from its start.
3. The model can ask for an `async_after` shorter than the default, never longer: on two real runs of
   t31 (Opus 5.5), it asked for 300 then 600 s as soon as it saw a build, and the command never moved to the
   background. With `--no-background`, the cap stays `--max-timeout`.
