// Rules of the native-versus-harness ladder (ladder.ts): which configurations the matrix declares, which run comes
// next given the results so far, and what makes a run count. Pure functions, tested in ladder-rules.test.ts; the
// runner does the I/O. The protocol is in tools/bench/ladder/README.md.

export type ProviderSpec = {
  native: string
  harness: string
  nativeFlags: string[]
  harnessFlags: string[]
  modelOption: string
  effortOption: string
  /** Field of the bench record that says which effort termorcharness was given (`claudeEffort`, `codexEffort`). */
  effortField: string
  models: { id: string; efforts: string[] }[]
}
export type Matrix = { format: string; providers: Record<string, ProviderSpec> }
export type Tier = { id: string; cases: string[]; maxRunUsd: number }
export type Protocol = {
  version: number
  tiers: Tier[]
  rounds: { saturated: number; discriminating: number }
  inheritSaturation: boolean
  maxCampaignUsd: number
  codexQuotaStopPercent: number
  providerErrorStreak: number
}

export type Config = {
  key: string
  provider: string
  model: string
  effort: string
  effortRank: number
  /** Key of the same model one effort lower, whose saturated tiers this one inherits. */
  lower: string | null
  order: number
}
export type ArmId = 'native' | 'harness'
export type Job = { config: string; tier: string; case: string; arm: ArmId; round: number }
/** `passed`/`failed`: the oracle's verdict. `error`: a turn ended in error (timeout, budget, quota, crash): no
 * delivery, counted as not passed, shown apart. `invalid`: nothing measured (engine not started, audit, a model or
 * effort other than requested, unknown cost): retried once, never a score. */
export type Outcome = 'passed' | 'failed' | 'error' | 'invalid'
export type Result = Job & { attempt: number; outcome: Outcome; costUsd: number | null; reason?: string }

export const jobKey = (job: Job) => `${job.config}|${job.tier}|${job.case}|${job.arm}|${job.round}`
export const MAX_ATTEMPTS = 2

export function configs(matrix: Matrix): Config[] {
  if (matrix.format !== 'termorcharness-ladder-matrix/1') throw new Error(`Unknown matrix format ${matrix.format}`)
  const out: Config[] = []
  for (const [provider, spec] of Object.entries(matrix.providers)) {
    for (const model of spec.models) {
      if (!model.efforts.length) throw new Error(`${provider}/${model.id}: no effort`)
      if (new Set(model.efforts).size !== model.efforts.length) throw new Error(`${provider}/${model.id}: repeated effort`)
      model.efforts.forEach((effort, rank) => out.push({
        key: `${provider}/${model.id}/${effort}`, provider, model: model.id, effort, effortRank: rank,
        lower: rank ? `${provider}/${model.id}/${model.efforts[rank - 1]}` : null, order: out.length,
      }))
    }
  }
  if (new Set(out.map((c) => c.key)).size !== out.length) throw new Error('Repeated configuration in the matrix')
  return out
}

/** Models of the matrix absent from the price table: their cost would be unknown, so the preflight refuses them. */
export function unpriced(matrix: Matrix, pricesSource: string): string[] {
  const priced = new Set([...pricesSource.matchAll(/^\s*"([a-z0-9.\-]+)",\s*$/gm)].map((m) => m[1]))
  return [...new Set(Object.values(matrix.providers).flatMap((p) => p.models.map((m) => m.id)))].filter((id) => !priced.has(id))
}

/** The final result of each job: its last attempt, once it is final (not an `invalid` or `error` with an attempt left). */
export function finals(results: Result[]): Map<string, Result> {
  const last = new Map<string, Result>()
  for (const r of results) {
    const key = jobKey(r)
    if (!last.has(key) || last.get(key)!.attempt < r.attempt) last.set(key, r)
  }
  const out = new Map<string, Result>()
  for (const [key, r] of last) {
    const retry = (r.outcome === 'invalid' || r.outcome === 'error') && r.attempt < MAX_ATTEMPTS
    if (!retry) out.set(key, r)
  }
  return out
}

export type TierState =
  | { status: 'blocked' }
  | { status: 'inherited' }
  | { status: 'open'; next: Job }
  | { status: 'saturated' | 'measured' | 'ceiling'; rounds: number }

