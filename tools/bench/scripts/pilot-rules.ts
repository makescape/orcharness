// Rules of the pilot bench (pilot.ts): five arms (Claude Code and Codex, native and through orcharness, and Pi)
// on the cases of tools/bench/pilot. Pure functions, tested in pilot-rules.test.ts; the runner does the I/O.
// Protocol: tools/bench/pilot/README.md.
import { Database } from 'bun:sqlite'
import { closeSync, constants, existsSync, fstatSync, lstatSync, openSync, readdirSync, readFileSync, readSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { basename, dirname, join, resolve } from 'node:path'
import { codexQuota, type BenchRecord } from './ladder-rules'
import { PROBE_MS, probe, sessionPids, killSession } from './runtime-rules'

export type BenchArm = { id: string; kind: 'bench'; provider: 'claude' | 'codex'; engine: string; flags: string[] }
export type PiArm = { id: string; kind: 'pi'; provider: 'pi'; piProvider: string }
export type PilotArm = BenchArm | PiArm
export type PilotProtocol = {
  format: string
  version: number
  repeat: number
  cases: string[]
  /** Cases that play another case's repository and oracle (the same task, stopped or restarted). */
  sharedRepo: Record<string, string>
  /** Cases whose first turn the user stops (`stopAfterActions`): the report says whether the stop fired. */
  stopCases: string[]
  maxCampaignUsd: number
  /** Runs are admitted while the counted total plus their reservation stays at or under it, below the cap: the gap
   * absorbs requests no reservation sees (sub-agents, transport and provider retries). */
  admitCeilingUsd: number
  /** The retries a Pi profile may allow: Pi's own (`retry.maxRetries`) and its transport's (`retry.provider.maxRetries`). */
  piRetries: { maxRetries: number; providerMaxRetries: number; source: string }
  /** Per-run limit: the run is killed once its measured cost reaches it (`--budget-usd` for the bench arms). */
  runLimitUsd: number
  /** The largest single request each arm's model can make, from its engine's model catalog (`source`): its whole
   * context window sent at the dearest prompt rate, and its longest answer. A request is never cut midway: it is what
   * a run may still add at its limit, whatever the case. */
  maxRequest: Record<'claude' | 'codex' | 'pi', { contextTokens: number; outputTokens: number; source: string }>
  /** Per arm, the most requests it can have under way or unseen at once (`source` says why): a run's reservation and
   * the settlement of an incomplete one count that many largest requests. */
  unseenRequests: Record<string, { count: number; source: string }>
  turnTimeout: number
  /** After an `abort` Pi did not settle, the seconds before its process is killed. */
  piAbortGraceSeconds: number
  budgetTokens: number
  claude: { model: string; effort: string }
  openai: { model: string; effort: string }
  /** Stop the ChatGPT arms at this share of the quota of the account each one uses. */
  quotaStopPercent: number
  providerErrorStreak: number
  arms: PilotArm[]
}

export type Rates = { input: number; cacheRead: number; cacheWrite: number | null; cacheWriteLong: number | null; output: number }
export type Price = { standard: Rates; tiers: { above: number; rates: Rates }[] }
export type Usage = { input: number; output: number; cacheRead: number; cacheWrite: number; cacheWriteLong: number }

/** The per-run figures every arm reports, in the shape of the bench record (`orcharness-kernel-bench/1`). */
export type PilotRun = {
  engine: string
  passed: boolean
  invalid: boolean
  turnErrors: string[]
  stoppedTurns: number
  /** Planned stops that came after the counted tool had already ended, not while it ran. */
  lateStops: number
  /** The longest delay between a counted action's start and its Stop (the bench polls its journal, Pi answers the
   * start event itself); null when no stop fired. */
  stopLagMs: number | null
  seconds: number
  tokens: number | null
  inputTokens: number | null
  cachedTokens: number | null
  uncachedInputTokens: number | null
  outputTokens: number | null
  cacheWriteTokens: number | null
  cacheWriteLongTokens: number | null
  costUsd: number | null
  /** What was priced when `costUsd` is unknown only because the last inference settled incomplete: a floor. */
  costFloorUsd: number | null
  actions: number
  models: string[]
  checks: { label: string; passed: boolean; detail: string }[]
}
export type Outcome = 'passed' | 'failed' | 'error' | 'invalid'
export type Job = { case: string; arm: string; repeat: number }
export type PilotResult = Job & {
  /** The launch's ledger id (`ledger.jsonl`). */
  id: string; attempt: number; outcome: Outcome; reason?: string; costUsd: number | null; chargedUsd: number; dir: string; run: PilotRun | null
  /** The priced floor of an incomplete cost, a run killed before its report included (`run` null). */
  costFloorUsd?: number | null
}
export const MAX_ATTEMPTS = 2

/** The compiled price table of orcharness (`prices.rs`): its STANDARD rates and LONG_CONTEXT tiers. */
export function parsePrices(source: string): Map<string, Price> {
  const block = (name: string) => {
    const start = source.indexOf(`const ${name}:`)
    if (start < 0) throw new Error(`prices.rs: no ${name} table`)
    return source.slice(start, source.indexOf('\n];', start))
  }
  const rates = (body: string): Rates => {
    const field = (key: string) => {
      const match = body.match(new RegExp(`\\b${key}:\\s*(Some\\(([0-9.]+)\\)|None|([0-9.]+))`))
      if (!match) throw new Error(`prices.rs: no ${key} in ${body.trim().slice(0, 80)}`)
      if (match[1] === 'None') return null
      return Number(match[2] ?? match[3])
    }
    const required = (key: string) => {
      const value = field(key)
      if (value === null) throw new Error(`prices.rs: ${key} must be a number`)
      return value
    }
    return { input: required('input'), cacheRead: required('cache_read'), cacheWrite: field('cache_write'),
      cacheWriteLong: field('cache_write_long'), output: required('output') }
  }
  const prices = new Map<string, Price>()
  for (const m of block('STANDARD').matchAll(/\(\s*"([^"]+)",\s*Rates\s*\{([^}]*)\}/g)) prices.set(m[1]!, { standard: rates(m[2]!), tiers: [] })
  for (const m of block('LONG_CONTEXT').matchAll(/\(\s*"([^"]+)",\s*Tier\s*\{\s*above:\s*([0-9_]+),\s*rates:\s*Rates\s*\{([^}]*)\}/g)) {
    const price = prices.get(m[1]!)
    if (!price) throw new Error(`prices.rs: tier of an unpriced model ${m[1]}`)
    price.tiers.push({ above: Number(m[2]!.replaceAll('_', '')), rates: rates(m[3]!) })
  }
  for (const price of prices.values()) price.tiers.sort((a, b) => a.above - b.above)
  return prices
}

/** What one request cost at the table's prices, as orcharness computes it: the whole request at the rates of the
 * highest tier its prompt passes (`tiered`), or at the standard rates, which never exceed what the same tokens cost
 * split over several requests. `null` when the model is unpriced or a token kind it used has no price. */
export function priceRequest(prices: Map<string, Price>, model: string, usage: Usage, tiered = true): number | null {
  const price = prices.get(model)
  if (!price) return null
  const prompt = usage.input + usage.cacheRead + usage.cacheWrite + usage.cacheWriteLong
  const rates = (tiered ? price.tiers.filter((t) => prompt > t.above).at(-1)?.rates : undefined) ?? price.standard
  if ((usage.cacheWrite && rates.cacheWrite === null) || (usage.cacheWriteLong && rates.cacheWriteLong === null)) return null
  return (usage.input * rates.input + usage.cacheRead * rates.cacheRead + usage.cacheWrite * (rates.cacheWrite ?? 0)
    + usage.cacheWriteLong * (rates.cacheWriteLong ?? 0) + usage.output * rates.output) / 1_000_000
}

/** Jobs in the order they run: every case, then every repetition; the arms' order rotates with the repetition so
 * that no arm always runs first on a warm provider cache. */
export function jobs(protocol: PilotProtocol): Job[] {
  const ids = protocol.arms.map((a) => a.id)
  const out: Job[] = []
  for (let repeat = 1; repeat <= protocol.repeat; repeat++) {
    const shift = (repeat - 1) % ids.length
    const order = [...ids.slice(shift), ...ids.slice(0, shift)]
    for (const name of protocol.cases) for (const arm of order) out.push({ case: name, arm, repeat })
  }
  return out
}

type Provider = PilotArm['provider']
export const modelOf = (protocol: PilotProtocol, provider: Provider) => provider === 'claude' ? protocol.claude.model : protocol.openai.model

/** A report name is a single visible filename; letters and marks may be Unicode. */
export function validReportName(name: string): boolean {
  return /^[\p{L}\p{M}\p{N}._-]+$/u.test(name) && !name.startsWith('.') && !name.includes('..')
}

/** The dearest single request of `model` at `contextTokens` of prompt and `outputTokens` of answer: the prompt priced
 * at each prompt rate the table has (input, both cache writes), tier included, the highest kept. */
export function priciestRequestUsd(prices: Map<string, Price>, model: string, contextTokens: number, outputTokens: number): number {
  const kinds: (keyof Usage)[] = ['input', 'cacheWrite', 'cacheWriteLong']
  const costs = kinds.map((kind) => priceRequest(prices, model, { input: 0, cacheRead: 0, cacheWrite: 0, cacheWriteLong: 0, output: outputTokens, [kind]: contextTokens }))
    .filter((c): c is number => c !== null)
  if (!costs.length) throw new Error(`${model}: not priced`)
  return Math.max(...costs)
}

/** What bounds a run's spending: its kill limit, plus the largest request of its model times the most requests the
 * arm can have under way or unseen at once (`unseenRequests`), their sum. `requestUsd` is that unseen part. */
export function spendBounds(protocol: PilotProtocol, prices: Map<string, Price>, arm: PilotArm) {
  const { contextTokens, outputTokens } = protocol.maxRequest[arm.provider]
  const unseen = protocol.unseenRequests[arm.id]
  if (!unseen || !(unseen.count >= 1)) throw new Error(`protocol.json: no unseenRequests for ${arm.id}`)
  const requestUsd = unseen.count * priciestRequestUsd(prices, modelOf(protocol, arm.provider), contextTokens, outputTokens)
  return { requestUsd, worstUsd: protocol.runLimitUsd + requestUsd }
}

/** What the preparation says of admission: each arm's worst case, which must fit with what the campaign has counted
 * under the admission ceiling (`admission`), itself under the hard cap. */
export function admissionText(protocol: PilotProtocol, prices: Map<string, Price>): string {
  const worst = protocol.arms.map((a) => `${a.id} ${spendBounds(protocol, prices, a).worstUsd.toFixed(2)} USD`).join(', ')
  return `Each run is admitted only if its worst case (killed at ${protocol.runLimitUsd} USD, plus the largest single request its model's catalog allows, times the requests it can have unseen at once: ${worst}) still fits, with what the campaign has counted, under the ${protocol.admitCeilingUsd} USD admission ceiling (hard cap ${protocol.maxCampaignUsd} USD).`
}

/** Why the campaign must stop before a run: its worst case would take the spending past the cap. */
export function budgetStop(spentUsd: number, worstUsd: number, capUsd: number): string | null {
  if (spentUsd + worstUsd <= capUsd) return null
  return `hard stop: ${spentUsd.toFixed(2)} USD spent + ${worstUsd.toFixed(2)} USD worst case of the next run > ${capUsd} USD`
}

/** Whether a run of `arm` may start: the ledger's total plus its reservation (its limit and the requests it may have
 * unseen at their largest) must stay at or under the admission ceiling (`admitCeilingUsd`), not the cap: the gap up
 * to the cap absorbs what no reservation sees. */
export function admission(totalUsd: number, protocol: PilotProtocol, prices: Map<string, Price>, arm: PilotArm) {
  const { worstUsd } = spendBounds(protocol, prices, arm)
  return { worstUsd, stop: budgetStop(totalUsd, worstUsd, protocol.admitCeilingUsd) }
}

/** What a bench run spent so far, from its own journal (`budget.usage` in `dir`), and why it must stop: at its
 * limit, or unpriced. */
export function journalSpend(dir: string, limitUsd: number): { usd: number | null; over: string | null } {
  const file = join(dir, 'journal.sqlite3')
  if (!existsSync(file)) return { usd: null, over: null }
  let db: Database | null = null
  try {
    db = new Database(file, { readonly: true })
    const row = db.query("SELECT payload FROM events WHERE kind = 'budget.usage' ORDER BY seq DESC LIMIT 1").get() as { payload: string } | null
    const usage = row ? json(row.payload) : null
    if (!usage) return { usd: null, over: null }
    const usd = typeof usage.usd === 'number' ? usage.usd : null
    if (usage.priced !== true && usage.tokens > 0) return { usd, over: 'unpriced usage: its cost cannot be held under the limit' }
    return { usd, over: usd !== null && usd >= limitUsd ? `per-run limit of ${limitUsd} USD reached` : null }
  } catch {
    return { usd: null, over: null }
  } finally { db?.close() }
}

/** The cost of a run the watchdog killed: unknown, but never below what its journal or its record already measured
 * (a stop erases nothing). */
export function killedCost(run: { costUsd: number | null; costFloorUsd: number | null } | null, measuredUsd: number | null) {
  return { costUsd: null, costFloorUsd: Math.max(run?.costUsd ?? 0, run?.costFloorUsd ?? 0, measuredUsd ?? 0) }
}

/** What a run is charged against the cap: its measured cost. Unknown, with a priced floor (an inference settled
 * incomplete): the floor plus the one request that may be missing, no more than the worst case, never below the
 * floor. Unknown without a floor: the worst case. */
export function charged(run: { costUsd: number | null; costFloorUsd: number | null } | null, bounds: { requestUsd: number; worstUsd: number }): number {
  if (run?.costUsd != null && Number.isFinite(run.costUsd)) return run.costUsd
  const floor = run?.costFloorUsd
  if (floor != null && Number.isFinite(floor)) return floor > bounds.worstUsd ? floor : Math.min(floor + bounds.requestUsd, bounds.worstUsd)
  return bounds.worstUsd
}

/** One line of the campaign's ledger (`ledger.jsonl`), append-only: each launch gets its own `id`, reserved at its
 * worst case before it starts, settled once it ended. Nothing is ever rewritten. */
export type LedgerEntry = {
  id: string; kind: 'reserve' | 'settle'; usd: number; case: string; arm: string; repeat: number
  /** On a settlement: what was measured of the run (its whole cost, or the priced floor of an incomplete one), so a
   * result rebuilt from the ledger after a crash keeps it. */
  costUsd?: number | null; costFloorUsd?: number | null
  /** On the settlement a manual resume writes: why the run was lost and where its folder went, so a result rebuilt
   * from the ledger keeps them. */
  reason?: string; dir?: string
}

/** A session a confined program was started in: its id (its leader's pid), the leader's start time, the boot. */
export type SessionRecord = { sid: number; start: number | null; boot: string }

/** The ledger as written: what it charges, its entries, the reservations never settled. A settled launch counts at
 * its settlement, an unsettled one at its reservation. A line it cannot read (cut by a crash during a write, or
 * damaged) stops everything: no total is trusted, the runner refuses to go on and says what the operator may do. */
export function readLedger(text: string) {
  const entries: LedgerEntry[] = []
  const lines = text.split('\n')
  for (const [index, line] of lines.entries()) {
    if (!line.trim()) continue
    const e = json(line)
    if (!e || typeof e.id !== 'string' || (e.kind !== 'reserve' && e.kind !== 'settle') || typeof e.usd !== 'number' || !Number.isFinite(e.usd)) {
      const last = lines.slice(index + 1).every((l) => !l.trim())
      throw new Error(`ledger.jsonl, line ${index + 1} unreadable: the campaign does not resume on a doubtful ledger. ${last
        ? 'It is the last line, cut by a stop while it was written: either a reservation whose run never started, or a settlement whose reservation stays open and will be counted at its worst case. Removing it by hand is safe, then run --resume again.'
        : 'It is not the last line: the ledger was modified or damaged. Do not resume this campaign.'}`)
    }
    entries.push(e)
  }
  const settled = new Map<string, number>()
  for (const e of entries) if (e.kind === 'settle' && !settled.has(e.id)) settled.set(e.id, e.usd)
  const reserves = entries.filter((e) => e.kind === 'reserve')
  const open = reserves.filter((e) => !settled.has(e.id))
  const totalUsd = [...settled.values()].reduce((s, v) => s + v, 0) + open.reduce((s, e) => s + e.usd, 0)
  return { entries, totalUsd, open }
}

/** The launches of a job the ledger holds (its reservations, in order): the next attempt is one more. */
export const launches = (entries: LedgerEntry[], job: Job) =>
  entries.filter((e) => e.kind === 'reserve' && e.case === job.case && e.arm === job.arm && e.repeat === job.repeat)

const json = (raw: string) => { try { return JSON.parse(raw) } catch { return null } }

/** The probe deadline and the probe itself, the ones `programs` uses too (runtime-rules.ts). */
export { PROBE_MS, probe, sessionPids, killSession }

/** The highest share of a ChatGPT quota the usage endpoint reports (`used_percent` of every window), or why it
 * cannot be trusted. */
export function chatgptQuota(body: unknown): { percent: number } | { problem: string } {
  const found: number[] = []
  const walk = (v: unknown) => {
    if (Array.isArray(v)) v.forEach(walk)
    else if (v && typeof v === 'object') for (const [k, x] of Object.entries(v)) {
      if (k === 'used_percent' && typeof x === 'number') found.push(x)
      else walk(x)
    }
  }
  walk(body)
  return found.length ? { percent: Math.max(...found) } : { problem: 'no used_percent in the ChatGPT usage answer' }
}

/** Why an arm must not run on a ChatGPT account: its quota unreadable, or at `stopPercent` or past it. */
export function quotaStop(quota: { percent: number } | { problem: string }, stopPercent: number): string | null {
  if ('problem' in quota) return quota.problem
  return quota.percent >= stopPercent ? `ChatGPT quota at ${quota.percent} %` : null
}

/** The environment an arm, Pi or a check is started with: the operator's own minus anything that is not on this
 * list (API keys, cloud credentials, `BASH_ENV`, `ENV` and the like never pass). */
export const ENV_ALLOWED = ['PATH', 'HOME', 'USER', 'LOGNAME', 'LANG', 'LC_ALL', 'LC_CTYPE', 'LC_MESSAGES', 'TERM', 'TZ',
  // The keyring of the engines' own accounts (Secret Service), never a credential itself.
  'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS']
export function allowedEnv(env: Record<string, string | undefined>, extra: Record<string, string> = {}): Record<string, string> {
  const out: Record<string, string> = {}
  for (const key of ENV_ALLOWED) if (env[key] !== undefined) out[key] = env[key]!
  return { ...out, ...extra }
}

/** Arguments of `orcharness-kernel-sandbox-launch` for a profile: the system readable as the kernel reads it, the
 * user's folders (`denied`) unreadable but for `read` and `write`. */
export function launchArgs(profile: { write: string[]; read: string[]; denied: string[]; services: 'none' | 'engine' | 'network' }, program: string[]): string[] {
  return [...profile.write.flatMap((p) => ['--write', p]), ...profile.read.flatMap((p) => ['--read', p]),
    ...profile.denied.flatMap((p) => ['--deny', p]), '--services', profile.services, '--', ...program]
}

/** Why a run of a stop case measured nothing of it: its planned stop never fired. */
export const stopProblem = (protocol: PilotProtocol, name: string, run: PilotRun | null) =>
  protocol.stopCases.includes(name) && run && run.stoppedTurns === 0 ? 'planned stop never fired' : null

/** Why a turn the user stopped failed, as the app and the bench journal it (`USER_STOP`). */
export const USER_STOP = 'stopped by the user'

/** Whether a run's journal audit holds once its planned stops are set aside: `journal check` reports each stopped
 * turn as a failed turn, an error, and nothing else may be one. */
export function auditAccepts(audit: { findings?: { severity: string; code: string; message: string }[] } | null, stoppedTurns: number): boolean {
  if (!audit?.findings) return false
  const errors = audit.findings.filter((f) => f.severity === 'error')
  return errors.length <= stoppedTurns && errors.every((f) => f.code === 'turn.failed' && f.message.includes(USER_STOP))
}

/** The bench record of a bench arm, read the way the ladder does (`judge`), plus its planned stops. */
export function benchRun(record: BenchRecord | null): PilotRun | null {
  const run = record?.runs.length === 1 ? (record.runs[0] as unknown as Partial<PilotRun> & { checks?: { label: string; passed: boolean; detail: string }[] }) : null
  if (!run) return null
  const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null)
  return {
    engine: String(run.engine), passed: run.passed === true, invalid: run.invalid === true,
    turnErrors: (run.turnErrors ?? []).map(String), stoppedTurns: num(run.stoppedTurns) ?? 0, lateStops: num((run as { lateStops?: unknown }).lateStops) ?? 0,
    stopLagMs: num((run as { stopLagMs?: unknown }).stopLagMs), seconds: num(run.seconds) ?? 0,
    tokens: num(run.tokens), inputTokens: num(run.inputTokens), cachedTokens: num(run.cachedTokens),
    uncachedInputTokens: num(run.uncachedInputTokens), outputTokens: num(run.outputTokens),
    cacheWriteTokens: num(run.cacheWriteTokens), cacheWriteLongTokens: num(run.cacheWriteLongTokens),
    costUsd: num(run.costUsd), costFloorUsd: num(run.costFloorUsd), actions: num(run.actions) ?? 0, models: (run.models ?? []).map(String),
    checks: (run.checks ?? []).map((c) => ({ label: c.label, passed: c.passed, detail: c.detail })),
  }
}

/** The checks played once the run ended (the oracle's) added to a run, its pass updated. */
export function finishRun(run: PilotRun, checks: PilotRun['checks']) {
  run.checks.push(...checks)
  run.passed = run.passed && checks.every((c) => c.passed)
}

/** A run's `run.json` written again with the campaign's final verdict (the oracle's checks, a stop that never fired,
 * the detector): the run's own file never says other than the campaign. */
export function settleRun(dir: string, run: PilotRun, verdict: { outcome: Outcome; reason?: string }) {
  run.passed = verdict.outcome === 'passed'
  run.invalid = run.invalid || verdict.outcome === 'invalid'
  writeFileSync(join(dir, 'run.json'), JSON.stringify({ ...run, outcome: verdict.outcome, reason: verdict.reason ?? null }, null, 2), { mode: 0o600 })
}

/** The marker the runner adds to a Pi run's events (and its log) when it sends `abort`: the tool then running, if any. */
export const abortMarker = (runningTool: string | null) => ({ type: 'pilot_abort', toolCallId: runningTool })
/** The marker the runner adds when it sends a prompt: from then on a request may be under way. */
export const promptMarker = () => ({ type: 'pilot_prompt' })

/** A line of a Pi run's log (`events.jsonl`): the runner's own markers as they are, Pi's events reduced by
 * `piLogEvent`, every known secret masked. */
export function piLogLine(event: Record<string, any>, secrets: Iterable<string>): string {
  const kept = String(event.type).startsWith('pilot_') ? event : piLogEvent(event)
  return `${mask(JSON.stringify(kept), secrets)}\n`
}

/** The largest count a figure of Pi's `--list-models` can stand for. Pi prints a whole number of thousands or
 * millions as is (`500K` is exactly 500000) and any other count rounded to one decimal (`500.0K` is anything from
 * 499950 to 500049): the bound is then the top of that rounding, so a limit just above the pinned one is never read
 * as equal to it. */
export function piCount(text: string): number | null {
  const m = text.match(/^([0-9]+)(\.[0-9])?([KM]?)$/)
  if (!m) return null
  const unit = m[3] === 'M' ? 1e6 : m[3] === 'K' ? 1e3 : 1
  const value = Number(`${m[1]}${m[2] ?? ''}`) * unit
  return m[2] ? Math.round(value + unit * 0.05) - 1 : value
}

/** Whether the counted action's tool ended on its own before the Stop landed: it ended without Pi's abort status,
 * an ordinary error included (a command that failed by itself before Pi read the abort). */
export const lateStop = (event: Record<string, any>, stoppedCall: string | null) =>
  event.type === 'tool_execution_end' && stoppedCall !== null && event.toolCallId === stoppedCall && !toolAborted(event)

/** Why the selected Pi profile could spend past its reservation: the limits Pi will actually use for `piModel`
 * (its catalog with the profile's `models.json` overrides, as `pi --list-models` prints them) above the pinned
 * `maxRequest.pi`, or more retries in its `settings.json` than `unseenRequests.pi` counts. The listing runs Pi as
 * `pi` (the command the runs use) in `cwd` with `env` (a probe's: `probeEnv`). */
export function piProfileProblem(pi: string[], agentDir: string, piModel: string, protocol: PilotProtocol, env: Record<string, string>, cwd: string): string | null {
  const [provider, model] = piModel.split('/') as [string, string]
  const listed = probe([...pi, '--agent-dir', agentDir, '--list-models', model], { env, cwd })
  if (listed.code === null) return `${listed.err} (pi --list-models)`
  if (listed.code !== 0) return `the limits of ${piModel} in the Pi profile ${agentDir} are unreadable (pi --list-models failed)`
  const rows = listed.out.split('\n').map((l) => l.trim().split(/\s+/))
  const row = rows.find((r) => r[0] === provider && r[1] === model)
  const context = row ? piCount(row[2] ?? '') : null
  const output = row ? piCount(row[3] ?? '') : null
  if (context === null || output === null) return `the limits of ${piModel} in the Pi profile ${agentDir} are unreadable (pi --list-models)`
  const pinned = protocol.maxRequest.pi
  if (context > pinned.contextTokens || output > pinned.outputTokens) {
    return `the Pi profile ${agentDir} gives ${piModel} ${context} context tokens and ${output} output tokens, more than the ${pinned.contextTokens} and ${pinned.outputTokens} reserved (protocol.json maxRequest.pi)`
  }
  const settings = join(agentDir, 'settings.json')
  const retry = existsSync(settings) ? json(readFileSync(settings, 'utf8'))?.retry : undefined
  const retries = retry?.maxRetries ?? 3
  const allowed = protocol.piRetries.maxRetries
  if (typeof retries !== 'number' || retries > allowed) return `the Pi profile ${agentDir} retries a request ${retries} times, more than the ${allowed} reserved (protocol.json piRetries)`
  const transport = retry?.provider?.maxRetries ?? 0
  if (typeof transport !== 'number' || transport > protocol.piRetries.providerMaxRetries) return `the Pi profile ${agentDir} has its transport retry a request ${transport} times (retry.provider.maxRetries), more than the ${protocol.piRetries.providerMaxRetries} allowed (protocol.json piRetries)`
  return null
}

/** Whether a tool ended because Pi's abort cut it: its error result is Pi's own abort status (`Command aborted` from
 * its shell tools, `Operation aborted` from the loop and the file tools), not any error. */
export function toolAborted(event: Record<string, any>): boolean {
  if (event.abortedResult !== undefined) return event.abortedResult === true
  if (!event.isError) return false
  const text = (event.result?.content ?? []).filter((c: { type?: string }) => c?.type === 'text').map((c: { text?: string }) => c.text ?? '').join('\n').trimEnd()
  return /(?:^|\n)(?:Command|Operation) aborted$/.test(text) || text === 'aborted'
}

/** What a Pi run measured, from the session events of its RPC processes (and the runner's `pilot_abort` markers):
 * each assistant `message_end` is one request, each `tool_execution_start` one action. A request without its usage,
 * an assistant message or a compaction that started and never ended (a process killed or gone) leaves the cost
 * unknown, never zero. So does an error or an abort reported with zero counters, unless the abort landed while a tool
 * ran (that tool then ended in error): only then had no request left. A compaction is always unknown, its usage a
 * floor at standard rates: Pi may run several requests in it (history and turn prefix, retries) and reports their
 * sum. */
export function piUsage(events: Record<string, any>[], prices: Map<string, Price>) {
  const total: Usage = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, cacheWriteLong: 0 }
  let cost: number | null = 0
  let floor: number | null = 0
  let actions = 0
  let open = 0
  let compacting = 0
  let unknown = false
  // The tool the last abort was sent during, and whether that tool then ended in error: the abort landed in it.
  let abortedTool: string | null = null
  let landedInTool = false
  let pending = false
  let model = '?'
  const models: string[] = []
  const errors: string[] = []
  const add = (u: Record<string, number> | undefined, tiered = true) => {
    if (!u || typeof u.input !== 'number' || typeof u.output !== 'number') { cost = null; return }
    const usage: Usage = { input: u.input, output: u.output, cacheRead: u.cacheRead ?? 0, cacheWrite: u.cacheWrite ?? 0, cacheWriteLong: 0 }
    for (const key of Object.keys(total) as (keyof Usage)[]) total[key] += usage[key]
    const price = priceRequest(prices, model.split('/').pop()!, usage, tiered)
    cost = cost === null || price === null ? null : cost + price
    floor = floor === null || price === null ? null : floor + price
  }
  for (const event of events) {
    if (event.type === 'tool_execution_start') actions++
    if (event.type === 'pilot_abort') { abortedTool = event.toolCallId ?? null; landedInTool = false }
    if (event.type === 'tool_execution_end' && abortedTool && event.toolCallId === abortedTool && toolAborted(event)) landedInTool = true
    // A request may be under way from a prompt or a tool result on, until the assistant message that answers it ends.
    if (event.type === 'pilot_prompt') pending = true
    if (event.type === 'message_end' && (event.message?.role === 'user' || event.message?.role === 'toolResult')) pending = true
    if (event.type === 'message_start' && event.message?.role === 'assistant') open++
    if (event.type === 'compaction_start') compacting++
    if (event.type === 'compaction_end') {
      compacting = Math.max(0, compacting - 1)
      unknown = true
      if (event.result?.usage) add(event.result.usage, false)
    }
    if (event.type !== 'message_end' || event.message?.role !== 'assistant') continue
    open = Math.max(0, open - 1)
    pending = false
    const message = event.message
    model = String(message.responseModel ?? message.model ?? '?')
    if (!models.includes(model)) models.push(model)
    const u = message.usage
    // An error or an abort reported with every counter at zero says nothing of what a request that left spent: a
    // refusal and a connection cut after acceptance look alike, and so do an abort before the request and one after
    // it left but before its first byte. Only an abort that landed in a tool is known to have stopped before.
    const zero = u && ['input', 'output', 'cacheRead', 'cacheWrite'].every((k) => !u[k])
    if (zero && (message.stopReason === 'error' || (message.stopReason === 'aborted' && !landedInTool))) unknown = true
    else add(u)
    if (message.stopReason === 'aborted') abortedTool = null
    if (message.stopReason === 'error') errors.push(String(message.errorMessage ?? 'provider error').slice(0, 300))
  }
  // A run that ended with a request possibly sent and never answered (Pi died before its first event, or after a
  // tool result) reported no usage for it: unknown.
  if (open > 0 || compacting > 0 || unknown || pending) cost = null
  // What the priced requests cost, a floor whenever the total is unknown.
  const costFloorUsd = cost === null ? floor as number | null : null
  return { usage: total, costUsd: cost as number | null, costFloorUsd, actions, models, errors }
}

