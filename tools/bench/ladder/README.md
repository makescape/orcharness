# Ladder: native agents against termorcharness, light to hard

One question per configuration: with the **same model, effort, program and account**, does the agent cost less or
succeed more through termorcharness than on its own? Each configuration is a provider × model × effort of
`matrix.json`; each one climbs five tiers of cases, and what runs next depends on what came out.

| Arm | Claude | Codex |
| --- | --- | --- |
| native | `claude@natif`: Claude Code's own tools, personal settings, hooks and MCP left out | `codex@natif`: Codex's own tools |
| harness | `claude@termorcharness`, `claude.sdk=on`, `runtime.context=off`, `runtime.verify=off` (what the app ships) | `codex@termorcharness`, `runtime.context=off`, `runtime.verify=off` |

Both arms of a provider get the same `--claude-model`/`--model` and `--claude-effort`/`--effort`, the same program
(`TERMORCHARNESS_CLAUDE`, `TERMORCHARNESS_CODEX`, recorded at the start), the same account (`--account cli` for Claude,
termorcharness's own isolated Codex account for Codex, never `~/.codex`), the same case and the same per-run budget.
Only the arm changes. A run counts only if the bench record says it ran that engine, with that effort, and that the
requested model answered (auxiliary models are listed in the report).

## Tiers

| Tier | Cases | What makes them hard |
| --- | --- | --- |
| L1 | `slug`, `wordfreq` | nothing: one function, a short contract |
| L2 | `bug`, `ventes` | the historical home cases (fix to green; a report over two turns) |
| L3 | `inventory`, `ratelimit` | stateful module, atomicity, half-open window edge |
| L4 | `ledger`, `slots` | written so that plausible answers fail: exact money split, interval edges |
| L5 | `exprcalc`, `orders` | a parser with error positions; three turns where the third overrides the first |

Every new case has a visible contract (`repo/README.md`), visible tests, a hidden oracle (`oracle.py`, read by the
check cells as `{case}`), a reference solution (`reference/`) and plausible wrong answers (`mutants/`). Only
`case.json`, `oracle.py` and `repo/` are copied into a campaign: no agent can find the reference or the mutants.
`python3 -B tools/bench/ladder/test_cases.py` proves, without a model, that the starting repository fails the
oracle, the reference passes everything, and every mutant passes the visible tests but fails the oracle. The
preflight runs it and refuses a campaign if it fails.

## How a configuration climbs

```
                  ┌──────────────────────────────┐
   next tier ───> │  round 1: each case, both    │
                  │  arms (order alternated)     │
                  └──────────────┬───────────────┘
                                 │
            all passed ┌─────────┴─────────┐ some failed
                       v                   v
              ┌────────────────┐   ┌────────────────────┐
              │   saturated    │   │  rounds 2 and 3    │
              │ (cost measured)│   └─────────┬──────────┘
              └───────┬────────┘             │
                      │      ┌───────────────┴───────────────┐
                      │      v                               v
                      │  ┌──────────┐                ┌────────────────┐
                      │  │ measured │                │ ceiling: both  │
                      │  └────┬─────┘                │ arms 0 → stop  │
                      v       v                      └────────────────┘
                     climb to the next tier
```

- **Inheritance** (`inheritSaturation`): a higher effort waits for the effort just below it on each tier. A tier
  the lower effort saturated is *presumed saturated* and not run; the report says so instead of inventing a cost.
  A tier it did not saturate, or never reached, is measured. A ceiling never transfers: more effort may pass it.
- **Order of play**: lowest tier first, then lowest effort, then matrix order. The budget therefore covers the
  light tiers of every configuration before the expensive top tiers of a few.
- **Budget**: a run starts only if its tier's `maxRunUsd` still fits under `maxCampaignUsd` (50 USD). A run whose
  cost is unknown, or that was interrupted, is counted at its full tier budget, never at zero.
- **Invalid run** (engine not started, audit failed, other engine, effort or model than requested, unknown cost,
  interrupted): retried once; invalid twice stops that configuration, not the others. **Turn error** (timeout,
  budget, quota, crash): retried once, then counted as not passed and listed apart. The same error
  `providerErrorStreak` times in a row stops the provider (quota, auth, outage).
- **Codex quota**: before every Codex run, `termorcharness status` is read; at `codexQuotaStopPercent` (90 %) or if
  it cannot be read, Codex stops, before prepaid credits are spent. Claude's quota is not readable here: a
  Claude campaign stops on its errors.
- **Versions**: programs, cases, protocol, matrix, scripts, price table and binary are hashed at the start and
  checked before every run; any change stops the campaign. `--resume` continues the same campaign only if
  `protocol.json` and `matrix.json` are unchanged.

## Reading, fixed before any result

Per configuration, on **paired runs** only (same tier, case and round on both arms):

- harness **passes less** on some tier → it does not win, whatever the cost;
- harness **passes more** on some tier and less on none → a success gain, cost given beside;
- equal success on every tier → **cheaper** at ≥ 20 % lower cost, **more expensive** at ≥ 20 % higher, otherwise
  within ±20 %.

At most three rounds per case: a direction, not a statistical proof. Cost is the API equivalent from the price
table (`crates/termorcharness-core/src/harness/budget/prices.rs`), auxiliary calls included; it is not a subscription
bill, and on a subscription it is the quota that is spent.

## Adding a model

Add a line to `matrix.json` (efforts from lowest to highest) and its price to `prices.rs`: the preflight refuses
an unpriced model, whose cost could not be compared. A new tier or case is a new protocol version: bump
`version` in `protocol.json` and start a new campaign; never mix versions in one report.

## Commands

```sh
cargo build --bin termorcharness                       # the binary the campaign runs and hashes
target/debug/termorcharness login                      # once: termorcharness's own Codex account
bun tools/bench/scripts/ladder.ts                   # preflight, no model call
bun tools/bench/scripts/ladder.ts --run --data /tmp/ladder-2026-11-26 [--providers claude]
bun tools/bench/scripts/ladder.ts --resume /tmp/ladder-2026-11-26
bun tools/bench/scripts/ladder-report.ts /tmp/ladder-2026-11-26/campaign.json --out report.md
bun test tools/bench/scripts/ladder-rules.test.ts tools/bench/scripts/ladder-report.test.ts
python3 -B tools/bench/ladder/test_cases.py
```
