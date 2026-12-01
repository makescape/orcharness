# Native termorcharness orchestration campaign

This exploratory campaign is separate from Harbor and from the in-memory
orchestration policy model. The four arms use the same native `termorcharnessd` daemon.
Each starts from a fresh local repository and session. No adapter schedules
or launches a worker, combines changes, fills in a result, or retries an
ambiguous request.

## Reproduce

Use Python 3.9+, Git with `merge-tree --write-tree`, a Unix socket, and the
native termorcharness sandbox. Build `termorcharnessd` with orchestration.

```sh
cargo build --locked -p termorcharness-host --bin termorcharnessd
python3 -I -B tools/bench/decisive/test_orchestration_campaign.py
TERMORCHARNESS_CAMPAIGN_NATIVE_TEST=target/debug/termorcharnessd \
  python3 -I -B tools/bench/decisive/test_orchestration_campaign.py NativeGateTest
python3 -I -B tools/bench/decisive/orchestration_campaign.py --plan
python3 -I -B tools/bench/decisive/orchestration_campaign.py --preflight --approval-files
python3 -I -B tools/bench/decisive/orchestration_campaign.py --cross-preflight
```

The cross-harness inventory looks for executable names on `PATH` only. In particular, the official DeepSeek Harness
launcher is [`dsh`](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/cli-help.md), not
`deepseek-harness`. Finding a command with that name and reading its version does not prove its identity or model,
permission, account and cost equivalence; the inventory reports those conditions as unverified.

The native smoke test uses the repository's scripted Codex app-server. It
makes no provider request and supplies no live quality or cost observation.
Preflight contacts the local daemon for sandbox, protocol, authentication and
model catalogue information. It starts no task and requests no inference.
It keeps its private diagnostic directory and reports it as `evidenceDir`.

The campaign now requires a daemon that supports `server_shutdown_for_update`, including the host admission guard.
On teardown it retries a bounded refusal while Python preparation is active; an unsupported RPC, unknown outcome or
unconfirmed shutdown preserves the daemon and evidence directory, marks the assignment incomplete and blocks further
admissions. Preflight tests this guarded shutdown before any inference. On 16/11/2026 the rebuilt local macOS daemon
passed preflight (`liveReady: true`, Seatbelt, the borrowed Codex CLI 0.169.0 profile) without starting an assignment.
The campaign tests against that daemon ran 21 cases, with 20 passing and the Linux-only Python preparation case
skipped. An older binary still fails preflight safely. Earlier that day, the 19 campaign tests passed without inference
on Linux ARM64, using the isolated prototype daemon, an
offline container, and `seccomp=unconfined` / `systempaths=unconfined` so termorcharness could establish its own sandbox.
One test simulates an older daemon and checks that preflight reports the blocker and no campaign is admitted. A separate
native Linux ARM64 probe used the actual unpatched daemon in an offline container, with Python environment preparation
disabled and no model profile: guarded shutdown returned an unknown-method error, preflight reported `liveReady: false`
and `inferenceRequested: false`, and the retained daemon still answered `server_version`. The test then stopped its
idle daemon in the disposable container; this cleanup is not a fallback used by the campaign runner.

The default model and effort come from the existing decisive protocol
(`gpt-6.1-sol`, `xhigh`). The runner verifies the borrowed `codex-cli` instance
under the local CLI profile. It never copies or reads a credential itself.
Use `--profile /private/path/settings.json` to choose explicit settings. The
only keys are `codex`, `codexHome`, `instance`, `model` and `effort`.
The first two are absolute paths. The same profile and executable hash apply
to every arm. A fresh session does not certify a cold provider cache. Cache
reads are collected separately.

```sh
python3 -I -B tools/bench/decisive/orchestration_campaign.py \
  --run /tmp/esc-live-study --approval-files
```

This is a live command. The fixed protocol contains 48 assignments with at
most 120,000 reported tokens, 3 USD API-equivalent and 420 elapsed seconds per
assignment, and a 144 USD API-equivalent campaign allocation. Reported usage
can cross the cap before the provider reports it. An unconfirmed cancellation
or unpriced or missing usage stops authorization of more assignments. For a
subscription, API-equivalent cost is an accounting measure.

The 240,000-token follow-up uses `--protocol tools/bench/decisive/termorcharness-orchestration-240k.json`
with the same assignments and dollar and time limits. Supply each prior
retained result as `--prior-receipt PATH` to include its verified cost in the
campaign allocation. Use `--preregister PATH` to record the selected daemon,
CLI, inputs, order, operator mode, and prior charges without starting a turn.
For the live run use `--run DIR --frozen-manifest PATH` with the same arguments.
The runner rejects differences before creating any assignment. It checks that
enough funds remain for the full per-assignment ceiling before admitting each
assignment. A reported dollar overrun stops new admissions. When prior
receipts record a token overrun, a repeat at the configured token limit also
stops new admissions. The campaign ledger preserves the known minimum if the
last assignment cannot be fully accounted.

