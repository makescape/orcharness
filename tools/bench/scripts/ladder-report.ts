// Report of a ladder campaign (ladder.ts): native against termorcharness, per configuration and tier, on paired runs
// only (same configuration, tier, case and round on both arms), so a round cut short by the budget never skews a
// comparison. Usage: bun tools/bench/scripts/ladder-report.ts <campaign.json> [--out report.md]
import { readFile, writeFile } from 'node:fs/promises'
import { configs, finals, states, type ArmId, type Matrix, type Protocol, type Result } from './ladder-rules'

type Row = Result & { seconds?: number; tokens?: number; models?: string[] }
type Campaign = {
  format: string; protocol: Protocol; matrix: Matrix; providers: string[]; started: string; spentUsd: number
  stoppedProviders: Record<string, string>; results: Row[]
  programs: { claude: { version: string | null }; codex: { version: string | null } }
}

/** Pre-registered reading of a configuration, the same for every campaign (tools/bench/ladder/README.md). */
export const CHEAPER_BY = 0.2

const sum = (values: number[]) => values.reduce((a, b) => a + b, 0)
const pct = (ratio: number) => `${ratio >= 0 ? '+' : '−'}${Math.abs(ratio * 100).toFixed(1)} %`
const usd = (value: number) => value.toFixed(4)

export type Pair = { case: string; round: number; native: Row; harness: Row }
export function pairs(results: Row[], config: string, tier: string): { paired: Pair[]; unpaired: number } {
  const done = [...finals(results).values()].filter((r) => r.config === config && r.tier === tier) as Row[]
  const byKey = new Map<string, Partial<Record<ArmId, Row>>>()
  for (const r of done) {
    const key = `${r.case}|${r.round}`
    byKey.set(key, { ...byKey.get(key), [r.arm]: r })
  }
  const paired: Pair[] = []
  let unpaired = 0
  for (const [key, arms] of byKey) {
    const [name, round] = key.split('|')
    // An invalid run measured nothing: its pair is left out, never scored.
    if (arms.native && arms.harness && arms.native.outcome !== 'invalid' && arms.harness.outcome !== 'invalid') {
      paired.push({ case: name!, round: Number(round), native: arms.native, harness: arms.harness })
    } else unpaired++
  }
  return { paired, unpaired }
}

export type Side = { passed: number; errors: number; runs: number; cost: number; seconds: number; tokens: number }
export function side(paired: Pair[], arm: ArmId): Side {
  const rows = paired.map((p) => p[arm])
  return {
    passed: rows.filter((r) => r.outcome === 'passed').length,
    errors: rows.filter((r) => r.outcome === 'error').length,
    runs: rows.length,
    cost: sum(rows.map((r) => r.costUsd ?? 0)),
    seconds: sum(rows.map((r) => r.seconds ?? 0)),
    tokens: sum(rows.map((r) => r.tokens ?? 0)),
  }
}

/** What a configuration's paired runs say, over all the tiers it measured. */
export function verdict(native: Side, harness: Side, perTier: { native: Side; harness: Side }[]): string {
  if (!native.runs) return 'nothing measured'
  const lowerSomewhere = perTier.some((t) => t.harness.passed < t.native.passed)
  const higherSomewhere = perTier.some((t) => t.harness.passed > t.native.passed)
  const ratio = native.cost ? harness.cost / native.cost - 1 : NaN
  if (lowerSomewhere && higherSomewhere) return 'mixed: the harness passes more on one tier and less on another'
  if (lowerSomewhere) return `harness passes less (${harness.passed}/${harness.runs} against ${native.passed}/${native.runs})`
  if (higherSomewhere) return `harness passes more (${harness.passed}/${harness.runs} against ${native.passed}/${native.runs}), cost ${pct(ratio)}`
  if (ratio <= -CHEAPER_BY) return `harness cheaper at equal success: ${pct(ratio)}`
  if (ratio >= CHEAPER_BY) return `harness more expensive at equal success: ${pct(ratio)}`
  return `equal success, cost within ±${CHEAPER_BY * 100} % (${pct(ratio)})`
}

