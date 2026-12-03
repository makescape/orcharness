// Rules shared by the home runners of the task loop (runtime.ts, native-comparison.ts): which configurations a
// campaign plays, the termorcharness options of a configuration, what makes a run of a review configuration invalid,
// and which engine programs termorcharness would run. Pure functions except the probes; tested in runtime-rules.test.ts.

import { readdirSync, readFileSync } from 'node:fs'
import { basename } from 'node:path'

export type Arm = {
  id: string
  engine: string
  sdk: boolean
  context: boolean
  verify: boolean
  /** Review trigger pre-registered for a `verify` configuration (`always`, `on_failure`, `manual`). */
  review?: string
  /** `--workers`: spawn_task, plan_tasks, wait and result for the task (termorcharness engines only). */
  workers?: boolean
  /** `--user-rules`: the user's rule files, termorcharness's and the agent's own, as Codescape reads them. */
  userRules?: boolean
}

export type Run = {
  invalid: boolean
  turnErrors: unknown[]
  runtime?: { verifications?: number; reviews?: number; reviewSessions?: number; reviewTrigger?: string | null }
}

export const REVIEW_TRIGGERS = ['always', 'on_failure', 'manual']

/** Configurations of `provider` (`claude`, `codex`), or all of them; an unknown provider is an error, never "all". */
export function selectArms<T extends Arm>(arms: T[], provider: string | undefined): T[] {
  if (provider === undefined) return arms
  const chosen = arms.filter((arm) => arm.engine.startsWith(`${provider}@`))
  if (!chosen.length) throw new Error(`No configuration for provider ${provider}`)
  return chosen
}

/** The protocol's own consistency: a review trigger only with verify, always explicit with verify (the default
 * `on_failure` never reviews a run whose declared checks pass, so a review configuration would measure nothing),
 * workers only on an termorcharness engine. */
export function armProblems(arms: Arm[]): string[] {
  const problems: string[] = []
  for (const arm of arms) {
    if (arm.review !== undefined && !REVIEW_TRIGGERS.includes(arm.review)) problems.push(`${arm.id}: unknown review trigger ${arm.review}`)
    if (arm.review !== undefined && !arm.verify) problems.push(`${arm.id}: a review trigger needs verify`)
    if (arm.verify && arm.review === undefined) problems.push(`${arm.id}: verify needs an explicit review trigger`)
    if (arm.workers && !arm.engine.endsWith('@termorcharness')) problems.push(`${arm.id}: workers need an termorcharness engine`)
  }
  if (new Set(arms.map((arm) => arm.id)).size !== arms.length) problems.push('configuration ids are not unique')
  return problems
}

/** The review policy file of a trigger, in the campaign directory: `--review-config` takes a path, not inline JSON. */
export const reviewFile = (data: string, trigger: string) => `${data}/review-${trigger}.json`
export const reviewPolicy = (trigger: string) => JSON.stringify({ trigger }) + '\n'

/** termorcharness options of a configuration: its flags, its review policy (a file of the campaign directory
 * `data`, written by the runner with `reviewPolicy`), its workers. */
export function armArgs(arm: Arm, data: string): string[] {
  const args = ['--flag', `claude.sdk=${arm.sdk ? 'on' : 'off'}`, '--flag', `runtime.context=${arm.context ? 'on' : 'off'}`,
    '--flag', `runtime.verify=${arm.verify ? 'on' : 'off'}`]
  if (arm.review !== undefined) args.push('--review-config', reviewFile(data, arm.review))
  if (arm.workers) args.push('--workers')
  if (arm.userRules) args.push('--user-rules')
  return args
}

/** Why a run measured nothing of its configuration: invalid or failed turn, or, for a review configuration, a
 * trigger other than the registered one journaled, no reviewer session at all, or a verified candidate without
 * its reviewer session (a refused reviewer journals none). `null` when the run counts. */
export function runProblem(arm: Arm, run: Run): string | null {
  if (run.invalid) return 'invalid run'
  if (run.turnErrors.length) return 'turn error'
  if (arm.review === undefined) return null
  const runtime = run.runtime
  if (!runtime || typeof runtime.reviewSessions !== 'number') return 'no review record (termorcharness older than the reviewSessions field)'
  if (runtime.reviewTrigger !== arm.review) return `review trigger ${runtime.reviewTrigger ?? 'none'} journaled, ${arm.review} registered`
  const verifications = runtime.verifications ?? runtime.reviews ?? 0
  if (runtime.reviewSessions === 0) return 'review configuration without any reviewer session'
  if (arm.review === 'always' && runtime.reviewSessions < verifications) return `${verifications} verification(s) but ${runtime.reviewSessions} reviewer session(s)`
  return null
}

