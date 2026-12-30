import { expect, test } from 'bun:test'
import protocol from '../memory/protocol.json'
import { ARMS, decide, jobs, protocolProblems, runProblem, type ArmId, type Protocol, type Result } from './memory-rules'

const rules = protocol as Protocol
const findable = ['generated', 'test-command']
type Cell = { passes: number; tokens?: number; actions?: number }

/** A whole campaign: every case passes 5 of 5 at 1000 tokens and 10 actions, unless `cells` says otherwise. */
function campaign(cells: Record<string, Partial<Record<ArmId, Cell>>>): Result[] {
  return jobs(rules).map((job) => {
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
  const all = jobs(rules)
  expect(all).toHaveLength(60)
  expect(new Set(all.map((job) => `${job.repeat}|${job.case}|${job.arm}`)).size).toBe(60)
  const first = all.filter((_, at) => at % 3 === 0)
  for (const arm of ARMS) expect(first.filter((job) => job.arm === arm).length).toBeGreaterThanOrEqual(6)
  expect(protocolProblems({ ...rules, arms: ['without', 'notes'] })).toHaveLength(1)
  expect(protocolProblems({ ...rules, harnessFlags: ['memory.notes=on'] })).toHaveLength(1)
})

test('a run counts only if its note was given, or not, as its arm says', () => {
  const run = { invalid: false, passed: false, turnErrors: [], tokens: 10, actions: 1 }
  expect(runProblem('notes', run, 1)).toBeNull()
  expect(runProblem('without', run, 0)).toBeNull()
  expect(runProblem('notes', run, 0)).toContain('not given')
  expect(runProblem('rules', run, 1)).toContain('was given')
  expect(runProblem('without', { ...run, invalid: true }, 0)).toBe('invalid run')
  expect(runProblem('without', { ...run, turnErrors: ['x'] }, 0)).toBe('turn error')
  expect(runProblem('without', { ...run, tokens: null }, 0)).toBe('no token count')
  expect(runProblem('without', undefined, 0)).toBe('no bench record')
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
