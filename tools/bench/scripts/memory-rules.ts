// Rules of the memory campaign (memory.ts): the order of the runs, what makes one count, and the decision fixed in
// tools/bench/memory/README.md before the first run. Pure functions, tested in memory-rules.test.ts.

export const ARMS = ['without', 'notes', 'rules', 'full'] as const
export type ArmId = (typeof ARMS)[number]
export type Rule = {
  /** Passes that `notes` needs on each hidden case. */
  hiddenPassesWithNotes: number
  /** Passes that it needs beyond `without` there. */
  hiddenPassesGained: number
  /** Passes that it may lose on a findable case. */
  findablePassesLost: number
  /** Share of the tokens or actions that it must save on the findable ones, and may not add. */
  findableSaving: number
  /** Passes behind `rules`, over every case, that close the gate. */
  passesBehindRules: number
  /** Share of the tokens of `without` that a full memory may not add on the findable cases. Absent from the campaigns
   * played before the arm `full`, which have none. */
  fullTokensAdded?: number
}
export type Protocol = {
  format: string
  repeat: number
  cases: string[]
  /** Those a campaign played, once it is recorded. */
  arms: ArmId[]
  /** The arms each harness plays when none is named. */
  harnesses?: Record<string, { arms: ArmId[] }>
  providers: Record<string, { engine: string; flags: string[] }>
  harnessFlags: string[]
  turnTimeout: number
  budgetTokens: number
  rule: Rule
}
export type Job = { repeat: number; case: string; arm: ArmId }
export type Result = Job & { passed: boolean; tokens: number; actions: number }
/** One run of a bench record (`orcharness-kernel-bench/1`). */
export type BenchRun = { invalid: boolean; passed: boolean; turnErrors: unknown[]; tokens: number | null; actions: number }

/** The pass thresholds in the README are per five runs, even for a supplement. */
const BASELINE = 5

export function protocolProblems(protocol: Protocol): string[] {
  const found: string[] = []
  if (protocol.format !== 'orcharness-memory-protocol/1') found.push(`unknown format ${protocol.format}`)
  const { arms } = protocol
  const has = (arm: ArmId) => arms.includes(arm)
  if (new Set(arms).size !== arms.length || arms.some((arm) => !ARMS.includes(arm))) found.push(`the arms are ${ARMS.join(', ')}`)
  // `notes` is decided against both others, `full` against `without`.
  if (!has('without') || !((has('notes') && has('rules')) || has('full'))) {
    found.push('a verdict needs without, notes and rules, or without and full')
  }
  if (has('full') && !(protocol.rule.fullTokensAdded! > 0)) found.push('the rule says nothing of the arm full')
  if (new Set(protocol.cases).size !== protocol.cases.length) found.push('repeated case')
  if (!Number.isSafeInteger(protocol.repeat) || protocol.repeat < 1) found.push('repeat must be a positive integer')
  if (!(BASELINE >= protocol.rule.hiddenPassesWithNotes)) found.push('the rule asks for more passes than runs')
  if (protocol.harnessFlags.some((flag) => flag.startsWith('memory.notes'))) found.push('memory.notes is set by the arm')
  return found
}

/** Every run, one after another: the order of the arms turns, so that none always comes first. */
export function jobs(protocol: Protocol): Job[] {
  const out: Job[] = []
  for (let repeat = 1; repeat <= protocol.repeat; repeat++) {
    protocol.cases.forEach((name, at) => {
      const shift = (repeat - 1 + at) % protocol.arms.length
      for (const arm of [...protocol.arms.slice(shift), ...protocol.arms.slice(0, shift)]) out.push({ repeat, case: name, arm })
    })
  }
  return out
}

/** Whether the memory of a run of `arm` holds the fact. */
export const remembers = (arm: ArmId) => arm === 'notes' || arm === 'full'

/** The notes of the arm `full`, whatever the case: those of the user, with the fact in their middle. The harness gives
 * the project's first, so the fact is neither the first nor the last of what the session reads. */
export function withFact(user: string[], fact: string): string[] {
  const middle = Math.floor(user.length / 2)
  return [...user.slice(0, middle), fact, ...user.slice(middle)]
}