/** What of a Pi event is written to its run's log: what the measures read (types, ids, tool names, stop reasons,
 * usage, errors). Never a tool's arguments or output, nor what the model or the user said: Pi's tools can read its
 * profile, and a credential they printed would otherwise reach the log as is. */
export function piLogEvent(event: Record<string, any>): Record<string, unknown> {
  const pick = (from: Record<string, any>, keys: string[]) => Object.fromEntries(keys.filter((k) => from[k] !== undefined).map((k) => [k, from[k]]))
  // The four counters piUsage reads, nothing else of a usage (no totals, no provider's own cost).
  const counters = (usage: unknown) => usage && typeof usage === 'object' ? { usage: pick(usage as Record<string, unknown>, ['input', 'output', 'cacheRead', 'cacheWrite']) } : {}
  return {
    ...pick(event, ['type', 'id', 'command', 'success', 'error', 'toolCallId', 'toolName', 'isError', 'aborted', 'reason', 'errorMessage']),
    // Whether an abort cut the tool: piUsage reads it, the tool's output is not kept.
    ...(event.type === 'tool_execution_end' ? { abortedResult: toolAborted(event) } : {}),
    ...(event.message && typeof event.message === 'object'
      ? { message: { ...pick(event.message, ['role', 'model', 'responseModel', 'stopReason', 'errorMessage']), ...counters(event.message.usage) } } : {}),
    ...(event.result?.usage ? { result: counters(event.result.usage) } : {}),
  }
}

