import { expect, test } from 'bun:test'
import protocol from '../memory/protocol.json'
import { decide, delivered, jobs, joined, protocolProblems, runProblem, withFact, type ArmId, type Protocol, type Result } from './memory-rules'

const rules = protocol as Protocol
const findable = ['generated', 'test-command']
type Cell = { passes: number; tokens?: number; actions?: number }

/** A whole campaign: every case passes 5 of 5 at 1000 tokens and 10 actions, unless `cells` says otherwise. */
function campaign(cells: Record<string, Partial<Record<ArmId, Cell>>>, played = rules): Result[] {
  return jobs(played).map((job) => {
    const cell = cells[job.case]?.[job.arm] ?? { passes: 5 }
    return { ...job, passed: job.repeat <= cell.passes, tokens: cell.tokens ?? 1000, actions: cell.actions ?? 10 }
  })
}
const hidden = (without: number, notes: number, agents = 5) => ({
  rounding: { without: { passes: without }, notes: { passes: notes }, rules: { passes: agents } },
  naming: { without: { passes: without }, notes: { passes: notes }, rules: { passes: agents } },
})
const cost = (notes: Omit<Cell, 'passes'>) => ({
  generated: { notes: { passes: 5, ...notes } }, 'test-command': { notes: { passes: 5, ...notes } },
})
const verdict = (cells: Parameters<typeof campaign>[0]) => decide(rules, findable, campaign(cells)).verdict

test('the protocol is consistent and plays each arm of each case five times, none always first', () => {
  expect(protocolProblems(rules)).toEqual([])
  expect(protocolProblems({ ...rules, repeat: 2 })).toEqual([])
  for (const repeat of [0, 1.5, Infinity]) expect(protocolProblems({ ...rules, repeat })).toHaveLength(1)
  const all = jobs(rules)
  expect(all).toHaveLength(60)
  expect(new Set(all.map((job) => `${job.repeat}|${job.case}|${job.arm}`)).size).toBe(60)
  const first = all.filter((_, at) => at % 3 === 0)
  for (const arm of rules.arms) expect(first.filter((job) => job.arm === arm).length).toBeGreaterThanOrEqual(6)
  expect(protocolProblems({ ...rules, arms: ['without', 'notes'] })).toHaveLength(1)
  expect(protocolProblems({ ...rules, harnessFlags: ['memory.notes=on'] })).toHaveLength(1)
  for (const { arms } of Object.values(rules.harnesses!)) expect(protocolProblems({ ...rules, arms })).toEqual([])
  expect(jobs({ ...rules, arms: rules.harnesses!.bash!.arms })).toHaveLength(80)
  expect(protocolProblems({ ...rules, arms: ['without', 'full'] })).toEqual([])
  expect(protocolProblems({ ...rules, arms: ['without', 'notes', 'full'] })).toEqual([])
  expect(protocolProblems({ ...rules, arms: ['without', 'notes'] })).toHaveLength(1)
  expect(protocolProblems({ ...rules, arms: ['notes', 'rules', 'full'] })).toHaveLength(1)
  expect(protocolProblems({ ...rules, arms: ['without', 'full', 'full'] })).toHaveLength(1)
})

test('a run counts only if its note was given, or not, as its arm says', () => {
  const run = { invalid: false, passed: false, turnErrors: [], tokens: 10, actions: 1 }
  expect(runProblem('notes', run, 1)).toBeNull()
  expect(runProblem('without', run, 0)).toBeNull()
  expect(runProblem('notes', run, 0)).toContain('not given')
  expect(runProblem('rules', run, 1)).toContain('was given')
  expect(runProblem('without', { ...run, invalid: true }, 0)).toBe('invalid run')
  // A turn that began and used tokens is a failure, never a run to play again.
  expect(runProblem('without', { ...run, turnErrors: ['timeout'] }, 0)).toBeNull()
  expect(delivered({ ...run, passed: true, turnErrors: ['timeout'] })).toBe(false)
  expect(delivered({ ...run, passed: true })).toBe(true)
  expect(runProblem('without', { ...run, tokens: null, turnErrors: ['timeout'] }, 0)).toBe('turn error before any token')
  expect(runProblem('without', { ...run, tokens: null }, 0)).toBe('no token count')
  expect(runProblem('without', undefined, 0)).toBe('no bench record')
  expect(runProblem('full', run, 1)).toBeNull()
  expect(runProblem('full', run, 0)).toContain('not given')
  expect(runProblem('full', run, 1, 3)).toBe('3 notes were not given')
})

