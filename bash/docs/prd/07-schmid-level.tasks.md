# Plan and tasks: PRD 07, bring the harness up to Philipp Schmid's single tool

PRD: `docs/prd/07-schmid-level.md` · base: `feat/prd-07` from `main` @ 7f7dac7

## Technical context
- Rust edition 2024, `rust-version` 1.88, dependencies `serde_json` and `ureq` only (`Cargo.toml`);
  feature `api` for the direct backend.
- Bash tool: schema and description `src/agent.rs:168-193`, execution `run_tool` `src/agent.rs:357`, journal and
  output copies `Harness::bash` `src/agent.rs:298-355`.
- Processes: `bash::run` / `run_io` `src/bash.rs:58-178` (groups killed at the end, `Groups`), sandbox
  `Sandbox::exec` `src/sandbox.rs:492` (docker with `timeout -s KILL`, `src/sandbox.rs:518`; bwrap per session).
- Backends: MCP `lean` `src/claude.rs:254-287`, `system/init` check `src/claude.rs:699-715`, tool call
  `src/claude.rs:857`, `--allowedTools` `src/claude.rs:80`; api `src/api.rs:115` (definition), `src/api.rs:344`
  (call), editable context `src/api.rs:162`.
- Bench: `bench/local/run.py` (arms, `parse_lean` `bench/local/run.py:287`), tasks `bench/local/tasks/tNN-*/`.
- Checks: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  `cargo clippy --all-targets --features api -- -D warnings`, `cargo test --features api`; bench:
  `cargo build && python3 -I -B -m unittest discover -s bench/local -t bench/local` and `python3 -I -B -m unittest discover -s bench -t bench`.

## Rules check (AGENTS.md and CLAUDE.md)
| rule | effect on this plan | passes? |
|---|---|---|
| stay minimal, addition justified by the bench | US5 adds the tasks and ablations that judge US1 and US2 | yes |
| core under about 1,500 lines (decision 1) | `view_media` in a new module `src/media.rs`; the core is measured (SC-005) | yes |
| a single tool without a PRD | this PRD is the second tool's | yes |
| no secret in the sandbox | log and copies written in the sandbox, which sees only tokens (`src/proxy.rs:1-7`) | yes |
| each turn journaled with its tokens | unchanged; fields added (FR-009, FR-010) | yes |
| fmt, clippy, test before commit | T090 | yes |
| docs in French, code in English (rule of the time; the docs are English since the move to the orcharness-kernel repository) | README and this file in French at the time | yes |
| no shim (CLAUDE.md) | `--keep-outputs` removed, replaced by `--no-keep-outputs`; `timeout` replaced by `async_after` | yes |

## Design per story

### US1 background
The command is started by a shell wrapper, inside the sandbox, which writes its output to
`$TMPDIR/lh-bg/<n>.log` (path as seen from the sandbox), waits at most `async_after` seconds, then:
- if it finished: returns the output and the exit code as today;
- otherwise: prints the output received, then a marker line with the pid and the log path; the command stays in
  its process group, killed by `Groups` at the end of the task (backend `none`), with the session (bwrap) or
  by a group `kill` at the end of the task (docker), and by the Stop.
- Hard cap: `timeout -s KILL <max_timeout>` around the command; the log ends with a line that says so.
- Log bounded to 64 MiB per run (the same quota as the copies, `src/agent.rs:321`).
- `--no-background` keeps the current stop at the delay, with `async_after` read as the delay.
- Schema: `command`, `description` required, `async_after` integer.
- `tool` journal line: `description`, `async_after`, and if moved to the background `backgrounded: true`, `pid`,
  `log`.

### US2 view_media
- `src/media.rs`: `impl Harness<'_> { pub fn view_media(&mut self, input) }`. Read through
  `self.sandbox.exec` (`stat` then `base64`), so the same view as bash on all three sandboxes.
- Type recognized from the bytes (PNG, JPEG, GIF, WebP signatures), dimensions read from the header, FR-006 limits.
- Counts as a tool call (`max_tool_calls`, `totals.tool_calls`).
- claude: `tools/list` lists `view_media` if `cfg.view_media`; `--allowedTools` and the `system/init`
  check expect `mcp__lean__bash` and `mcp__lean__view_media`; MCP result
  `{"type":"image","data":..,"mimeType":..}`.
- api: one more tool definition, a `tool_result` with a base64 `image` block; the editable context replaces
  the image with a text `[image: <path>]` in `context.json` and keeps the block in the request.
- Journal: `{"role":"tool","tool":"view_media","path","media_type","bytes","width","height"}`.
- FR-010: the `start` line (claude and api) carries `system_bytes` and `tools_bytes`.

### US3 full copy by default
`keep_outputs` true by default (groundwork done), `--no-keep-outputs`. Check the claude + `none` case named in
the help (`src/main.rs:33`): the copy must be readable from the sandbox, otherwise say so in the message.

