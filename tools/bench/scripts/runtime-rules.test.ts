import { expect, test } from 'bun:test'
import runtime from '../runtime/protocol.json'
import native from '../native-comparison/protocol.json'
import { armArgs, armProblems, programChanges, reviewPolicy, runProblem, selectArms, type Arm, type Programs } from './runtime-rules'

const review: Arm = { id: 'claude-D', engine: 'claude@termorcharness', sdk: true, context: true, verify: true, review: 'always' }
const run = (runtime?: object) => ({ invalid: false, turnErrors: [], runtime })

test('both protocols pre-register an explicit review trigger and stay consistent', () => {
  expect(armProblems(runtime.arms as Arm[])).toEqual([])
  expect(armProblems(native.arms as Arm[])).toEqual([])
  for (const arm of [...runtime.arms, ...native.arms] as Arm[]) if (arm.verify) expect(arm.review).toBe('always')
  // The default trigger (on_failure) never reviews a run whose checks pass: verify without a trigger is refused.
  expect(armProblems([{ ...review, review: undefined }])).toEqual(['claude-D: verify needs an explicit review trigger'])
  expect(armProblems([{ ...review, verify: false }])[0]).toContain('needs verify')
  expect(armProblems([{ id: 'n', engine: 'claude@natif', sdk: false, context: false, verify: false, workers: true }])[0]).toContain('termorcharness engine')
})

test('Claude-only selection keeps every Claude configuration, workers included, and none of Codex', () => {
  const claude = selectArms(runtime.arms as Arm[], 'claude')
  expect(claude.map((a) => a.id)).toEqual(['claude-A', 'claude-B', 'claude-C', 'claude-D', 'claude-E'])
  expect(selectArms(runtime.arms as Arm[], 'codex').map((a) => a.id)).toEqual(['codex-A', 'codex-B', 'codex-C'])
  expect(selectArms(runtime.arms as Arm[], undefined)).toHaveLength(runtime.arms.length)
  expect(() => selectArms(runtime.arms as Arm[], 'opencode')).toThrow('No configuration')
})

test('a configuration becomes termorcharness options: flags, explicit review policy, workers', () => {
  // --review-config takes a file (measured: inline JSON is read as a missing path and the turn fails).
  expect(armArgs(review, '/d')).toEqual(['--flag', 'claude.sdk=on', '--flag', 'runtime.context=on', '--flag', 'runtime.verify=on',
    '--review-config', '/d/review-always.json'])
  expect(JSON.parse(reviewPolicy('always'))).toEqual({ trigger: 'always' })
  const workers = (runtime.arms as Arm[]).find((a) => a.id === 'claude-E')!
  expect(armArgs(workers, '/d')).toContain('--workers')
  expect(armArgs(workers, '/d')).toContain('runtime.verify=off')
  expect(armArgs((runtime.arms as Arm[])[0]!, '/d')).not.toContain('--review-config')
})

test('a review configuration in which no reviewer session ran is invalid, not a score', () => {
  expect(runProblem(review, run({ verifications: 1, reviewSessions: 1, reviewTrigger: 'always' }))).toBeNull()
  expect(runProblem(review, run({ verifications: 0, reviewSessions: 0, reviewTrigger: 'always' }))).toContain('without any reviewer session')
  expect(runProblem(review, run({ verifications: 2, reviewSessions: 1, reviewTrigger: 'always' }))).toContain('2 verification(s) but 1')
  expect(runProblem(review, run({ verifications: 1, reviewSessions: 1, reviewTrigger: 'on_failure' }))).toContain('on_failure journaled')
  expect(runProblem(review, run({ reviews: 1 }))).toContain('no review record')
  // Without a review policy only validity and turn errors count.
  const plain: Arm = { ...review, verify: false, review: undefined }
  expect(runProblem(plain, run())).toBeNull()
  expect(runProblem(plain, { invalid: false, turnErrors: ['timeout'] })).toBe('turn error')
})

test('a program that changed during the campaign is named', () => {
  const at = (version: string): Programs => ({ claude: { path: '/c', version }, codex: { path: '/x', version: '0.167.1' } })
  expect(programChanges(at('2.1.322'), at('2.1.322'), ['claude'])).toEqual([])
  expect(programChanges(at('2.1.322'), at('2.1.323'), ['claude'])[0]).toContain('2.1.322 (/c) at the start, 2.1.323 (/c) now')
  expect(programChanges(at('2.1.322'), at('2.1.323'), ['codex'])).toEqual([])
})
