// Short, balanced runtime comparison. Invocation: bun tools/bench/scripts/runtime.ts [--run] [--data PATH] [--provider claude|codex]
// Without --run: preflight without inference (configurations, estimate, engine programs, first command).
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import protocol from '../runtime/protocol.json'
import { armArgs, armProblems, programChanges, programs, reviewFile, reviewPolicy, runProblem, selectArms, type Arm } from './runtime-rules'
const root = resolve(import.meta.dir, '../../..')
const binary = join(root, 'target/debug/orcharness-kernel')
const sdk = join(root, 'kernel/claude-sdk/dist/orcharness-kernel-claude-sdk')
const stamp = new Date().toISOString().replaceAll(':', '-').replaceAll('.', '-')
const option = (name: string) => {
  const index = process.argv.indexOf(name)
  if (index < 0) return undefined
  const value = process.argv[index + 1]
  if (!value || value.startsWith('--')) throw new Error(`Missing ${name} value`)
  return value
}
const data = resolve(option('--data') ?? `/tmp/orcharness-runtime-${stamp}`)
const provider = option('--provider')
const run = process.argv.includes('--run')
if (!protocol.models.claude.startsWith('claude-opus-') || protocol.claudeEffort !== 'medium') throw new Error('Claude reference benchmarks require Opus medium')
const problems = armProblems(protocol.arms as Arm[])
if (problems.length) throw new Error(`Protocol: ${problems.join('; ')}`)
const arms = selectArms(protocol.arms as Arm[], provider)
const digest = (bytes: Uint8Array | string) => createHash('sha256').update(bytes).digest('hex')
const jobs = []
for (let repeat = 0; repeat < protocol.repeat; repeat++) {
  for (const name of protocol.cases) {
    const shift = repeat % arms.length
    const order = [...arms.slice(shift), ...arms.slice(0, shift)]
    for (const arm of order) {
      const dir = join(data, `${repeat + 1}-${name}-${arm.id}`)
      const command = [binary, 'bench', name, '--cases', join(root, 'tools/bench/runtime/cases'), '--engines', arm.engine,
        '--data', dir, '--bench-dir', join(dir, 'reports'), '--yes', '--account', protocol.claudeAccount,
        '--codex-home', join(homedir(), '.codex'), '--model', protocol.models.codex, '--claude-model', protocol.models.claude,
        '--effort', protocol.effort, '--claude-effort', protocol.claudeEffort, '--turn-timeout', '300', '--budget-tokens', '1000000',
        ...armArgs(arm, data)]
      jobs.push({ repeat: repeat + 1, name, arm, dir, command })
    }
  }
}