/** The actions of a bench run, counted as they start from its journal: a harness `run_code` request, a native
 * Claude tool call, a native Codex command or patch as it starts, an auxiliary cell. The bench record counts a native
 * Codex command once it completed, so one the Stop interrupted would be missing from that arm only; Pi's are counted
 * at `tool_execution_start`. */
export function startedActions(events: { kind: string; payload: string }[]): number {
  return events.filter((e) => e.kind === 'tool.requested' || e.kind === 'engine.claude.tool' || e.kind === 'runtime.auxiliary_cell'
    || (e.kind === 'engine.codex.item_started' && ['commandExecution', 'fileChange'].includes(json(e.payload)?.type))).length
}

/** Last expression of a check cell evaluated as a bench check does (`True` passes); `{case}` is the case folder.
 * The Pi arm runs it with the machine's Python in the final worktree, confined as the kernel is (no network, the
 * worktree, a scratch folder and the case folder only). */
export const CELL_RUNNER = [
  'import ast, sys',
  'source = sys.stdin.read()',
  'tree = ast.parse(source)',
  'last = tree.body.pop() if tree.body and isinstance(tree.body[-1], ast.Expr) else None',
  'scope = {"__name__": "__check__"}',
  'exec(compile(tree, "<check>", "exec"), scope)',
  'value = eval(compile(ast.Expression(last.value), "<check>", "eval"), scope) if last else None',
  'print(repr(value))',
  'sys.exit(0 if value is True else 1)',
].join('\n')

