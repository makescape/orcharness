import { expect, test } from 'bun:test'
import { codexQuota, configs, judge, jobKey, nextJob, providerStuck, states, unpriced, type Job, type Matrix, type Outcome, type Protocol, type Result } from './ladder-rules'

const matrix: Matrix = {
  format: 'termorcharness-ladder-matrix/1',
  providers: {
    p: { native: 'p@natif', harness: 'p@termorcharness', nativeFlags: [], harnessFlags: [], modelOption: '--model', effortOption: '--effort', effortField: 'pEffort',
      models: [{ id: 'm', efforts: ['low', 'high'] }] },
  },
}
const protocol: Protocol = {
  version: 1,
  tiers: [{ id: 'L1', cases: ['a'], maxRunUsd: 1 }, { id: 'L2', cases: ['b'], maxRunUsd: 2 }],
  rounds: { saturated: 1, discriminating: 3 },
  inheritSaturation: true,
  maxCampaignUsd: 50,
  codexQuotaStopPercent: 90,
  providerErrorStreak: 2,
}
const all = configs(matrix)
const LOW = 'p/m/low', HIGH = 'p/m/high'

/** Plays the ladder: `verdict` decides each run's outcome; returns the results in the order they ran. Without
 * `stopAfter`, the ladder must end by itself. */
function play(verdict: (job: Job, attempt: number) => Outcome, stopAfter?: number): Result[] {
  const results: Result[] = []
  for (let i = 0; i < (stopAfter ?? 100); i++) {
    const next = nextJob(all, protocol, results, {}, 0)
    if (!next) return results
    results.push({ ...next.job, attempt: next.attempt, outcome: verdict(next.job, next.attempt), costUsd: 0.1 })
  }
  if (stopAfter === undefined) throw new Error('ladder did not end')
  return results
}

test('the matrix expands to configurations, each knowing the effort below it', () => {
  expect(all.map((c) => [c.key, c.lower])).toEqual([[LOW, null], [HIGH, LOW]])
  expect(() => configs({ ...matrix, providers: { p: { ...matrix.providers.p!, models: [{ id: 'm', efforts: ['x', 'x'] }] } } })).toThrow('repeated effort')
  expect(() => configs({ ...matrix, format: 'other' })).toThrow('Unknown matrix format')
})

test('saturated tiers take one round and are inherited by the higher effort', () => {
  const results = play(() => 'passed')
  expect(results.map((r) => `${r.config} ${r.tier} ${r.arm}`)).toEqual([
    `${LOW} L1 native`, `${LOW} L1 harness`, `${LOW} L2 native`, `${LOW} L2 harness`,
  ])
  const final = states(all, protocol, results, {})
  expect(final.get(HIGH)!.tiers).toEqual({ L1: { status: 'inherited' }, L2: { status: 'inherited' } })
})

test('a tier with a failure is replayed up to three rounds, then the ladder climbs', () => {
  const results = play((job) => (job.config === LOW && job.tier === 'L1' && job.arm === 'native' ? 'failed' : 'passed'))
  const low = results.filter((r) => r.config === LOW && r.tier === 'L1')
  expect(low.length).toBe(6)
  expect(low.map((r) => r.round)).toEqual([1, 1, 2, 2, 3, 3])
  // Arms alternate their order from one round to the next.
  expect(low.map((r) => r.arm)).toEqual(['native', 'harness', 'harness', 'native', 'native', 'harness'])
  // The higher effort measures L1 itself, since the lower one did not saturate it.
  expect(results.some((r) => r.config === HIGH && r.tier === 'L1')).toBe(true)
  expect(states(all, protocol, results, {}).get(LOW)!.tiers.L1).toEqual({ status: 'measured', rounds: 3 })
})

test('a ceiling stops the configuration; the higher effort still tries that tier', () => {
  const results = play((job) => (job.config === LOW ? 'failed' : 'passed'))
  const final = states(all, protocol, results, {})
  expect(final.get(LOW)!.stopped).toBe('ceiling at L1')
  expect(results.some((r) => r.config === LOW && r.tier === 'L2')).toBe(false)
  expect(final.get(HIGH)!.tiers.L1).toEqual({ status: 'saturated', rounds: 1 })
  expect(results.some((r) => r.config === HIGH && r.tier === 'L2')).toBe(true)
})

test('an invalid run is retried once; twice invalid stops the configuration without blocking the effort above', () => {
  const results = play((job, attempt) => (job.config === LOW && job.tier === 'L1' && job.arm === 'native' ? 'invalid' : 'passed'))
  const native = results.filter((r) => r.config === LOW && r.arm === 'native' && r.tier === 'L1')
  expect(native.map((r) => r.attempt)).toEqual([1, 2])
  const final = states(all, protocol, results, {})
  expect(final.get(LOW)!.stopped).toContain('invalid twice')
  expect(results.some((r) => r.config === LOW && r.tier === 'L2')).toBe(false)
  // Regression: a stopped lower effort with an unfinished tier used to block the higher effort forever.
  expect(results.some((r) => r.config === HIGH && r.tier === 'L2')).toBe(true)
})

