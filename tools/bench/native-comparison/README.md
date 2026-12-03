# Comparison with native Claude Code

The current protocol (v3) uses **Opus medium**, as requested on
09/11/2026. The `2026-11-09.md`/`.json` results are the old **low** campaign;
they prove nothing for medium and are retained without rewriting their measurements.
The CLI now records `claudeEffort` per run and the runner requires medium.
[Medium results](results/2026-11-09-opus-medium.md): 27/27 runs succeeded,
SDK only −49.4% equivalent API cost; systematic review +27.1% compared with native.

**Protocol 4 (12/11/2026), nothing else changed:** the `verified` configuration names its review trigger,
`always`, passed as a policy file (`--review-config`); termorcharness's default is now `on_failure`, which never reviews a
run whose declared checks pass, whereas on 09/11 every candidate was reviewed (12 reviews in 9 runs). A `verified`
run in which no reviewer session ran, or one with a verified candidate and no reviewer session, is invalid, never a
score (`runProblem`, `tools/bench/scripts/runtime-rules.ts`; `native-report.ts` refuses it too). Claude Code is no longer
pinned (`cliVersion` removed): the runner records what `termorcharness programs --json` says termorcharness runs (2.1.322 on
this Mac on 12/11/2026; its local contract validation lives in the app's data directory and was not read here), uses that program for every arm and stops if it changes.
The preflight prints the estimate from the medium campaign of 09/11: 2.11 M tokens, 14 min of runs, 4.28 $ API
equivalent for 27 runs (`native` 1.540 $, `sdk` 0.779 $, `verified` 1.957 $), with Claude Code 2.1.319.

**Superseded by the [ladder](../ladder/README.md) (26/11/2026)**, which plays these cases among others for every model and effort. **Protocol 5 (26/11/2026):** two arms only, `native` and `sdk-only` (`claude.sdk` on, `runtime.context` and
`runtime.verify` off), the configuration the app ships with termorcharness 0.2.0, so the campaign says whether the
shipped harness is still cheaper than native Claude Code. 3 cases × 2 arms × 3 repetitions, 18 runs. The `sdk` and
`verified` arms described below belong to protocols 3 and 4. The cases `ledger`, `slots` and `quota` of the 12/11
campaigns are not in this repository and are not run.
**Protocol 6 (28/11/2026):** the `sdk-only` arm takes `--user-rules`, so both arms read the user's rule files: native
Claude Code reads `~/.claude/CLAUDE.md` from a campaign folder under the home, termorcharness gives it to its engine. The
campaign refuses a `--data` folder outside the home. Without equal rules, a quality comparison measures the rules.

Protocol fixed before the campaign in `protocol.json`: 3 cases × 3 configurations ×
3 repetitions, 27 runs total. Native/SDK/review order rotates per repetition.
Same CLI account, one Claude Code binary for all arms (recorded per campaign; 2.1.319 on 09/11), Opus 5.5 model,
`medium` effort since version 3 (low before).
No cheaper model reserved for a single arm, no fallback after a refusal.

Configurations:

- `native`: Claude Code native tools, isolated Bash, edits accepted.
- `sdk`: Agent SDK, kernel tools and persistent context, without review.
- `verified`: same SDK, declared checks followed by bounded review and corrections.

The user’s personal settings, hooks and MCP are excluded from the native arm
by the existing adapter; it keeps native tools and prompt. The kernel
and its engine remain isolated. No `bypassPermissions`. SDK arms request
one-hour caching, to avoid attributing a gain from 5-minute pricing to the
kernel; native keeps its cache policy. Fill cost may vary with the provider’s
existing cache; alternating order and min–max are published, with no promise
of a cold cache or subscription billing.

Cases:

- `bug`: unchanged historical fixture, correction of three Python functions.
- `ventes`: unchanged historical fixture, CSV report over two turns.
- `inventory`: new business module with atomicity and strict validation.
  Visible tests in the repo and an independent acceptance oracle outside the worktree.
  Same README and same final tests for all three arms. The reviewer cannot see
  the hidden oracle. Visible checks alone do not guarantee compliance; the
  final oracle decides measured success.

Protocol revision 2: the initial trial on 09/11 was stopped after discovering that
`onlyChanged` counted Python `__pycache__` files as out-of-scope changes. The two
SDK runs for inventory had passed the visible and hidden tests, but failed this
file check. The fixture now includes the same bytecode `.gitignore` for all three
configurations. The initial trial remains stored separately and is not merged
with the new campaign; changes to business code, tests or contract remain refused.

Criterion fixed before results: for each SDK arm, all runs succeed, no case has
a lower success rate than native, and total cost is at least 20% lower. At most,
this proves equal acceptance quality at lower cost **on this corpus**, not better
general quality. Both SDK arms remain published, including the one that does not
win. Duration and tokens are reported separately; review, corrections and failed
trials are included in cost per success. Duration includes engine startup and its
work loop, but not the common final oracles run afterwards. It includes the
additional checks and reviews for the `verified` arm.

What it can and cannot conclude: equal acceptance at lower cost on these three in-house cases, or not; never a
general quality result (`BENCH.md` (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), "What the benchmark does not yet tell us": short cases written by us).

```sh
bun tools/bench/scripts/native-comparison.ts                 # preflight without inference (estimate, programs, first command)
bun tools/bench/scripts/native-comparison.ts --run --data /tmp/native-confirmatory
bun tools/bench/scripts/native-report.ts /tmp/native-confirmatory/campaign.json
bun test tools/bench/scripts/native-report.test.ts
python3 -B tools/bench/native-comparison/test_oracle.py
```

`--pilot` reduces the run to one repetition and never allows the report to announce
a confirmatory gain. Campaigns have a 10 USD equivalent API cost cap,
2 USD per run (stops after provider usage is observed, not a strict invoice cap).
The runner reserves the budget for a run before launching it.

Each run has separate private data, a recorded command, a report and a journal
audit. Fixtures and executables are hashed and verified between runs; local
source hashes are recorded. An invalid measurement stops the campaign and
forbids the comparative score; a measured functional failure remains a result.
Do not rebuild the harness or modify the runner during a campaign. No change to
desktop app settings or rebuild is needed.