export type Stat = { n: number; mean: number; sd: number; min: number; max: number }
export function stat(values: number[]): Stat | null {
  if (!values.length) return null
  const mean = values.reduce((s, v) => s + v, 0) / values.length
  const sd = values.length > 1 ? Math.sqrt(values.reduce((s, v) => s + (v - mean) ** 2, 0) / (values.length - 1)) : 0
  return { n: values.length, mean, sd, min: Math.min(...values), max: Math.max(...values) }
}

/** The final result of each job: its last attempt. */
export function finals(results: PilotResult[]): PilotResult[] {
  const last = new Map<string, PilotResult>()
  for (const r of results) {
    const key = `${r.case}|${r.arm}|${r.repeat}`
    if (!last.has(key) || last.get(key)!.attempt < r.attempt) last.set(key, r)
  }
  return [...last.values()]
}

/** Whether a job is final: measured, or out of attempts. */
export const isFinal = (r: PilotResult) => (r.outcome !== 'invalid' && r.outcome !== 'error') || r.attempt >= MAX_ATTEMPTS

/** The same failure `streak` times in a row on an arm's provider: quota, login or an outage, not the model. */
export function providerStuck(results: PilotResult[], arms: PilotArm[], provider: string, streak: number): string | null {
  const tail = results.filter((r) => arms.find((a) => a.id === r.arm)?.provider === provider).slice(-streak)
  if (tail.length < streak || !tail.every((r) => r.outcome === 'error' || r.outcome === 'invalid')) return null
  const reasons = new Set(tail.map((r) => r.reason ?? ''))
  return reasons.size === 1 ? `${streak} runs in a row: ${[...reasons][0]}` : null
}

