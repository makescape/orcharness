import { expect, test } from 'bun:test'
import { report, validate, type Campaign } from './native-report'

function campaign(): Campaign {
  return { format: 'termorcharness-native-comparison/1', pilot: false,
    protocol: { repeat: 1, caseNames: ['bug'], model: 'model', effort: 'low', arms: [{ id: 'native' }, { id: 'sdk' }] },
    results: ['native', 'sdk'].map(arm => ({ case: 'bug', arm, repeat: 1, exit: 0, auditExit: 0, record: { runs: [{
      passed: true, invalid: false, turnErrors: [], models: ['model'], tokens: 100, seconds: 1,
      costUsd: arm === 'native' ? 1 : 0.5, runtime: { reviews: 0, corrections: 0, completion: null },
    }] } })) }
}
test('refuses incomplete campaigns, duplicate runs and failed measurement', () => {
  const missing = campaign(); missing.results.pop(); expect(() => validate(missing)).toThrow('Incomplete')
  const duplicate = campaign(); duplicate.results[1] = duplicate.results[0]!; expect(() => validate(duplicate)).toThrow('duplicate')
  const invalid = campaign(); invalid.results[1]!.auditExit = 1; expect(() => validate(invalid)).toThrow('Invalid')
  const unknown = campaign(); unknown.results[1]!.record!.runs[0]!.costUsd = null as unknown as number; expect(() => validate(unknown)).toThrow('costUsd')
  const wrongModel = campaign(); wrongModel.results[1]!.record!.runs[0]!.models = ['cheaper-model']; expect(() => validate(wrongModel)).toThrow('model')
  const failedTurn = campaign(); failedTurn.results[1]!.record!.runs[0]!.turnErrors = ['timeout']; expect(() => validate(failedTurn)).toThrow('Invalid')
})
test('retains failures and their cost; a cheap failure cannot win', () => {
  const c = campaign(); c.results[1]!.record!.runs[0]!.passed = false
  const text = report(c)
  expect(text).toContain('aucune réussite')
  expect(text).toContain('non démontré')
})
test('a pilot cannot prove a confirmatory win', () => {
  const c = campaign(); c.pilot = true
  expect(report(c)).toContain('non démontré')
  c.pilot = false
  expect(report(c)).toContain('atteint sur ce corpus')
})

test('medium campaigns require effort recorded by the actual CLI run', () => {
  const c = campaign(); c.protocol.version = 3; c.protocol.effort = 'medium'
  expect(() => validate(c)).toThrow('effort')
  for (const result of c.results) result.record!.claudeEffort = 'medium'
  expect(() => validate(c)).not.toThrow()
})

test('protocol 4: a review configuration without its reviewer session is invalid, never a score', () => {
  const c = campaign(); c.protocol.version = 4; c.protocol.effort = 'medium'
  c.protocol.arms[1] = { id: 'sdk', engine: 'claude@termorcharness', sdk: true, context: true, verify: true, review: 'always' }
  for (const result of c.results) result.record!.claudeEffort = 'medium'
  const runtime = c.results[1]!.record!.runs[0]!.runtime
  Object.assign(runtime, { verifications: 1, reviewSessions: 0, reviewTrigger: 'always' })
  expect(() => validate(c)).toThrow('without any reviewer session')
  Object.assign(runtime, { reviewSessions: 1 })
  expect(() => validate(c)).not.toThrow()
})
