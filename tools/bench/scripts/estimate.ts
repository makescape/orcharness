// Estimate a local bench campaign: cost of one run (all cases, all engines) × REPEAT.
// Start from the latest campaign in results/ run with the same cases, engines, and cards; else, for a subset of engines
// (`repeat-maison.sh --engines`, e.g. Claude only), the latest such campaign that played a superset of them, counting
// only the runs of the requested engines; otherwise the reference in protocol.env. Never invent a number: always state
// its source.
// Usage: bun tools/bench/scripts/estimate.ts <results dir> <cases…> -- <engines> <grant> <Claude account> <repeat> <ref tokens> <ref seconds> <ref $> <ref source>
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

type Run = { case: string; engine: string; tokens?: number | null; seconds?: number | null; costUsd?: number | null; invalid?: boolean }
type Record = { format?: string; cases?: string[]; engines?: string[]; grant?: string; claudeAccount?: string | null; repeat?: number; date?: string; runs?: Run[] }

const args = process.argv.slice(2)
const split = args.indexOf('--')
if (split < 1 || args.length - split - 1 !== 8) {
  console.error('usage : estimate.ts <results> <cas…> -- <moteurs> <grant> <compte claude> <repeat> <ref jetons> <ref s> <ref $> <ref source>')
  process.exit(2)
}
const [results, ...cases] = args.slice(0, split)
const [engines, grant, account, repeatText, refTokens, refSeconds, refUsd, refSource] = args.slice(split + 1)
const repeat = Number(repeatText)
// Engines have been named provider@harness since 07/11/2026; an older table keeps the previous names (same table as
// `ENGINE_ALIASES` de termorcharness-bench, `usecase/names.rs`).
const ALIASES: { [old: string]: string } = {
  termorcharness: 'codex@termorcharness',
  codex: 'codex@natif',
  'termorcharness-claude': 'claude@termorcharness',
  claude: 'claude@natif',
  'claude-bypass': 'claude@bypass',
  cursor: 'cursor@natif',
}
const canonical = (engine: string) => ALIASES[engine] ?? engine
const same = (a: string[] = [], b: string[]) => a.length === b.length && [...a].sort().join() === [...b].sort().join()
// `bench` writes `once` when no scope is given.
const grantOf = (value: string) => value === '' ? 'once' : value
const usesClaude = engines.split(',').some((engine) => engine.includes('claude'))

const wanted = engines.split(',').map(canonical)
const covers = (played: string[] = []) => wanted.every((engine) => played.map(canonical).includes(engine))

function latest(subset: boolean): { file: string; record: Record } | null {
  let files: string[] = []
  try { files = readdirSync(results).filter((name) => name.endsWith('.md')).sort().reverse() } catch { return null }
  for (const file of files) {
    const text = readFileSync(join(results, file), 'utf8')
    const block = text.match(/```json termorcharness-bench\n([\s\S]*?)\n```/)
    if (!block) continue
    let record: Record
    try { record = JSON.parse(block[1]) } catch { continue }
    if (record.format !== 'termorcharness-bench/1' || !record.repeat || !record.runs?.length) continue
    const engineMatch = subset ? covers(record.engines) : same(record.engines?.map(canonical), wanted)
    if (!same(record.cases, cases) || !engineMatch || (record.grant ?? 'once') !== grantOf(grant)) continue
    // A table from before 07/11/2026 has no account: it ran on `default`.
    if (usesClaude && (record.claudeAccount ?? 'default') !== account) continue
    return { file, record }
  }
  return null
}

const exact = latest(false)
const found = exact ?? latest(true)
let tokens = Number(refTokens)
let seconds = Number(refSeconds)
let usd: number | null = Number(refUsd)
let source = refSource
if (found) {
  // From a wider campaign, only the requested engines' runs.
  const mine = found.record.runs!.filter((run) => wanted.includes(canonical(run.engine)))
  const valid = mine.filter((run) => !run.invalid)
  const sum = (pick: (run: Run) => number | null | undefined) => valid.reduce((total, run) => total + (pick(run) ?? 0), 0)
  // Per run: the campaign ran each case × engine pair `repeat` times (a case can exclude an engine, hence
  // the pairs actually run); an invalid run does not count.
  const couples = new Set(mine.map((run) => `${run.case}\u0000${run.engine}`)).size
  const passes = valid.length / couples
  if (passes > 0) {
    tokens = sum((run) => run.tokens) / passes
    seconds = sum((run) => run.seconds) / passes
    // A cost missing from the table is not zero.
    usd = valid.some((run) => typeof run.costUsd === 'number') ? sum((run) => run.costUsd) / passes : null
    source = `results/${found.file} (${found.record.date ?? 'date inconnue'}, ${valid.length} passages valides${exact ? '' : `, moteurs ${wanted.join(', ')} seulement, extraits d'une campagne à ${found.record.engines?.length ?? '?'} moteurs`})`
  }
}

const k = (n: number) => `${(n / 1000).toFixed(0)} k`
const minutes = (s: number) => `${Math.round(s / 60)} min`
console.log(`Source        : ${source}`)
if (!found && wanted.length !== 4) console.log('               (référence jouée sur les quatre moteurs : elle surestime une campagne à moins de moteurs)')
if (!found && usesClaude && account !== 'default') console.log(`               (référence jouée sur le compte default ; aucune campagne encore sur ${account})`)
const cost = (times: number) => usd === null ? 'coût Claude non mesuré' : `${(usd * times).toFixed(2)} $ côté Claude au prix public`
console.log(`Par passage   : ${k(tokens)} jetons · ${minutes(seconds)} · ${cost(1)}`)
console.log(`Campagne ×${repeat} : ${k(tokens * repeat)} jetons · ${minutes(seconds * repeat)} · ${cost(repeat)}`)
console.log("Abonnements : ChatGPT et Claude ne sont pas facturés au jeton, mais la campagne consomme leurs quotas (voir `termorcharness status`).")
