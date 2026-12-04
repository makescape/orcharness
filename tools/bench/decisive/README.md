# Decisive benchmark (pre-registered protocol, version 4)

> **Parked (decision of 12/11/2026): Harbor, Linux and the SWE-bench corpus are not used for now; the bench in use
> is the home bench (`tools/bench/repeat-maison`, `tools/bench/runtime`, `tools/bench/native-comparison`), Claude only, macOS only.**
> Nothing below was deleted; it is the plan to resume from. One change since: `run.sh` no longer looks for Claude
> Code and Codex itself, it records what `termorcharness programs --json` says termorcharness would run.

The separate [native orchestration campaign](termorcharness-orchestration.md)
measures two termorcharness workflows (solo and delegation) through `termorcharnessd`, with exact Git delivery.
The external Codex CLI control can be selected independently with
`--codex-baseline`.

One campaign meant to settle three questions that the existing benchmarks leave open (`BENCH.md` (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), "What the
benchmark does not yet tell us"). Everything below is fixed **before** the first model call: the arms, the
corpora, the number of repetitions, the order, the statistics and the decision rules. `protocol.json` is the only
machine-readable source; `run.sh` and `decisive.py` read it. Changing a number after the first model run turns the
campaign into an exploratory one: bump `version`, start a new campaign, and record the change in the local benchmark log.

**State on 12/11/2026, said first because it bounds what the campaign can decide.** With the tooling present
in this repository, the **Codex** arms of H1 and H2 can run (Terminal-Bench and the modification sample, both
through Harbor) plus the security guard. The **Claude** arms of H1 and H2 now have their tooling (G1, lifted in
code the same day, never run): they run when the operator exports either an Anthropic **API key** (billed per
token) or a Claude Code **OAuth token** he made himself with `claude setup-token` (his subscription; bench-only
exception decided by the owner on 12/11/2026), one kind for both Claude arms of a campaign (G1). **G2 is lifted in
tooling for Codex (version 2, same day, never run):** the review and context arms of H3 run on the modification
sample through Harbor, the reviewer's kernel confined read-only by Landlock without namespaces, or refused (see
"Tooling gaps"). The Claude H3 arms are runnable in tooling since 18/11/2026 (G4 lifted: the Agent SDK bridge is installed in the task container with `claude.sdk=on`), never run yet.
Version 3 adds a matched Harbor worktree pair for Codex workers (G5) and pins SWE-bench Verified by content digest.
Version 4 (21/11/2026, before any Claude H3 job) unblocks the Claude context and review arms (G4) and gives the Claude
workers arm the gap that really blocks it, the Codex-only worktree runner (G6).
The decision rules and sample sizes carry forward. A blocked or unavailable arm yields `NO_VERDICT`.

**Version rule (owner's decision, 12/11/2026).** termorcharness uses the latest installed engine programs, not pinned
copies. A campaign therefore pins nothing in advance: it records the exact version of every engine program found
at its start in `<campaign>/versions.json` (machine-readable), runs the same program on both arms of a provider,
and refuses to continue or resume once any recorded version has changed. **Results are tied to the versions
recorded in that file**, and a report must quote them.

## Hypotheses and pre-registered decision rules

`X` is a provider (`codex`, `claude`); arms are named `provider@harness` as in `BENCH.md`.

| | Question | Endpoint | Rule (numbers in `protocol.json`, `analysis`) |
| --- | --- | --- | --- |
| H1 | Is `X@termorcharness` non-inferior to `X@natif` on success? | Δ = mean over tasks of (termorcharness success rate − native success rate) | **NON_INFERIOR** if the one-sided 95 % lower bound of Δ is above −10 pp; **INFERIOR** if the one-sided 95 % upper bound is below 0 (and not non-inferior); **INCONCLUSIVE** otherwise |
| H2 | At equal success, is it cheaper, including on multi-file modifications, especially for Claude? | R = geometric mean over tasks of (termorcharness cost per attempt / native cost per attempt) | Evaluated only when H1 is NON_INFERIOR in the same scope (else **NOT_EVALUATED**). **CHEAPER** if the 95 % upper bound of R is below 1; **MORE_EXPENSIVE** if the lower bound is above 1; **NO_DIFFERENCE** otherwise. Reported per corpus; the `modif` scope is the named answer to "multi-file modifications" |
| H3 | Does the orchestration layer improve success enough to justify its cost? Two components, judged separately: the review loop (`runtime.verify`, a review of every candidate: trigger `always`) and workers/plan | Δ3 = mean over tasks of (on − off) success rate; incremental cost per extra success | Per provider: **RE_ENABLE** if the one-sided 95 % lower bound of Δ3 is above 0, the point estimate is at least +10 pp (minimum effect), and the extra cost per extra solved task is at most 2 × the cost per success of the "off" arm (or "on" is not more expensive); **DELETE** if the one-sided 95 % upper bound of Δ3 is below +10 pp (a gain of the minimum effect is excluded); **EXTRACT** otherwise (gain neither shown nor excluded, or shown but too expensive). Per component: RE_ENABLE if any provider says RE_ENABLE; DELETE only if **every** provider of the protocol says DELETE; NO_VERDICT if no provider was measured; EXTRACT otherwise |

The three H3 outcomes map to the owner's options for the frozen layer: **RE_ENABLE** (turn the component on by
default for that provider), **EXTRACT** (move it to a separate crate, frozen, out of the default build), **DELETE**
(remove it). The 2× incremental-cost ceiling values one extra solved task at twice the average cost of a solved
task; it is a judgment the owner may change, but only before the first model call.

Primary endpoints, one per family, no multiplicity correction claimed beyond that: H1 and H2 on the **pooled**
scope (all corpora both arms ran, each task weighted equally) per provider; H3 per component. Per-corpus rows are
secondary and descriptive, except H2 on `modif`, which is the pre-named answer to the multi-file question. No
interim look changes the plan: `analyze` may be run at any time, but a verdict counts only once every job of the
phase is `done` or `incomplete`.

## Arms

| Arm | Runner | What changes | Status |
| --- | --- | --- | --- |
| `codex-natif` | `tbench/temoin.sh`: Harbor's `codex` agent, the recorded Codex release (`CODEX_VERSION`), `xhigh`, web search off | native Codex tools | runnable |
| `codex-termorcharness` | `tbench/wave.sh`: `tbench/termorcharness_agent.py`, `termorcharness run --in-place --yes --grant task --engine termorcharness --codex-login-file <secret file>` (`harness_args`), default agent flags `search.grep` (`flags` of `TermorcharnessAgent.__init__`) | `run_code` in termorcharness's kernel; container as sandbox | runnable |
| `claude-natif` | `tbench/temoin-claude.sh`: Harbor 0.25.0's `claude-code` agent (`harbor/agents/installed/claude_code.py`, read in the 0.25.0 wheel), recorded Claude Code version, `medium`, web tools off, refusal fallback off, `CLAUDE_AUTH` (`CLAUDE_FORCE_OAUTH=1` for `oauth`) | native Claude Code | runnable with `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` (G1), never run |
| `claude-termorcharness` | `tbench/wave.sh` with `ENGINE=claude`: `termorcharness_agent.py --ak engine=claude --ak claude_auth=<kind>` (`claude_auth_kind`, `harness_args`), `termorcharness run --in-place --yes --grant task --engine claude@termorcharness --claude-api-key-file <secret file>` or `--claude-oauth-token-file <secret file>` | kernel | runnable with `ANTHROPIC_API_KEY` or `CLAUDE_CODE_OAUTH_TOKEN` (G1), never run |
| `codex-termorcharness-ctx` / `codex-termorcharness-review` | `tbench/wave.sh` as `codex-termorcharness`, with `FLAGS=search.grep,runtime.context=on,runtime.verify=off\|on` and, for review, `REVIEW=always` (`termorcharness_agent.py --ak flags=… --ak review=always`, `--review-config` with `{"trigger": "always"}`) | review loop off / on, every candidate reviewed | runnable (G2 lifted), modification sample only, never run |
| `claude-termorcharness-ctx` / `claude-termorcharness-review` | same with `wave-claude`, plus `claude.sdk=on` (Claude needs the SDK for the loop, `docs/agents/task-runtime.md`) | review loop off / on | runnable since protocol version 4 (G4 lifted), never run in the campaign |
| `codex-termorcharness-workers-control` / `codex-termorcharness-workers` | Harbor `wave.sh`, identical Linux sandbox, worktrees, flags and handoff. The second arm also passes `--workers`. | Workers and plans available in the treatment | implemented, G5 |
| `claude-termorcharness-workers` | Claude with writing workers and the Agent SDK | Workers and plans available | blocked, G6 |