### US4 description
Refusal without `description` in `run_tool` as for `command` (`src/agent.rs:363-366`).

### US5 bench
- `bench/local/run.py`: arms `lean-nomedia` (`--no-view-media`) and `lean-nobg` (`--no-background`);
  metrics per arm: tokens per successful task, share of cache read (read / (read + written)), commands per bash call
  (split on `&&`, `||`, `;`, `|`, end of line, outside heredocs and strings), `system_bytes + tools_bytes`.
- Tasks: `t29-media-chart` (a value readable only on a PNG), `t30-media-screenshot` (a defect visible on a
  screenshot), `t31-long-build` (a 150 s script that produces an artifact), `t32-long-server` (a slow server to
  query while it runs). Deterministic fixtures, no network.

## Justified complexity
None.

## Tasks
Format: `- [ ] TNNN [P] [USn] <verb> <exact path> (check: <command>)`

### Phase 1: groundwork (done by the orchestrator before the agents)
- [x] T001 Add `background`, `view_media` to `Config` and `pub(crate) sandbox` to `Harness` in
  `src/agent.rs` (check: `cargo build`)
- [x] T002 Replace `--keep-outputs` with `--no-keep-outputs`, add `--no-background` and `--no-view-media`
  in `src/main.rs` (check: `cargo test`)

### Phase 2: US1, US3, US4 (agent A, owns `src/agent.rs`, `src/bash.rs`, `src/sandbox.rs`, `src/context.rs`, `src/main.rs`, `README.md`)
- [x] T010 [US4] Make `description` required and journaled in `src/agent.rs` (check: test of the refusal without
  description)
- [x] T011 [US1] Replace `timeout` with `async_after` in the schema and description of `src/agent.rs`
  (check: schema test)
- [x] T012 [US1] Write the background wrapper and its marker for `none` and `bwrap` in
  `src/bash.rs` / `src/sandbox.rs` (check: test of US1 scenarios 1, 2, 3)
- [x] T013 [US1] Port the wrapper to `docker:<container>` in `src/sandbox.rs` (check: unit test of
  the built command; a real docker run if a container is available, otherwise say it was not done)
- [x] T014 [US1] `--max-timeout` cap and log quota in `src/bash.rs` / `src/agent.rs` (check: test of
  scenario 4 with a 2 s cap)
- [x] T015 [US1] Journal `backgrounded`, `pid`, `log` in `src/agent.rs` (check: journal test)
- [x] T016 [US3] Check the default copy on each sandbox in `src/agent.rs` (check: test with an output of
  100,000 bytes)
- [x] T017 Update the options and bash behavior in `README.md` (check: `grep` of the options)

### Phase 3: US2 (agent B, owns the new `src/media.rs`, `src/claude.rs`, `src/api.rs`; one `mod media;` line in `src/main.rs`)
- [x] T020 [P] [US2] Write `src/media.rs`: read through the sandbox, type, dimensions, limits, journal (check:
  tests on minimal PNG, JPEG, GIF, WebP built in memory, refusal on size, dimensions, type)
- [x] T021 [P] [US2] Serve `view_media` in `src/claude.rs`: `tools/list`, `--allowedTools`, `system/init`
  check, routing by name, MCP image block (check: tests `args()` and `mcp_answer`)
- [x] T022 [P] [US2] Serve `view_media` in `src/api.rs`: definition, routing, image block, editable context
  (check: `cargo test --features api`)
- [x] T023 [P] [US2] Write `system_bytes` and `tools_bytes` in the `start` line of `src/claude.rs` and
  `src/api.rs` (check: test on the `start` line)

### Phase 4: US5 (agent C, owns `bench/local/**`)
- [x] T030 [P] [US5] Add the metrics to the report in `bench/local/run.py` (check:
  `python3 -I -B -m unittest discover -s bench/local -t bench/local`)
- [x] T031 [P] [US5] Add the `lean-nomedia` and `lean-nobg` arms in `bench/local/run.py` (check: test of the
  built commands)
- [x] T032 [P] [US5] Create `bench/local/tasks/t29-media-chart` and `t30-media-screenshot` (check: `ref.sh` then
  `verify.sh` prints `PASS`, `verify.sh` without an answer fails)
- [x] T033 [P] [US5] Create `bench/local/tasks/t31-long-build` and `t32-long-server` (check: same)
- [x] T034 [P] [US5] Document in `bench/local/README.md` (check: reread)

### Phase 5: finish (orchestrator)
- [x] T090 Integrate A, B, C on `feat/prd-07`, run all the checks of the technical context (check: outputs
  pasted in the report)
- [x] T091 Measure `wc -l src/agent.rs src/bash.rs src/context.rs` (SC-005)
- [x] T092 Run a short real run per available backend with an image and a long command (check:
  journal)