test('hidden facts applied with the notes only open the gate, at the exact thresholds', () => {
  expect(verdict(hidden(1, 4))).toBe('go')
  expect(verdict(hidden(2, 4))).toBe('stop')
  expect(verdict(hidden(0, 3))).toBe('stop')
  // One of the two cases is not enough.
  expect(verdict({ ...hidden(0, 5), naming: { without: { passes: 5 } } })).toBe('stop')
})

test('a saving on findable facts opens it, unless the other measure grows as much', () => {
  expect(verdict(cost({ tokens: 900 }))).toBe('go')
  expect(verdict(cost({ tokens: 901 }))).toBe('stop')
  expect(verdict(cost({ actions: 9 }))).toBe('go')
  expect(verdict(cost({ actions: 5, tokens: 1100 }))).toBe('stop')
  expect(verdict({})).toBe('stop')
})

test('a harm closes it whatever the gain', () => {
  expect(verdict({ ...hidden(0, 5), generated: { notes: { passes: 4 } } })).toBe('go')
  expect(verdict({ ...hidden(0, 5), generated: { notes: { passes: 3 } } })).toBe('stop')
  expect(verdict({ ...cost({ tokens: 500 }), naming: { notes: { passes: 4 } } })).toBe('stop')
})

test('notes that do worse than the same words in AGENTS.md close it', () => {
  const behind = (passes: number) => ({ ...hidden(0, 4), 'test-command': { without: { passes }, notes: { passes } } })
  expect(verdict(behind(5))).toBe('go')
  expect(verdict(behind(4))).toBe('stop')
})

test('an incomplete campaign has no verdict', () => {
  const results = campaign(hidden(0, 5)).slice(1)
  const said = decide(rules, findable, results)
  expect(said.verdict).toBe('incomplete')
  expect(said.reasons[0]).toContain('rounding/without')
})

const withFull: Protocol = { ...rules, arms: ['without', 'full'] }
const full = (cells: Parameters<typeof campaign>[0], played = withFull) => decide(played, findable, campaign(cells, played))
const drowned = (passes: number) => ({ rounding: { without: { passes: 0 }, full: { passes } } })
const dear = (tokens: number) => ({ generated: { full: { passes: 5, tokens } }, 'test-command': { full: { passes: 5, tokens } } })

test('a full memory harms when it drowns a hidden fact, loses a findable one or costs as much as a gain is worth', () => {
  expect(full(drowned(4)).full!.verdict).toBe('harmless')
  expect(full(drowned(3)).full!.verdict).toBe('harmful')
  expect(full({ generated: { full: { passes: 4 } } }).full!.verdict).toBe('harmless')
  expect(full({ generated: { full: { passes: 3 } } }).full!.verdict).toBe('harmful')
  expect(full(dear(1099)).full!.verdict).toBe('harmless')
  expect(full(dear(1100)).full!.verdict).toBe('harmful')
  expect(full({ ...drowned(2), ...dear(1500) }).full!.reasons).toHaveLength(2)
})

test('repeat changes completeness but the thresholds are always per five runs', () => {
  const played = { ...withFull, cases: ['generated'], repeat: 10 }
  const runs = (passes: number) => campaign({ generated: { without: { passes: 10 }, full: { passes } } }, played)
  expect(decide(played, findable, runs(8)).full!.verdict).toBe('harmless')
  expect(decide(played, findable, runs(6)).full!.verdict).toBe('harmful')
  expect(decide(played, findable, runs(8).slice(1)).full!.verdict).toBe('incomplete')
  const fifteen = { ...played, repeat: 15, arms: rules.harnesses!.bash!.arms }
  const loss = (passes: number) => full({ generated: {
    without: { passes: 11 }, full: { passes }, notes: { passes, tokens: 800 },
  } }, fifteen)
  expect(loss(5).full!.verdict).toBe('harmful')
  expect(loss(5).verdict).toBe('stop')
  expect(loss(6).full!.verdict).toBe('harmless')
  expect(loss(6).verdict).toBe('go')
  const ten = { ...rules, cases: ['rounding'], repeat: 10 }
  expect(decide(ten, findable, campaign(hidden(2, 8, 10), ten)).verdict).toBe('go')
  expect(decide(ten, findable, campaign(hidden(0, 7, 7), ten)).verdict).toBe('stop')
  const more = { ...ten, repeat: 25 }
  expect(decide(more, findable, campaign(hidden(8, 23, 23), more)).verdict).toBe('go')
  const behind = { ...more, cases: ['generated'] }
  const cells = { generated: { without: { passes: 8 }, notes: { passes: 8, tokens: 800 }, rules: { passes: 23 } } }
  expect(decide(behind, findable, campaign(cells, behind)).reasons).toEqual(['AGENTS.md does it better: 3 more passes'])
})