export function report(c: Campaign): string {
  const selected: Matrix = { ...c.matrix, providers: Object.fromEntries(c.providers.map((p) => [p, c.matrix.providers[p]!])) }
  const all = configs(selected)
  const current = states(all, c.protocol, c.results, c.stoppedProviders)
  const out: string[] = []
  out.push(`# Ladder, native against termorcharness (${c.started.slice(0, 10)})`, '')
  out.push(`Protocol v${c.protocol.version} · Claude Code ${c.programs.claude.version ?? '—'} · Codex ${c.programs.codex.version ?? '—'} · `
    + `${c.results.length} runs · ${c.spentUsd.toFixed(2)} USD API equivalent spent (cap ${c.protocol.maxCampaignUsd}).`, '')
  out.push('API-equivalent cost from the bench record, auxiliary calls included; not a subscription bill or a quota. '
    + `Paired runs only. At most ${c.protocol.rounds.discriminating} rounds per case: a direction, not a statistical proof.`, '')
  for (const [provider, reason] of Object.entries(c.stoppedProviders)) out.push(`- **${provider} stopped**: ${reason}`)
  out.push('', '## By configuration', '')
  out.push('| Configuration | Native passed | Harness passed | Native USD | Harness USD | Cost | Duration | Reading |')
  out.push('| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |')
  const details: string[] = []
  for (const config of all) {
    const state = current.get(config.key)!
    const tiers = c.protocol.tiers.map((t) => ({ tier: t, ...pairs(c.results, config.key, t.id) }))
    const measured = tiers.filter((t) => t.paired.length)
    const perTier = measured.map((t) => ({ native: side(t.paired, 'native'), harness: side(t.paired, 'harness') }))
    const allPairs = measured.flatMap((t) => t.paired)
    const n = side(allPairs, 'native'), h = side(allPairs, 'harness')
    const cost = n.cost ? pct(h.cost / n.cost - 1) : '—'
    const duration = n.seconds ? pct(h.seconds / n.seconds - 1) : '—'
    out.push(`| ${config.key} | ${n.passed}/${n.runs} | ${h.passed}/${h.runs} | ${usd(n.cost)} | ${usd(h.cost)} | ${cost} | ${duration} | ${verdict(n, h, perTier)}${state.stopped ? ` · stopped: ${state.stopped}` : ''} |`)
    details.push(`### ${config.key}`, '')
    details.push('| Tier | Status | Native passed | Harness passed | Errors (n/h) | Native USD/run | Harness USD/run | Cost | Native USD/success | Harness USD/success | Unpaired |')
    details.push('| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |')
    for (const t of tiers) {
      const status = state.tiers[t.tier.id]
      const label = !status ? 'not reached' : status.status === 'inherited' ? `presumed saturated (${config.lower?.split('/').pop()} saturated it), not run` : status.status
      if (!t.paired.length) { details.push(`| ${t.tier.id} | ${label} | — | — | — | — | — | — | — | — | ${t.unpaired} |`); continue }
      const a = side(t.paired, 'native'), b = side(t.paired, 'harness')
      const perSuccess = (s: Side) => (s.passed ? usd(s.cost / s.passed) : 'no success')
      details.push(`| ${t.tier.id} | ${label} | ${a.passed}/${a.runs} | ${b.passed}/${b.runs} | ${a.errors}/${b.errors} | ${usd(a.cost / a.runs)} | ${usd(b.cost / b.runs)} | ${a.cost ? pct(b.cost / a.cost - 1) : '—'} | ${perSuccess(a)} | ${perSuccess(b)} | ${t.unpaired} |`)
    }
    details.push('')
  }
  out.push('', `Reading, fixed before any result: the harness is "cheaper" at ≥ ${CHEAPER_BY * 100} % lower cost with no tier where it passes less.`, '')
  out.push('## By tier', '', ...details)
  const odd = c.results.filter((r) => r.outcome === 'error' || r.outcome === 'invalid')
  if (odd.length) {
    out.push('## Errors and invalid runs', '', '| Run | Attempt | Outcome | Reason |', '| --- | ---: | --- | --- |')
    for (const r of odd) out.push(`| ${r.config} ${r.tier} ${r.case} ${r.arm} round ${r.round} | ${r.attempt} | ${r.outcome} | ${(r.reason ?? '').replaceAll('|', '\\|').replaceAll('\n', ' ')} |`)
    out.push('')
  }
  const aux = new Set(c.results.flatMap((r) => (r.models ?? []).filter((m) => !m.includes(r.config.split('/')[1]!))))
  if (aux.size) out.push(`Other models seen next to the requested one (auxiliary calls, counted in the cost): ${[...aux].join(', ')}.`, '')
  return out.join('\n')
}

if (import.meta.main) {
  const file = process.argv[2]
  if (!file) throw new Error('Usage: bun tools/bench/scripts/ladder-report.ts <campaign.json> [--out report.md]')
  const campaign: Campaign = JSON.parse(await readFile(file, 'utf8'))
  if (campaign.format !== 'termorcharness-ladder/1') throw new Error('Not a ladder campaign')
  const markdown = report(campaign)
  const outIndex = process.argv.indexOf('--out')
  if (outIndex > 0) await writeFile(process.argv[outIndex + 1]!, markdown)
  else console.log(markdown)
}
