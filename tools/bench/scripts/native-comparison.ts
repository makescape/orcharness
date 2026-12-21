// Run sequentially: the two harnesses share one provider account and machine.
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, rmSync } from 'node:fs'
import { cp, mkdir, readFile, readdir, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import protocol from '../native-comparison/protocol.json'
import { armArgs, armProblems, programChanges, programs, reviewFile, reviewPolicy, runProblem, type Arm } from './runtime-rules'

const root = resolve(import.meta.dir, '../../..')
const binary = join(root, 'target/debug/orcharness-kernel')
const sdk = join(root, 'kernel/claude-sdk/dist/orcharness-kernel-claude-sdk')
const arg = (name: string) => {
  const index = process.argv.indexOf(name)
  if (index < 0) return undefined
  const value = process.argv[index + 1]
  if (!value || value.startsWith('--')) throw new Error(`Missing ${name} value`)
  return value
}
const data = resolve(arg('--data') ?? `/tmp/orcharness-native-${new Date().toISOString().replaceAll(':', '-')}`)
const pilot = process.argv.includes('--pilot')
const repeats = pilot ? 1 : protocol.repeat
if (!protocol.model.startsWith('claude-opus-') || protocol.effort !== 'medium') throw new Error('Claude reference benchmarks require Opus medium')
const problems = armProblems(protocol.arms as Arm[])
// Native Claude Code reads the user's ~/.claude/CLAUDE.md only from a folder under the home (it walks up
// the parents; `--setting-sources=project,local` keeps it from reading it as the user's): equal rules need both.
if ((protocol.arms as Arm[]).some((arm) => arm.userRules) && !data.startsWith(`${homedir()}/`)) problems.push(`userRules needs --data under ${homedir()}, where native Claude Code reads ~/.claude/CLAUDE.md`)
if (problems.length) throw new Error(`Protocol: ${problems.join('; ')}`)
const digest = (bytes: Uint8Array | string) => createHash('sha256').update(bytes).digest('hex')
type Job = { name: string; arm: Arm; repeat: number; dir: string }
const commandOf = (job: Job) => [binary, 'bench', job.name, '--cases', join(data, 'cases'), '--engines', job.arm.engine,
  '--data', job.dir, '--bench-dir', join(job.dir, 'reports'), '--yes', '--account', protocol.account,
  '--claude-model', protocol.model, '--claude-effort', protocol.effort, '--turn-timeout', '300',
  '--budget-usd', String(protocol.maxRunUsd), '--budget-tokens', '2000000',
  // Keep the long-cache policy; do not attribute a 5m-vs-1h tariff change to the kernel.
  '--claude-cache-ttl', '1h', ...armArgs(job.arm, data)]
const command = commandOf
const jobs: Job[] = Array.from({ length: repeats }, (_, repeat) => protocol.caseNames.flatMap(name => {
  const arms = [...protocol.arms.slice(repeat), ...protocol.arms.slice(0, repeat)]
  return arms.map(arm => ({ name, arm, repeat: repeat + 1, dir: join(data, `${repeat + 1}-${name}-${arm.id}`) }))
})).flat()
console.log(`${pilot ? 'PILOT' : 'CONFIRMATORY'}: ${jobs.length} runs; ${protocol.model}, effort ${protocol.effort}; maximum ${protocol.maxCampaignUsd} USD API equivalent. Native Bash sandbox, kernel isolation retained; no bypass.\nData: ${data}`)
// Estimate from the medium reference of 09/11/2026 (same cases, arms and repetitions, protocol 3): its own runs, summed.
const reference = JSON.parse(await readFile(join(root, 'tools/bench/native-comparison/results/2026-11-09-opus-medium.json'), 'utf8')) as { results: { record: { runs: { tokens: number; seconds: number; costUsd: number }[] } }[] }
const refRuns = reference.results.map(r => r.record.runs[0]!)
const scale = jobs.length / refRuns.length
const total = (field: 'tokens' | 'seconds' | 'costUsd') => refRuns.reduce((s, r) => s + r[field], 0) * scale
console.log(`Estimate: ${(total('tokens') / 1e6).toFixed(2)} M tokens, ${Math.ceil(total('seconds') / 60)} min of runs, ${total('costUsd').toFixed(2)} USD API equivalent (not a subscription bill), from results/2026-11-09-opus-medium.json (${refRuns.length} runs, Claude Code 2.1.319, every candidate of 'verified' reviewed: 12 reviews in 9 runs) × ${scale.toFixed(2)}.`)
console.log(`Example command: ${JSON.stringify(jobs[0] && command(jobs[0]))}`)
if (!process.argv.includes('--run')) {
  if (existsSync(binary)) {
    const probe = mkdtempSync(join(tmpdir(), 'orcharness-native-programs-'))
    try {
      const found = programs(binary, probe).claude
      console.log(`Claude Code orcharness would run: ${found.path ?? 'not found'} ${found.version ?? 'unreadable version'}`)
    } finally { rmSync(probe, { recursive: true, force: true }) }
  } else console.log(`orcharness absent (${binary}): cargo build --bin orcharness`)
  console.log(`Claude SDK bridge: ${existsSync(sdk) ? sdk : 'absent (bun --cwd kernel/claude-sdk run build)'}`)
  process.exit(0)
}
const sdkPackage = JSON.parse(await readFile(join(root, 'kernel/claude-sdk/package.json'), 'utf8'))
if (sdkPackage.dependencies['@anthropic-ai/claude-agent-sdk'] !== protocol.sdkVersion) throw new Error('SDK pin mismatch')
// Refuse to mix a new campaign into a previous run, even an interrupted one.
await mkdir(data, { mode: 0o700 })
// The Claude Code orcharness runs, recorded once and fixed for the campaign: both arms run this very program.
const probeData = join(data, 'programs-probe')
const recorded = programs(binary, probeData)
const cli = recorded.claude.path
if (!cli || !recorded.claude.version) throw new Error('Claude Code not found by orcharness-kernel programs')
const cases = join(data, 'cases')
await mkdir(cases)
for (const trigger of new Set((protocol.arms as Arm[]).flatMap((a) => a.review ?? []))) await writeFile(reviewFile(data, trigger), reviewPolicy(trigger), { mode: 0o600 })
for (const name of protocol.caseNames) {
  const source = name === 'inventory' ? join(root, 'tools/bench/native-comparison/cases', name) : join(root, 'kernel/bench/fixtures', name)
  await cp(source, join(cases, name), { recursive: true })
  if (name === 'inventory') continue
  const file = join(cases, name, 'case.json')
  const fixture = JSON.parse(await readFile(file, 'utf8'))
  fixture.verification = name === 'bug'
    ? [{ name: 'Visible unit tests', code: "import subprocess, sys\nr = subprocess.run([sys.executable, '-B', '-m', 'unittest', '-q'], capture_output=True, text=True)\nprint(r.stdout, r.stderr)\nr.returncode == 0" }]
    : [{ name: 'Report exists and input remains readable', code: "from pathlib import Path\nPath('rapport.md').is_file() and Path('ventes.csv').is_file()" }]
  await writeFile(file, JSON.stringify(fixture, null, 2))
}
const hashes: Record<string, string> = {}
async function hashTree(dir: string) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) await hashTree(path)
    else if (entry.isFile()) hashes[path] = digest(await readFile(path))
    else throw new Error(`Unexpected fixture entry: ${path}`)
  }
}
await hashTree(cases)
for (const file of [binary, sdk, cli, join(root, 'tools/bench/native-comparison/protocol.json'), import.meta.path]) hashes[file] = digest(await readFile(file))
const sourceInventory = Bun.spawnSync(['git', 'ls-files', '--cached', '--others', '--exclude-standard'], { cwd: root })
if (sourceInventory.exitCode !== 0) throw new Error('Cannot inventory source')
const source: Record<string, string> = {}
for (const path of new TextDecoder().decode(sourceInventory.stdout).trim().split('\n')) {
  try { source[path] = digest(await readFile(join(root, path))) }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
    source[path] = 'deleted'
  }
}
const results: unknown[] = []
const metadata = { format: 'orcharness-native-comparison/1', pilot, protocol, programs: recorded, source, hashes, started: new Date().toISOString(), results }
const persist = () => writeFile(join(data, 'campaign.json'), JSON.stringify(metadata, null, 2), { mode: 0o600 })
await persist()
let totalCost = 0
for (const [index, job] of jobs.entries()) {
  // Admit the next run only if its whole declared budget fits the campaign cap.
  if (totalCost + protocol.maxRunUsd > protocol.maxCampaignUsd) throw new Error(`Campaign cost guard: ${totalCost.toFixed(3)} USD already consumed`)
  for (const [path, hash] of Object.entries(hashes)) if (digest(await readFile(path)) !== hash) throw new Error(`Artifact changed: ${path}`)
  const changes = programChanges(recorded, programs(binary, probeData), ['claude'])
  if (changes.length) throw new Error(`Engine program changed during campaign: ${changes.join('; ')}`)
  await mkdir(job.dir, { mode: 0o700 })
  const command = commandOf(job)
  console.log(`[${index + 1}/${jobs.length}] ${job.name}/${job.arm.id}/${job.repeat}`)
  await writeFile(join(job.dir, 'command.json'), JSON.stringify(command), { mode: 0o600 })
  const child = Bun.spawn(command, { cwd: root, env: { ...process.env, ORCHARNESS_KERNEL_CLAUDE: cli, ORCHARNESS_KERNEL_CLAUDE_SDK: sdk },
    stdout: Bun.file(join(job.dir, 'run.log')), stderr: Bun.file(join(job.dir, 'stderr.log')) })
  const exit = await child.exited
  const audit = Bun.spawnSync([binary, 'journal', 'check', '--data', job.dir, '--json'], { cwd: root })
  await writeFile(join(job.dir, 'audit.json'), audit.stdout, { mode: 0o600 })
  const reports = await readdir(join(job.dir, 'reports')).catch(() => [])
  const markdown = reports.length === 1 ? await readFile(join(job.dir, 'reports', reports[0]!), 'utf8') : ''
  const record = markdown.match(/```json (?:termorcharness|termorch-kernel|orcharness-kernel)-bench\s*([\s\S]*?)```/)?.[1]
  const parsed = record ? JSON.parse(record) : null
  results.push({ case: job.name, arm: job.arm.id, repeat: job.repeat, exit, auditExit: audit.exitCode, record: parsed })
  await persist()
  // A review configuration in which no reviewer session ran measured nothing of the review: invalid, never a score.
  const problem = parsed?.runs?.length === 1 ? runProblem(job.arm as Arm, parsed.runs[0]) : 'no single run'
  if (exit !== 0 || audit.exitCode !== 0 || parsed?.claudeEffort !== protocol.effort || problem) {
    throw new Error(`Invalid run: ${job.dir}. Retained, no comparative score.`)
  }
  const run = parsed.runs[0]
  if (run.costUsd === null || !Number.isFinite(run.costUsd)) throw new Error(`Unknown cost: ${job.dir}`)
  totalCost += run.costUsd
  console.log(`  ${run.passed ? 'PASS' : 'FAIL'} · ${run.tokens} tokens · ${run.seconds}s · $${run.costUsd.toFixed(4)} · total $${totalCost.toFixed(3)}`)
}
console.log(`Complete: ${join(data, 'campaign.json')}`)