export type Programs = {
  claude: { path: string | null; version: string | null; status?: string | null; locallyValidated?: boolean }
  codex: { path: string | null; version: string | null; status?: string | null; locallyValidated?: boolean }
  claudeSdk?: { path: string | null }
}

/** How long a probe (a status command) may take before it is killed: a synchronous spawn holds back even a runner's
 * SIGTERM handler, so a probe that hangs would keep a stopped runner alive. */
export const PROBE_MS = 10_000

/** Every live process of a session (`/proc/<pid>/stat`, field 6), the bench's own process groups and the engines'
 * alike. */
export function sessionPids(sid: number): number[] {
  const out: number[] = []
  for (const entry of readdirSync('/proc')) {
    if (!/^\d+$/.test(entry)) continue
    try {
      const stat = readFileSync(`/proc/${entry}/stat`, 'utf8')
      const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ')
      // A zombie has ended: it runs and spends nothing, only its parent has yet to read its status.
      if (Number(fields[3]) === sid && fields[0] !== 'Z') out.push(Number(entry))
    } catch { /* gone */ }
  }
  return out
}

/** Kills every process of a session: no group of it (a bridge's, an engine's) outlives the run. */
export function killSession(sid: number, signal: NodeJS.Signals = 'SIGKILL') {
  for (const pid of sessionPids(sid)) try { process.kill(pid, signal) } catch { /* gone */ }
}

/** A probe: `cmd` run with `PROBE_MS` as its deadline, in a session of its own (`setsid` runs it in place: its pid is
 * the session's). That session is killed whole when the probe returns, whatever its end: nothing it started outlives
 * it. Past its deadline it answers nothing: `code` null, no output, `err` saying so (a refusal for its caller, which
 * reads `out` only after a zero `code`). */
export function probe(cmd: string[], options: { cwd?: string; env?: Record<string, string> }): { code: number | null; out: string; err: string } {
  const r = Bun.spawnSync(['setsid', ...cmd], { ...options, timeout: PROBE_MS, killSignal: 'SIGKILL' })
  for (let i = 0; i < 20 && sessionPids(r.pid).length; i++) killSession(r.pid)
  const decode = (b: Uint8Array | undefined) => new TextDecoder().decode(b ?? new Uint8Array())
  if (r.exitedDueToTimeout || r.exitCode === null) {
    return { code: null, out: '', err: `${basename(cmd[0]!)} ${cmd.slice(1).filter((a) => !a.startsWith('/')).join(' ')} gave no answer within ${PROBE_MS / 1000} s` }
  }
  return { code: r.exitCode, out: decode(r.stdout), err: decode(r.stderr) }
}

/** What termorcharness says it would run (`termorcharness programs --json`), never looked up again here; `env`
 * replaces this process's environment for the probe (the pilot's allowed one). Past `PROBE_MS` it is refused. On
 * Linux it is a `probe` (its session killed with it); elsewhere (`platform`: macOS, where the home runners also
 * measure) a direct timed call, since a probe needs setsid and /proc. */
export function programs(binary: string, data: string, env?: Record<string, string>, platform: string = process.platform): Programs {
  const cmd = [binary, 'programs', '--json', '--data', data]
  const options = env ? { env } : {}
  const direct = () => {
    const d = Bun.spawnSync(cmd, { ...options, timeout: PROBE_MS, killSignal: 'SIGKILL' })
    return { code: d.exitedDueToTimeout ? null : d.exitCode, out: d.stdout.toString(), err: d.stderr.toString() }
  }
  const r = platform === 'linux' ? probe(cmd, options) : direct()
  if (r.code === null) throw new Error(`termorcharness programs gave no answer within ${PROBE_MS / 1000} s`)
  if (r.code !== 0) throw new Error(`termorcharness programs failed: ${r.err}`)
  const parsed = JSON.parse(r.out)
  if (parsed.format !== 'termorcharness-programs/1') throw new Error('termorcharness programs: unknown format')
  return parsed
}

/** Engine programs that changed since the campaign's start (a Claude Code that updated itself). */
export function programChanges(recorded: Programs, now: Programs, engines: string[]): string[] {
  return engines.filter((engine) => {
    const key = engine === 'claude' ? 'claude' : 'codex'
    return recorded[key].path !== now[key].path || recorded[key].version !== now[key].version
  }).map((engine) => {
    const key = engine === 'claude' ? 'claude' : 'codex'
    return `${engine}: ${recorded[key].version} (${recorded[key].path}) at the start, ${now[key].version} (${now[key].path}) now`
  })
}
