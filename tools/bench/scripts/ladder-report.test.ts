import { expect, test } from 'bun:test'
import { pairs, report, side, verdict, type Side } from './ladder-report'
import type { Matrix, Protocol, Result } from './ladder-rules'

const row = (arm: 'native' | 'harness', outcome: Result['outcome'], cost: number | null, extra: Partial<Result> = {}): Result & { seconds: number } => ({
  config: 'p/m/low', tier: 'L1', case: 'a', arm, round: 1, attempt: 1, outcome, costUsd: cost, seconds: 10, ...extra,
})

test('only complete, valid pairs are compared', () => {
  const results = [
    row('native', 'passed', 1), row('harness', 'passed', 0.5),
    row('native', 'passed', 1, { round: 2 }), // its harness run never happened (budget)
    row('native', 'failed', 1, { round: 3 }), row('harness', 'invalid', null, { round: 3, attempt: 2 }),
  ]
  const { paired, unpaired } = pairs(results, 'p/m/low', 'L1')
  expect(paired.map((p) => p.round)).toEqual([1])
  expect(unpaired).toBe(2)
  // A first invalid attempt is not final: the pair waits for its retry.
  expect(pairs([row('native', 'passed', 1), row('harness', 'invalid', null)], 'p/m/low', 'L1').paired).toEqual([])
})

const s = (passed: number, runs: number, cost: number): Side => ({ passed, errors: 0, runs, cost, seconds: 1, tokens: 1 })
test('the reading is fixed: success first, then a 20 % cost threshold', () => {
  expect(verdict(s(4, 4, 1), s(4, 4, 0.6), [{ native: s(4, 4, 1), harness: s(4, 4, 0.6) }])).toBe('harness cheaper at equal success: −40.0 %')
  expect(verdict(s(4, 4, 1), s(4, 4, 0.9), [{ native: s(4, 4, 1), harness: s(4, 4, 0.9) }])).toContain('within ±20 %')
  expect(verdict(s(4, 4, 1), s(3, 4, 0.5), [{ native: s(4, 4, 1), harness: s(3, 4, 0.5) }])).toContain('harness passes less')
  expect(verdict(s(2, 4, 1), s(3, 4, 1.5), [{ native: s(2, 4, 1), harness: s(3, 4, 1.5) }])).toContain('harness passes more')
  expect(verdict(s(3, 6, 1), s(3, 6, 1), [{ native: s(2, 3, 0.5), harness: s(3, 3, 0.5) }, { native: s(1, 3, 0.5), harness: s(0, 3, 0.5) }])).toContain('mixed')
  expect(verdict(s(0, 0, 0), s(0, 0, 0), [])).toBe('nothing measured')
})

test('a campaign renders, inherited tiers said as not run', () => {
  const matrix: Matrix = { format: 'termorcharness-ladder-matrix/1', providers: { p: { native: 'p@natif', harness: 'p@termorcharness', nativeFlags: [], harnessFlags: [], modelOption: '--model', effortOption: '--effort', effortField: 'e', models: [{ id: 'm', efforts: ['low', 'high'] }] } } }
  const protocol: Protocol = { version: 1, tiers: [{ id: 'L1', cases: ['a'], maxRunUsd: 1 }], rounds: { saturated: 1, discriminating: 3 }, inheritSaturation: true, maxCampaignUsd: 50, codexQuotaStopPercent: 90, providerErrorStreak: 3 }
  const markdown = report({ format: 'termorcharness-ladder/1', protocol, matrix, providers: ['p'], started: '2026-11-26T12:00:00Z', spentUsd: 1.5,
    stoppedProviders: {}, programs: { claude: { version: '2.1.332' }, codex: { version: null } },
    results: [row('native', 'passed', 1), row('harness', 'passed', 0.5)] })
  expect(markdown).toContain('| p/m/low | 1/1 | 1/1 | 1.0000 | 0.5000 | −50.0 %')
  expect(markdown).toContain('harness cheaper at equal success')
  expect(markdown).toContain('presumed saturated (low saturated it), not run')
  expect(side([], 'native').runs).toBe(0)
})
