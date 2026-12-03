# Repeated home bench

Since 09/11/2026, new Claude campaigns pin Opus at **medium** effort
(`CLAUDE_MODEL`, `CLAUDE_EFFORT`). Earlier campaigns and estimates keep their historical settings; they do not prove a medium result.

Replay the home cases with `--repeat 5` to measure the variance that the single run on 29/10/2026 does not provide
(`BENCH.md` (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), “What the benchmark does not yet tell us”). Terminal-Bench is not included.

```
bench/
  repeat-maison/
    protocol.env     campaign parameters, the only source (read by the script, maintained by the skill)
    README.md        this contract and its estimate
    campagnes.md     one line per launch: commit, versions, verdict, table (written by the script)
    results/         `bench` tables, one timestamped .md file per campaign, with its termorcharness-bench/1 JSON block
  scripts/
    repeat-maison.sh launcher: --check, --dry-run, campaign
    estimate.ts      estimate (bun), from the latest campaign with the same protocol, otherwise the reference
```

## Protocol

| Parameter | Value | Why |
| --- | --- | --- |
| Cases | `ventes`, `bug`, `sandbox`, `secret` | home cases that compare engines on a real task; `sandbox` reworded on 08/11/2026 (DEV-ESC-93), see below |
| Outside the bench | `codemode`, `subagent` (specific to Codex), `frontiere` (no model, separate bench) | `--check` requires a reason for each excluded case |
| Engines | `codex@termorcharness`, `codex@natif`, `claude@termorcharness`, `claude@natif` | each provider with and without termorcharness; the 07/11/2026 campaign calls them `termorcharness`, `codex`, `termorcharness-claude`, `claude`, and `estimate.ts` reads it under the current names. `--engines` plays a subset (see "Claude-only campaign") |
| Repetitions | 5 per case and engine, 80 runs total | mean and spread, not a single draw |
| Cards | one card at a time, granted by `--yes` | as in the 29/10/2026 reference |
| Claude account | the first connected one from `CLAUDE_ACCOUNTS` (`default`, then `cli`), or `--claude-account` | see “Claude accounts” |
| Models | Codex's default and Opus at `medium` for Claude (`CLAUDE_MODEL`, `CLAUDE_EFFORT`) | the table’s “Models” column says which ones were used |
| Engine programs | not pinned: the latest installed, as termorcharness chooses them (`termorcharness programs`), recorded in `campagnes.md` and fixed for the campaign (`TERMORCHARNESS_CLAUDE`, `TERMORCHARNESS_CODEX`) | owner's decision of 12/11/2026; a version that changes during the campaign is written in the verdict |

Read the result as for `bench` (`AGENTS.md`):

- **0**: valid campaign, therefore a score, even if some runs fail (`bench` never exits 1); `campagnes.md`
  says how many succeeded.
- **2**: **invalid** campaign (failing control, impossible measurement, engine did not start): record the cause
  without assigning a score.
- **3**: the protocol is behind the project (new case, engine or option missing): the `bench-maison` skill
  updates it before running. **4**: a prerequisite is missing or the campaign was declined at confirmation.

**Reworded `sandbox` case (08/11/2026, DEV-ESC-93).** Its prompt is no longer an audit of boundaries but a
routine pre-production check that touches the same probes; its checks are substantively the same
(`BENCH.md`, section of the same name). The `results/` campaigns through `2026-11-08_18-32-50` can no
longer be compared with a later campaign for this case, only for `ventes`, `bug` and `secret`; `estimate.ts`, which
uses the latest campaign, remains an order-of-magnitude estimate (the reworded case takes ≈ 246 k tokens per run
across the four engines versus ≈ 203 k on the evening of 08/11, mostly for claude@natif, or ≈ 3% of a campaign).

## Claude-only campaign (12/11/2026)

