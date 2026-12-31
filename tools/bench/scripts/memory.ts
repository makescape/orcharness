// Is a session better with the notes the user approved? Protocol and decision: tools/bench/memory/README.md.
//
//   bun tools/bench/scripts/memory.ts [--provider claude|codex]        preflight, no model call
//   bun tools/bench/scripts/memory.ts --run [--provider …] [--data <dir>]
//   bun tools/bench/scripts/memory.ts --run --package <dir> [--harness kernel|bash] [--arms without,full]
//   bun tools/bench/scripts/memory.ts --probe rounding/full,naming/without --package <dir> …     those runs, no verdict
//   bun tools/bench/scripts/memory.ts --report <dir>/campaign.json     the verdict again, by the rule of today
//   bun tools/bench/scripts/memory.ts --report <campaign> --with <supplement>     both together
//
// --cases a,b and --repeat <n>: a supplement, for some of the cases of an earlier campaign.
//
// Without --package, the Kernel's own bench command plays the runs, built from this repository. With one, its daemons do.
//
// Runs are sequential: the arms share one account and one machine.
import { constants, Database } from 'bun:sqlite'
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, realpathSync, rmSync } from 'node:fs'
import { appendFile, cp, mkdir, readdir, readFile, rename, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import protocolFile from '../memory/protocol.json'
import { play, type HarnessId, type Notes, type Played, type Usage } from './memory-daemon'
import { decide, delivered, jobs, joined, protocolProblems, runProblem, withFact, type ArmId, type BenchRun, type Job, type Protocol, type Result, type Verdict } from './memory-rules'
import { programChanges, programs } from './runtime-rules'

type Fact = { fact: string; findable: boolean }
type Campaign = {
  format: 'orcharness-memory/1'; provider: string; protocol: Protocol; facts: Record<string, Fact>; programs: unknown
  hashes: Record<string, string>; started: string; verdict: Verdict | null
  /** Absent: the Kernel, by its bench command. */
  harness?: HarnessId; package?: string
  results: (Result & { dir: string; usage?: Usage; questions?: number })[]
  discarded: (Job & { dir: string; reason: string })[]
}

const root = resolve(import.meta.dir, '../../..')
const memory = join(root, 'tools/bench/memory')
const binary = join(root, 'target/debug/orcharness-kernel')
const daemon = join(root, 'target/debug/orcharness-kerneld')
const sdk = join(root, 'kernel/claude-sdk/dist/orcharness-kernel-claude-sdk')
const ATTEMPTS = 2

const argv = process.argv.slice(2)
const option = (name: string) => {
  const index = argv.indexOf(name)
  if (index < 0) return undefined
  const value = argv[index + 1]
  if (!value || value.startsWith('--')) throw new Error(`Missing ${name} value`)
  return value
}
const harness = (option('--harness') ?? 'kernel') as HarnessId
const shipped = option('--package') && resolve(option('--package')!)
const played = (protocolFile as Protocol).harnesses![harness]
if (!played) throw new Error(`No harness ${harness}: ${Object.keys((protocolFile as Protocol).harnesses!).join(', ')}`)
const protocol: Protocol = {
  ...(protocolFile as Protocol), arms: (option('--arms')?.split(',') as ArmId[] | undefined) ?? played.arms,
  cases: option('--cases')?.split(',') ?? protocolFile.cases, repeat: Number(option('--repeat') ?? protocolFile.repeat),
}
for (const name of protocol.cases) if (!protocolFile.cases.includes(name)) throw new Error(`No case ${name}: ${protocolFile.cases.join(', ')}`)
const digest = (bytes: Uint8Array | string) => createHash('sha256').update(bytes).digest('hex')
const text = (bytes: Uint8Array | undefined) => new TextDecoder().decode(bytes ?? new Uint8Array())

async function facts(): Promise<Record<string, Fact>> {
  const out: Record<string, Fact> = {}
  for (const name of protocol.cases) out[name] = JSON.parse(await readFile(join(memory, 'cases', name, 'memory.json'), 'utf8'))
  return out
}

function report(campaign: Campaign) {
  const findable = Object.entries(campaign.facts).filter(([, fact]) => fact.findable).map(([name]) => name)
  const said = decide(campaign.protocol, findable, campaign.results)
  for (const [name, passes] of Object.entries(said.passes)) {
    const runs = (arm: string) => campaign.results.filter((run) => run.case === name && run.arm === arm).length
    console.info(`${name.padEnd(14)} ${Object.entries(passes).map(([arm, n]) => `${arm} ${n}/${runs(arm)}`).join(' · ')}`)
  }
  const share = (change: number | null | undefined) => (change == null ? '?' : `${change > 0 ? '+' : ''}${(change * 100).toFixed(1)} %`)
  for (const [name, arms] of Object.entries(said.findable)) for (const [arm, { tokens, actions }] of Object.entries(arms)) {
    const before = said.findable[name]!.without
    const against = (now: number | null, then: number | null | undefined) => (arm === 'without' || !then || now === null ? '' : ` (${share((now - then) / then)})`)
    console.info(`${name}, ${arm}: mean ${tokens === null ? '?' : Math.round(tokens)} tokens${against(tokens, before?.tokens)}, ${actions?.toFixed(1) ?? '?'} actions${against(actions, before?.actions)}, over the runs that passed`)
  }
  for (const [arm, { tokens, actions }] of Object.entries(said.changes)) console.info(`findable facts, ${arm} against without: ${share(tokens)} tokens, ${share(actions)} actions, one weight per case`)
  const under = campaign.harness ? `${campaign.provider} in ${campaign.harness}` : campaign.provider
  if (said.verdict !== 'unplayed') console.info(`Verdict for ${under}: ${said.verdict}. ${said.reasons.join('; ')}`)
  if (said.full) console.info(`A full memory, ${under}: ${said.full.verdict}. ${said.full.reasons.join('; ')}`)
  return said
}

/** The user's approval, by the harness itself, in the data folder of one run. */
async function keep(dir: string, fact: string) {
  const child = Bun.spawn([daemon, '--data', dir, '--stdio'], {
    env: { ...process.env, ORCHARNESS_KERNEL_FLAGS: 'memory.notes=on' }, stdin: 'pipe', stdout: 'pipe', stderr: Bun.file(join(dir, 'note.log')),
  })
  const params = { key: `bench-${digest(fact).slice(0, 16)}`, scope: 'user', text: fact }
  child.stdin.write(JSON.stringify({ id: 1, method: 'harness_memory_add', params }) + '\n')
  await child.stdin.flush()
  const timer = setTimeout(() => child.kill(), 60_000)
  let buffer = '', answer: { result?: { state?: string }; error?: unknown } | undefined
  const decoder = new TextDecoder()
  for await (const chunk of child.stdout) {
    buffer += decoder.decode(chunk, { stream: true })
    const lines = buffer.split('\n')
    buffer = lines.pop()!
    answer = lines.filter(Boolean).map((line) => JSON.parse(line)).find((line) => line.id === 1)
    if (answer) break
  }
  child.stdin.end()
  await child.exited
  clearTimeout(timer)
  if (answer?.result?.state !== 'active') throw new Error(`The note was not kept: ${JSON.stringify(answer?.error ?? answer ?? 'no answer')}. See ${dir}/note.log`)
}

/** How many times the journal of a run, which has ended, says that notes were given. */
function given(dir: string): number {
  const file = join(dir, 'journal.sqlite3')
  if (!existsSync(file)) return 0
  const url = pathToFileURL(file)
  // macOS SQLite refuses a closed WAL database read-only when its sidecars are gone.
  if (!existsSync(`${file}-wal`)) url.searchParams.set('immutable', '1')
  const journal = new Database(url.href, constants.SQLITE_OPEN_READONLY | constants.SQLITE_OPEN_URI)
  try {
    return (journal.query("SELECT count(*) AS n FROM events WHERE kind = 'memory.given'").get() as { n: number }).n
  } finally { journal.close() }
}

async function record(dir: string): Promise<BenchRun | undefined> {
  const names = await readdir(join(dir, 'reports')).catch(() => [])
  if (names.length !== 1) return undefined
  const markdown = await readFile(join(dir, 'reports', names[0]!), 'utf8')
  const block = markdown.match(/```json orcharness-kernel-bench\s*([\s\S]*?)```/)?.[1]
  return block ? JSON.parse(block).runs[0] : undefined
}

const past = option('--report')
if (past) {
  const read = async (path: string) => JSON.parse(await readFile(resolve(path), 'utf8')) as Campaign
  const campaign = await read(past), more = option('--with')
  report(more ? joined(campaign, await read(more)) : campaign)
  process.exit(0)
}

const provider = option('--provider') ?? 'claude'
const spec = protocol.providers[provider]
if (!spec) throw new Error(`No provider ${provider}: ${Object.keys(protocol.providers).join(', ')}`)
const data = resolve(option('--data') ?? join(tmpdir(), `orcharness-memory-${new Date().toISOString().replaceAll(/[:.]/g, '-')}`))
const all = jobs(protocol)
const known = await facts()

const problems = protocolProblems(protocol)
const filler = JSON.parse(await readFile(join(memory, 'full.json'), 'utf8')) as { user: string[]; project: string[] }
if (!shipped && harness !== 'kernel') problems.push('--harness bash needs --package: its daemon, and the Kernel beside it')
if (!shipped && protocol.arms.includes('full')) problems.push('the arm full needs --package: the notes of a project are kept once it exists')
if (shipped && provider !== 'claude') problems.push('--package plays Claude only')
if (shipped && process.platform !== 'darwin') problems.push('--package confines its checks with sandbox-exec, on macOS')
const validation = Bun.spawnSync(['python3', '-B', join(memory, 'test_cases.py')], { cwd: root })
if (validation.exitCode !== 0) problems.push(`the cases fail their own validation:\n${text(validation.stderr).slice(-2000)}`)
if (!shipped) for (const program of [binary, daemon]) if (!existsSync(program)) problems.push(`absent: ${program} (cargo build --bin orcharness-kernel --bin orcharness-kerneld)`)
if (!shipped && provider === 'claude' && !existsSync(sdk)) problems.push(`Claude SDK bridge absent: bun --cwd kernel/claude-sdk run build`)
if (existsSync(data)) problems.push(`the campaign directory exists: ${data}`)

const command = (job: Job, dir: string) => [binary, 'bench', job.case, '--cases', join(data, 'cases', job.arm), '--engines', spec.engine,
  '--data', dir, '--bench-dir', join(dir, 'reports'), '--yes', ...spec.flags,
  ...(provider === 'codex' ? ['--codex-home', join(homedir(), '.codex')] : []),
  '--turn-timeout', String(protocol.turnTimeout), '--budget-tokens', String(protocol.budgetTokens),
  ...[...protocol.harnessFlags, `memory.notes=${job.arm === 'notes' ? 'on' : 'off'}`].flatMap((flag) => ['--flag', flag])]
const probes = option('--probe')?.split(',').map((name): Job => {
  const [of, arm] = name.split('/')
  if (!protocol.cases.includes(of!) || !protocol.arms.includes(arm as ArmId)) throw new Error(`No run ${name}`)
  return { repeat: 0, case: of!, arm: arm as ArmId }
})
console.info(`${all.length} runs on ${shipped ? `${provider} in ${harness}, by the daemons of ${shipped}` : spec.engine}: ${protocol.cases.length} cases × ${protocol.arms.length} arms (${protocol.arms.join(', ')}) × ${protocol.repeat}. Bound: ${shipped ? '' : `${(all.length * protocol.budgetTokens / 1e6).toFixed(0)} M tokens, `}${Math.ceil(all.length * protocol.turnTimeout / 3600)} h${shipped ? '; the daemons take no bound of tokens' : ''}.`)
console.info(`Private data: ${data}`)
if (!shipped) console.info(`Example command: ${JSON.stringify(command(all[0]!, join(data, 'runs/1')))}`)
if (problems.length) throw new Error(`Not ready:\n- ${problems.join('\n- ')}`)
/** A package has no command that names the programs of the engines: its harnesses take the one of the PATH, whose link
 * is followed once, so that an update of Claude Code meanwhile changes no run. */
const claude = Bun.which('claude')
const pinned = claude ? realpathSync(claude) : undefined
const found = (where: string): ReturnType<typeof programs> => {
  if (!shipped) return programs(binary, where)
  const path = pinned
  const version = path && text(Bun.spawnSync([path, '--version']).stdout).split(' ')[0]
  return { format: 'orcharness-programs/1', claude: { path, version }, codex: {} } as unknown as ReturnType<typeof programs>
}
const programOf = (all: ReturnType<typeof programs>) => (provider === 'claude' ? all.claude : all.codex)
if (!argv.includes('--run') && !probes) {
  const probe = mkdtempSync(join(tmpdir(), 'orcharness-memory-programs-'))
  try {
    const engine = programOf(found(probe))
    console.info(`Program: ${engine.path ?? 'not found'} ${engine.version ?? 'unreadable version'}`)
  } finally { rmSync(probe, { recursive: true, force: true }) }
  console.info('Ready. Nothing was played: add --run.')
  process.exit(0)
}

await mkdir(data, { recursive: true, mode: 0o700 })
// What an arm plays: neither the reference, the wrong answers nor the fact are where an agent could look.
for (const arm of protocol.arms) for (const name of protocol.cases) {
  const to = join(data, 'cases', arm, name)
  await mkdir(to, { recursive: true })
  for (const part of ['case.json', 'oracle.py', 'repo']) await cp(join(memory, 'cases', name, part), join(to, part), { recursive: true })
  if (arm === 'rules') await appendFile(join(to, 'repo/AGENTS.md'), `# Notes for agents\n\n- ${known[name]!.fact}\n`)
}
// The user's own instructions go with each turn of a daemon: the same ones, from the first run to the last.
const own = join(homedir(), '.claude/CLAUDE.md')
const frozen = shipped
  ? [...Object.keys(JSON.parse(await readFile(join(shipped, 'harness.json'), 'utf8')).files).map((file) => join(shipped, file)), ...(existsSync(own) ? [own] : [])]
  : [binary, daemon, ...(provider === 'claude' ? [sdk] : [])]
const hashes = async () => Object.fromEntries(await Promise.all(frozen.map(async (path) => [path, digest(await readFile(path))] as const)))
const probeData = join(data, 'programs-probe')
const recorded = found(probeData)
const engine = programOf(recorded)
if (!engine.path || !engine.version) throw new Error(`${provider}: no program orcharness would run`)
const campaign: Campaign = {
  format: 'orcharness-memory/1', provider, protocol, facts: known, programs: recorded, hashes: await hashes(),
  started: new Date().toISOString(), verdict: null, ...(shipped ? { harness, package: shipped } : {}), results: [], discarded: [],
}
const save = async () => {
  const path = join(data, 'campaign.json')
  await writeFile(`${path}.part`, JSON.stringify(campaign, null, 2), { mode: 0o600 })
  await rename(`${path}.part`, path)
}
await save()

const env = { ...process.env, ORCHARNESS_KERNEL_CLAUDE_SDK: sdk, ORCHARNESS_KERNEL_CLAUDE: recorded.claude.path ?? '', ORCHARNESS_KERNEL_CODEX: recorded.codex.path ?? '' }
/** The notes of a run: the fact alone, or in the middle of a memory filled to its bounds. */
const notesOf = (job: Job): Notes => {
  const { fact } = known[job.case]!
  if (job.arm === 'full') return { user: withFact(filler.user, fact), project: filler.project }
  return { user: job.arm === 'notes' ? [fact] : [], project: [] }
}
async function perform(job: Job, dir: string): Promise<Played & { exit?: number }> {
  if (shipped) {
    const flag = (name: string) => spec!.flags[spec!.flags.indexOf(name) + 1]!
    return play({
      harness, bin: join(shipped, 'bin'), dir, from: join(data, 'cases', job.arm, job.case), claude: engine.path!,
      model: flag('--claude-model'), effort: flag('--claude-effort'), flags: protocol.harnessFlags, notes: notesOf(job),
      timeoutMs: protocol.turnTimeout * 1000,
    }).catch((error: Error) => ({ run: undefined, given: 0, missing: 0, error: error.message }))
  }
  if (job.arm === 'notes') await keep(dir, known[job.case]!.fact)
  const child = Bun.spawn(command(job, dir), { cwd: root, env, stdout: Bun.file(join(dir, 'run.log')), stderr: Bun.file(join(dir, 'stderr.log')) })
  const exit = await child.exited
  return { run: await record(dir), given: given(dir), missing: 0, exit }
}
for (const [index, job] of (probes ?? all).entries()) {
  for (let attempt = 1; ; attempt++) {
    if (JSON.stringify(await hashes()) !== JSON.stringify(campaign.hashes)) throw new Error('A program of orcharness changed during the campaign')
    const changes = programChanges(recorded, found(probeData), [provider])
    if (changes.length) throw new Error(`Engine program changed during the campaign: ${changes.join('; ')}`)
    // The order alone: its path must not tell the agent which arm it plays.
    const dir = join(data, 'runs', `${index + 1}-${attempt}`)
    await mkdir(dir, { recursive: true, mode: 0o700 })
    console.info(`[${index + 1}/${(probes ?? all).length}] ${job.case} · ${job.arm} · ${job.repeat}${attempt > 1 ? ' · again' : ''}`)
    const { run, given: times, missing, questions, usage, error, exit } = await perform(job, dir)
    const problem = runProblem(job.arm, run, times, missing)
    if (!problem) {
      campaign.results.push({ ...job, passed: delivered(run!), tokens: run!.tokens!, actions: run!.actions, ...(usage ? { usage, questions } : {}), dir })
      if (probes) console.info(JSON.stringify({ ...run, given: times, questions, usage }))
      await save()
      break
    }
    campaign.discarded.push({ ...job, dir, reason: `${problem} (${error ?? `exit ${exit}`})` })
    await save()
    if (attempt === ATTEMPTS) throw new Error(`Campaign stopped: ${job.case}/${job.arm} measured nothing twice (${problem}). See ${dir}`)
  }
}
if (!probes) campaign.verdict = report(campaign)
await save()
console.info(`Done: ${join(data, 'campaign.json')}`)
