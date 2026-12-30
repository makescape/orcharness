// Is a session better with the notes the user approved? Protocol and decision: tools/bench/memory/README.md.
//
//   bun tools/bench/scripts/memory.ts [--provider claude|codex]        preflight, no model call
//   bun tools/bench/scripts/memory.ts --run [--provider …] [--data <dir>]
//   bun tools/bench/scripts/memory.ts --report <dir>/campaign.json     the verdict again
//
// Runs are sequential: the arms share one account and one machine.
import { constants, Database } from 'bun:sqlite'
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, rmSync } from 'node:fs'
import { appendFile, cp, mkdir, readdir, readFile, rename, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import protocolFile from '../memory/protocol.json'
import { decide, jobs, protocolProblems, runProblem, type BenchRun, type Job, type Protocol, type Result, type Verdict } from './memory-rules'
import { programChanges, programs } from './runtime-rules'

type Fact = { fact: string; findable: boolean }
type Campaign = {
  format: 'orcharness-memory/1'; provider: string; protocol: Protocol; facts: Record<string, Fact>; programs: unknown
  hashes: Record<string, string>; started: string; verdict: Verdict | null
  results: (Result & { dir: string })[]
  discarded: (Job & { dir: string; reason: string })[]
}

const root = resolve(import.meta.dir, '../../..')
const memory = join(root, 'tools/bench/memory')
const binary = join(root, 'target/debug/orcharness-kernel')
const daemon = join(root, 'target/debug/orcharness-kerneld')
const sdk = join(root, 'kernel/claude-sdk/dist/orcharness-kernel-claude-sdk')
const protocol = protocolFile as Protocol
const ATTEMPTS = 2

const argv = process.argv.slice(2)
const option = (name: string) => {
  const index = argv.indexOf(name)
  if (index < 0) return undefined
  const value = argv[index + 1]
  if (!value || value.startsWith('--')) throw new Error(`Missing ${name} value`)
  return value
}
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
    console.info(`${name.padEnd(14)} ${Object.entries(passes).map(([arm, n]) => `${arm} ${n}/${campaign.protocol.repeat}`).join(' · ')}`)
  }
  for (const [arm, { tokens, actions }] of Object.entries(said.findable)) {
    console.info(`findable facts, ${arm}: median ${tokens ?? '?'} tokens, ${actions ?? '?'} actions over the runs that passed`)
  }
  console.info(`Verdict for ${campaign.provider}: ${said.verdict}. ${said.reasons.join('; ')}`)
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
  report(JSON.parse(await readFile(resolve(past), 'utf8')) as Campaign)
  process.exit(0)
}

const provider = option('--provider') ?? 'claude'
const spec = protocol.providers[provider]
if (!spec) throw new Error(`No provider ${provider}: ${Object.keys(protocol.providers).join(', ')}`)
const data = resolve(option('--data') ?? join(tmpdir(), `orcharness-memory-${new Date().toISOString().replaceAll(/[:.]/g, '-')}`))
const all = jobs(protocol)
const known = await facts()

const problems = protocolProblems(protocol)
const validation = Bun.spawnSync(['python3', '-B', join(memory, 'test_cases.py')], { cwd: root })
if (validation.exitCode !== 0) problems.push(`the cases fail their own validation:\n${text(validation.stderr).slice(-2000)}`)
for (const program of [binary, daemon]) if (!existsSync(program)) problems.push(`absent: ${program} (cargo build --bin orcharness-kernel --bin orcharness-kerneld)`)
if (provider === 'claude' && !existsSync(sdk)) problems.push(`Claude SDK bridge absent: bun --cwd kernel/claude-sdk run build`)
if (existsSync(data)) problems.push(`the campaign directory exists: ${data}`)

const command = (job: Job, dir: string) => [binary, 'bench', job.case, '--cases', join(data, 'cases', job.arm), '--engines', spec.engine,
  '--data', dir, '--bench-dir', join(dir, 'reports'), '--yes', ...spec.flags,
  ...(provider === 'codex' ? ['--codex-home', join(homedir(), '.codex')] : []),
  '--turn-timeout', String(protocol.turnTimeout), '--budget-tokens', String(protocol.budgetTokens),
  ...[...protocol.harnessFlags, `memory.notes=${job.arm === 'notes' ? 'on' : 'off'}`].flatMap((flag) => ['--flag', flag])]