/** Arms in the order a round plays them: alternated by round and by case, so neither arm always runs first on a
 * warm cache. */
export function armOrder(round: number, caseIndex: number): ArmId[] {
  return (round + caseIndex) % 2 === 1 ? ['native', 'harness'] : ['harness', 'native']
}

function tierState(config: Config, tier: Tier, done: Map<string, Result>, protocol: Protocol, lowerState: TierState | null): TierState {
  if (lowerState && protocol.inheritSaturation) {
    if (lowerState.status === 'blocked' || lowerState.status === 'open') return { status: 'blocked' }
    if (lowerState.status === 'saturated' || lowerState.status === 'inherited') return { status: 'inherited' }
  }
  let rounds = 0
  for (let round = 1; round <= protocol.rounds.discriminating; round++) {
    for (const [caseIndex, name] of tier.cases.entries()) {
      for (const arm of armOrder(round, caseIndex)) {
        const job = { config: config.key, tier: tier.id, case: name, arm, round }
        if (!done.has(jobKey(job))) return { status: 'open', next: job }
      }
    }
    rounds = round
    const runs = [...done.values()].filter((r) => r.config === config.key && r.tier === tier.id && r.round <= round)
    const passed = (arm: ArmId) => runs.filter((r) => r.arm === arm && r.outcome === 'passed').length
    if (runs.every((r) => r.outcome === 'passed') && round >= protocol.rounds.saturated) return { status: 'saturated', rounds }
    if (round >= protocol.rounds.discriminating) {
      return passed('native') === 0 && passed('harness') === 0 ? { status: 'ceiling', rounds } : { status: 'measured', rounds }
    }
  }
  return { status: 'measured', rounds }
}

export type ConfigState = { tiers: Record<string, TierState>; stopped: string | null; next: Job | null }

/** Where every configuration stands. A configuration stops after a ceiling (both arms 0 on a tier), when a job
 * stayed invalid after its retry, or when its provider is stopped (quota, repeated errors). */
export function states(all: Config[], protocol: Protocol, results: Result[], stoppedProviders: Record<string, string>): Map<string, ConfigState> {
  const done = finals(results)
  const out = new Map<string, ConfigState>()
  for (const config of all) {
    const lower = config.lower ? out.get(config.lower) ?? null : null
    const state: ConfigState = { tiers: {}, stopped: stoppedProviders[config.provider] ?? null, next: null }
    const broken = [...done.values()].find((r) => r.config === config.key && r.outcome === 'invalid')
    if (broken) state.stopped ??= `invalid twice: ${jobKey(broken)} (${broken.reason ?? 'no reason'})`
    for (const tier of protocol.tiers) {
      // A lower effort that stopped before finishing this tier says nothing about it: this one measures it. One
      // still running blocks it until its verdict on this tier is known.
      let lowerTier: TierState | null = null
      if (lower) {
        const seen = lower.tiers[tier.id]
        const unfinished = !seen || seen.status === 'open' || seen.status === 'blocked'
        lowerTier = unfinished ? (lower.stopped ? null : { status: 'blocked' }) : seen
      }
      const tierStateNow = tierState(config, tier, done, protocol, lowerTier)
      state.tiers[tier.id] = tierStateNow
      if (tierStateNow.status === 'open') { if (!state.stopped) state.next = tierStateNow.next; break }
      if (tierStateNow.status === 'blocked') break
      if (tierStateNow.status === 'ceiling') { state.stopped ??= `ceiling at ${tier.id}`; break }
    }
    out.set(config.key, state)
  }
  return out
}

/** The next run: lowest tier first, then lowest effort, then matrix order, among those whose tier budget still
 * fits the campaign's. `null` when nothing is left or nothing fits. */