- [x] T093 Full bench SC-001 to SC-004: `python3 bench/local/run.py run --out .work/bench-prd07 ...` (check:
  report; if it is not run, say so)

## Dependencies and parallelism
- Phase 1 before everything. Phases 2, 3 and 4 in parallel, each in its worktree, on the files it owns.
- Shared contracts: option names (`--no-background`, `--no-view-media`, `--no-keep-outputs`), journal
  fields (`description`, `backgrounded`, `pid`, `log`, `tool`, `system_bytes`, `tools_bytes`), tool name
  `view_media`. B calls `crate::agent::tool_description` and `input_schema` without changing them.
- Phase 5 after all three.

## Coverage
| FR / SC | tasks |
|---|---|
| FR-001 | T010, T011 |
| FR-002 | T012, T013 |
| FR-003 | T012, T013, T014 |
| FR-004 | T002, T012 |
| FR-005 | T020, T021, T022 |
| FR-006 | T020 |
| FR-007 | T002, T021, T022 |
| FR-008 | T002, T016 |
| FR-009 | T010, T015, T020 |
| FR-010 | T023 |
| FR-011 | T030 |
| FR-012 | T031, T032, T033 |
| SC-001, SC-002 | T093 |
| SC-003, SC-004 | T031, T032, T033, T093 |
| SC-005 | T091 |
| SC-006 | T090 |

## Phase 6: convergence (10/12/2026)
Findings after integration, against the PRD:
- SC-001 to SC-004: not run (full bench, paid and long). Command:
  `python3 bench/local/run.py run --out .work/bench-prd07 --arms lean,lean-nomedia,lean-nobg` (see
  `bench/local/README.md`).
- SC-004 does not decide as it stands: on two real runs of t31 (Opus 5.5, effort low), the model asked
  for `async_after` 300 then 600 by itself; the 150 s command never moved to the background. The
  `--no-background` arm will therefore have the same result as long as the model picks the delay.
- FR-003: the Stop between two calls did not kill the background jobs on bwrap (session kept); fixed.

- [x] T100 [US1] Kill the background jobs at a Stop between two calls in `src/claude.rs` (check:
  `cargo test --test claude a_stop_between_two_calls_kills_the_background_jobs`, fails without the fix)
- [x] T101 [US5] Remove the announced build duration from `bench/local/tasks/t31-long-build/task.md` (check:
  real run, PASS)
- [x] T102 [US1] Cap `async_after` at the default when the background is on: `max_async_after` computed in
  `src/main.rs`, applied in `src/agent.rs` (PRD decision 3; check:
  `cargo test async_after_is_capped` and `cargo test agent::`)

## Bench results (10/12/2026)
Contract of `.work/compare-big.md` (Opus 5.5, effort medium, 5m cache, 2 passes, alternating order), Claude Code
2.1.341, script `.work/run-prd07.sh`, results `.work/bench-prd07-*`. The `compare-big.md` reference dates from
Claude Code 2.1.334: a control run of the same day replays t10 to t23 with the `main` binary from before PRD 07
(7f7dac7, `.work/bench-prd07-control-*`).

| criterion | measure | verdict |
|---|---|---|
| SC-001 | t10 to t23: 28/28 (control 28/28) | met |
| SC-002 | $0.1576 per run against $0.1541 for the same-day control, i.e. +2.3 % ($0.124 on 2.1.334: the rise also hits the control) | met |
| SC-003 | t29 and t30: 4/4 in both arms; $0.0201 and 9,339 tokens per successful task with `view_media`, $0.1175 and 48,469 without (the model decodes the PNG in Python) | met |
| SC-004 | t31 and t32: 4/4 in both arms, no delay exceeded; one move to the background with PRD 07, and 4 requests over 120 s without it | met, but weakly discriminating |
| SC-005 | 1,500 lines | met |
| SC-006 | fmt, clippy and test, with and without `api` | met |

Finding out of scope: in 24 control runs out of 28 (18 out of 28 with PRD 07), the first command ends with
`ls ~/.claude/skills`, absent from the sandbox, and the call counts as an error (code 2).

## Full bench (10/12/2026)
All tasks (t01 to t32), arms `lean`, `lean-nomedia` and `lean-nobg`, one pass, Opus 5.5, effort medium,
5m cache, Claude Code 2.1.341, results `.work/bench-prd07-full`. The checkers of t24 to t28 were replayed
with `LH_ORCHARNESS_DIR` (forgotten at launch, `bench/local/README.md:115`), without restarting an agent.

| arm | successes | cost per run |
|---|---|---|
| `lean` (full PRD 07) | 31/32 | $0.0976 |
| `lean-nomedia` | 32/32 | $0.1038 |
| `lean-nobg` | 32/32 | $0.1032 |

Only failure: t08 in the `lean` arm; the model left the old name in a text of `render()` and said so in
its final answer (t08 succeeded 3 times out of 3 in the previous benches).
