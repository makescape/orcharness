// Rules of the memory campaign (memory.ts): the order of the runs, what makes one count, and the decision fixed in
// tools/bench/memory/README.md before the first run. Pure functions, tested in memory-rules.test.ts.

export const ARMS = ['without', 'notes', 'rules'] as const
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
}
export type Protocol = {
  format: string
  repeat: number
  cases: string[]
  arms: ArmId[]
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

export function protocolProblems(protocol: Protocol): string[] {
  const found: string[] = []
  if (protocol.format !== 'orcharness-memory-protocol/1') found.push(`unknown format ${protocol.format}`)
  if ([...protocol.arms].sort().join() !== [...ARMS].sort().join()) found.push(`the arms are ${ARMS.join(', ')}`)
  if (new Set(protocol.cases).size !== protocol.cases.length) found.push('repeated case')
  if (!(protocol.repeat >= protocol.rule.hiddenPassesWithNotes)) found.push('the rule asks for more passes than runs')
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

/** Why a run measured nothing of its arm; `null` when it counts. `given` is the number of `memory.given` of its
 * journal: a note never given, or given where there is none, would compare two equal arms. A failed turn is a run
 * that did not deliver, unless the engine never answered: that one is played again. */
export function runProblem(arm: ArmId, run: BenchRun | undefined, given: number): string | null {
  if (!run) return 'no bench record'
  if (run.invalid) return 'invalid run'
  if (run.turnErrors.length) return 'turn error'
  if (!run.tokens) return 'no token count'
  if (arm === 'notes' && given === 0) return 'the note was not given'
  if (arm !== 'notes' && given > 0) return 'a note was given'
  return null
}

const median = (values: number[]) => {
  const sorted = [...values].sort((a, b) => a - b)
  const middle = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[middle]! : (sorted[middle - 1]! + sorted[middle]!) / 2
}

export type Verdict = {
  verdict: 'go' | 'stop' | 'incomplete'
  reasons: string[]
  passes: Record<string, Record<ArmId, number>>
  /** Medians over the findable cases, of the runs that passed; `null` when none did. */
  findable: Record<ArmId, { tokens: number | null; actions: number | null }>
}

/** The decision of the README, in its order. `findable`: the cases whose fact the repository tells. */
export function decide(protocol: Protocol, findable: string[], results: Result[]): Verdict {
  const { rule, repeat, cases } = protocol
  const of = (arm: ArmId, names: string[]) => results.filter((r) => r.arm === arm && names.includes(r.case))
  const passes = Object.fromEntries(cases.map((name) => [name, Object.fromEntries(ARMS.map((arm) =>
    [arm, of(arm, [name]).filter((r) => r.passed).length])) as Record<ArmId, number>]))
  const medians = (arm: ArmId) => {
    const good = of(arm, findable).filter((r) => r.passed)
    return good.length
      ? { tokens: median(good.map((r) => r.tokens)), actions: median(good.map((r) => r.actions)) }
      : { tokens: null, actions: null }
  }
  const measured = { without: medians('without'), notes: medians('notes'), rules: medians('rules') }
  const answer = (verdict: Verdict['verdict'], ...reasons: string[]): Verdict => ({ verdict, reasons, passes, findable: measured })

  const missing = cases.flatMap((name) => ARMS.filter((arm) => of(arm, [name]).length !== repeat).map((arm) => `${name}/${arm}`))
  if (missing.length) return answer('incomplete', `not ${repeat} runs: ${missing.join(', ')}`)

  const hidden = cases.filter((name) => !findable.includes(name))
  const lost = (name: string) => passes[name]!.without - passes[name]!.notes
  const harmed = cases.filter((name) => lost(name) > (findable.includes(name) ? rule.findablePassesLost : 0))
  if (harmed.length) return answer('stop', `fewer passes with the notes: ${harmed.join(', ')}`)

  const reasons: string[] = []
  if (hidden.length && hidden.every((name) => passes[name]!.notes >= rule.hiddenPassesWithNotes && -lost(name) >= rule.hiddenPassesGained)) {
    reasons.push('the hidden facts are applied with the notes and not without')
  }
  const change = (key: 'tokens' | 'actions') => {
    const [before, after] = [measured.without[key], measured.notes[key]]
    return before === null || after === null || before === 0 ? null : (after - before) / before
  }
  const changes = [change('tokens'), change('actions')]
  if (changes.every((c) => c !== null && c < rule.findableSaving) && changes.some((c) => c! <= -rule.findableSaving)) {
    reasons.push('the findable facts cost less with the notes')
  }
  if (!reasons.length) return answer('stop', 'no gain large enough')

  const total = (arm: ArmId) => cases.reduce((sum, name) => sum + passes[name]![arm], 0)
  const behind = total('rules') - total('notes')
  if (behind >= rule.passesBehindRules) return answer('stop', `AGENTS.md does it better: ${behind} more passes`)
  return answer('go', ...reasons, `passes over every case: ${total('notes')} with the notes, ${total('rules')} with AGENTS.md`)
}