export function nextJob(all: Config[], protocol: Protocol, results: Result[], stoppedProviders: Record<string, string>, spentUsd: number): { job: Job; attempt: number } | null {
  const current = states(all, protocol, results, stoppedProviders)
  const tierIndex = new Map(protocol.tiers.map((t, i) => [t.id, i]))
  const candidates = all.flatMap((c) => current.get(c.key)!.next ? [{ config: c, job: current.get(c.key)!.next! }] : [])
    .filter(({ job }) => spentUsd + protocol.tiers[tierIndex.get(job.tier)!]!.maxRunUsd <= protocol.maxCampaignUsd)
    .sort((a, b) => tierIndex.get(a.job.tier)! - tierIndex.get(b.job.tier)! || a.config.effortRank - b.config.effortRank || a.config.order - b.config.order)
  const chosen = candidates[0]
  if (!chosen) return null
  const attempts = results.filter((r) => jobKey(r) === jobKey(chosen.job)).length
  return { job: chosen.job, attempt: attempts + 1 }
}

export type BenchRun = {
  engine: string; passed: boolean; invalid: boolean; turnErrors: unknown[]; costUsd: number | null
  models?: string[]; tokens?: number; seconds?: number
}
export type BenchRecord = { runs: BenchRun[]; [field: string]: unknown }

/** What a run counts as, from the bench's exit code, its journal audit and its record. */
export function judge(exit: number, auditExit: number, record: BenchRecord | null, expected: { engine: string; model: string; effort: string; effortField: string }): { outcome: Outcome; reason?: string } {
  if (!record) return { outcome: 'invalid', reason: 'no bench record' }
  if (record.runs.length !== 1) return { outcome: 'invalid', reason: `${record.runs.length} runs in the record` }
  const run = record.runs[0]!
  if (exit === 2 || run.invalid) return { outcome: 'invalid', reason: 'bench says invalid' }
  if (exit !== 0 && exit !== 1) return { outcome: 'invalid', reason: `bench exit ${exit}` }
  if (auditExit !== 0) return { outcome: 'invalid', reason: 'journal audit failed' }
  if (run.engine !== expected.engine) return { outcome: 'invalid', reason: `engine ${run.engine}, ${expected.engine} requested` }
  if (record[expected.effortField] !== expected.effort) return { outcome: 'invalid', reason: `${expected.effortField} ${String(record[expected.effortField])}, ${expected.effort} requested` }
  // Auxiliary models (a title, a classifier) may show up; the requested one must have answered.
  if (!run.models?.some((m) => m.split('/').pop() === expected.model || m.split('/').pop()?.startsWith(`${expected.model}[`))) {
    return { outcome: 'invalid', reason: `models ${JSON.stringify(run.models ?? [])}, ${expected.model} requested` }
  }
  if (run.costUsd === null || !Number.isFinite(run.costUsd)) return { outcome: 'invalid', reason: 'unknown cost' }
  if (run.turnErrors.length) return { outcome: 'error', reason: String(run.turnErrors[0]).slice(0, 300) }
  return { outcome: run.passed ? 'passed' : 'failed' }
}

/** The highest usage percentage `termorcharness status` prints for ChatGPT, or why it cannot be trusted. */
export function codexQuota(statusText: string): { percent: number } | { problem: string } {
  const lines = statusText.split('\n').filter((l) => l.startsWith('Quotas'))
  if (!lines.length) return { problem: 'no quota line in termorcharness status (not logged in?)' }
  if (lines.some((l) => l.includes('blocked'))) return { problem: 'included usage blocked by the service' }
  const percents = lines.flatMap((l) => [...l.matchAll(/(\d+)% over/g)].map((m) => Number(m[1])))
  if (!percents.length) return { problem: `unreadable quota: ${lines.join(' / ')}` }
  return { percent: Math.max(...percents) }
}

/** The same error repeated `streak` times in a row on a provider: quota, auth or an outage, not the model. */
export function providerStuck(results: Result[], all: Config[], provider: string, streak: number): string | null {
  const ofProvider = results.filter((r) => all.find((c) => c.key === r.config)?.provider === provider)
  const tail = ofProvider.slice(-streak)
  if (tail.length < streak || !tail.every((r) => r.outcome === 'error' || r.outcome === 'invalid')) return null
  const reasons = new Set(tail.map((r) => r.reason ?? ''))
  return reasons.size === 1 ? `${streak} runs in a row: ${[...reasons][0]}` : null
}