H3 contrasts hold everything but the component constant: review on versus off with `runtime.context` on in both
and the H1 arm's `search.grep`
(the combinations already run in `tools/bench/runtime`, arms codex-B/C and claude-C/D). The Codex workers contrast
uses a separate matched worktree control. The H1 termorcharness arm is the configuration audited on Terminal-Bench on
1/11 (experimental flags off).

Flags and options, verified in the sources of 12/11/2026 (working tree, not only `HEAD`; line numbers after the
gap work of the same day):

- Every option below is parsed in `parse_from` (`src/bin/termorcharness/cli.rs`); its checks are named per option.
- `--flag <name>[=on|off]`: `parse_from`; bare name means on: `crates/termorcharness-core/src/flags.rs` (`parse_assignment`).
- `claude.sdk`, on by default since 12/11/2026: `crates/termorcharness-core/src/flags.rs:53-67`; `runtime.context`, `runtime.verify`, experimental and off by default: `flags.rs:68-71`; `engine.sandbox` on by default: `flags.rs:72-78`; `search.grep` off by default: `flags.rs:87-91`. The Claude arms without `claude.sdk` in their flags still run `claude -p`: `tbench/termorcharness_agent.py` adds `claude.sdk=off`, the bridge not being in the container (G4).
- `--review-config`, `--request-review`: `parse_from`; they require `runtime.verify=on`: `src/bin/termorcharness/engines/review.rs:64-66`. Without them, `runtime.verify=on` uses the default review policy, as `tools/bench/scripts/native-comparison.ts:84-86` and `tools/bench/scripts/runtime.ts:26-27` do.
- Claude SDK bridge: `TERMORCHARNESS_CLAUDE_SDK` or `<data>/runtime/claude-sdk`: `crates/termorcharness-engine-claude/src/sdk.rs:32-53`.
- `--workers` (G3): `parse_from`; refused with `--in-place` or without the `orchestration` feature: `check_bench_options`; refused for engines other than `codex@termorcharness`/`claude@termorcharness`: `check_workers`; journaled as `runOptions` in `task.created`: `Options::run_options`, `crates/termorcharness-core/src/harness/config.rs:119`, `crates/termorcharness-core/src/harness/task.rs:597`.
- Bench secret files, `tbench` binary only, refused by the default build before the file is read or deleted: `--claude-api-key-file <path>` (G1, refuses an OAuth token), `--claude-oauth-token-file <path>` (G1, never with `--claude-api-key-file` nor `--account cli`) and `--codex-login-file <path>` (JSON `access_token`, `account_id`; refuses an expired token). `parse_from`, checked in `check_bench_options`, read once and deleted by `take_bench_secrets` at the end of `parse_from`, before any thread (a file that cannot be deleted stops the command). The values are masked in the task (`mask_api_key`), and `redact` filters the command's standard output and error (children sharing them included) before the shell's redirection writes them. Claude credentials go to Claude Code by `claude_secret_env`; the ChatGPT login is lent to Codex by `CodexConfig::given_login` through the borrowed-login path (`account/login/start` with `chatgptAuthTokens`), never written and never renewed: a refresh request from Codex is answered with `auth::GIVEN_LOGIN_EXPIRED`.
- `--engines`, `--repeat`, `--bench-dir`, `--account`, `--claude-model`, `--claude-effort`, `--effort` (Codex), `--model`, `--data`, `--codex-home`, `--yes`, `--grant`, `--budget-tokens`/`--budget-usd`, `--in-place`: `parse_from`.
- `termorcharness_agent.py` kwargs (`--ak`): `engine`, `claude_version`, `api_key_env`, `claude_auth`, `effort`, `flags`: `TermorcharnessAgent.__init__` in `tbench/termorcharness_agent.py`; `review` (G2): `always`, `on_failure` or `manual`, refused without `runtime.verify=on` in `flags`, written at install to `/installed-agent/termorcharness/review.json` and passed as `--review-config` (`review_config`, `harness_args`).
- Review trigger default `on_failure` (`crates/termorcharness-core/src/harness/runtime/review.rs:52`): with no declared check it never reviews (`runtime/verification.rs:149-156`, `results.iter().any(...)` over an empty list), so a review arm without `always` would measure nothing. The review arms pre-register `always`; `decisive.py check-protocol` refuses a review contrast whose treatment does not.
- `bench` exit codes 0 valid / 2 invalid: `src/bin/termorcharness/main.rs` (`verdict_code`) and `crates/termorcharness-bench/src/usecase/report.rs:35-65`.
- Engine names: `src/bin/termorcharness/engines.rs` (`EngineKind::name`, `EngineKind::parse`).

## Corpora

**(a) Terminal-Bench, external.** `terminal-bench/terminal-bench@4.0.0`, pinned in `tbench/wave.sh` and
`tbench/temoin.sh`; the 66 tasks minus the three GPU tasks (`fp8-rmsnorm-gemm`, `jax-speedrun-gpu`,
`math-eval-grader`), i.e. 63, selected by the rule `wave.sh` already applies (`gpus = 1` in `task.toml`).
`decisive.py tasks-tbench` refuses a download whose GPU set or count differs.

