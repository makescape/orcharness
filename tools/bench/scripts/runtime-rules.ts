// Rules shared by the home runners of the task loop (runtime.ts, native-comparison.ts): which configurations a
// campaign plays, the termorcharness options of a configuration, what makes a run of a review configuration invalid,
// and which engine programs termorcharness would run. Pure functions except `programs`; tested in runtime-rules.test.ts.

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

/** What termorcharness says it would run (`termorcharness programs --json`), never looked up again here. */
export function programs(binary: string, data: string): Programs {
  const probe = Bun.spawnSync([binary, 'programs', '--json', '--data', data])
  if (probe.exitCode !== 0) throw new Error(`termorcharness programs failed: ${new TextDecoder().decode(probe.stderr)}`)
  const parsed = JSON.parse(new TextDecoder().decode(probe.stdout))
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