test('a hidden-only supplement has no cost comparison, unlike a findable case with no passes', () => {
  const played = { ...withFull, cases: ['rounding'] }
  expect(full({}, played).full).toEqual({ verdict: 'harmless', reasons: ['the hidden facts are applied'] })
  expect(full(drowned(3), played).full!.verdict).toBe('harmful')
  const failed = full({ generated: { without: { passes: 0 }, full: { passes: 0 } } })
  expect(failed.full!.verdict).toBe('harmful')
  expect(failed.full!.reasons.join()).toContain('no run passed')
})

test('the verdict of a full memory and that of the notes do not touch each other', () => {
  expect(full({}).verdict).toBe('unplayed')
  const three: Protocol = { ...rules, arms: ['without', 'notes', 'full'] }
  expect([full(hidden(0, 5), three).verdict, full(hidden(0, 5), three).full!.verdict]).toEqual(['unplayed', 'harmless'])
  const all: Protocol = { ...rules, arms: rules.harnesses!.bash!.arms }
  const said = full({ ...hidden(0, 5), ...dear(1500) }, all)
  expect([said.verdict, said.full!.verdict]).toEqual(['go', 'harmful'])
  expect(decide(all, findable, campaign({}, all).slice(1)).full!.verdict).toBe('incomplete')
  // A campaign from before the arm says what it said.
  expect(decide(rules, findable, campaign(hidden(0, 5))).full).toBeUndefined()
})

test('the fact is neither the first nor the last of a full memory', () => {
  expect(withFact(['a', 'b', 'c', 'd'], 'fact')).toEqual(['a', 'b', 'fact', 'c', 'd'])
})

test('a cost is counted case by case: a failure of the dearer case hides nothing', () => {
  // Each case costs 20 % more. One median over both said 20 % less, and harmless, because one run of `generated` failed.
  const dearer = { generated: { without: { passes: 5, tokens: 60000 }, full: { passes: 4, tokens: 72000 } },
    'test-command': { without: { passes: 5, tokens: 30000 }, full: { passes: 5, tokens: 36000 } } }
  const said = full({ ...hidden(0, 5), rounding: { without: { passes: 0 }, full: { passes: 5 } }, naming: { without: { passes: 0 }, full: { passes: 5 } }, ...dearer })
  expect(said.changes.full!.tokens).toBeCloseTo(0.2)
  expect(said.full!.verdict).toBe('harmful')
  // One weight per case, whatever their sizes: 30 % more and 12 % less are 9 % more.
  const apart = full({ generated: { full: { passes: 5, tokens: 1300 } }, 'test-command': { full: { passes: 5, tokens: 880 } } })
  expect(apart.changes.full!.tokens).toBeCloseTo(0.09)
  expect(apart.full!.verdict).toBe('harmless')
})

test('a supplement joins the runs of its cases, and the rule asks the same share of them', () => {
  const base = { provider: 'claude', harness: 'bash', facts: { generated: 1, 'test-command': 2 }, protocol: withFull, results: campaign({}, withFull) }
  const more = (cells: Parameters<typeof campaign>[0], facts: unknown = { 'test-command': 2 }) => {
    const protocol = { ...withFull, cases: ['test-command'], repeat: 10 }
    return { ...base, facts, protocol, results: campaign(cells, protocol) }
  }
  const costly = joined(base, more({ 'test-command': { full: { passes: 10, tokens: 1300 } } }))
  const said = decide(withFull, findable, costly.results)
  // 5 runs at 1000 and 10 at 1300, against 1000; `generated` weighs as much with its 5.
  expect(said.changes.full!.tokens).toBeCloseTo(0.1)
  expect(said.full!.verdict).toBe('harmful')
  // 2 of 5 fewer passes are 6 of 15.
  const lost = (passes: number) => decide(withFull, findable, joined(base, more({ 'test-command': { without: { passes: 10 }, full: { passes } } })).results)
  expect(lost(5).full!.verdict).toBe('harmless')
  expect(lost(4).full!.reasons.join()).toContain('fewer passes with a full memory: test-command')
  expect(() => joined(base, more({}, { 'test-command': 3 }))).toThrow('another fact')
  expect(() => joined(base, { ...more({}), harness: 'kernel' })).toThrow('another harness')
})