// Estimate per configuration from the reference campaign's runs; a configuration it did not play has no figure.
type RefRun = { arm: string; tokens: number | null; seconds: number | null; costUsd: number | null }
const reference = JSON.parse(readFileSync(join(root, 'tools/bench/runtime', protocol.reference.source), 'utf8')) as { protocol: { effort: string }; runs: RefRun[] }
const fmt = (n: number, digits = 0) => n.toFixed(digits)
let tokens = 0, seconds = 0, usd = 0
const unmeasured: string[] = []
console.info(`${jobs.length} runs: ${protocol.cases.length} cases × ${protocol.repeat} repeats × ${arms.length} configurations (${arms.map((a) => a.id).join(', ')}).`)
for (const arm of arms) {
  const mine = reference.runs.filter((r) => r.arm === arm.id)
  const runs = protocol.repeat * protocol.cases.length
  if (!mine.length || mine.some((r) => r.tokens === null || r.seconds === null || r.costUsd === null)) {
    unmeasured.push(arm.id)
    console.info(`  ${arm.id}: ${runs} runs, no reference measure (never played)`)
    continue
  }
  const mean = (pick: (r: RefRun) => number) => mine.reduce((s, r) => s + pick(r), 0) / mine.length
  const [t, s, u] = [mean((r) => r.tokens!), mean((r) => r.seconds!), mean((r) => r.costUsd!)]
  tokens += t * runs; seconds += s * runs; usd += u * runs
  console.info(`  ${arm.id}: ${runs} × ${fmt(t)} tokens, ${fmt(s, 1)} s, ${fmt(u, 4)} USD (mean of ${mine.length} reference runs)`)
}
console.info(`Measurable total: ${(tokens / 1e6).toFixed(2)} M tokens, ${Math.ceil(seconds / 60)} min, ${usd.toFixed(2)} USD of equivalent API (not a subscription bill)${unmeasured.length ? `, without ${unmeasured.join(', ')}` : ''}. Source: tools/bench/runtime/${protocol.reference.source}, effort ${reference.protocol.effort}: an order of magnitude for effort ${protocol.claudeEffort}, not a measure.`)
console.info(`Private data: ${data}`)
console.info(`Example command: ${JSON.stringify(jobs[0]?.command)}`)
const engines = [...new Set(arms.map((a) => a.engine.split('@')[0]!))]
if (!run) {
  if (existsSync(binary)) {
    const probe = mkdtempSync(join(tmpdir(), 'orcharness-runtime-programs-'))
    try {
      const found = programs(binary, probe)
      for (const engine of engines) {
        const p = engine === 'claude' ? found.claude : found.codex
        console.info(`${engine} program orcharness would start: ${p.path ?? 'not found'} ${p.version ?? 'unreadable version'}`)
      }
      if (engines.includes('claude')) console.info(`Claude SDK: ${existsSync(sdk) ? sdk : 'missing (bun --cwd kernel/claude-sdk run build)'}`)
    } finally { rmSync(probe, { recursive: true, force: true }) }
  } else console.info(`orcharness missing (${binary}): cargo build --bin orcharness`)
  process.exit(0)
}
// Never mixes into an earlier campaign, even an interrupted one.
if (existsSync(data)) throw new Error(`Campaign directory exists: ${data}`)
await mkdir(data, { recursive: true, mode: 0o700 })
const fileHashes: Record<string, string> = {}
async function hashTree(dir: string) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) await hashTree(path)
    else if (entry.isFile()) fileHashes[path.slice(root.length + 1)] = digest(await readFile(path))
  }
}
await hashTree(join(root, 'tools/bench/runtime/cases'))
for (const trigger of new Set(arms.flatMap((a) => a.review ?? []))) await writeFile(reviewFile(data, trigger), reviewPolicy(trigger), { mode: 0o600 })
// The programs orcharness runs, recorded once and fixed for the campaign: both arms run this very program.
const probeData = join(data, 'programs-probe')
const recorded = programs(binary, probeData)
for (const engine of engines) {
  const p = engine === 'claude' ? recorded.claude : recorded.codex
  if (!p.path || !p.version) throw new Error(`${engine}: no program orcharness would run`)
}
const claude = recorded.claude.path ?? ''
const codex = recorded.codex.path ?? ''
const source = Bun.spawnSync(['git', 'ls-files', '--cached', '--others', '--exclude-standard'], { cwd: root })
if (source.exitCode !== 0) throw new Error('Cannot inventory source')
const sourceHashes: Record<string,string> = {}
for (const path of new TextDecoder().decode(source.stdout).trim().split('\n')) {
  try { sourceHashes[path] = digest(await readFile(join(root,path))) } catch (error) {
    // A deleted tracked source is represented explicitly, never silently omitted.
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') sourceHashes[path] = 'deleted'
    else throw error
  }
}
const metadata = { protocol, arms, provider: provider ?? 'all', programs: recorded, source: sourceHashes, executables: {codex,claude}, files: fileHashes, binary: digest(await readFile(binary)), sdk: digest(await readFile(sdk)), started: new Date().toISOString(), results: [] as unknown[] }
await writeFile(join(data, 'campaign.json'), JSON.stringify(metadata, null, 2), { mode: 0o600 })
for (const [index, job] of jobs.entries()) {
  // Freeze executable artifacts for the entire campaign.
  if (digest(await readFile(binary)) !== metadata.binary || digest(await readFile(sdk)) !== metadata.sdk) throw new Error('Executable changed during campaign')
  for (const [path, hash] of Object.entries(fileHashes)) {
    if (digest(await readFile(join(root,path))) !== hash) throw new Error(`Fixture changed: ${path}`)
  }
  const changes = programChanges(recorded, programs(binary, probeData), engines)
  if (changes.length) throw new Error(`Engine program changed during campaign: ${changes.join('; ')}`)
  await mkdir(job.dir, { recursive: true, mode: 0o700 })
  console.info(`[${index + 1}/${jobs.length}] ${job.arm.id} · ${job.name} · ${job.repeat}`)
  const child = Bun.spawn(job.command, { cwd: root, env: { ...process.env, ORCHARNESS_KERNEL_CLAUDE_SDK: sdk, ORCHARNESS_KERNEL_CODEX: codex, ORCHARNESS_KERNEL_CLAUDE: claude }, stdout: Bun.file(join(job.dir, 'run.log')), stderr: 'pipe' })
  const stderr = await new Response(child.stderr).text()
  const exit = await child.exited
  await writeFile(join(job.dir, 'stderr.log'), stderr, { mode: 0o600 })
  const audit=Bun.spawnSync([binary,'journal','check','--data',job.dir,'--json'],{cwd:root});
  await writeFile(join(job.dir,'audit.json'),audit.stdout,{mode:0o600});
  if (audit.exitCode!==0) throw new Error(`Journal audit failed: ${job.dir}`)
  const reports = await readdir(join(job.dir, 'reports')).catch(() => [])
  const markdown = reports.length === 1 ? await readFile(join(job.dir, 'reports', reports[0]!), 'utf8') : ''
  const block = markdown.match(/```json(?: (?:termorch-kernel|orcharness-kernel)-bench)?\s*([\s\S]*?)```/g)?.map(text => text.replace(/^```json(?: (?:termorch-kernel|orcharness-kernel)-bench)?\s*/, '').replace(/```$/, '')).map(text => JSON.parse(text)).find(value => value.format === 'orcharness-kernel-bench/1' || value.schema === 'orcharness-kernel-bench/1')
  // A review configuration in which no reviewer session ran measured nothing of the review: invalid, never a score.
  const problem = !block ? 'no orcharness-kernel-bench record' : block.runs.map((r: Parameters<typeof runProblem>[1]) => runProblem(job.arm, r)).find((p: string | null) => p) ?? null
  metadata.results.push({ repeat: job.repeat, case: job.name, arm: job.arm.id, exit, problem, record: block ?? null })
  await writeFile(join(data, 'campaign.json'), JSON.stringify(metadata, null, 2), { mode: 0o600 })
  if (exit !== 0 || problem) throw new Error(`Campaign invalid: ${job.arm.id}/${job.name} exited ${exit}${problem ? ` (${problem})` : ''}. See ${job.dir}`)
}
console.info(`Done: ${join(data, 'campaign.json')}`)