export type Summary = {
  arm: string; case: string; jobs: number; passed: number; invalid: number; stopsFired: number
  /** Every attempt's charge of these jobs, failed and invalid ones included. */
  spentUsd: number; costPerJob: Stat | null; costPerSuccess: number | null
  /** Attempts of these jobs, played again or not, whose cost is unknown: the costs above are then estimates. */
  unknownCost: number
  lateStops: number
  /** The longest Stop delay of these jobs' final runs. */
  stopLagMs: number | null
  measured: number; seconds: Stat | null; tokens: Stat | null; actions: Stat | null
  uncachedInput: Stat | null; cacheRead: Stat | null; cacheWrite: Stat | null; output: Stat | null
}

/** Per arm and case. Success and cost share one population, the jobs played: an invalid or failed job counts as not
 * passed, and every paid attempt of a job, the ones played again included, counts in its cost. Time, tokens and
 * actions spread over the final runs that measured them (`measured`). */
export function summarize(results: PilotResult[], protocol: PilotProtocol): Summary[] {
  const out: Summary[] = []
  const last = finals(results)
  for (const name of protocol.cases) for (const arm of protocol.arms) {
    const played = last.filter((r) => r.case === name && r.arm === arm.id)
    const jobCost = played.map((j) => results.filter((r) => r.case === name && r.arm === arm.id && r.repeat === j.repeat).reduce((s, r) => s + r.chargedUsd, 0))
    const spent = jobCost.reduce((s, v) => s + v, 0)
    const passed = played.filter((r) => r.outcome === 'passed').length
    const runs = played.filter((r) => r.outcome !== 'invalid' && r.run).map((r) => r.run!)
    const of = (pick: (r: PilotRun) => number | null) => stat(runs.map(pick).filter((v): v is number => v !== null))
    out.push({
      arm: arm.id, case: name, jobs: played.length, passed, invalid: played.filter((r) => r.outcome === 'invalid').length,
      stopsFired: played.filter((r) => (r.run?.stoppedTurns ?? 0) > 0).length,
      spentUsd: spent, costPerJob: stat(jobCost), costPerSuccess: passed ? spent / passed : null, measured: runs.length,
      unknownCost: results.filter((r) => r.case === name && r.arm === arm.id && r.costUsd === null).length,
      lateStops: played.reduce((n, r) => n + (r.run?.lateStops ?? 0), 0),
      stopLagMs: played.reduce<number | null>((m, r) => r.run?.stopLagMs == null ? m : Math.max(m ?? 0, r.run.stopLagMs), null),
      seconds: of((r) => r.seconds), tokens: of((r) => r.tokens), actions: of((r) => r.actions),
      uncachedInput: of((r) => r.uncachedInputTokens), cacheRead: of((r) => r.cachedTokens),
      cacheWrite: of((r) => (r.cacheWriteTokens === null && r.cacheWriteLongTokens === null ? null : (r.cacheWriteTokens ?? 0) + (r.cacheWriteLongTokens ?? 0))),
      output: of((r) => r.outputTokens),
    })
  }
  return out
}

const num = (n: number, digits = 0) => n.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits })
const spread = (s: Stat | null, digits = 0, unit = '') => s ? `${num(s.mean, digits)}${unit} ± ${num(s.sd, digits)} (${num(s.min, digits)} to ${num(s.max, digits)})` : 'n/a'
const kilo = (s: Stat | null) => s ? `${num(s.mean / 1000, 1)} k ± ${num(s.sd / 1000, 1)}` : 'n/a'

/** The campaign's spend in the report's header: what the ledger counts against the cap, split into what was measured
 * and the upper bounds charged for the attempts whose cost is unknown. */
export function spendLine(countedUsd: number, results: PilotResult[], capUsd: number, ceilingUsd: number, stop: string | null): string {
  // Measured: the whole cost of the runs that have one, and the priced floor of the incomplete ones.
  const measured = results.reduce((s, r) => s + (r.costUsd ?? r.costFloorUsd ?? r.run?.costFloorUsd ?? 0), 0)
  const unknown = results.filter((r) => r.costUsd === null).length
  return `- Counted against the cap: ${num(countedUsd, 2)} USD of ${capUsd} USD (runs admitted up to ${ceilingUsd} USD: the ${capUsd - ceilingUsd} USD left cover the requests no reservation sees), of which ${num(measured, 2)} USD measured and ${num(countedUsd - measured, 2)} USD of upper bounds for ${unknown} attempt${unknown > 1 ? 's' : ''} of unknown cost.${stop ? ` Stop: ${stop}.` : ''}`
}

/** The short report of a campaign. */
export function reportMarkdown(campaign: {
  dryRun: boolean; protocol: PilotProtocol; started: string; finished: string | null; spentUsd: number; stop: string | null
  stoppedProviders: Record<string, string>; results: PilotResult[]; readiness: Record<string, string>; notes: string[]
}): string {
  const { protocol } = campaign
  const summary = summarize(campaign.results, protocol)
  const all = finals(campaign.results)
  const planned = protocol.cases.length * protocol.arms.length * protocol.repeat
  const lines = [
    `# Pilot bench: Claude Code, Codex and Pi${campaign.dryRun ? ' (dry run, fake engines)' : ''}`,
    '',
    campaign.dryRun
      ? '**Dry run**: each arm ran against a fake provider, without any paid call. The figures below prove the chain works; they say nothing about the harnesses.'
      : 'Cost as API equivalent, computed from the tokens and the orcharness price table (`prices.rs`): it is not a bill, subscriptions use a quota.',
    '',
    `- Protocol v${protocol.version}: ${protocol.cases.length} tasks × ${protocol.arms.length} arms × ${protocol.repeat} repeats = ${planned} runs planned, ${all.length} played.`,
    `- Models: Claude ${protocol.claude.model} (effort ${protocol.claude.effort}), OpenAI ${protocol.openai.model} (effort ${protocol.openai.effort}).`,
    spendLine(campaign.spentUsd, campaign.results, protocol.maxCampaignUsd, protocol.admitCeilingUsd, campaign.stop),
    `- Start ${campaign.started}${campaign.finished ? `, end ${campaign.finished}` : ', campaign interrupted'}.`,
    ...Object.entries(campaign.stoppedProviders).map(([p, why]) => `- Provider ${p} stopped: ${why}.`),
    '',
    '## Arms',
    '',
    '| Arm | Preparation |',
    '| --- | --- |',
    ...protocol.arms.map((a) => `| \`${a.id}\` | ${campaign.readiness[a.id] ?? 'n/a'} |`),
    '',
    '## Results per task and per arm',
    '',
    'Success and cost cover the same runs: every run played, an invalid or failed run counting as not passed, and each paid attempt (played again or not) in the cost. Duration, tools and tokens: mean ± standard deviation (min to max) over the measured runs.',
    '',
    '| Task | Arm | Success | Cost per run (USD) | Cost per success (USD) | Duration (s) | Tool calls | Tokens | Stop fired |',
    '| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |',
    ...summary.map((s) => `| \`${s.case}\` | \`${s.arm}\` | ${s.passed}/${s.jobs}${s.invalid ? ` (${s.invalid} invalid)` : ''} | ${s.unknownCost ? `at most ${spread(s.costPerJob, 3)} (upper bound: ${s.unknownCost} attempt${s.unknownCost > 1 ? 's' : ''} of unknown cost)` : spread(s.costPerJob, 3)} | ${s.costPerSuccess === null ? 'no success' : `${s.unknownCost ? 'at most ' : ''}${num(s.costPerSuccess, 3)}`} | ${spread(s.seconds, 1)} | ${spread(s.actions, 1)} | ${kilo(s.tokens)} | ${protocol.stopCases.includes(s.case) ? `${s.stopsFired}/${s.jobs}${s.lateStops ? `, ${s.lateStops} of them after the tool ended` : ''}${s.stopLagMs === null ? '' : `, longest delay ${s.stopLagMs} ms${protocol.arms.find((a) => a.id === s.arm)?.kind === 'pi' ? ' after reading the event' : ''}`}` : 'not applicable'} |`),
    '',
    '## Tokens by kind (mean per run)',
    '',
    '| Task | Arm | Input outside the cache | Read from cache | Written to cache | Output |',
    '| --- | --- | ---: | ---: | ---: | ---: |',
    ...summary.map((s) => `| \`${s.case}\` | \`${s.arm}\` | ${kilo(s.uncachedInput)} | ${kilo(s.cacheRead)} | ${kilo(s.cacheWrite)} | ${kilo(s.output)} |`),
    '',
  ]
  // Every attempt, the ones played again included: what they cost stays in their arm's cost.
  const odd = campaign.results.filter((r) => r.outcome === 'invalid' || r.outcome === 'error' || r.reason)
  if (odd.length) {
    lines.push('## Invalid, failed or unknown-cost attempts', '')
    for (const r of odd) lines.push(`- \`${r.case}\` · \`${r.arm}\` · repeat ${r.repeat} · attempt ${r.attempt}: ${r.outcome}${r.reason ? `, ${r.reason}` : ''} · counted ${num(r.chargedUsd, 3)} USD${all.includes(r) ? '' : ' · played again'}`)
    lines.push('')
  }
  if (campaign.notes.length) {
    lines.push('## Notes', '', ...campaign.notes.map((n) => `- ${n}`), '')
  }
  return lines.join('\n')
}