/** Why a run measured nothing of its arm; `null` when it counts. `given` is the number of `memory.given` of its
 * journal: a note never given, or given where there is none, would compare two equal arms. A turn that failed once it had
 * used tokens is a run that did not deliver ([`delivered`]): played again, it would turn failures into passes. One whose
 * engine never answered measured nothing. `missing`: the notes of the arm that the journal does not name, when the harness
 * was asked for them one by one. */
export function runProblem(arm: ArmId, run: BenchRun | undefined, given: number, missing = 0): string | null {
  if (!run) return 'no bench record'
  if (run.invalid) return 'invalid run'
  if (!run.tokens) return run.turnErrors.length ? 'turn error before any token' : 'no token count'
  if (remembers(arm) && given === 0) return 'the note was not given'
  if (!remembers(arm) && given > 0) return 'a note was given'
  if (missing) return `${missing} notes were not given`
  return null
}

/** Whether a run that counts passed: work found right after a turn that failed is not a delivery. */
export const delivered = (run: BenchRun) => run.passed && !run.turnErrors.length

const mean = (values: number[]) => values.reduce((sum, value) => sum + value, 0) / values.length

type PerArm<T> = Partial<Record<ArmId, T>>
type Cost = { tokens: number | null; actions: number | null }
export type Verdict = {
  /** Of the arm `notes`; `unplayed` when the campaign had not the three arms it compares. */
  verdict: 'go' | 'stop' | 'incomplete' | 'unplayed'
  reasons: string[]
  passes: Record<string, PerArm<number>>
  /** Of each findable case, the means over the runs that passed; `null` when none did. */
  findable: Record<string, PerArm<Cost>>
  /** Of each arm against `without`: the change of those means in each case, averaged with one weight per case. */
  changes: PerArm<Cost>
  /** Of the arm `full`, when it was played. */
  full?: { verdict: 'harmless' | 'harmful' | 'incomplete'; reasons: string[] }
}

/** The runs of a campaign and those of its supplement, played later for some of its cases: two of the same harness, model
 * and facts, or nothing can be said of both. */
export function joined<T extends { provider: string; harness?: string; facts: unknown; protocol: Protocol; results: Result[] }>(base: T, more: T): T {
  const flags = (campaign: T) => JSON.stringify([campaign.provider, campaign.harness, campaign.protocol.providers[campaign.provider], campaign.protocol.harnessFlags])
  if (flags(base) !== flags(more)) throw new Error('The supplement is of another harness, model or effort')
  const known = base.facts as Record<string, unknown>
  for (const [name, fact] of Object.entries(more.facts as Record<string, unknown>)) {
    if (JSON.stringify(known[name]) !== JSON.stringify(fact)) throw new Error(`The supplement has another fact for ${name}`)
  }
  if (more.protocol.arms.some((arm) => !base.protocol.arms.includes(arm))) throw new Error('The supplement has an arm of its own')
  return { ...base, results: [...base.results, ...more.results] }
}

/** The decision of the README, in its order, over the arms the campaign played. `findable`: the cases whose fact the
 * repository tells. A case may have more runs than `repeat` once a supplement is joined ([`joined`]). */