The 320,000-token follow-up uses `--protocol tools/bench/decisive/termorcharness-orchestration-320k.json`.
In the fixed and revision arms, the controller requests the native assembly after stage 2, checks its complete
candidate tree against the fixture, and materializes that exact proposal before requesting the independent review.
The harness requires this provenance before native apply. A model copying the same files can produce an identical
tree without establishing the required lineage. The independent review is scoped to the candidate worktree, and
the controller grades the original checkout after native apply. The earlier 320,000-token attempts remain expenses
under the same campaign allocation. Their different controller and prompts make them ineligible as pairs for the
corrected setup.

The controller handles the one inert fixture-trust card in every arm. The
native daemon blocks on it before launching the engine, so the controller can
verify the effective flags and install a shared native budget under the
coordinator before releasing it. All other cards require an operator response.
In `--approval-files` mode, the controller posts an exact request in
`approvals/*.request.json` and waits. From another terminal,
review that file and record the actual decision.

```sh
python3 -I -B tools/bench/decisive/orchestration_campaign.py \
  --decide /tmp/esc-live-study/003-revision/approvals/FINGERPRINT.request.json \
  --decision allow
```

The request binds the entire card, including any proposal ID, by SHA-256.
There is only one answer per request. The live controller validates it and
resumes the same native turn. Waiting time counts. A response after the
deadline is refused. When a discretionary request is unresolved, the
assignment is incomplete and the campaign stops admitting new assignments.
Its receipt records the wait separately from overall elapsed time and keeps
the exact card. If the controller is terminated, it does not replay an
interrupted assignment. Run the report over the retained data. Without
`--approval-files`, an interactive terminal is required.

## Outcomes and evidence

The preregistered order counterbalances the four arm positions in each family.
The twelve task instances cover a simple edit, independent writes, and a
requirement released only after the first stage. Each assignment receives the
same case inputs and staged user messages, with only its workflow instruction
changed. On the simple and independent cases, the revision is a check-only
addition and measures the overhead of that workflow. On late cases it must
produce the compatibility artifact. The late requirement is a controlled user
input at stage two. It is not a claim that the model independently discovered
an unavailable requirement.

- **Solo.** No worker or read-only delegate. The final independent reviewer is
  common to every arm.
- **Delegation.** Explicit `spawn_task`/result integration and output from a
  worker. An empty or unused worker does not establish exposure to the arm.
- **Fixed.** One plan whose combining node is admitted by the native scheduler.
  Its journal must link each required predecessor artifact to an accepted
  checkpoint. The model integrates the result into its coordinator worktree.
- **Revision.** The same initial fixed plan, then one human-approved additive
  step linked to accepted evidence. Its own accepted checkpoint must contain
  the late compatibility output where required.

Every arm delivers its coordinator checkpoint through the native apply action.
The last coordinator turn requests independent native verification and
deterministic checks. The receipt must name the exact tree. The grader compares
all expected tracked paths, modes and blob bytes, and verifies the actual
delivered checkout through a separate evaluator index. The grader does not
assemble changes and never applies a worker checkpoint on behalf of the model.

The private campaign directory keeps the frozen protocol/order, executable
hashes, source of model configuration, RPC receipts, native SQLite journal,
worktrees, full event export, operator decisions and per-assignment results.
Accounting includes coordinator turns and corrections, worker registrations
and launch intents, sub-agents, reviewer attempts, reported cache usage and
failed attempts. Unknown amounts remain unknown. Protocol messages, final
delivery, fixture trust and discretionary decisions are recorded separately.
An unconfirmed attempt or missing usage prevents a complete comparison. Each native usage event must be
attributed to exactly one inference attempt: matching token totals alone cannot detect a duplicated attribution
that cancels an omitted one. Ambiguous attribution leaves the total cost unconfirmed.
The sum of task-level costs must also agree with the shared-pool deltas and final receipt; matching token counts
alone do not establish cost consistency.

```sh
python3 -I -B tools/bench/decisive/orchestration_campaign.py --report /tmp/esc-live-study
```

The analysis reports descriptive within-case differences from solo only after
all scheduled arms have an outcome and complete accounting. It supplies no
confirmatory effect margin or head-to-head verdict.

## Separate cross-harness coverage