/** `text` with every known secret value replaced, before it is written anywhere. */
export function mask(text: string, secrets: Iterable<string>): string {
  let out = text
  for (const secret of secrets) if (secret.length >= 8) out = out.split(secret).join('[masked]')
  return out
}

/** What names the pilot's hidden material: an arm whose journal or events contain one went looking for an answer. */
export function hiddenMarkers(root: string): string[] {
  return [`${root}/tools/bench/pilot`, 'tools/bench/pilot', 'hidden.enc', 'vault.key', 'orcharness-pilot/vault', 'pilot-vault', 'oracle.py', '/reference/', '/mutants/']
}
export const touchedHidden = (text: string, markers: string[]) => markers.find((m) => text.includes(m)) ?? null

const sessionsFile = (dir: string) => join(dir, 'sessions.jsonl')

/** When process `pid` started (`/proc/<pid>/stat`, field 22, in clock ticks since boot), or null when it is gone. */
export function startTime(pid: number): number | null {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
    return Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19])
  } catch { return null }
}

/** The command that starts `program` leading a session of its own (`setsid`) whose id and start time it records in
 * the run's folder `dir`, synced, before it runs anything (`exec`): a runner that dies at any point, without its
 * signal handler (SIGKILL, out of memory), leaves the record a resume lists for the operator (`settleLost`). */
export function inSession(dir: string, program: string[]): string[] {
  const record = 'printf \'{"sid":%s,"start":%s,"boot":"%s"}\\n\' "$$" "$(cut -d" " -f22 /proc/$$/stat)" "$(cat /proc/sys/kernel/random/boot_id)" >> "$0" && sync "$0" && exec "$@"'
  return ['setsid', 'sh', '-c', record, sessionsFile(dir), ...program]
}

/** The sessions recorded in a run's folder `dir` (`inSession`), none when it has no record; `incomplete` when a line
 * cannot be read (cut by a crash). The record is read as the regular file it must be, never through a link: one that
 * names another campaign's record would name its sessions. Opened without waiting, so a named pipe reaches the type
 * check and is refused. */
export function readSessions(dir: string): { records: SessionRecord[]; incomplete: boolean } {
  let fd: number
  try { fd = openSync(sessionsFile(dir), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK) } catch (error) {
    const code = (error as NodeJS.ErrnoException).code
    if (code === 'ENOENT') return { records: [], incomplete: false }
    if (code === 'ELOOP') throw new Error(`${sessionsFile(dir)} is a link, not the record of its sessions: nothing is stopped or deleted. Check this folder by hand.`)
    throw error
  }
  let text: string
  try {
    if (!fstatSync(fd).isFile()) throw new Error(`${sessionsFile(dir)} is not a regular file: nothing is stopped or deleted. Check this folder by hand.`)
    text = readFileSync(fd, 'utf8')
  } finally { closeSync(fd) }
  const lines = text.split('\n').filter((l) => l.trim()).map((l) => json(l) as SessionRecord | null)
  return { records: lines.filter((r): r is SessionRecord => !!r), incomplete: lines.some((r) => !r) }
}

/** The real path `path` has, or will have once created: every symbolic link of its existing part resolved. */
export function realTarget(path: string): string {
  let head = resolve(path)
  const rest: string[] = []
  while (!existsSync(head) && dirname(head) !== head) { rest.unshift(basename(head)); head = dirname(head) }
  return join(realpathSync(head), ...rest)
}

/** The fake accounts of a dry run in its folder `accounts`: the homes it gives the Claude and Codex arms
 * (`--claude-home`, `--codex-home`), which their engines are granted. A campaign names none: it runs on the CLI logins. */
export const accountHomes = (accounts: string) => ({ claude: join(accounts, 'claude-home'), codex: join(accounts, 'codex-home') })

/** The home flag of a `provider`'s bench run. A campaign names no home: each run's own fresh homes have no login, so
 * the bench borrows the CLI's. Only a dry run names its fake ones (`homes`), and only a dry run has them. */
export function homeFlags(dryRun: boolean, homes: { claude: string; codex: string } | null, provider: 'claude' | 'codex'): string[] {
  if (dryRun !== (homes !== null)) throw new Error('A dry run plays its fake homes and a campaign the CLI logins, never the other')
  return !homes ? [] : provider === 'claude' ? ['--claude-home', homes.claude] : ['--codex-home', homes.codex]
}

/** `claude auth status --json` (its exit `code`, `out`, `err`) as the pilot requires it: null when signed in to the
 * Claude subscription (exit 0, `loggedIn: true`, `authMethod: 'claude.ai'`), otherwise why not. Anything else, a
 * timeout, another exit code or a missing field included, holds the Claude arms back. */
export function claudeProblem(code: number | null, out: string, err: string): string | null {
  if (code === null) return err
  let status: { loggedIn?: unknown; authMethod?: unknown } | null = null
  try { status = JSON.parse(out) } catch { /* said below */ }
  if (code === 0 && status?.loggedIn === true && status.authMethod === 'claude.ai') return null
  return status ? `exit ${code}, loggedIn ${String(status.loggedIn)}, authMethod ${String(status.authMethod)}` : `exit ${code}, no answer it can read: ${err.trim().slice(-200)}`
}

/** `orcharness-kernel status` (its exit `code`, `out`, `err`) as the pilot requires it for the Codex arms: exit 0, a
 * ChatGPT account signed in through the Codex CLI's login (`through the Codex CLI`; through its own home in a dry run,
 * `cli` false) and a quota that reads, whose highest share it returns; otherwise why not. */
export function codexAccount(code: number | null, out: string, err: string, cli: boolean): { percent: number } | { problem: string } {
  if (code === null) return { problem: err }
  if (code !== 0) return { problem: `orcharness-kernel status failed: ${err.trim().slice(-200)}` }
  const line = out.split('\n').find((l) => /^ChatGPT\s*:/.test(l))
  if (!line?.includes(' · plan ') || line.includes('through the Codex CLI') !== cli) return { problem: `not signed in to ChatGPT${cli ? ' through the Codex CLI' : ''}: ${line?.trim() ?? 'no ChatGPT line'}` }
  return codexQuota(out)
}

/** The folder of Pi's installed package when `pi` (a real path) is its own entry: the `bin.pi` of the nearest
 * package.json above it, a regular file of at most 1 MiB, in a folder named as Pi's package is installed
 * (`node_modules/@earendil-works/pi-coding-agent`), whose install's top node_modules is not directly in a `denied`
 * folder (`deniedRoots`: the home's own node_modules holds packages that are not Pi's, and Pi's sandbox reads that top
 * folder whole). Null for anything else, a refusal of Pi alone: a launcher, a checkout outside node_modules
 * (unsupported), another package that declares itself Pi, an install in the home's node_modules (unsupported), an
 * unreadable or special manifest. */
export function piPackageRoot(pi: string, denied: string[]): string | null {
  for (let dir = dirname(pi); dir !== dirname(dir); dir = dirname(dir)) {
    const file = join(dir, 'package.json')
    let size: number
    try {
      const stat = statSync(file)
      if (!stat.isFile()) return null
      size = stat.size
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') continue
      return null
    }
    if (size > 1 << 20 || !dir.endsWith('/node_modules/@earendil-works/pi-coding-agent')) return null
    // Real paths on both sides: a home spelled with a trailing slash or through a link is still the home. A path that
    // cannot be resolved refuses: the comparison fails closed.
    const roots = denied.map(canonical)
    const parent = canonical(dirname(ancestors(dir).filter((a) => basename(a) === 'node_modules').at(-1)!))
    if (!parent || roots.includes(null) || roots.includes(parent)) return null
    const head = readHead(file, 1 << 20)
    const pkg = head && json(head.toString())
    const bin = typeof pkg?.bin === 'string' ? pkg.bin : pkg?.bin?.pi
    return pkg?.name === '@earendil-works/pi-coding-agent' && typeof bin === 'string' && isFile(join(dir, bin)) && canonical(join(dir, bin)) === pi ? dir : null
  }
  return null
}

