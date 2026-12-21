import { expect, test } from 'bun:test'
import runtime from '../runtime/protocol.json'
import native from '../native-comparison/protocol.json'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { armArgs, armProblems, programChanges, probe, programs, PROBE_MS, reviewPolicy, runProblem, selectArms, type Arm, type Programs } from './runtime-rules'

const review: Arm = { id: 'claude-D', engine: 'claude@orcharness', sdk: true, context: true, verify: true, review: 'always' }
const run = (runtime?: object) => ({ invalid: false, turnErrors: [], runtime })

test('both protocols pre-register an explicit review trigger and stay consistent', () => {
  expect(armProblems(runtime.arms as Arm[])).toEqual([])
  expect(armProblems(native.arms as Arm[])).toEqual([])
  for (const arm of [...runtime.arms, ...native.arms] as Arm[]) if (arm.verify) expect(arm.review).toBe('always')
  // The default trigger (on_failure) never reviews a run whose checks pass: verify without a trigger is refused.
  expect(armProblems([{ ...review, review: undefined }])).toEqual(['claude-D: verify needs an explicit review trigger'])
  expect(armProblems([{ ...review, verify: false }])[0]).toContain('needs verify')
  expect(armProblems([{ id: 'n', engine: 'claude@natif', sdk: false, context: false, verify: false, workers: true }])[0]).toContain('orcharness engine')
})

test('Claude-only selection keeps every Claude configuration, workers included, and none of Codex', () => {
  const claude = selectArms(runtime.arms as Arm[], 'claude')
  expect(claude.map((a) => a.id)).toEqual(['claude-A', 'claude-B', 'claude-C', 'claude-D', 'claude-E'])
  expect(selectArms(runtime.arms as Arm[], 'codex').map((a) => a.id)).toEqual(['codex-A', 'codex-B', 'codex-C'])
  expect(selectArms(runtime.arms as Arm[], undefined)).toHaveLength(runtime.arms.length)
  expect(() => selectArms(runtime.arms as Arm[], 'opencode')).toThrow('No configuration')
})

test('a configuration becomes orcharness options: flags, explicit review policy, workers', () => {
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

// A session is listed through /proc and started with setsid: the session test runs on Linux only (skipped elsewhere).
test.skipIf(process.platform !== 'linux')('orcharness-kernel programs runs as a probe (Linux only: setsid and /proc): its session goes with it, at its deadline or after a clean exit', () => {
  const dir = mkdtempSync(join(tmpdir(), 'runtime-programs-'))
  const mark = `${30 + Math.random()}`
  const gone = () => Bun.spawnSync(['pgrep', '-f', `sleep ${mark}`]).exitCode === 1
  try {
    // Round 19's case: `orcharness-kernel programs --json` had no deadline; a hung one held the runner before its preflight.
    // Round 20's: programs() ran it outside a session of its own, so the child it forked outlived the kill.
    writeFileSync(join(dir, 'orcharness'), `#!/bin/sh\nsleep ${mark} &\nexec sleep ${mark}\n`, { mode: 0o755 })
    const started = Date.now()
    expect(() => programs(join(dir, 'orcharness'), dir)).toThrow(`orcharness-kernel programs gave no answer within ${PROBE_MS / 1000} s`)
    expect(Date.now() - started).toBeLessThan(PROBE_MS + 5000)
    expect(gone()).toBe(true)
    // A probe that answers and exits 0 after forking a child that closed its outputs: that child goes too.
    const answer = JSON.stringify({ format: 'orcharness-programs/1', claude: { path: null, version: null }, codex: { path: null, version: null } })
    writeFileSync(join(dir, 'orcharness'), `#!/bin/sh\nsleep ${mark} </dev/null >/dev/null 2>&1 &\necho '${answer}'\n`, { mode: 0o755 })
    expect(programs(join(dir, 'orcharness'), dir)).toEqual(JSON.parse(answer))
    expect(gone()).toBe(true)
    writeFileSync(join(dir, 'probe'), `#!/bin/sh\nsleep ${mark} </dev/null >/dev/null 2>&1 &\necho ok\n`, { mode: 0o755 })
    expect(probe([join(dir, 'probe')], { cwd: dir })).toEqual({ code: 0, out: 'ok\n', err: '' })
    expect(gone()).toBe(true)
  } finally {
    Bun.spawnSync(['pkill', '-f', `sleep ${mark}`])
    rmSync(dir, { recursive: true, force: true })
  }
}, 30_000)

test('orcharness-kernel programs outside Linux is a direct timed call, without setsid', () => {
  const dir = mkdtempSync(join(tmpdir(), 'runtime-programs-'))
  const mark = `${30 + Math.random()}`
  try {
    // Round 21's case: macOS has neither setsid nor /proc, and the home runners measure there too. A PATH without
    // setsid stands for it: the Linux probe cannot start, the direct call answers.
    const answer = { format: 'orcharness-programs/1', claude: { path: null, version: null }, codex: { path: null, version: null } }
    writeFileSync(join(dir, 'orcharness'), `#!/bin/sh\necho '${JSON.stringify(answer)}'\n`, { mode: 0o755 })
    const env = { PATH: join(dir, 'empty') }
    expect(programs(join(dir, 'orcharness'), dir, env, 'darwin')).toEqual(answer)
    expect(() => programs(join(dir, 'orcharness'), dir, env, 'linux')).toThrow()
    // Round 22's case: an answer at once stayed green without the deadline. A witness that hangs is refused at it.
    writeFileSync(join(dir, 'orcharness'), `#!/bin/sh\nexec /bin/sleep ${mark}\n`, { mode: 0o755 })
    const started = Date.now()
    expect(() => programs(join(dir, 'orcharness'), dir, env, 'darwin')).toThrow(`orcharness-kernel programs gave no answer within ${PROBE_MS / 1000} s`)
    expect(Date.now() - started).toBeGreaterThanOrEqual(PROBE_MS - 250)
    expect(Date.now() - started).toBeLessThan(PROBE_MS + 5000)
  } finally {
    Bun.spawnSync(['pkill', '-f', `sleep ${mark}`])
    rmSync(dir, { recursive: true, force: true })
  }
}, 40_000)
