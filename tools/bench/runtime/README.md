# Short task loop bench

New Claude campaigns use **Opus medium** (`claudeEffort` in the
protocol), independently of Codex effort. The campaign of 09/11 published in
`results/2026-11-09.*` was run in low; its cost reference is historical
and must not be presented as a medium measurement.

`protocol.json` (version 3, 12/11/2026) fixes 2 cases × 3 repetitions × 8 configurations = **48 runs**, or
**30 runs** for the Claude configurations alone (`--provider claude`). Configuration order rotates at each
repetition, among the configurations played. The visible `verification` checks are distinct from the final `checks` oracles and from the
files placed outside the fixture repo. The model and reviewer do not receive the final checks.

| Provider | A | B | C | D | E |
| --- | --- | --- | --- | --- | --- |
| Claude | historical CLI | SDK only | SDK + context | SDK + context + tests/review/corrections, trigger `always` | SDK + context + `--workers` |
| Codex | historical | context | context + tests/review/corrections, trigger `always` | not applicable | not applicable |

Version 3 (12/11/2026) changes three things, before any run of it:

- **Review trigger explicit.** termorcharness's default trigger is now `on_failure` (`ReviewConfig::default`,
  `crates/termorcharness-core/src/harness/runtime/review.rs`): a run whose declared checks pass is not reviewed. The `verify`
  configurations therefore pre-register `"review": "always"`, passed as `--review-config <file>` (a path: inline
  JSON is read as a missing file, measured without a model on 12/11/2026); the runner writes
  `review-always.json` in the campaign directory. On 09/11 every candidate was reviewed (`claude-D`: 3 reviews on
  `bug`, 12 on `context-lifecycle`, in `results/2026-11-09.md`).
- **A review configuration without its reviewer session is invalid, never a score.** The `termorcharness-bench/1` record
  now carries, per run, `runtime.verifications` (`verification.started`), `runtime.reviewSessions`
  (`runtime.auxiliary_started` with role `review`) and `runtime.reviewTrigger` (last `verification.configured`).
  `runProblem` (`tools/bench/scripts/runtime-rules.ts`, tested) makes a run of a review configuration invalid when the
  journaled trigger is not the registered one, when no reviewer session ran at all, or when a verified candidate
  had none; the runner then stops, as for any invalid run.
- **Workers (`claude-E`).** `--workers` gives the task `spawn_task`, `plan_tasks`, `wait` and `result`
  (`docs/agents/workers.md`); both cases are fixtures committed into a fresh git repository by the runner
  (`prepare_repo`), so each worker gets its own worktree. Its control is `claude-C`. What a worker changes stays in
  its worktree and the checks read the coordinator's (`tools/bench/decisive/README.md`, G3); `workers` per run counts
  `worker.spawned`, so "offered but never used" is visible, and the workers' spending is added to the run's. Never
  run with a model: no reference figure.
- Engine programs are no longer pinned (`versions.claude`, `versions.codex` removed): the runner records what
  `termorcharness programs --json` says termorcharness runs, exports those paths to every run, and stops if one changes.

`bug` keeps the initial tests intact. `context-lifecycle` imposes a conversation-only constraint,
restarts the engine before turn 2, compacts before turn 4, and has a receipt that must not be rewritten.
The requested compaction has no effect in A/B without context. After restart, A receives the historical summary.
Codex B/C reconstructs from the journal; Claude C/D resumes its native session. This is a restart through
the bench factory, not proof of the SSH/desktop supervisor or of an interruption during a side effect.

```sh
bun --cwd claude-sdk run build
cargo build --bin termorcharness
bun tools/bench/scripts/runtime.ts --provider claude                                        # preflight, no inference
bun tools/bench/scripts/runtime.ts --provider claude --run --data /tmp/termorcharness-runtime-claude  # the Claude campaign, 30 runs
bun tools/bench/scripts/runtime-report.ts /tmp/termorcharness-runtime-claude/campaign.json
```

Without `--provider` every configuration is played, Codex included, as before. The first invocation displays the
configurations, the estimate per configuration, the programs termorcharness would run and the first command, without
inference; `--run` refuses an existing campaign directory.

Estimate of the Claude campaign, printed by the preflight from the runs of `results/2026-11-09.json` (low effort,
so an order of magnitude for `medium`, not a measurement): per configuration 6 runs × the mean of its 6 reference
runs, A 29,113 tokens, 18.8 s, 0.0549 $; B 29,495, 19.8 s, 0.0541 $; C 31,128, 24.2 s, 0.0666 $; D 81,966, 47.1 s,
0.2029 $; E never measured. Total without E: ≈ 1.03 M tokens, ≈ 11 min of runs, ≈ 2.27 $ API equivalent.

What it can and cannot conclude. Three repetitions of two short in-house cases describe what each layer of the task
loop costs (tokens, duration, API-equivalent dollars), whether the review and the workers really ran, and whether
the oracle still passes; they cannot show that the review loop or the workers improve success (on 09/11 every
configuration passed 6/6, so there is no failure for a component to repair), nor decide whether to re-enable,
extract or delete them. `BENCH.md` (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), "What the benchmark does not yet tell us": "**Short cases written by us**: longer
tasks (multiple files, multiple turns) will be needed, followed by an external corpus to avoid measuring only what
we anticipated." The pre-registered decision rules for that question are in `tools/bench/decisive/README.md` (parked). The second consumes quotas from the
CLI accounts connected on the machine, without copying their credentials. Models, effort and versions are fixed
by the protocol. Executable and fixture hashes are recorded with the results in the private directory. Do not
modify Rust or executables during the campaign. An invalid check or a launch error stops the campaign.

Tokens and equivalent API cost come from the normalized task budget, including summaries/reviews, not from the
last total of a single native session. A model without a price produces an unknown cost. Internal CLI calls
(for example, Haiku) are retained when reported. Results must be read with the reduced sample size in mind;
three repetitions do not prove general superiority. Per-request reuse columns do not yet cover auxiliary calls;
do not use them to compare configurations with/without review. The total share read from cache does use the
normalized budget.

The initial source is HEAD `040a4ed128db9bbf294ec77dae42e92c83aef1c6`; the private archive and its manifest were
created before the changes. A is the historical path instrumented in the same binary as the other arms. This is
not a comparison of two independent releases; this choice isolates the options and keeps the metrics identical.

The runner records the programs termorcharness would run (`termorcharness programs --json`), fixes their paths for the
campaign (`TERMORCHARNESS_CLAUDE`, `TERMORCHARNESS_CODEX`), checks them again before every run, and records hashes of the
sources, bridge, harness and fixtures. Turn errors make the campaign invalid, even if the `bench` executable
could produce a table. Preliminary trial logs are separate from the 42 comparative runs.

Measured reference from 09/11/2026: 42 runs, 3,463,620 tokens, about 31 minutes of campaign time and 4.195 USD
equivalent API cost (price table from 08/11/2026). Subscription quotas cannot be inferred from this amount.
`protocol.json.reference` keeps this source for the next preflight.