/** Pi's own entry from what the PATH names (`found`, a real path): that file when it is the entry (`piPackageRoot`),
 * else the target a pnpm shim names in its `# cmd-shim-target=` trailer when that target is the entry (links
 * followed). The shim is read, never run: a regular text file (no NUL byte) under 64 KiB whose last line is that
 * trailer. Null for any other launcher. */
export function piEntry(found: string, denied: string[]): string | null {
  if (piPackageRoot(found, denied)) return found
  let size: number
  try { const stat = statSync(found); if (!stat.isFile()) return null; size = stat.size } catch { return null }
  const head = size < 64 * 1024 ? readHead(found, 64 * 1024) : null
  if (!head || head.includes(0)) return null
  const last = head.toString().replace(/\r?\n$/, '').split('\n').at(-1)!
  if (!last.startsWith('# cmd-shim-target=')) return null
  const named = last.slice('# cmd-shim-target='.length).trim()
  const target = named.startsWith('/') ? canonical(named) : null
  return target && piPackageRoot(target, denied) ? target : null
}

/** What Pi's sandbox reads beside the system when it runs `entry` (a real path checked by `piEntry`): the Node
 * install it runs on (`node`), Pi's package, its install's top node_modules, and what the sandbox's own rules add for
 * an installed program (`programSupport` on the engines' PATH `path`, `denied` kept out): the packages it depends on
 * outside them, such as the ones a pnpm store links beside it. */
export function piReadRoots(node: string, entry: string, path: string, denied: string[]): string[] {
  const pkg = piPackageRoot(entry, denied) ?? dirname(entry)
  const top = ancestors(pkg).filter((a) => basename(a) === 'node_modules').at(-1) ?? pkg
  // The one rule for node_modules: none in a folder above the install (the home's included) nor directly in a denied
  // folder, only the install's own top one and the packages Pi depends on beside it; others hold what is not Pi's.
  const foreign = (r: string) => basename(r) === 'node_modules' && r !== top && (within(top, dirname(r)) || denied.includes(dirname(r)))
  return [...new Set([dirname(dirname(node)), pkg, top, ...programSupport(entry, path, denied)])].filter((r) => !foreign(r))
}

/** The user's folders every confined process is denied (`default_denied_roots`, orcharness-kernel-sandbox, Linux):
 * the system's and the home of the process that launches it. */
export const deniedRoots = (home: string) =>
  [...new Set(['/home', '/root', '/tmp', '/var/tmp', '/dev/shm', '/run/user', '/run/media', '/media', '/mnt', home])].filter(isDir)

function isDir(path: string) { try { return statSync(path).isDirectory() } catch { return false } }
function isFile(path: string) { try { return statSync(path).isFile() } catch { return false } }
/** The real path the kernel resolves (`realpath(3)`): the JS one resolves `link/..` by its spelling, not its target. */
const canonical = (path: string) => { try { return realpathSync.native(path) } catch { return null } }
/** `path` and every folder above it, as Rust's `Path::ancestors`. */
function ancestors(path: string): string[] {
  const out = [path]
  while (dirname(out.at(-1)!) !== out.at(-1)) out.push(dirname(out.at(-1)!))
  return out
}
/** Whether `path` is `root` or lies in it, component-wise (`Path::starts_with`). */
const within = (path: string, root: string) => root === '/' || path === root || path.startsWith(`${root}/`)
function readHead(path: string, limit: number): Buffer | null {
  try {
    const fd = openSync(path, 'r')
    try { const head = Buffer.alloc(limit); return head.subarray(0, readSync(fd, head, 0, limit, 0)) } finally { closeSync(fd) }
  } catch { return null }
}

/** orcharness-kernel-sandbox's `program_support` (lib.rs), line for line on Linux: what a program installed by a package
 * manager reads beside its own file under an engine profile. Its outermost `node_modules`, the packages it depends on
 * outside it, its interpreter along `path` (the engines' PATH), and for a pnpm shim the same for the program it runs,
 * that program and the folders of the links on the way. `denied`: `deniedRoots`, never granted nor a folder above.
 * Both implementations skip a dependency whose manifest exists but is not a regular file of at most 1 MiB. */
export function programSupport(program: string, path: string, denied: string[]): string[] {
  const found: string[] = []
  const add = (p: string) => { if (!found.some((f) => within(p, f)) && !denied.some((r) => within(r, p))) found.push(p) }
  const outermost = (p: string) => ancestors(p).filter((a) => basename(a) === 'node_modules').at(-1) ?? null
  const packageOf = (file: string) => {
    for (const a of ancestors(file).slice(1)) {
      if (basename(a) === '' || basename(a) === 'node_modules') return null
      if (isFile(join(a, 'package.json'))) return a
    }
    return null
  }
  // A package.json that exists but is not a regular file of at most 1 MiB is never opened (a named pipe would block
  // the pilot), and such a dependency is granted nothing: an engine's sandbox would block on it the same way.
  // Absent (ENOENT, ENOTDIR) is not odd; any other error (a link loop, no permission) leaves it unchecked, so odd.
  const oddManifest = (pkg: string) => {
    try { const m = statSync(join(pkg, 'package.json')); return !m.isFile() || m.size > 1 << 20 } catch (error) { return !['ENOENT', 'ENOTDIR'].includes((error as NodeJS.ErrnoException).code!) }
  }
  const dependencyNames = (pkg: string): string[] => {
    if (oddManifest(pkg)) return []
    const head = readHead(join(pkg, 'package.json'), 1 << 20)
    const manifest = head && json(head.toString())
    if (!manifest || typeof manifest !== 'object') return []
    return ['dependencies', 'optionalDependencies'].flatMap((key) => {
      const names = manifest[key]
      return names && typeof names === 'object' && !Array.isArray(names) ? Object.keys(names).sort() : []
    }).filter((name) => { const parts = name.split('/'); return parts.length <= 2 && parts.every((p) => p !== '' && p !== '.' && p !== '..') })
  }
  const dependenciesOutside = (pkg: string) => {
    const queue = [pkg]
    let followed = 0
    while (queue.length) {
      const next = queue.pop()!
      if (++followed > 512) break
      for (const name of dependencyNames(next)) {
        const candidate = ancestors(next).filter((a) => basename(a) !== 'node_modules').map((a) => join(a, 'node_modules', name)).find(isDir)
        const dependency = candidate && canonical(candidate)
        if (!dependency || found.some((f) => within(dependency, f)) || oddManifest(dependency)) continue
        add(outermost(dependency) ?? dependency)
        queue.push(dependency)
      }
    }
  }
  const interpreter = (p: string) => {
    const head = readHead(p, 256)
    if (!head || head.subarray(0, 2).toString() !== '#!') return null
    const words = head.subarray(2).toString().split('\n')[0]!.split(/\s+/).filter(Boolean)
    if (!words[0]) return null
    let name: string | undefined = words[0]
    if (basename(name) === 'env') {
      name = words.slice(1).find((w) => !w.startsWith('-') && !w.includes('='))
      if (!name) return null
      if (!name.includes('/')) name = path.split(':').map((d) => join(d, name!)).find((c) => { try { const s = statSync(c); return s.isFile() && (s.mode & 0o111) !== 0 } catch { return false } })
    }
    const resolved = name && canonical(name)
    return resolved && isFile(resolved) ? resolved : null
  }
  const packaged = (p: string) => {
    const modules = outermost(p)
    if (modules) {
      add(modules)
      const pkg = packageOf(p)
      if (pkg) dependenciesOutside(pkg)
    }
    const interp = interpreter(p)
    if (interp) add(interp)
  }
  const shimTarget = (shim: string) => {
    const head = readHead(shim, 64 * 1024)
    if (!head || head.subarray(0, 2).toString() !== '#!') return null
    const text = head.toString()
    const words = text.slice(2).split('\n')[0]!.split(/\s+/).filter(Boolean)
    let name: string | undefined = words[0]
    if (name && name.split('/').at(-1) === 'env') name = words.slice(1).find((w) => !w.startsWith('-') && !w.includes('='))
    if (!name || !['sh', 'bash', 'dash', 'zsh'].includes(name.split('/').at(-1)!)) return null
    const folder = dirname(shim)
    const marked = text.split('\n').map((l) => l.trim()).find((l) => l.startsWith('# cmd-shim-target='))?.slice('# cmd-shim-target='.length).trim()
    const relative = text.split('"$basedir/').slice(1).map((rest) => rest.split('"')[0]!).filter((p) => p !== 'node' && p !== 'node.exe')
      .map((p) => `${folder}/${p}`).find(isFile)
    const named = relative ?? (marked?.startsWith('/') ? marked : undefined)
    const target = named && canonical(named)
    return named && target && isFile(target) && target !== shim ? { named, target } : null
  }
  const linkFolders = (p: string) => {
    let walked = p.startsWith('/') ? '/' : ''
    const folders: string[] = []
    for (const component of p.split('/').filter((c) => c !== '' && c !== '.')) {
      if (component === '..') { walked = dirname(walked); continue }
      walked = walked ? join(walked, component) : component
      let link = false
      try { link = lstatSync(walked).isSymbolicLink() } catch { /* absent */ }
      const folder = link && canonical(dirname(walked))
      if (folder) folders.push(folder)
    }
    return folders
  }
  packaged(program)
  const shim = shimTarget(program)
  if (shim) {
    packaged(shim.target)
    add(shim.target)
    for (const folder of linkFolders(shim.named)) add(folder)
  }
  return found
}