test('an error is retried once, then counts as not passed', () => {
  const results = play((job, attempt) => (job.config === LOW && job.tier === 'L1' && job.arm === 'harness' && attempt === 1 ? 'error' : 'passed'))
  const harness = results.filter((r) => r.config === LOW && r.tier === 'L1' && r.arm === 'harness')
  expect(harness.map((r) => [r.attempt, r.outcome])).toEqual([[1, 'error'], [2, 'passed']])
  expect(states(all, protocol, results, {}).get(LOW)!.tiers.L1).toEqual({ status: 'saturated', rounds: 1 })
})

test('nothing starts when the tier budget no longer fits the campaign cap; cheaper tiers still do', () => {
  expect(nextJob(all, protocol, [], {}, 49.5)).toBeNull()
  const l1 = play(() => 'passed', 2)
  const next = nextJob(all, protocol, l1, {}, 48.5)
  expect(next).toBeNull() // L2 needs 2 USD of room, only 1.5 left
  expect(nextJob(all, protocol, l1, {}, 47.9)?.job.tier).toBe('L2')
})

test('a stopped provider runs nothing', () => {
  expect(nextJob(all, protocol, [], { p: 'quota at 95 %' }, 0)).toBeNull()
  expect(states(all, protocol, [], { p: 'quota at 95 %' }).get(LOW)!.stopped).toBe('quota at 95 %')
})

const expected = { engine: 'p@natif', model: 'm', effort: 'low', effortField: 'pEffort' }
const run = { engine: 'p@natif', passed: true, invalid: false, turnErrors: [], costUsd: 0.2, models: ['m', 'aux-model'] }
test('judge tells a measured run from one that measured nothing', () => {
  expect(judge(0, 0, { pEffort: 'low', runs: [run] }, expected)).toEqual({ outcome: 'passed' })
  expect(judge(1, 0, { pEffort: 'low', runs: [{ ...run, passed: false }] }, expected)).toEqual({ outcome: 'failed' })
  expect(judge(0, 0, null, expected).outcome).toBe('invalid')
  expect(judge(2, 0, { pEffort: 'low', runs: [run] }, expected).outcome).toBe('invalid')
  expect(judge(0, 1, { pEffort: 'low', runs: [run] }, expected).reason).toBe('journal audit failed')
  expect(judge(0, 0, { pEffort: 'high', runs: [run] }, expected).reason).toContain('pEffort high')
  expect(judge(0, 0, { pEffort: 'low', runs: [{ ...run, engine: 'p@termorcharness' }] }, expected).outcome).toBe('invalid')
  expect(judge(0, 0, { pEffort: 'low', runs: [{ ...run, models: ['other'] }] }, expected).reason).toContain('m requested')
  expect(judge(0, 0, { pEffort: 'low', runs: [{ ...run, models: ['vendor/m[1m]'] }] }, expected).outcome).toBe('passed')
  expect(judge(0, 0, { pEffort: 'low', runs: [{ ...run, costUsd: null }] }, expected).reason).toBe('unknown cost')
  expect(judge(1, 0, { pEffort: 'low', runs: [{ ...run, passed: false, turnErrors: ['délai du tour dépassé'] }] }, expected))
    .toEqual({ outcome: 'error', reason: 'délai du tour dépassé' })
})

test('the Codex quota guard reads termorcharness status and refuses what it cannot read', () => {
  expect(codexQuota('ChatGPT  : x · offre pro\nQuotas   : codex · 23 % sur 5 h, 71 % sur 7 j · crédits 12\n')).toEqual({ percent: 71 })
  expect(codexQuota('ChatGPT  : non connecté\n')).toHaveProperty('problem')
  expect(codexQuota('Quotas   : codex · aucune fenêtre\n')).toHaveProperty('problem')
  expect(codexQuota('Quotas   : codex · 10 % sur 5 h\nQuotas   : usage inclus bloqué par le service\n')).toHaveProperty('problem')
})

test('the same error several times in a row stops the provider', () => {
  const base = { config: LOW, tier: 'L1', case: 'a', arm: 'native' as const, round: 1, attempt: 1, costUsd: null }
  const errors = [{ ...base, outcome: 'error' as const, reason: 'rate limited' }, { ...base, round: 2, outcome: 'error' as const, reason: 'rate limited' }]
  expect(providerStuck(errors, all, 'p', 2)).toBe('2 runs in a row: rate limited')
  expect(providerStuck([errors[0]!, { ...base, outcome: 'error', reason: 'timeout' }], all, 'p', 2)).toBeNull()
  expect(providerStuck(errors.slice(0, 1), all, 'p', 2)).toBeNull()
})

test('a model missing from the price table is reported', () => {
  const prices = '    (\n        "m",\n        Price {\n'
  expect(unpriced(matrix, prices)).toEqual([])
  expect(unpriced(matrix, '    (\n        "other",\n')).toEqual(['m'])
})

test('job keys separate every dimension', () => {
  expect(jobKey({ config: LOW, tier: 'L1', case: 'a', arm: 'native', round: 2 })).toBe('p/m/low|L1|a|native|2')
})