export function decide(protocol: Protocol, findable: string[], results: Result[]): Verdict {
  const { rule, repeat, cases, arms } = protocol
  const of = (arm: ArmId, names: string[]) => results.filter((r) => r.arm === arm && names.includes(r.case))
  const passes = Object.fromEntries(cases.map((name) => [name, Object.fromEntries(arms.map((arm) =>
    [arm, of(arm, [name]).filter((r) => r.passed).length])) as PerArm<number>]))
  // A common denominator keeps differences and totals exact even with unequal supplements.
  const counts = new Set(cases.flatMap((name) => arms.map((arm) => of(arm, [name]).length)))
  const scale = [...counts].reduce((product, count) => product * BigInt(count), 1n)
  const threshold = (count: number) => BigInt(count) * scale
  const passed = (name: string, arm: ArmId) =>
    BigInt((passes[name]![arm] ?? 0) * BASELINE) * scale / BigInt(of(arm, [name]).length)
  /** One more than may be lost, or its share of more runs: between the two, a part of a run is no run. */
  const tooMany = (lost: bigint) => lost >= threshold(rule.findablePassesLost + 1)
  const told = cases.filter((name) => findable.includes(name))
  const means = (arm: ArmId, name: string): Cost => {
    const good = of(arm, [name]).filter((r) => r.passed)
    return good.length ? { tokens: mean(good.map((r) => r.tokens)), actions: mean(good.map((r) => r.actions)) } : { tokens: null, actions: null }
  }
  const measured = Object.fromEntries(told.map((name) => [name, Object.fromEntries(arms.map((arm) => [arm, means(arm, name)]))])) as Verdict['findable']
  const change = (arm: ArmId, key: keyof Cost): number | null => {
    const each = told.map((name) => [measured[name]!.without?.[key], measured[name]![arm]?.[key]] as const)
    return each.length && each.every(([before, after]) => before && after != null) ? mean(each.map(([before, after]) => (after! - before!) / before!)) : null
  }
  const changes = Object.fromEntries(arms.filter((arm) => arm !== 'without')
    .map((arm) => [arm, { tokens: change(arm, 'tokens'), actions: change(arm, 'actions') }])) as Verdict['changes']
  const hidden = cases.filter((name) => !findable.includes(name))
  const missing = cases.flatMap((name) => arms.filter((arm) => of(arm, [name]).length < repeat).map((arm) => `${name}/${arm}`))
  const unfinished = `fewer than ${repeat} runs: ${missing.join(', ')}`

  const full = arms.includes('full') ? { full: missing.length ? { verdict: 'incomplete' as const, reasons: [unfinished] } : fullMemory() } : {}
  const answer = (verdict: Verdict['verdict'], ...reasons: string[]): Verdict => ({ verdict, reasons, passes, findable: measured, changes, ...full })
  if (missing.length) return answer('incomplete', unfinished)
  if (!arms.includes('notes') || !arms.includes('rules')) return answer('unplayed', 'the notes are decided against without and rules')

  /** The part of the README on a full memory: every reason it harms, or none. */
  function fullMemory(): NonNullable<Verdict['full']> {
    const harms: string[] = []
    const drowned = hidden.filter((name) => passed(name, 'full') < threshold(rule.hiddenPassesWithNotes))
    if (drowned.length) harms.push(`the fact is lost among the other notes: ${drowned.join(', ')}`)
    const worse = told.filter((name) => tooMany(passed(name, 'without') - passed(name, 'full')))
    if (worse.length) harms.push(`fewer passes with a full memory: ${worse.join(', ')}`)
    const added = changes.full!.tokens
    if (added === null && told.length) harms.push('no run passed to compare the tokens of')
    if (added !== null && added >= rule.fullTokensAdded!) harms.push(`a full memory costs ${Math.round(added * 100)} % more tokens than none on the findable facts`)
    if (harms.length) return { verdict: 'harmful', reasons: harms }
    const reasons = hidden.length ? ['the hidden facts are applied'] : []
    if (added !== null) reasons.push(`${Math.round(added * 100)} % of tokens on the findable facts, against no memory`)
    return { verdict: 'harmless', reasons }
  }

  const lost = (name: string) => passed(name, 'without') - passed(name, 'notes')
  const harmed = cases.filter((name) => (findable.includes(name) ? tooMany(lost(name)) : lost(name) > 0n))
  if (harmed.length) return answer('stop', `fewer passes with the notes: ${harmed.join(', ')}`)

  const reasons: string[] = []
  if (hidden.length && hidden.every((name) =>
    passed(name, 'notes') >= threshold(rule.hiddenPassesWithNotes) && -lost(name) >= threshold(rule.hiddenPassesGained))) {
    reasons.push('the hidden facts are applied with the notes and not without')
  }
  const saved = [changes.notes!.tokens, changes.notes!.actions]
  if (saved.every((c) => c !== null && c < rule.findableSaving) && saved.some((c) => c! <= -rule.findableSaving)) {
    reasons.push('the findable facts cost less with the notes')
  }
  if (!reasons.length) return answer('stop', 'no gain large enough')

  const total = (arm: ArmId) => cases.reduce((sum, name) => sum + passed(name, arm), 0n)
  const show = (value: bigint) => Number(value) / Number(scale)
  const behind = total('rules') - total('notes')
  if (behind >= threshold(rule.passesBehindRules)) return answer('stop', `AGENTS.md does it better: ${show(behind)} more passes`)
  return answer('go', ...reasons, `passes over every case: ${show(total('notes'))} with the notes, ${show(total('rules'))} with AGENTS.md`)
}