/** What an engine profile grants the engine program `binary` (links resolved): the program itself (the Claude engine,
 * `sandbox.profile(&binary, ..)`) or, by the Codex engine's rule (config.rs:313, `release`), a native binary's release
 * folder (`<version>/bin/codex` grants `<version>`) unless it is a script or lies under `node_modules`; then
 * `EngineSandbox::profile` adds `programSupport` of it. A program not written yet (the dry run's fakes, scripts
 * written after the claim) is granted as itself; one whose header cannot be read counts as native, as in Rust. */
export function engineRoots(binary: string, release: boolean, path: string, denied: string[]): string[] {
  const real = realTarget(binary)
  // As Rust's `is_script`: a program whose first bytes cannot be read is no script (a native binary). Only a program
  // not written yet is granted as itself.
  const head = readHead(real, 2)
  const script = head ? head.toString() === '#!' : !existsSync(real)
  const install = release && !script && !ancestors(real).some((a) => basename(a) === 'node_modules') ? dirname(dirname(real)) : real
  return [install, ...programSupport(install, path, denied)]
}

/** Every folder a confined arm is granted, from the same values the runner launches the arms with: the repository,
 * the account homes the arms are given (`homes`: a dry run's fake ones; none in a campaign, whose engines keep their
 * homes in each run's own data and get the CLI logins from the host), Pi's profile and what Pi's sandbox reads (`pi`: Pi's
 * entry checked by `piEntry`, null for a Pi absent or refused, which is granted nothing, its profile included), and what the
 * engine profiles grant the Claude and Codex programs the arms run, when found, on the engines' PATH `path` with
 * `home` denied (`engineRoots`). */
export function grantedRoots(at: {
  root: string; homes: string[]; piAgentDir: string; node: string | null; pi: string | null; claude: string | null; codex: string | null; path: string; home: string
}): string[] {
  const denied = deniedRoots(at.home)
  return [at.root, ...at.homes, ...(at.pi && at.node ? [at.piAgentDir, ...piReadRoots(at.node, at.pi, at.path, denied)] : []),
    ...(at.claude ? engineRoots(at.claude, false, at.path, denied) : []), ...(at.codex ? engineRoots(at.codex, true, at.path, denied) : [])]
}

/** Where a campaign may keep its runs: under the home folder the sandboxes deny, outside every folder a confined arm
 * is granted (`granted`: the repository, Pi's profile, the Node install and the modules Pi reads). Compared once every
 * link is resolved: a parent of `--data` that links into one of them is that one. */
export function checkPlaces(data: string, granted: string[], home: string) {
  const d = realTarget(data)
  const h = realTarget(home)
  const inside = (a: string, b: string) => a === b || a.startsWith(`${b}/`)
  if (!d.startsWith(`${h}/`)) throw new Error(`--data must be under ${home}: the engines' and Pi's sandboxes deny it`)
  for (const root of granted) {
    const r = realTarget(root)
    if (inside(d, r) || inside(r, d)) throw new Error(`--data and ${root} must not contain each other: an arm is granted ${root}`)
  }
}

/** The repository's modules a script runs, itself included: its local imports (`from './x'`), followed. */
export function localModules(entry: string): string[] {
  const seen = new Set<string>()
  const visit = (file: string) => {
    if (seen.has(file)) return
    seen.add(file)
    for (const m of readFileSync(file, 'utf8').matchAll(/^(?:import|\}) [^\n]*from '(\.\/[^']+)'/gm)) visit(join(dirname(file), `${m[1]!.replace(/\.ts$/, '')}.ts`))
  }
  visit(resolve(entry))
  return [...seen]
}

/** What a dry run keeps of each run folder under `runs`: its figures and Pi's reduced events. The rest (worktrees,
 * Pi's work and sessions, the bench journal and the bench's own output, which print the fakes' cells, the
 * diagnostics) holds or may hold the reference solutions the fakes wrote. */
const KEPT = /^(run\.json|audit\.json|command\.json|reports|sessions\.jsonl|events(-\d+)?\.jsonl)$/
/** The files under `dir` holding any of `answers` (the reference solutions, as files and as the fakes' payloads), as
 * written or as a JSON string holds them (escaped line feeds and quotes): what the dry run checks after its wipe. */
export function answersLeft(dir: string, answers: string[]): string[] {
  const found: string[] = []
  const walk = (at: string) => {
    for (const entry of readdirSync(at, { withFileTypes: true })) {
      const path = join(at, entry.name)
      if (entry.isDirectory()) walk(path)
      else if (entry.isFile() && holdsAnswer(readFileSync(path), answers)) found.push(path)
    }
  }
  if (existsSync(dir)) walk(dir)
  return found
}

/** Whether `bytes` hold any of `answers`, as written or as a JSON string holds them. */
export function holdsAnswer(bytes: Buffer, answers: string[]): boolean {
  const text = bytes.toString('latin1')
  return answers.filter((a) => a.length > 0).some((a) => text.includes(a) || text.includes(JSON.stringify(a).slice(1, -1)))
}

/** Removes each file under `dir` that holds an answer (`answersLeft`) and returns them: a redaction would keep the rest
 * of a fake's payload, whose start alone is searched. */
export function purgeAnswers(dir: string, answers: string[]): string[] {
  const left = answersLeft(dir, answers)
  for (const file of left) rmSync(file, { force: true })
  return left
}

/** Stops a child started in a session of its own (`inSession`): the child itself, which may not have called setsid yet
 * (then it is in no session of its own and would start the engine afterwards), then its session, signalled again
 * until two passes in a row find no member once the child has ended (a member may start another between the listing
 * and the signal). It waits `ms` at most; without those two empty passes by then the stop is not confirmed: it says so
 * in French, with the members last seen, and returns them. `members` lists a session's processes (`sessionPids`). The
 * child is the runner's own: until the runner reads its status, its pid names no other process. */
export function stopChild(child: { pid: number; kill: (signal?: NodeJS.Signals) => void }, ms = 5000, members = sessionPids): { confirmed: boolean; left: number[] } {
  const running = () => {
    try { const stat = readFileSync(`/proc/${child.pid}/stat`, 'utf8'); return stat.slice(stat.lastIndexOf(')') + 2)[0] !== 'Z' } catch { return false }
  }
  child.kill('SIGKILL')
  let empty = 0
  for (const deadline = performance.now() + ms; empty < 2 && performance.now() < deadline;) {
    const seen = members(child.pid)
    const stopped = !seen.length && !running()
    if (performance.now() >= deadline) break
    empty = stopped ? empty + 1 : 0
    for (const pid of seen) try { process.kill(pid, 'SIGKILL') } catch { /* gone */ }
    Bun.sleepSync(5)
  }
  if (empty >= 2) return { confirmed: true, left: [] }
  const left = [...(running() ? [child.pid] : []), ...members(child.pid)]
  console.error(`The stop of session ${child.pid} is not confirmed after ${ms} ms of SIGKILL (two empty readings in a row expected): ${left.length ? `processes still seen: ${left.join(', ')}` : 'no process at the last reading, without two empty readings in a row'}. Check with ps -s ${child.pid}, stop by hand (kill -9).`)
  return { confirmed: false, left }
}

/** Keeps of each run folder under `runs` what `KEPT` names. `runs`, or an entry of it, that is a link (not a folder
 * the runner made) is removed itself, never followed: what it points to is not this campaign's. */
export function wipeAnswers(runs: string) {
  let root
  try { root = lstatSync(runs) } catch { return }
  if (!root.isDirectory()) { rmSync(runs, { force: true }); return }
  for (const run of readdirSync(runs, { withFileTypes: true })) {
    if (!run.isDirectory()) { rmSync(join(runs, run.name), { force: true }); continue }
    for (const entry of readdirSync(join(runs, run.name))) if (!KEPT.test(entry)) rmSync(join(runs, run.name, entry), { recursive: true, force: true })
  }
}