The distinct `--cross-preflight` inventory covers termorcharness, Claude Code, Codex CLI,
DeepSeek Harness and OpenCode. It records the selected `termorcharnessd` file's SHA-256 without running that daemon; its
version and identity remain unverified until a native preflight. For the other candidates, an executable name and
version do not establish identity or comparable configuration. Before adding a live adapter, record proof that it can
select the same exact model and effort under a matched account/endpoint,
comparable permission and tool boundaries, consistent cache policy, a native
delivery action on the same fixture, and complete usage for all attempts.
An adapter may translate operations and collect evidence. Work supplied by
the adapter has no product score. Runs with unverified model identity or
incomplete telemetry are ineligible.

### Isolated DeepSeek Harness availability (16 November 2026)

The official npm package `@deepseek-ai/dsh` version `0.2.2-rc.1` was installed under `/tmp/termorcharness-deepseek-cli`
with lifecycle scripts disabled, using Node 26.12.0 and an empty temporary home. Its registry integrity is
`sha512-ijR9UEVYkG15Q/Q79JzvzLBzQOQfc63VLr9n6flpwHPhr5IKn2UxthnSoto/P9l7qGd7pPvI1Ra6TW7LH3oKpg==`.
`dsh --version`, `dsh --help`, `dsh headless --help`, and `dsh --profile headless --dump-default-config` completed
without an account or inference. The default profile names `deepseek-official/deepseek-flash`; this is not the
preregistered Codex model, and no equivalence of model, effort, permissions, credentials or costs has been established.
The upstream source checkout inspected separately was commit `39163dd30f703a79079e2d2446545cff3c453738`; its CLI
package reports `0.2.2-rc.3`, so it must not be treated as source evidence for the installed `rc.1` package. The
`--ignore-scripts` installation establishes CLI availability only, not that the complete native runtime works.

The candidate can be inventoried without changing global installation or using user credentials:

```sh
env -i HOME=/tmp/termorcharness-deepseek-cli-home DSH_HOME=/tmp/termorcharness-deepseek-cli-home/dsh \
  PATH=/tmp/termorcharness-deepseek-cli/node_modules/.bin:/opt/homebrew/opt/node@26/bin:/Users/kevin/.local/bin:/opt/homebrew/bin:/usr/bin:/bin \
  /usr/bin/python3 -I -B tools/bench/decisive/orchestration_campaign.py --cross-preflight
```

The temporary paths and Node binary are specific to this machine; they are not durable benchmark dependencies.

A separate headless smoke test used a scripted Messages-compatible server on loopback, an empty home and a fixture
key. macOS Seatbelt denied outbound connections other than localhost; a TEST-NET negative control returned `EPERM`.
The CLI exited 0, returned the scripted text and produced a JSON event stream. The local server observed two requests:
one advertised 24 tools and the other none. The stream showed one usage event (3 input and 1 output token); it does
not establish the outcome or cost of the other request. [The synthetic result](results/2026-11-16-deepseek-headless-fixture.json)
is not a model-quality or cost comparison, and does not validate filesystem confinement, tool execution or complete
attempt accounting. No external model was called.

A [follow-up synthetic accounting probe](results/2026-11-16-deepseek-title-accounting-fixture.json) gave the two
requests different usage values and delayed the main response until the auxiliary request had completed. The
zero-tool request contained the installed title provider's system instruction; the session journal recorded both
`session/title-llm-request` and its `FIXTURE_TITLE` result. Its response supplied 17 input and 7 output tokens,
while the main response supplied 3 and 1. The headless stream and the inspected session records exposed the main
usage only. This is evidence of incomplete accounting through those surfaces for `0.2.2-rc.1` in this setup, not a
claim about provider billing, other telemetry or other versions. A comparison must capture auxiliary-request usage
independently or remain ineligible.

A **separate existing Codex-only baseline** runs on Harbor when its prerequisites
are present. The launcher verifies the identical `gpt-6.1-sol` and `xhigh` in
`tbench/temoin.sh` and `tbench/wave.sh`, and passes the same Linux Codex version
to both arms. The change under test is Codex's native tools versus termorcharness's
kernel tools. These are external corpus scores, separate from the four-mode
native workflow study. Reuse the existing task selection and analysis.

```sh
tools/bench/decisive/run.sh --dry-run --phase tbench --codex-baseline
tools/bench/decisive/run.sh --phase tbench --codex-baseline
```

The preflight also works for `modif` and `pilot`. The external runner needs
Harbor, native Linux x86-64 Docker, the pinned dataset and its local tasks,
the Linux harness binaries, and the same registered Codex login and model
on both arms. No new live Claude, DeepSeek or OpenCode adapter is enabled
without the corresponding common conditions and accounting.