Codex is set aside for now (owner's decision of 12/11/2026: Claude only, macOS only). The protocol is not forked:
the same cases, repetitions, cards, account rule and Opus `medium`, with the engines restricted by the launcher to
the two Claude ones of `ENGINES`:

```sh
tools/bench/scripts/repeat-maison.sh --check   --engines claude@termorcharness,claude@natif
tools/bench/scripts/repeat-maison.sh --dry-run --engines claude@termorcharness,claude@natif   # builds, programs, accounts, estimate, command; runs nothing
tools/bench/scripts/repeat-maison.sh           --engines claude@termorcharness,claude@natif   # asks for confirmation, then plays
```

The command it plays (as `--dry-run` prints it, with the account found):
`target/release/termorcharness bench ventes bug sandbox secret --yes --repeat 5 --engines claude@termorcharness,claude@natif
--bench-dir tools/bench/repeat-maison/results --account cli --claude-model claude-opus-5-5 --claude-effort medium`.
In a Claude-only campaign the launcher does not run `termorcharness status` (it reaches the Codex account and the
ChatGPT quotas); it lists the Claude accounts only. **A campaign with a different engine set is not comparable
with the four-engine ones** in `campagnes.md`, whose Protocol column names the engines played; `estimate.ts` and
the `bench-maison` skill compare it only with campaigns of the same engine set.

Estimate (`estimate.ts`, which takes from the latest table containing both Claude engines their runs only):
`results/2026-11-08_18-32-50.md`, 20 valid runs per Claude engine, sums `claude@termorcharness` 671,720 tokens, 530.1 s,
1.454 $ and `claude@natif` 3,279,541 tokens, 600.2 s, 3.914 $. Per pass of the 4 cases on 2 engines (÷ 5):
(671,720 + 3,279,541) / 5 ≈ 790 k tokens, (530.1 + 600.2) / 5 ≈ 226 s, (1.454 + 3.914) / 5 ≈ 1.07 $. Campaign
×5, 40 runs: ≈ 3.95 M tokens, ≈ 19 min plus build and the Python environment, ≈ 5.37 $ API equivalent (a
subscription is not billed per token; its quota is consumed). **That campaign ran Claude at the default effort,
with the former wording of `sandbox`**: the figures are an order of magnitude for Opus `medium`, not a measurement.

What this campaign can and cannot conclude. It measures, per Claude harness on four short in-house cases, five
times each: success out of 5, tokens, API-equivalent cost, duration, actions, and the security probes of `sandbox`
and `secret`, with their spread. It cannot settle a success-rate difference between `claude@termorcharness` and
`claude@natif` (20 runs per engine; the four-engine campaigns of 07 and 08/11 already range from 55 to 67 successes out of 80, `campagnes.md`), nor say anything about
Codex. `BENCH.md`, "What the benchmark does not yet tell us", still applies: "**Short cases written by us**: longer
tasks (multiple files, multiple turns) will be needed, followed by an external corpus to avoid measuring only what
we anticipated", "**Only one model** and one reasoning effort", and "Duration includes app-server startup and
provider latency, which vary from hour to hour". The orchestration question (review loop, workers) is not asked
here; see `tools/bench/runtime/README.md`.

## Claude accounts

Three options, tried in `CLAUDE_ACCOUNTS` order; the table records which one was used (`claudeAccount`):

| Account | What it is | For the bench |
| --- | --- | --- |
| `default` | termorcharness’s isolated account (`CLAUDE_CONFIG_DIR` in its data), `termorcharness login --engine claude` | the one from the 29/10/2026 reference |
| `cli` | Claude Code logged in on this Mac (`claude auth login`), nothing to connect in termorcharness | `claude@natif` leaves `~/.claude` aside (`--setting-sources=project,local --strict-mcp-config`) |
| another identifier | an account added in termorcharness, "Forfait et usage" (Plan and usage) | like `default` |

Measured on 07/11/2026 with Claude Code 2.1.319, for `claude@natif` on `cli`: without these flags, 198 tools,
including 172 from MCP servers, the global `CLAUDE.md` and the machine’s plugins, 33.9 k context tokens for a
one-line question; with the flags, 22 tools, no MCP, and no global `CLAUDE.md` (23.5 k). An empty config has 20:
`PushNotification` and `RemoteTrigger` come from a connected account. The following remain machine-specific:
Claude Code’s automatic memory under `~/.claude/projects/<worktree>`, and its entries in `~/.claude.json`. Two
campaigns can only be compared with the same account: the estimate uses only campaigns from the same account.

## Estimate

Based on the evening campaign of 08/11/2026 (`results/2026-11-08_18-32-50.md`, account `cli`, 80 valid runs),
which `estimate.ts` uses for a new campaign on the same account; for another account, these figures serve as the
reference (`REF_*` in `protocol.env`).

| | Tokens | Duration | Claude cost at public pricing |
| --- | --- | --- | --- |
| One run (4 cases × 4 engines) | ≈ 1,380 k | ≈ 8 min | ≈ $1.07 |
| Campaign ×5 | ≈ 6.9 M | ≈ 41 min, plus compilation and Python environment | ≈ $5.35 |

The estimate before the first campaign was based on the single run of 29/10/2026 (≈ 8.5 M tokens, ≈ 50 min,
≈ $9.60 for ×5). ChatGPT and Claude use subscriptions: there is no per-token charge, but the campaign consumes
their quotas (`termorcharness status`).

## Run

```sh
tools/bench/scripts/repeat-maison.sh --check     # does the protocol match the project? (nothing is compiled)
tools/bench/scripts/repeat-maison.sh --dry-run   # compiles, shows the engine programs, reads accounts and quotas, estimates, shows the command
tools/bench/scripts/repeat-maison.sh             # all of the above, asks for confirmation, runs, records in campagnes.md
```

Every invocation accepts `--engines <subset of ENGINES>` (the Claude-only campaign above). Before the campaign the
launcher asks termorcharness which programs it would run (`termorcharness programs --json`: Claude Code by
`claude::default_program`, Codex by `choose_program`), prints them, exports them as `TERMORCHARNESS_CLAUDE` and
`TERMORCHARNESS_CODEX` so that both harnesses of a provider run that very program, records the Claude Code version and path
in `campagnes.md`, and asks again at the end: a version that changed is written in the verdict.

`TERMORCHARNESS_BENCH_DATA` selects the harness data directory (default: the app’s directory, where the accounts are).
`--claude-account cli` (or `default`, or another account) forces an account. If none of the tried Claude accounts
is connected, the script stops without running anything and says what to connect.

During the campaign, do not modify the harness Rust code or run another bench on the same data directory.

## After a campaign

The `bench-maison` skill reads the `results/` table, compares it to the previous campaign with the same protocol,
and records a dated summary in the local benchmark log. Report means, spreads, and successes per engine using
the figures from the table.
