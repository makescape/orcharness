import { readFile } from 'node:fs/promises'
import { runProblem, type Arm } from './runtime-rules'

export type Run = {
  passed: boolean; invalid: boolean; turnErrors: string[]; tokens: number; seconds: number; costUsd: number;
  models: string[]; runtime: { reviews: number; corrections: number; completion: string | null; verifications?: number; reviewSessions?: number; reviewTrigger?: string | null }
}
export type Campaign = {
  format: string; pilot: boolean;
  protocol: { version?: number; repeat: number; caseNames: string[]; model: string; effort: string; arms: ({ id: string } & Partial<Arm>)[] };
  results: { case: string; arm: string; repeat: number; exit: number; auditExit: number; record: { runs: Run[]; claudeEffort?: string } | null }[]
}

export function validate(c: Campaign) {
  if (c.format !== 'termorcharness-native-comparison/1') throw new Error('Unknown campaign format')
  const count = c.pilot ? 1 : c.protocol.repeat
  const expected = new Set(c.protocol.caseNames.flatMap(name => c.protocol.arms.flatMap(arm =>
    Array.from({ length: count }, (_, i) => `${name}/${arm.id}/${i + 1}`))))
  const seen = new Set<string>()
  for (const result of c.results) {
    const key = `${result.case}/${result.arm}/${result.repeat}`
    const run = result.record?.runs[0]
    if (!expected.has(key) || seen.has(key)) throw new Error(`Unexpected/duplicate run: ${key}`)
    seen.add(key)
    if (result.exit !== 0 || result.auditExit !== 0 || result.record?.runs.length !== 1 || !run || run.invalid || run.turnErrors.length) throw new Error(`Invalid run: ${key}`)
    if ((c.protocol.version ?? 0) >= 3 && result.record?.claudeEffort !== c.protocol.effort) throw new Error(`Requested effort not recorded: ${key}`)
    // Since protocol 4 a review configuration names its trigger: a run without its reviewer session is invalid.
    const arm = c.protocol.arms.find(a => a.id === result.arm)
    if ((c.protocol.version ?? 0) >= 4 && arm?.review !== undefined) {
      const problem = runProblem(arm as Arm, run)
      if (problem) throw new Error(`Invalid run: ${key}: ${problem}`)
    }
    for (const field of ['tokens', 'seconds', 'costUsd'] as const) if (!Number.isFinite(run[field]) || run[field] < 0) throw new Error(`Unknown/invalid ${field}: ${key}`)
    if (!run.models.includes(c.protocol.model)) throw new Error(`Requested model not measured: ${key}`)
  }
  if (seen.size !== expected.size) throw new Error(`Incomplete campaign: ${seen.size}/${expected.size}; no comparative score`)
}

const median = (values: number[]) => {
  const sorted = values.toSorted((a, b) => a - b), middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[middle]! : (sorted[middle - 1]! + sorted[middle]!) / 2
}
const sum = (runs: Run[], field: 'costUsd' | 'tokens' | 'seconds') => runs.reduce((total, run) => total + run[field], 0)

export function report(c: Campaign) {
  validate(c)
  const out = [`# Claude Code natif contre kernel + Agent SDK`, '',
    `${c.pilot ? 'Pilote exploratoire' : 'Campagne confirmatoire'} : ${c.results.length} passages, ${c.protocol.model}, effort ${c.protocol.effort}.`,
    'Coût API équivalent rapporté, appels auxiliaires inclus ; ce montant ne mesure pas le débit de quota ni la facture d’un abonnement.', '',
    '| Cas | Configuration | Réussites | Jetons moyens | Durée médiane (s) | Coût moyen USD (min–max) |',
    '| --- | --- | ---: | ---: | ---: | ---: |']
  const runsFor = (arm: string, name?: string) => c.results.filter(r => r.arm === arm && (!name || r.case === name)).map(r => r.record!.runs[0]!)
  for (const name of c.protocol.caseNames) for (const arm of c.protocol.arms) {
    const runs = runsFor(arm.id, name), costs = runs.map(r => r.costUsd)
    out.push(`| ${name} | ${arm.id} | ${runs.filter(r => r.passed).length}/${runs.length} | ${(sum(runs, 'tokens') / runs.length).toFixed(0)} | ${median(runs.map(r => r.seconds)).toFixed(1)} | ${(sum(runs, 'costUsd') / runs.length).toFixed(4)} (${Math.min(...costs).toFixed(4)}–${Math.max(...costs).toFixed(4)}) |`)
  }
  out.push('', '| Configuration | Réussites | Coût total USD | Coût par réussite USD, échecs inclus | Écart coût vs natif | Écart durée totale |', '| --- | ---: | ---: | ---: | ---: | ---: |')
  const native = runsFor('native'), nativeCost = sum(native, 'costUsd'), nativeTime = sum(native, 'seconds')
  for (const arm of c.protocol.arms) {
    const runs = runsFor(arm.id), success = runs.filter(r => r.passed).length, cost = sum(runs, 'costUsd')
    out.push(`| ${arm.id} | ${success}/${runs.length} | ${cost.toFixed(4)} | ${success ? (cost / success).toFixed(4) : 'aucune réussite'} | ${nativeCost ? ((cost / nativeCost - 1) * 100).toFixed(1) + ' %' : 'non mesurable'} | ${nativeTime ? ((sum(runs, 'seconds') / nativeTime - 1) * 100).toFixed(1) + ' %' : 'non mesurable'} |`)
  }
  out.push('', '## Décision selon le critère fixé avant campagne', '')
  for (const arm of c.protocol.arms.filter(a => a.id !== 'native')) {
    const runs = runsFor(arm.id)
    const regression = c.protocol.caseNames.some(name => runsFor(arm.id, name).filter(r => r.passed).length < runsFor('native', name).filter(r => r.passed).length)
    const meets = !c.pilot && runs.every(r => r.passed) && !regression && nativeCost > 0 && sum(runs, 'costUsd') <= nativeCost * 0.8
    out.push(`- ${arm.id} : objectif « tous les cas réussis, aucune régression par cas, au moins 20 % moins cher » **${meets ? 'atteint sur ce corpus' : 'non démontré'}**.`)
  }
  const sdkArms = c.protocol.arms.filter(a => a.id !== 'native').length
  const kept = sdkArms === 1 ? 'La configuration SDK reste publiée' : `Les ${sdkArms} configurations SDK restent publiées`
  out.push('', `Une réussite égale à moindre coût ne démontre pas une meilleure qualité de code. Trois répétitions et des tâches internes courtes ne prouvent pas une supériorité générale. ${kept} ; aucun échec ni coût de revue n’est écarté.`, '')
  return out.join('\n')
}

if (import.meta.main) {
  const path = process.argv[2]
  if (!path) throw new Error('Usage: bun tools/bench/scripts/native-report.ts <campaign.json>')
  console.log(report(JSON.parse(await readFile(path, 'utf8'))))
}