console.info(`${all.length} runs on ${spec.engine}: ${protocol.cases.length} cases × ${protocol.arms.length} arms (${protocol.arms.join(', ')}) × ${protocol.repeat}. Bound: ${(all.length * protocol.budgetTokens / 1e6).toFixed(0)} M tokens, ${Math.ceil(all.length * protocol.turnTimeout / 3600)} h; never measured yet.`)
console.info(`Private data: ${data}`)
console.info(`Example command: ${JSON.stringify(command(all[0]!, join(data, 'runs/1')))}`)
if (problems.length) throw new Error(`Not ready:\n- ${problems.join('\n- ')}`)
const programOf = (found: ReturnType<typeof programs>) => (provider === 'claude' ? found.claude : found.codex)
if (!argv.includes('--run')) {
  const probe = mkdtempSync(join(tmpdir(), 'orcharness-memory-programs-'))
  try {
    const found = programOf(programs(binary, probe))
    console.info(`Program: ${found.path ?? 'not found'} ${found.version ?? 'unreadable version'}`)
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
const frozen = [binary, daemon, ...(provider === 'claude' ? [sdk] : [])]
const hashes = async () => Object.fromEntries(await Promise.all(frozen.map(async (path) => [path, digest(await readFile(path))] as const)))
const probeData = join(data, 'programs-probe')
const recorded = programs(binary, probeData)
const engine = programOf(recorded)
if (!engine.path || !engine.version) throw new Error(`${provider}: no program orcharness would run`)
const campaign: Campaign = {
  format: 'orcharness-memory/1', provider, protocol, facts: known, programs: recorded, hashes: await hashes(),
  started: new Date().toISOString(), verdict: null, results: [], discarded: [],
}
const save = async () => {
  const path = join(data, 'campaign.json')
  await writeFile(`${path}.part`, JSON.stringify(campaign, null, 2), { mode: 0o600 })
  await rename(`${path}.part`, path)
}
await save()

const env = { ...process.env, ORCHARNESS_KERNEL_CLAUDE_SDK: sdk, ORCHARNESS_KERNEL_CLAUDE: recorded.claude.path ?? '', ORCHARNESS_KERNEL_CODEX: recorded.codex.path ?? '' }
for (const [index, job] of all.entries()) {
  for (let attempt = 1; ; attempt++) {
    if (JSON.stringify(await hashes()) !== JSON.stringify(campaign.hashes)) throw new Error('A program of orcharness changed during the campaign')
    const changes = programChanges(recorded, programs(binary, probeData), [provider])
    if (changes.length) throw new Error(`Engine program changed during the campaign: ${changes.join('; ')}`)
    // The order alone: its path must not tell the agent which arm it plays.
    const dir = join(data, 'runs', `${index + 1}-${attempt}`)
    await mkdir(dir, { recursive: true, mode: 0o700 })
    if (job.arm === 'notes') await keep(dir, known[job.case]!.fact)
    console.info(`[${index + 1}/${all.length}] ${job.case} · ${job.arm} · ${job.repeat}${attempt > 1 ? ' · again' : ''}`)
    const child = Bun.spawn(command(job, dir), { cwd: root, env, stdout: Bun.file(join(dir, 'run.log')), stderr: Bun.file(join(dir, 'stderr.log')) })
    const exit = await child.exited
    const run = await record(dir)
    const problem = runProblem(job.arm, run, given(dir))
    if (!problem) {
      campaign.results.push({ ...job, passed: run!.passed, tokens: run!.tokens!, actions: run!.actions, dir })
      await save()
      break
    }
    campaign.discarded.push({ ...job, dir, reason: `${problem} (exit ${exit})` })
    await save()
    if (attempt === ATTEMPTS) throw new Error(`Campaign stopped: ${job.case}/${job.arm} measured nothing twice (${problem}). See ${dir}`)
  }
}
campaign.verdict = report(campaign)
await save()
console.info(`Done: ${join(data, 'campaign.json')}`)