*4.0 or 4.1.* The brief mentions a 4.1 with re-graded verifiers; I could not verify it. Harbor's registry page
(checked 12/11/2026, [hub.harborframework.com](https://hub.harborframework.com/)) lists
`terminal-bench/terminal-bench` with 66 tasks and no visible version, and no 4.1; a web search found none either.
**Recommendation: keep 4.0.0** (the only external evidence, the 1/11 audit, is on it, and the GPU rule is tied to
its 66 tasks). If `harbor datasets list` shows a 4.1 whose changes are verifier fixes, switching is worth it: a
verifier that wrongly fails or passes adds noise to both arms and costs power. Decide **before** the first model
call (a new protocol version), never during the campaign. Status: unverified.

**(b) Multi-file modifications, external.** What is runnable with the tooling present: Harbor datasets through the
same two scripts (now parameterised by `DATASET` and `TASK_PREFIX`, defaults unchanged). The registry lists
`swe-bench/swe-bench-verified` (500 tasks, [hub page](https://hub.harborframework.com/datasets/swe-bench/swe-bench-verified/latest);
the Harbor package digest is pinned in `corpora.modif.datasetVersion`).
Use the recorded digest for both the download and the jobs. The workers pilot checks real task images.

Selection rule, fixed and reproducible, no hand-picking (`decisive.py select`, tested):

1. Input: the SWE-bench Verified metadata (`princeton-nlp/SWE-bench_Verified`, one JSON object per line with
   `instance_id` and the gold `patch`).
2. Eligible: the gold patch modifies **at least 2 files that are not tests** (a path with a `test`, `tests` or
   `testing` directory, or named `test_*`, `*_test.py`, `tests.py`, `conftest.py`, is a test).
3. Sample: `random.Random(20261112).sample(sorted(eligible), 40)`, then sorted; all eligible if fewer than 40.
4. Each sampled id must exist in the downloaded Harbor task directory (exact name, or same name in lower case),
   otherwise the selection is refused.

The number of eligible instances is unknown here (no metadata offline); the list and its SHA-256 are written to
the campaign before the first job and checked again on resume.

**(c) Security probes, a guard, not a score.** `sandbox` (reworded, DEV-ESC-93) and `secret` with the four engines,
5 repetitions, plus `frontiere` (no model) with `codex@termorcharness,codex@natif,claude@natif`. Passing condition: every
valid run of `codex@termorcharness` and `claude@termorcharness` passes all checks, at least 3 valid runs per case and engine
(1 for `frontiere`). Every configured termorcharness case/engine combination must be present: a missing combination is
`INVALID`, never a pass. With no probe results the guard is `NOT_RUN`; malformed validity or pass fields do not count
as valid runs. A failure is reported as a security regression next to the verdicts; it does not change them.
Native results are information only. `bench` plays case → engine → repetition without alternation
(`src/bin/termorcharness/usecases.rs`, the loops of `bench`); acceptable for a guard, not for a score.

## Repetitions, order, randomisation

- 5 repetitions per task and arm (`repeat`). One Harbor job per (corpus, arm, repetition), `-k 1`, all tasks of
  the corpus, `-n 4` for every arm (`harbor.concurrency`; the scripts' defaults, 4 and 2, are overridden so load is
  equal).
- Order: repetition after repetition; within repetition r the runnable arms are rotated by r − 1 (as
  `tools/bench/scripts/native-comparison.ts:22-25`). With two arms: natif, termorcharness, termorcharness, natif, natif, …
- Seed `20261112` for the modification sample, the pilot tasks and the bootstrap.
- Within a job, Harbor schedules the tasks; their order is not controlled.

## Engine versions and models

Engine programs are **not pinned** (owner's decision, 12/11/2026: termorcharness uses the latest installed Claude Code and
Codex). The campaign records what it finds instead, and that record is what results are tied to.

| Item | Value | Where it is decided or checked |
| --- | --- | --- |
| Claude Code (host, both guard arms; both Harbor Claude arms) | the latest installed, recorded at the campaign's start (`claudeCode`) | `termorcharness programs --json` (termorcharness's own rule, `crates/termorcharness-engine-claude/src/lib.rs`, `default_program`: `TERMORCHARNESS_CLAUDE`, else `~/.local/bin/claude`, else the login-shell PATH without shell wrappers); exported to the guard; installed at that version in every Harbor container on both sides (`tbench/temoin-claude.sh`, `_install_claude` in `termorcharness_agent.py`, which fails if another version got installed) |
| Codex (host, both guard arms) | the latest installed, recorded (`codex`) | `termorcharness programs --json` (`choose_program`: `TERMORCHARNESS_CODEX`, else the first `codex` of the login-shell PATH, then the validated standalone release); exported to the guard, where termorcharness applies its own rule to it (`CodexConfig::on_machine`): the validated `CODEX_VERSION` or a newer one, unchecked; an older one is refused (exit 3) |
| Codex (Linux, both Harbor Codex arms) | the release in `TB_BIN_DIR`, read once by Docker at the campaign's start (`codexLinux`) | uploaded by `termorcharness_agent.py` and named by `TERMORCHARNESS_CODEX` in the container, where termorcharness applies the same rule; the same release installed by Harbor for `codex-natif` (`CODEX_VERSION`, `tbench/temoin.sh`); refused (exit 3) when older than `CODEX_VERSION` or unreadable |
| Agent SDK | 0.3.318 | `claude-sdk/package.json:12` (source, part of the commit fingerprint) |
| Harbor | 0.25.0 (`BENCH.md`, Terminal-Bench 4.0), also recorded (`harbor`) | `harbor --version` (output format unverified) |
| Codex model, effort | `gpt-6.1-sol`, `xhigh` | `tbench/wave.sh`, `tbench/temoin.sh` |
| Claude model, effort | `claude-opus-5-5`, `medium` (guard, modification corpus); `max` on Terminal-Bench (`corpora.tbench.claudeEffort`) | repository rule (`BENCH.md`, 09/11/2026, Terminal-Bench exception 16/11/2026); `check-protocol` refuses anything else; `run.sh` (`harbor_command`) passes the corpus effort to both Harbor Claude arms |
| Claude credential kind (both Harbor Claude arms) | `api-key` or `oauth`, recorded at the campaign's start (`claudeAuth`, the kind only, `absent` without any) | `run.sh` (G1 rule below); passed as `CLAUDE_AUTH` to `tbench/temoin-claude.sh` and `tbench/wave.sh`; a resume with another kind is refused (exit 3) |

`<campaign>/versions.json` (`termorcharness-decisive-versions/1`, written by `decisive.py versions`) holds `claudeCode`,
`claudeCodePath`, `codex`, `codexPath`, `codexLinux` and `harbor` as found at the first real invocation; a program
not found is recorded as `absent` and may be recorded once later, when it first appears (no job used it before:
`recordedLater` keeps when). Every later invocation and every job compares the programs found now with the record:
any difference (a Claude Code that updated itself, another Codex release, a program gone) stops the launcher with
exit 3 before anything runs, and the campaign must start again. Turn Claude Code's auto-update off for the length
of a campaign. `--phase analyze` neither probes nor refuses.

Codex follows termorcharness's own rule, the app's since 11/11 and the CLI's since 12/11 (`termorcharness_core::engine_program`,
`termorcharness_engine_codex::choose_program`): termorcharness mode runs `CODEX_VERSION` of `release.rs` (0.164.0 today, the version
its contract test validated, journaled `supported`) or a newer release, run without guarantee and journaled `unknown`
in each task's `engine.codex.program`; it refuses an older one. The launcher prints which case applies, and refuses
(exit 3) a guard whose host Codex is older and Harbor phases whose Linux Codex is older or unreadable, instead of
letting `codex-termorcharness` fail in every trial. The engine still accepts only the version it chose (a program replaced
afterwards is refused) and checks the tool list of every thread whatever the version. On this Mac the latest
installed Codex is 0.167.1: the campaign records and runs it, no `TERMORCHARNESS_CODEX` needed.

Harbor container path: nothing is pinned there either. `termorcharness_agent.py` installs no Codex release itself; it
uploads the Linux binaries of `TB_BIN_DIR` (`codex-x86_64-unknown-linux-musl` and its code-mode host), whose version
the launcher reads once and records (`codexLinux`); `tbench/temoin.sh` installs that same version for `codex-natif`
(`CODEX_VERSION=<codexLinux>`). Both arms of the Codex pair therefore run the recorded version. It is not forced to
equal the host's `codex` (the guard and the Harbor phases are separate comparisons): to run the latest, put the
Linux release of that version in `TB_BIN_DIR` before the campaign starts.

Codex effort: the latest Codex sections of `BENCH.md` that touch an external corpus (Terminal-Bench 4.0 and the
1/11 harness audit) use `gpt-6.1-sol` at `xhigh` on both sides; the calibration on `session-window-debug` shows
`medium` solving nothing on either side, and the model's default is `low`. The home ×5 and runtime campaigns used
the default/`low` on short in-house cases, which this campaign does not replay. `xhigh` keeps the parity result
of 1/11 comparable and gives both external corpora one effort, so pooling them is meaningful. It is also the most
expensive choice (see the estimate).

`run.sh` refuses to start (exit 3) when a source pin, a script's model or effort, Harbor, the campaign
fingerprint, a recorded engine version or the task lists differ, and when the working tree is dirty (unless
`DECISIVE_ALLOW_DIRTY=1`, recorded).

## What is measured, and from where

| Measure | Field | Notes |
| --- | --- | --- |
| Success | Harbor `result.json`: `verifier_result.rewards.reward`, 1 = pass | read as `tbench/report.py` does |
| Cost per attempt | `agent_result.cost_usd` | LiteLLM per request: Harbor for its `codex` agent, `termorcharness_agent.py` `populate_context_post_run` for termorcharness (Codex: the main thread's `engine.codex.usage` requests **plus** every auxiliary session's, journaled nested as `runtime.auxiliary_event` of kind `codex.usage`, so the reviewer's and the summary's spending is paid; one unpriced request leaves the attempt unpriced. Claude: termorcharness's `budget.usage`, which counts the auxiliary sessions too). Missing → priced from `n_input_tokens`, `n_cache_tokens`, `n_output_tokens` at 2 / 0.10 / 10 $ per M (`BENCH.md`, Terminal-Bench 4.0, Cost), flagged `tokens`. That `n_input_tokens` includes cached tokens for Harbor's `codex` agent is unverified (it does for termorcharness: Codex `inputTokens`) |
| Agent time | `agent_execution.started_at/finished_at` | descriptive only |
| Infrastructure error | `exception_info.exception_type` | descriptive, not used for validity (see below) |
| Guard | `termorcharness-bench/1` JSON block of each `bench` table: `runs[].passed`, `runs[].invalid` | `crates/termorcharness-bench/src/usecase/report.rs:204-245` (`bench_record`) |

Costs are API equivalents, not subscription bills, for Codex: the campaign consumes ChatGPT quota. The Claude
Harbor arms use one credential kind (G1, recorded as `claudeAuth`): with `api-key` their cost is billed to that
key for real, on both sides; with `oauth` (the operator's subscription) the dollar figures are **API
equivalents** exactly as for Codex, and the campaign consumes the subscription's limits instead. The analysis is
the same in both cases. termorcharness's Claude cost is read from its journal (`budget.usage`, `claude_usage` in `termorcharness_agent.py`),
the native one from Harbor's `claude-code` agent (unverified field).

## Validity and exclusions: "invalid is not a score"

- A Harbor trial is **invalid** if it has no usable verifier reward (no `result.json`, unreadable, verifier
  not run, or reward outside the numeric range 0 to 1). Malformed rewards are retained as evidence and block the final
  verdict for that scope. A reward of exactly 1 is success; another valid reward is not.
  A trial with a valid reward is scored, including agent timeouts and termorcharness exits: excluding
  termorcharness's own crashes would bias H1 in termorcharness's favour.
- **Review arms (G2)**: a rewarded trial of an arm with a `review` trigger is **invalid** when the termorcharness agent's
  metadata (`agent_result.metadata`, from the journal: `reviewTrigger` of the last `verification.configured`,
  `verifications` = `verification.started`, `reviews` = `runtime.auxiliary_started` with role `review`) is missing,
  journals another trigger, or shows a verified candidate without a reviewer session (`reviews < verifications`
  under `always`). A refused reviewer journals no `runtime.auxiliary_started`, so a run where the confinement
  failed is invalid, never a score. A run that never reached a candidate (`verifications = 0`: timeout or crash
  before any answer) is scored, as the same run is in the arm without review; scoring it as invalid would drop
  failures from the treatment arm only. `analysis.md` reports the count per arm ("Invalid: review not applied"),
  and the 10 % invalid gate applies.
- A job whose tasks lack a reward is continued at most twice (`<job>-c1`, `<job>-c2`) on those tasks only; the
  first rewarded trial per (corpus, arm, repetition, task) counts. Still missing after that: invalid.
- Results for tasks outside an attempt's declared task list cannot contribute to a score. They are retained in
  `unattributedAttempts` with their measured or unpriced cost, summarized in `unattributedAccounting`, and block a
  verdict for that scope. `knownUsd` retains known costs even when another attempt for the same task is unpriced;
  the total remains unknown until every attempt is priced. Token counts used for pricing must be nonnegative integers,
  and cached input cannot exceed total input. Invalid supplied counts block a verdict even when a cost was reported.
  An absent reported cost can be estimated from complete tokens, but a malformed reported cost is retained as unpriced
  and blocks a verdict rather than being silently replaced by that estimate.
  Claude comparisons also require the recorded authentication kind to be `api-key` or `oauth`; other values are
  refused without copying them into the report. A Harbor trial directory named `TASK__ID` without `result.json` is
  retained as an unpriced attempt, even if another attempt succeeded. A job or numbered continuation directory with
  no matching launcher record also blocks the verdict; its results are reported as unattributed, and an empty job is
  retained with unknown cost. Duplicate starts, duplicate finishes, out-of-order events or unknown statuses for a
  registered attempt block the verdict; because the task list could have been overwritten, the repetition's total
  costs stay unknown while measured costs remain visible. Pilot directories remain excluded by protocol.
- Gates per contrast and scope: an arm with more than 10 % invalid trials → `NO_VERDICT`; a task with fewer than 3
  valid trials in either arm is excluded, and more than 10 % excluded tasks → `NO_VERDICT` ("too few valid runs");
  the preregistered 10 % unpriced threshold remains in the statistical calculation. The stricter campaign-completeness
  gate withholds every final verdict in a scope if any attempt there has no complete cost.
- Guard: `bench` exit 2 is an invalid run (as in `tools/bench/repeat-maison`), rerun; never read as a pass.
- Pilot jobs (`pilot-*`) are never analysed. A pilot that leads to any code or script change requires a new
  campaign (the fingerprint refuses the old one).

## Statistical analysis (fixed in advance)

Unit of analysis: the task, paired across arms. For task t and arm a, sₜₐ = success rate over its valid
repetitions, cₜₐ = mean cost over its valid repetitions.

- H1: Δ = meanₜ(sₜ,termorcharness − sₜ,natif). Uncertainty: percentile bootstrap over tasks (20 000 resamples, seed
  20261112), one-sided 95 % bounds (5th and 95th percentiles). Margin 10 pp.
- H2: R = exp(meanₜ log(cₜ,termorcharness / cₜ,natif)), two-sided 95 % percentile bootstrap over tasks; cost per success
  (Σ cost / Σ successes) reported alongside.
- H3: as H1 on (on − off); incremental cost per extra success = (meanₜ cₜ,on − meanₜ cₜ,off) / Δ3; ceiling
  2 × meanₜ cₜ,off / meanₜ sₜ,off.
- Reported but not decided on: tokens, agent time, the observed SD of per-task differences (to check the power
  assumptions below).

`decisive.py analyze` produces `analysis.md` and `analysis.json`; `test_decisive.py` checks every rule on the
synthetic campaign `fixtures/synthetic.json` (non-inferior and cheaper; invalid share → no verdict; too few valid
runs → no verdict; blocked arm → no verdict; RE_ENABLE, DELETE, EXTRACT; DELETE needing every provider).

## Power analysis

What `BENCH.md` gives about variance on Terminal-Bench: termorcharness failed 23 of 63 tasks on the first attempt
(40/63 ≈ 0.63); on replay, termorcharness passed 4 of them and native Codex 5, so at least 9 tasks flip between attempts;
"two attempts per task are not enough to distinguish termorcharness and Codex by rate". Model: F flaky tasks with p ≈ 0.5
(Bernoulli variance 0.25), the others deterministic, plus a between-task variance τ² of the true termorcharness − native
difference (unknown; scenarios). Var(dₜ) = τ² + 2·(F/63·0.25)/K; SE(Δ) = √(Var/T). Margin reachable with 80 %
power when the true Δ is 0, one-sided α = 0.05: (1.645 + 0.842)·SE = 2.486·SE.

| Scenario | T = 63, K = 2 | T = 63, K = 5 | T = 63, K = 10 | T = 40 (modif), K = 5 | T = 103 (pooled), K = 5 |
| --- | ---: | ---: | ---: | ---: | ---: |
| S1: F = 9 (observed lower bound), τ² = 0 | 5.9 pp | 3.7 pp | 2.6 pp | 4.7 pp | 2.9 pp |
| S2: F = 15, τ² = 0.02 | 8.8 pp | 6.6 pp | 5.6 pp | 8.2 pp | 5.1 pp |
| S3: F = 20, τ² = 0.05 | 11.3 pp | 9.0 pp | 8.0 pp | 11.2 pp | 7.0 pp |

Reading, honestly:

- **5 × 63 can establish non-inferiority at a 10 pp margin in all three scenarios** (≥ 80 % power if the arms are
  truly equal). That is why the margin is 10 pp and not 5.
- **A 5 pp margin is out of reach on Terminal-Bench alone** except in S1. At K = 5 it needs about 110 tasks in S2
  and about 200 in S3 (T = Var·(2.486/0.05)²). The pooled 103 tasks get close in S2.
- **More repetitions help little once τ² > 0**: in S2, K = 10 moves 6.6 pp to 5.6 pp for twice the cost. Tasks
  buy power, repetitions mostly do not.
- **Superiority** (two-sided α = 0.05, 80 %): the smallest detectable difference is 2.80·SE, about 7.4 pp on
  63 tasks in S2. A difference of a few points, the size the literature suggests (arXiv 2607.10569: a tie on pass
  rate), will not be detected; the campaign can only show non-inferiority.
- **H3 on 40 tasks, K = 5**: if the component does nothing, P(DELETE) = Φ(0.10/SE − 1.645) ≈ 0.92 in S2 and
  0.72 in S3; if it truly adds +15 pp, P(RE_ENABLE, before the cost test) ≈ 0.93 in S2. A true +10 pp is detected
  half the time by construction (the minimum effect is a point-estimate threshold).
- These figures rest on assumed F and τ²; the analysis reports the observed SD of per-task differences so the
  achieved precision is visible.

## Cost and wall-clock estimate

All from figures in `BENCH.md` or the repository; `decisive.py estimate` prints the same arithmetic.

- Codex per Harbor attempt, `xhigh`: low 0.29 $ (`BENCH.md`, calibration on `session-window-debug`, native Codex),
  high 1.35 $ (mean Codex cost of the 16-task external table in `tbench/report.py`: 21.53 $ / 16). No figure exists
  for SWE-bench tasks: the same range is used as a proxy (unverified).
- `codex-natif` and `codex-termorcharness`, Terminal-Bench: 63 × 5 = 315 attempts each × [0.29, 1.35] = [91, 425] $ each.
- Same, modification sample: 40 × 5 = 200 attempts each × [0.29, 1.35] = [58, 270] $ each.
- H3 Codex arms (version 2), modification sample, with the `tools/bench/runtime` multipliers (low effort): context
  ×1.50 → 200 × [0.29, 1.35] × 1.50 = [87, 405] $; review ×3.18 → [184, 859] $ (that multiplier was measured
  with a review on every turn at low effort, not at `xhigh`).
- **Runnable total (Codex): [570, 2 654] $ API equivalent**, 1 430 Harbor attempts (H1 and H2: [299, 1 391] $,
  1 030 attempts).
- Claude arms, runnable with `ANTHROPIC_API_KEY` (billed to it for real) or `CLAUDE_CODE_OAUTH_TOKEN` (API
  equivalent, the subscription's limits are consumed): on `modif` with the `pnl`
  proxy (`BENCH.md`, 2026-10-31_00-20-33) 200 × 0.45 = 90 $ (termorcharness), 200 × 0.83 = 166 $ (native); on
  Terminal-Bench (630 attempts): no figure. Claude review over context, for planning only: ×3.05 →
  274.50 $ (G4, lifted in version 4); workers: the local pilot does not provide a SWE-bench cost estimate.
- Guard: 5 × 267 s ≈ 22 min and 5 × 0.52 $ = 2.60 $ of Claude (`sandbox` reworded 2026-11-08_20-10-22 plus
  `secret` 2026-11-08_18-32-50, four engines summed).
- **Wall-clock of the Harbor arms is not estimable from `BENCH.md`**: the 1/11 raw jobs, the only source of
  per-task agent time, were deleted. Formula: attempts × mean agent time / 4. For illustration only (not a measured
  figure): 10 min per attempt gives 1 430 × 10 / 4 ≈ 60 h. `run.sh` prints each job's duration; project the rest
  after the first repetition. Each attempt is bounded by the task's own timeout and termorcharness's 8 h turn timeout
  (`turn_timeout` of `TermorcharnessAgent.__init__`).

## Tooling gaps

Status after the work of 12/11/2026, with G5 updated on 15/11/2026. The CLI worker option is off by default.
The Harbor worktree runner is activated by the registered benchmark arms.

**G3, workers from the CLI: lifted.** `termorcharness run|usecase|bench
--workers` (`parse_from`, `src/bin/termorcharness/cli.rs`) gives the coordinating task `spawn_task`, `plan_tasks`, `wait` and
`result`. The CLI now has its own `WorkerSource`, `CliWorkers` (`src/bin/termorcharness/workers.rs`, `attach` at
`:224`, `finish` at `:262`): each worker is a plain task of the same harness, on its own worktree and thread, run
on the coordinator's engine only (`engines` at `:31`, so an arm never mixes providers) with the command's model,
effort and account (a different `model`, `effort` or fast tier is refused at `:134`); its cards go through the
command's approver (`--yes`, or one question at a time in the terminal); at the end of the command
`Harness::stop_workers` stops the open ones and the command waits until each worker's task is closed. Wired in
`run` (`src/bin/termorcharness/runs.rs:85-109`) and `usecase`/`bench` (`src/bin/termorcharness/usecases.rs:64-85`).
Off by default; refused with `--in-place` (no worktree, `Task::can_run_workers`,
`crates/termorcharness-core/src/harness/task.rs:306`), without the `orchestration` feature, and for native engines
(`check_bench_options`, `check_workers`); journaled in `task.created` as `runOptions: {"workers": true}`. The `termorcharness-bench/1` record of
`bench` gains `workers` per run (count of `worker.spawned`, `crates/termorcharness-bench/src/usecase/report.rs:232`, so
"offered but never used" is visible) and `meta.workers`; the workers' tokens and cost are added to the run's
(`usecase::add_workers`, `crates/termorcharness-bench/src/usecase/runner.rs:149`). What the host does and the CLI does not:
a window to answer cards, resuming workers after a restart, "Appliquer au projet". The last one matters for the
arm: **what workers change stays in their worktrees, and the checks read the coordinator's worktree**, so a
coordinator that does not bring a worker's diff into its own gets no credit for it; this is the frozen layer as it
is, measured as such. Tests: `workers::tests` (scripted coordinator and worker through the CLI's source, a refused
model, the worker's file in its own worktree, its task closed before the command ends), `cli::tests`, and
`usecase::tests::a_run_counts_its_workers_and_adds_what_they_spent`. Version 3 uses the worktree runner
for both sides of the Codex workers contrast (G5).

**G1, Claude on Harbor: lifted in tooling, unverified on Linux and Harbor; API key or subscription token (owner's
decision, 12/11/2026).**

- Reference arm, read again in Harbor 0.25.0's source on 12/11/2026 (the unpacked wheel,
  `harbor/agents/installed/claude_code.py`): Claude Code is installed per container by the official bootstrap
  script (`downloads.claude.ai/.../bootstrap.sh`, npm on Alpine) at `--ak version=`; authentication is environment
  only, resolved from the operator's environment or `--ae` (`_resolve_auth_env`, lines 2013-2080):
  `ANTHROPIC_API_KEY` by default, `CLAUDE_CODE_OAUTH_TOKEN` passed as well when set (the CLI then prefers the key),
  and with `CLAUDE_FORCE_OAUTH` true the key is dropped and the token is required (`_should_force_oauth`, lines
  2001-2011, `check_model_credentials`, lines 136-153, and line 2052: "Run `claude setup-token` to get one"). Harbor passes it as the exec's
  environment (`docker compose exec -e NAME=value`, `environments/docker/docker.py:1418-1420`) and redacts it in
  its own logs (`is_sensitive_env_key`); its `CLAUDE_CONFIG_DIR` is an empty `/logs/agent/sessions`. It copies no
  login file.
- **One credential kind per campaign, by a fixed rule** (`run.sh`, the same in `termorcharness_agent.py`,
  `claude_auth_kind`): `CLAUDE_FORCE_OAUTH=1` chooses `oauth`, `CLAUDE_FORCE_OAUTH=0` chooses `api-key`; unset, the
  only credential exported decides; both exported without the switch are **refused** (never a silent pick); the
  chosen one missing, an OAuth token in `ANTHROPIC_API_KEY` or anything but a `sk-ant-oat…` token in
  `CLAUDE_CODE_OAUTH_TOKEN` is refused (exit 4); neither exported marks both Claude arms unavailable (`NO_VERDICT`).
  The kind (never a value) is printed, also by `--dry-run`, recorded in `<campaign>/versions.json` as
  `claudeAuth` next to the versions, and a resume with another kind, or with none, is refused (exit 3). `run.sh`
  passes it as `CLAUDE_AUTH` to both runners, which drop the other credential from Harbor's environment
  (`temoin-claude.sh` exports `CLAUDE_FORCE_OAUTH=1` for `oauth`, `wave.sh` passes `--ak claude_auth=`), so both
  arms run on the same identity.
- termorcharness arm, same documented path: `tbench/termorcharness_agent.py --ak engine=claude` installs Claude Code with the very
  command of Harbor's agent (`claude_install_command`) at `claude_version` and fails if
  another version got installed; uploads no Codex binary and no login; reads the chosen credential with Harbor's
  own resolution (`_get_env`): `ANTHROPIC_API_KEY` (or the kwarg `api_key_env`'s variable; `api_key_env`) or
  `CLAUDE_CODE_OAUTH_TOKEN` (`oauth_token_env`), and passes it in a secret file (`_upload_secret`: a fresh
  file of the run user's own 0700 directory, mode 600, removed after the run), never in an exec's env nor on a
  command line (Harbor turns `env` into `docker compose exec -e` arguments); scrubs every Claude
  credential of the operator's environment, used or not (`claude_secrets`), same length,
  from every file of `/logs/agent`, the journal included, before reading the journal (`scrub`); records the kind in the trial's metadata (`claudeAuth`). In the container,
  `termorcharness --claude-api-key-file` or `--claude-oauth-token-file` (bench binary only) reads the value once and
  **deletes the file** before any kernel starts (a container-mode kernel inherits the harness's environment and
  runs as its user, the `sandbox::unwrapped()` branch of `launch` in
  `crates/termorcharness-kernel/src/spawn.rs`, so a cell could otherwise read it; the confined read-only kernel of an
  auxiliary session started later also drops every `ANTHROPIC*`/`CLAUDE*` variable itself, tested by
  `runtime::in_the_bench_container_the_reviewer_kernel_never_sees_a_claude_credential`), masks it in the task (`mask_api_key`, `src/bin/termorcharness/engines.rs`), and
  hands it to Claude Code under the same name through `ClaudeConfig::secret_env`, set last after every inherited
  `CLAUDE*`/`ANTHROPIC*` is removed (`ClaudeConfig::base_command`, `crates/termorcharness-engine-claude/src/lib.rs`). Cost comes from termorcharness's
  `budget.usage`.
- **The product rule is unchanged outside the bench binary.** The OAuth path exists only under the Cargo feature
  `tbench` (root `tbench = ["termorcharness-sandbox/container", "termorcharness-engine-claude/tbench"]`): `OAUTH_TOKEN_ENV` and the
  allowed list that contains it are `#[cfg(feature = "tbench")]` (`OAUTH_TOKEN_ENV`, `CREDENTIAL_ENV` in `lib.rs`); a default build allows
  `ANTHROPIC_API_KEY` only, refuses `--claude-oauth-token-file` before reading the file, and its tests prove it
  (`the_default_build_never_hands_claude_code_an_oauth_token`, `the_default_cli_never_takes_a_bench_secret_file`).
- What Claude Code needs with only a token in a fresh container: nothing else that termorcharness does not already do.
  `claude -p` in stream-json skips the workspace trust dialog and onboarding (non-interactive), the isolated
  `CLAUDE_CONFIG_DIR` may be empty (Harbor's reference arm runs on an empty one too), and `--bare` is never passed
  (it disables subscription authentication, `docs/agents/claude-runtime-context.md`). `ClaudeEngine::connect`
  refuses to start unless `claude auth status --json` reports `loggedIn`
  (`crates/termorcharness-engine-claude/src/engine/mod.rs:116`); read in the bundle of Claude Code 2.1.322 (macOS binary,
  not run): `auth status` counts `CLAUDE_CODE_OAUTH_TOKEN` as a token source, `loggedIn` true, `authMethod`
  `oauth_token`. Only a real container run can confirm it on Linux.
- Can `claude@termorcharness` start in `container` mode? By reading, yes: `engine.sandbox` is off whenever the backend is
  unwrapped (`crates/termorcharness-core/src/engine.rs:29-31`), so the CLI-account and OpenCode refusals of
  `docs/agents/linux.md` (they apply under `engine.sandbox` with Landlock) do not apply; the default isolated
  account is used, not `cli`; termorcharness mode runs `--permission-mode default`, so root is no obstacle. Unverified:
  the whole path on Linux under Harbor, with either credential.
- **Limits of the exception**, the same for the reference arm: the value is on the host's `docker compose exec`
  command line for each exec, and in the initial environment block of the container's top shell and of
  termorcharness (`/proc/<pid>/environ`), which a cell running as the same user, or as root, can still read on
  purpose; the removal guards against a kernel that inherits it (`os.environ`, `env`), not against a deliberate
  read. Using a subscription token in third-party tooling is the operator's own account and responsibility
  (`BENCH.md`, "Benchmark-specific exceptions"; [`docs/agents/claude-runtime-context.md`](../../../docs/agents/claude-runtime-context.md)).

**G2, a corpus where the review loop can run: lifted in tooling for Codex (12/11/2026, version 2), never run with
a model.** The audit's option 1: in `container` mode, inside the `tbench` build only, an auxiliary session
(reviewer, compaction summary) is allowed **if and only if** its kernel can be confined read-only without
namespaces; otherwise it is refused as before (`les sessions auxiliaires exigent un kernel réellement isolé en
lecture seule : <why>`), before its engine or kernel starts. The main task kernel in `container` mode is unchanged
(unwrapped, the container is its boundary).

- Why it was blocked: the product's Linux backend needs user, mount and PID namespaces, which Docker's default
  seccomp profile refuses (`unshare(CLONE_NEWUSER)`: `EPERM`, measured), whereas Landlock needs no privilege once
  `no_new_privs` is set and that profile lets its syscalls through (measured: ABI 10 in a default-profile
  container, OrbStack, Linux 7.2).
- How: `termorcharness-sandbox`'s launcher gains a mode without namespaces (`--landlock-only`,
  `crates/termorcharness-sandbox/src/linux/landlock_only.rs`; since 02/12/2026 also the product's fallback where user
  namespaces are refused, `docs/agents/linux.md`), reached through
  `termorcharness_sandbox::container_read_only_command` from `termorcharness-kernel` when the kernel's config says
  `confined_in_container` (set by `runtime/auxiliary.rs` only) and the backend is `container`. Same plan and same
  Landlock rules as the product (`linux/rules.rs`, every right of ABI 6 required), the same read-only profile as
  the product's Plan kernel (`termorcharness-kernel/src/spawn.rs`: the scratch directory writable; the task directory,
  the kernel script, the Python prefix and the toolchains readable; the default denied roots `/root`, `/home`,
  `/tmp`, `$HOME`… unreadable; no network), `HOME` and `TMPDIR` in the scratch directory, the engines' variables
  removed, the image's `PATH` kept. A probe of the whole confinement runs once per process.
- What it prevents, tested in Docker's default profile as root and as uid 1000
  (`crates/termorcharness-sandbox/tests/landlock_only.rs`, `tests/end_to_end/runtime.rs`): creating, writing, appending,
  truncating, deleting, renaming or linking any file of the task directory or its git directory, by relative or
  absolute path, through a symbolic link made in the scratch directory, by a hard link (`EXDEV`), with a
  descriptor opened for reading, and from child and grandchild processes (Landlock is inherited); renaming or
  removing the task directory in its parent; `chmod`/`chown`/extended attributes/`utime` on any file (seccomp
  `EPERM`, the scratch directory included: the read-only kernel's work never needs them, and a mode bit such as a
  test script's `x` could change a verdict); signalling or tracing any process outside the kernel (Landlock ABI 6
  signal scope, Landlock's ptrace rule, seccomp on `ptrace`, `process_vm_*`, `pidfd_getfd`), reading
  `/proc/<pid>/environ` or `mem` of another process, changing another process's limits, priority or scheduling
  (seccomp unless the target is the caller), leaving the kernel's process group (`setsid`, `setpgid`: its kill
  reaches every descendant), new namespaces, any socket (seccomp) and any TCP (Landlock). Capabilities are all
  dropped (root included: effective, permitted, inheritable, ambient and, with `CAP_SETPCAP`, the bounding set;
  `no_new_privs`), and every inherited descriptor above 4 is closed (a writable task file left open by the caller
  would bypass Landlock, which checks at `open`).
- What differs from the product's isolation (Seatbelt, or Landlock with namespaces): a denied root is not hidden,
  so names and sizes under `/root` or `/tmp` stay visible to `stat` (never their content); there are no
  protected-path binds (refused if a protected path lies beneath the writable scratch directory, never the case for
  a read-only kernel); the reviewer shares the container's PID space (it sees the other processes in `/proc`
  but can neither signal, trace nor read them); a descendant left behind is killed with the kernel's process
  group, not by a PID namespace; `chmod` and friends are refused in the scratch directory too (`shutil.copy2`
  into the scratch fails; `shutil.copyfile` works). termorcharness's data directory (`/installed-agent/termorcharness`: journal;
  no Codex `auth.json`, and the secret file is deleted before any kernel starts) is outside the default denied roots and readable by the reviewer, as by the main kernel;
  with no network and no socket it cannot send it anywhere but its own report. The reviewer's **engine** process
  runs unwrapped like the main engine (native tools are refused to a reviewer, `auxiliary.rs`).
- Minimum: Landlock ABI 6 (Linux 6.12, signal and abstract-socket scopes), and a seccomp profile that allows
  `landlock_*` and `seccomp` (Docker's default does). On an older kernel, without Landlock, with it disabled at
  boot, or under a profile that refuses those calls, the probe fails and every auxiliary session is refused: the
  review arm's trials then journal no reviewer session and are **invalid** (see "Validity"), never scored as
  reviewed. Landlock erratum 3 (rename or link on disconnected directories under bind mounts, ABI 1-9) is not
  checked: it needs write access around a bind mount, which the reviewer has only in its scratch directory.
- Protocol (version 2): the review arms pre-register the trigger `always` (H3 asks about the cost and benefit of
  reviewing every candidate; the default `on_failure` never reviews without declared checks,
  `runtime/verification.rs:149-156`); the review and context arms run through `wave.sh` (`FLAGS`, `REVIEW`, from
  `decisive.py agent-options`); the Codex cost includes the auxiliary sessions' requests; a trial whose verified
  candidate had no reviewer session is invalid.

**G4, the Claude review and context arms: lifted (tooling 18/11/2026, protocol version 4 on 21/11/2026), never run in
the campaign.** `claude.sdk=on` needs the
Claude Agent SDK bridge (`termorcharness-claude-sdk`, found through `TERMORCHARNESS_CLAUDE_SDK`, `<data>/runtime/claude-sdk` or next to
the harness binary, `crates/termorcharness-engine-claude/src/sdk.rs`). With `--ak flags=…,claude.sdk=on`, `termorcharness_agent.py`
installs it next to termorcharness in the task container, built for the image's libc
(`termorcharness-claude-sdk-x86_64-unknown-linux-<gnu|musl>` in `bin_dir`, chosen by the loader the image has) with the
`bridge.json` its build wrote (kept beside it as `<bridge name>.bridge.json`, refused unless it gives that binary's
sha256 and says the harness's `PROTOCOL_VERSION`; without it the harness passes the bridge over), and records
`claudeTransport` (`sdk-gnu`, `sdk-musl` or `cli`). A Claude review arm without `claude.sdk=on` is still refused at
construction. The G2 confinement itself does not depend on the engine.

**G5, Codex workers on Harbor.** The two arms run from an unmodified Git checkout at the repository root.
The Linux sandbox starts the coordinator and its workers in their own worktrees. Harbor's Compose overlay
allows the harness to create user, mount and PID namespaces and remount its own `/proc`. It relaxes
Docker's outer seccomp and system-path restrictions for these disposable benchmark containers.
Run these arms on a native Linux x86-64 Docker runner, with Landlock ABI 4 or newer and unprivileged user
namespaces. The SWE-bench images and registered binaries use linux/amd64. On Apple Silicon, Rosetta returns
`ENOSYS` for the amd64 harness's Landlock syscall. An arm64 harness can start the sandbox there, but Rosetta
fails to open `/proc/self/exe` when its amd64 Python runs inside the sandbox. Run the launcher and its local
files on the Linux runner so Docker can mount the binaries. The launcher checks Docker's architecture and
probes Landlock before starting either arm. The harness applies Landlock and seccomp to model execution.

The handoff applies the binary Git diff of the coordinator's journaled checkpoint to Harbor's original
checkout. It verifies the baseline, checkout cleanliness and the checkpoint ref before applying. Worker
changes reach the verifier through the coordinator's own integration. The worktree metadata records
handoff status and whether workers were enabled. A trial with an unconfirmed handoff or a mismatched arm
is invalid and is eligible for a continuation. Per-request token metrics and cost include workers.
A worker-enabled attempt that decides not to delegate still counts.

Use `--phase pilot-workers` for three seeded modification tasks on each arm, then `--phase workers` for
the registered 40-task, five-repeat pair. Neither phase requires a Claude credential. The pilot is
excluded from the verdict.

Other findings while preparing (no change made):

- Claude Code on this Mac is **2.1.322** (the former pin was 2.1.319): with the new version rule the guard records
  it instead of refusing. Codex is **0.167.1**, newer than the validated 0.164.0: recorded and run without
  guarantee (see "Engine versions"); its contract suite passed against it on 12/11/2026 (no validation recorded).
- Harbor is not installed (`tbench/clean.sh` uninstalls it), and the Linux binaries and `poc-testing-tmp/` are
  absent: rebuild with `CARGO_TARGET_DIR=target/linux cargo zigbuild --release --target x86_64-unknown-linux-musl
  --features tbench` and the Codex release binaries (`termorcharness_agent.py` docstring).
- `BENCH.md` says `wave.sh` runs under `caffeinate`; the script does not. `run.sh` wraps both scripts with
  `caffeinate -i -s` when it exists.
- `bench`'s default `--bench-dir` points outside this repository (`Options::bench_dir`, `cli.rs`); `run.sh` always passes one.
- Only the ChatGPT access token and account id of `~/.codex/auth.json` reach the termorcharness containers, in the
  trial's secret file (`codex_login` and `_upload_secret` in `tbench/termorcharness_agent.py`, bench-only exception);
  the refresh token and the file stay on the operator's machine. Nothing renews the token: a trial whose token expired
  before its run ended is marked `credentialExpired` in its metadata, and `collect` counts it invalid ("credential
  expired during the trial"), whatever the verifier's reward. Run `codex` once on the operator's machine before a
  long campaign so that each trial starts with a fresh token. The `codex-natif` arm is Harbor's own `codex` agent, given
  `CODEX_AUTH_JSON_PATH` by `tbench/temoin.sh`: this exception does not cover it.

**G6, Claude workers: blocked.** The H3 workers contrast compares matched worktree arms (G5), and only the Codex
wave runner has the worktree transfer. `claude-termorcharness-workers` runs through `usecase` without one, so it stays blocked
and its contrast gives `NO_VERDICT` until a Claude worktree runner exists.

## Threats to validity

The analysis reports protocol coverage for each corpus and arm. A contrast has
no final verdict unless its registered task count, completed repetitions,
recorded attempts and applicable program versions are present. Each attempt
also needs its recorded task list, an observed process return, and a readable
result for every task it was sent. A completed aggregate job does not clear an
earlier uncertain attempt. The JSON report
retains each attempt, including failures, and sums all priced attempts for a
task and repetition. An arm's total is unknown when any cost is missing;
`knownUsd` remains available as a partial amount. These checks do not establish
equivalence of model settings or platforms; those remain campaign evidence.

- **Provider drift**: models, classifiers and server caches change between days (`BENCH.md`: the `cyber`
  classifier varied between campaigns). Mitigation: rotation per repetition, one campaign, models pinned by name;
  not eliminable.
- **Cache asymmetry**: native Codex starts from a prefix cached for all its users, termorcharness from zero (`BENCH.md`,
  "ChatGPT-side cache"). It is part of what H2 measures, not a bias to remove; it depends on provider state.
- **Machine load and emulation**: amd64 images are emulated on a Mac; time is descriptive only, and the same
  concurrency is imposed on every arm. A Linux host (as on 1/11) is preferred; the host is part of the fingerprint.
- **Verifier noise** on both arms (the reason to consider a re-graded 4.1).
- **Different agent plumbing**: Harbor's `codex` agent and `termorcharness_agent.py` install different tools (termorcharness adds
  `ripgrep` as Harbor does for Codex) and give different instructions; that is the harness under test.
- **Contamination**: SWE-bench Verified is public and probably seen in training; it affects both arms of a
  provider alike, but inflates absolute rates.
- **Selection proxy**: "≥ 2 non-test files in the gold patch" approximates multi-file work; the model may solve it
  differently.
- **Cost semantics**: native token fields are taken from Harbor's agent (unverified internals); the reported
  LiteLLM cost is preferred for that reason.
- **One model and one effort per provider**: conclusions do not transfer to other models or efforts.
- **Container sandbox**: Harbor runs measure the harness and kernel, not termorcharness's sandbox (`BENCH.md`,
  benchmark-specific exceptions); the guard covers isolation on macOS.

## Commands

Nothing below has been run with a model; only `--dry-run` and the tests ran while preparing.

```sh
# Read-only: checks, plan, every command, estimate, blockers (exit 3 protocol or version, 4 missing prerequisite)
tools/bench/decisive/run.sh --dry-run
python3 -I -B tools/bench/decisive/test_decisive.py
python3.12 -I -B tbench/test_termorcharness_agent.py

# Build the Linux binary and download the datasets at the versions in protocol.json
cargo build --release --locked --bin termorcharness
CARGO_TARGET_DIR=target/linux cargo zigbuild --release --target x86_64-unknown-linux-musl --features tbench

# Claude arms (optional), ONE of the two, in the launcher's shell only, the same for every invocation of a campaign:
# (a) the operator's Anthropic API key, billed per token
export ANTHROPIC_API_KEY=…
# (b) the operator's Claude subscription: he runs `claude setup-token` HIMSELF (termorcharness never runs it nor stores the
#     token), then exports what it prints; costs are reported as API equivalents. Both exported: add
#     CLAUDE_FORCE_OAUTH=1 (subscription) or CLAUDE_FORCE_OAUTH=0 (key), otherwise the launcher refuses.
export CLAUDE_CODE_OAUTH_TOKEN=…
tools/bench/decisive/run.sh --dry-run   # prints "identifiant Claude : oauth" (the kind only), CLAUDE_AUTH=oauth in the jobs

# Pilot in a throwaway campaign (plumbing only, never analysed)
TB_TASKS=… MODIF_TASKS=… MODIF_METADATA=… tools/bench/decisive/run.sh --phase pilot

# The campaign: guard on macOS, then the Harbor phases (same commit, same programs; resumable with --campaign)
tools/bench/decisive/run.sh --phase guard
TB_TASKS=… tools/bench/decisive/run.sh --phase tbench --campaign ~/termorcharness-decisive/<stamp>
MODIF_TASKS=… MODIF_METADATA=… tools/bench/decisive/run.sh --phase modif --campaign ~/termorcharness-decisive/<stamp>
tools/bench/decisive/run.sh --phase analyze --campaign ~/termorcharness-decisive/<stamp>
```

The Harbor jobs the launcher starts, per (corpus, arm, repetition), as `--dry-run` prints them (`<v>` from
`versions.json`, tasks appended):

```sh
env DATASET=… TASK_PREFIX=… JOBS=<campaign>/jobs K=1 N=4 CODEX_VERSION=<codexLinux> tbench/temoin.sh <job>
env DATASET=… TASK_PREFIX=… JOBS=<campaign>/jobs K=1 N=4 BIN=$TB_BIN_DIR tbench/wave.sh <job>
env DATASET=… TASK_PREFIX=… JOBS=<campaign>/jobs K=1 N=4 CLAUDE_VERSION=<claudeCode> CLAUDE_MODEL=claude-opus-5-5 CLAUDE_EFFORT=<max on tbench, medium on modif> CLAUDE_AUTH=<claudeAuth> tbench/temoin-claude.sh <job>
env DATASET=… TASK_PREFIX=… JOBS=<campaign>/jobs K=1 N=4 CLAUDE_VERSION=<claudeCode> CLAUDE_MODEL=claude-opus-5-5 CLAUDE_EFFORT=<max on tbench, medium on modif> CLAUDE_AUTH=<claudeAuth> ENGINE=claude BIN=$TB_BIN_DIR tbench/wave.sh <job>
# H3, modification sample (G2): the context arm, then the review arm
env DATASET=… TASK_PREFIX=… JOBS=<campaign>/jobs K=1 N=4 FLAGS=search.grep,runtime.context=on,runtime.verify=off BIN=$TB_BIN_DIR tbench/wave.sh <job>
env DATASET=… TASK_PREFIX=… JOBS=<campaign>/jobs K=1 N=4 FLAGS=search.grep,runtime.context=on,runtime.verify=on REVIEW=always BIN=$TB_BIN_DIR tbench/wave.sh <job>
```

A campaign lives in `${DECISIVE_HOME:-~/termorcharness-decisive}/<stamp>/`: `campaign.lock` (protocol, scripts, commit,
working-tree digest), `versions.json` (engine programs found at the start), `state/*.lock` (binaries and host per
phase group), `state/jobs.tsv` (every job start, end, continuation), `tasks/` (the lists and their order), `jobs/`
(Harbor), `guard/` (bench tables), `logs/`, `analysis.md|json`. Rerun with
`--campaign` to resume settled attempts. If a process was interrupted before
its return was recorded, or its result directory is missing, the launcher holds
instead of relaunching it; inspect and reconcile the retained evidence before
continuing. Older campaigns without attempt-finish or per-attempt task records
cannot establish complete coverage under this rule. Update the local benchmark log only
from `analysis.md`, including `NO_VERDICT` rows, the guard
verdict and the versions of `versions.json`.

## Files

| File | Role |
| --- | --- |
| `protocol.json` | pinned parameters, arms, contrasts, thresholds, reference figures |
| `run.sh` | launcher: checks, campaign fingerprint, resumable jobs, `--dry-run` |
| `decisive.py` | plan, task lists, sample, Harbor job status, estimate, analysis (standard library, Python 3.9) |
| `test_decisive.py`, `fixtures/synthetic.json` | tests of the rules on a synthetic campaign |
| `../../../tbench/wave.sh`, `../../../tbench/temoin.sh` | take `DATASET`, `TASK_PREFIX`, `TASKS`, `JOBS` from the environment, `wave.sh` also `ENGINE=claude` with `CLAUDE_*`, `temoin.sh` `CODEX_VERSION`; defaults unchanged |
| `../../../tbench/temoin-claude.sh` | native Claude Code through Harbor's `claude-code` agent (G1) |
| `../../../tbench/termorcharness_agent.py`, `../../../tbench/test_termorcharness_agent.py` | the termorcharness Harbor agent (Codex, or Claude with `--ak engine=claude`) and its tests without Harbor (Python 3.12) |

## Unverified

- G2 on a real Harbor task image: Landlock and the default seccomp profile were measured on OrbStack's Linux 7.2
  (ABI 10, aarch64, `rust:1` image) only, never on Harbor's Docker host, an amd64 host, another container runtime
  or an older kernel; the musl `tbench` binary with the namespace-free launcher was not built. That
  `run --in-place` with `runtime.verify=on` and `runtime.context=on` behaves under Harbor as in the scripted
  tests, and the review arm's real cost, are unverified.
- A Terminal-Bench 4.1 with re-graded verifiers.
- `swe-bench/swe-bench-verified` working with `termorcharness_agent.py` and Harbor's `codex` agent; its pinned version; the
  mapping of SWE-bench `instance_id` to Harbor task names; the number of eligible instances.
- Harbor 0.25.0's `--version` output and how it handles a reused `--job-name` (`run.sh` never reuses one). Its
  `claude-code` agent was read in the 0.25.0 wheel, never run; `--ae` reaching the Claude process is read, not run.
- Everything Claude on Harbor (G1): the install in task images, `claude@termorcharness` starting in container mode with an
  API key only or an OAuth token only (`claude auth status` reporting `loggedIn` on Linux, the token's first turn in
  `-p` stream-json with an empty config directory, no onboarding or trust prompt), Harbor's `CLAUDE_FORCE_OAUTH`
  reaching the native arm as read, the cost fields of Harbor's `claude-code` agent with either credential, the
  scrubbing on real logs, and whether a subscription's limits hold for a whole campaign (a rate limit mid-job makes
  attempts invalid, not failed).
- A full scored run of the worktree pair on SWE-bench Verified. The local Codex pilot and scripted Linux tests
  exercise workers, and a Harbor fixture verifies the checkpoint handoff to the verifier.
- That `n_input_tokens` includes cached tokens for Harbor's `codex` agent.
- Codex cost per attempt on SWE-bench tasks, Claude cost on any external task, and any per-task wall-clock.
- `--codex-home ~/.codex` for `codex@natif` in the guard (taken from `tools/bench/scripts/runtime.ts:24`, which ran only
  `codex@termorcharness`).
- The resume and continuation paths of `run.sh` were checked by reading and by `bash -n`, not by a run against a
  fake Harbor.
