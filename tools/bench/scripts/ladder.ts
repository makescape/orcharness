// Native-versus-harness ladder: every model × effort of tools/bench/ladder/matrix.json, from the lightest tier to
// the hardest, each tier played by the native agent and by orcharness with the same model, effort, program and
// account. What runs next depends on what came out (ladder-rules.ts). Protocol: tools/bench/ladder/README.md.
//
//   bun tools/bench/scripts/ladder.ts                                  preflight, no model call
//   bun tools/bench/scripts/ladder.ts --run --data <dir> [--providers claude,codex]
//   bun tools/bench/scripts/ladder.ts --resume <dir>
//   bun tools/bench/scripts/ladder-report.ts <dir>/campaign.json
//
// Runs are sequential: both arms share one account and one machine.
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, rmSync } from 'node:fs'
import { cp, mkdir, readFile, readdir, rename, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { codexQuota, configs, judge, nextJob, providerStuck, states, unpriced, type BenchRecord, type Config, type Job, type Matrix, type Protocol, type Result } from './ladder-rules'
import { programChanges, programs, type Programs } from './runtime-rules'

const root = resolve(import.meta.dir, '../../..')
const ladder = join(root, 'tools/bench/ladder')
const binary = join(root, 'target/debug/orcharness-kernel')
const sdk = join(root, 'kernel/claude-sdk/dist/orcharness-kernel-claude-sdk')
const pricesFile = join(root, 'kernel/core/src/harness/budget/prices.rs')
// orcharness's own isolated Codex account (`orcharness-kernel login`), shared by both Codex arms: never ~/.codex, whose
// personal settings and MCP servers would reach the native arm only.
const codexHome = join(homedir(), 'Library/Application Support/orcharness/codex-home')

type FullProtocol = Protocol & {
  format: string; caseSources: Record<string, string>; turnTimeout: number; budgetTokens: number
  claudeAccount: string; claudeCacheTtl: string
}
type Campaign = {
  format: 'orcharness-ladder/1'; protocol: FullProtocol; matrix: Matrix; providers: string[]; programs: Programs
  hashes: Record<string, string>; started: string; spentUsd: number; stoppedProviders: Record<string, string>
  inFlight: (Job & { attempt: number; dir: string; started: string }) | null
  results: (Result & { dir: string; tokens?: number; seconds?: number; models?: string[]; finished: string })[]
}

const argv = process.argv.slice(2)
const option = (name: string) => {
  const index = argv.indexOf(name)
  if (index < 0) return undefined
  const value = argv[index + 1]
  if (!value || value.startsWith('--')) throw new Error(`Missing ${name} value`)
  return value
}
const digest = (data: Uint8Array | string) => createHash('sha256').update(data).digest('hex')
const read = async (path: string) => JSON.parse(await readFile(path, 'utf8'))
const caseSource = (protocol: FullProtocol, name: string) => join(root, protocol.caseSources[name] ?? join('tools/bench/ladder/cases', name))
const text = (bytes: Uint8Array) => new TextDecoder().decode(bytes)

async function load(): Promise<{ protocol: FullProtocol; matrix: Matrix }> {
  const protocol: FullProtocol = await read(join(ladder, 'protocol.json'))
  const matrix: Matrix = await read(join(ladder, 'matrix.json'))
  if (protocol.format !== 'orcharness-ladder-protocol/1') throw new Error(`Unknown protocol format ${protocol.format}`)
  return { protocol, matrix }
}

/** Everything that would make a campaign meaningless, found before any model call. */
async function problems(protocol: FullProtocol, matrix: Matrix, providers: string[]): Promise<string[]> {
  const found: string[] = []
  const missing = unpriced({ ...matrix, providers: Object.fromEntries(providers.map((p) => [p, matrix.providers[p]!])) }, await readFile(pricesFile, 'utf8'))
  if (missing.length) found.push(`not in the price table (${pricesFile}): ${missing.join(', ')}`)
  for (const tier of protocol.tiers) for (const name of tier.cases) {
    if (!existsSync(join(caseSource(protocol, name), 'case.json'))) found.push(`case ${name}: no case.json at ${caseSource(protocol, name)}`)
  }
  const validation = Bun.spawnSync(['python3', '-B', join(ladder, 'test_cases.py')], { cwd: root })
  if (validation.exitCode !== 0) found.push(`ladder cases fail their own validation:\n${text(validation.stderr).slice(-2000)}`)
  if (!existsSync(binary)) found.push(`orcharness absent (${binary}): cargo build --bin orcharness`)
  if (providers.includes('claude') && !existsSync(sdk)) found.push(`Claude SDK bridge absent (${sdk}): bun --cwd kernel/claude-sdk run build`)
  return found
}

function codexStatus(probe: string): ReturnType<typeof codexQuota> {
  const status = Bun.spawnSync([binary, 'status', '--data', probe, '--codex-home', codexHome], { cwd: root })
  return codexQuota(text(status.stdout))
}

function command(protocol: FullProtocol, matrix: Matrix, config: Config, job: Job, cases: string, dir: string): string[] {
  const spec = matrix.providers[config.provider]!
  const tier = protocol.tiers.find((t) => t.id === job.tier)!
  const engine = job.arm === 'native' ? spec.native : spec.harness
  const flags = (job.arm === 'native' ? spec.nativeFlags : spec.harnessFlags).flatMap((f) => ['--flag', f])
  const account = config.provider === 'claude'
    ? ['--account', protocol.claudeAccount, '--claude-cache-ttl', protocol.claudeCacheTtl]
    : ['--codex-home', codexHome]
  return [binary, 'bench', job.case, '--cases', cases, '--engines', engine, '--data', dir, '--bench-dir', join(dir, 'reports'),
    '--yes', spec.modelOption, config.model, spec.effortOption, config.effort, '--turn-timeout', String(protocol.turnTimeout),
    '--budget-usd', String(tier.maxRunUsd), '--budget-tokens', String(protocol.budgetTokens), ...account, ...flags]
}

async function hashTree(dir: string, into: Record<string, string>) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) await hashTree(path, into)
    else if (entry.isFile()) into[path] = digest(await readFile(path))
    else throw new Error(`Unexpected entry in a case: ${path}`)
  }
}

async function persist(data: string, campaign: Campaign) {
  // Written aside then renamed: an interruption never leaves a half-written campaign.json.
  const file = join(data, 'campaign.json')
  await writeFile(`${file}.tmp`, JSON.stringify(campaign, null, 2), { mode: 0o600 })
  await rename(`${file}.tmp`, file)
}

async function start(data: string, protocol: FullProtocol, matrix: Matrix, providers: string[]): Promise<Campaign> {
  await mkdir(data, { mode: 0o700 }) // refuses an existing directory: a new campaign never mixes with an old one
  const recorded = programs(binary, join(data, 'programs-probe'))
  for (const p of providers) {
    const found = recorded[p === 'claude' ? 'claude' : 'codex']
    if (!found.path || !found.version) throw new Error(`${p}: no program found by orcharness-kernel programs`)
  }
  const cases = join(data, 'cases')
  await mkdir(cases)
  for (const tier of protocol.tiers) for (const name of tier.cases) {
    // Only what a bench reads: the reference solution and the mutants never sit where an agent could find them.
    const source = caseSource(protocol, name)
    await mkdir(join(cases, name))
    for (const part of ['case.json', 'oracle.py', 'repo']) {
      if (existsSync(join(source, part))) await cp(join(source, part), join(cases, name, part), { recursive: true })
    }
  }
  const hashes: Record<string, string> = {}
  await hashTree(cases, hashes)
  for (const file of [binary, join(ladder, 'protocol.json'), join(ladder, 'matrix.json'), import.meta.path, join(import.meta.dir, 'ladder-rules.ts'), pricesFile]) {
    hashes[file] = digest(await readFile(file))
  }
  if (providers.includes('claude')) hashes[sdk] = digest(await readFile(sdk))
  const campaign: Campaign = { format: 'orcharness-ladder/1', protocol, matrix, providers, programs: recorded, hashes,
    started: new Date().toISOString(), spentUsd: 0, stoppedProviders: {}, inFlight: null, results: [] }
  await persist(data, campaign)
  return campaign
}

async function play(data: string, campaign: Campaign) {
  const { protocol, matrix } = campaign
  const selected: Matrix = { ...matrix, providers: Object.fromEntries(campaign.providers.map((p) => [p, matrix.providers[p]!])) }
  const all = configs(selected)
  const probe = join(data, 'programs-probe')
  if (campaign.inFlight) {
    // Interrupted mid-run: what it spent is unknown, so its whole tier budget is counted, and the run is retried.
    const lost = campaign.inFlight
    const tier = protocol.tiers.find((t) => t.id === lost.tier)!
    if (existsSync(lost.dir)) await rename(lost.dir, `${lost.dir}-interrupted`)
    campaign.results.push({ ...lost, outcome: 'invalid', costUsd: null, reason: 'interrupted', dir: `${lost.dir}-interrupted`, finished: new Date().toISOString() })
    campaign.spentUsd += tier.maxRunUsd
    campaign.inFlight = null
    await persist(data, campaign)
  }
  for (;;) {
    const next = nextJob(all, protocol, campaign.results, campaign.stoppedProviders, campaign.spentUsd)
    if (!next) break
    const { job, attempt } = next
    const config = all.find((c) => c.key === job.config)!
    for (const [path, hash] of Object.entries(campaign.hashes)) {
      if (digest(await readFile(path)) !== hash) throw new Error(`Changed since the campaign started: ${path}. Start a new campaign.`)
    }
    const changes = programChanges(campaign.programs, programs(binary, probe), [config.provider])
    if (changes.length) throw new Error(`Engine program changed: ${changes.join('; ')}. Results are tied to the recorded versions; start a new campaign.`)
    if (config.provider === 'codex') {
      const quota = codexStatus(probe)
      const reason = 'problem' in quota ? quota.problem
        : quota.percent >= protocol.codexQuotaStopPercent ? `ChatGPT quota at ${quota.percent} % (stop at ${protocol.codexQuotaStopPercent} %), before prepaid credits are used` : null
      if (reason) {
        campaign.stoppedProviders.codex = reason
        console.log(`codex stopped: ${reason}`)
        await persist(data, campaign)
        continue
      }
    }
    const dir = join(data, 'runs', job.config.replaceAll('/', '_'), job.tier, job.case, `${job.arm}-r${job.round}-a${attempt}`)
    await mkdir(join(dir, '..'), { recursive: true })
    await mkdir(dir, { mode: 0o700 })
    const argvOfRun = command(protocol, matrix, config, job, join(data, 'cases'), dir)
    await writeFile(join(dir, 'command.json'), JSON.stringify(argvOfRun), { mode: 0o600 })
    campaign.inFlight = { ...job, attempt, dir, started: new Date().toISOString() }
    await persist(data, campaign)
    const tier = protocol.tiers.find((t) => t.id === job.tier)!
    console.log(`[${campaign.results.length + 1}] ${job.config} ${job.tier} ${job.case} ${job.arm} round ${job.round}${attempt > 1 ? ` (attempt ${attempt})` : ''} · spent ${campaign.spentUsd.toFixed(2)}/${protocol.maxCampaignUsd} USD`)
    // Both arms of a provider run the very program recorded at the start.
    const pinned = config.provider === 'claude'
      ? { ORCHARNESS_KERNEL_CLAUDE: campaign.programs.claude.path!, ORCHARNESS_KERNEL_CLAUDE_SDK: sdk }
      : { ORCHARNESS_KERNEL_CODEX: campaign.programs.codex.path! }
    const env = { ...process.env, ...pinned }
    const child = Bun.spawn(argvOfRun, { cwd: root, env, stdout: Bun.file(join(dir, 'run.log')), stderr: Bun.file(join(dir, 'stderr.log')) })
    const exit = await child.exited
    const audit = Bun.spawnSync([binary, 'journal', 'check', '--data', dir, '--json'], { cwd: root })
    await writeFile(join(dir, 'audit.json'), audit.stdout, { mode: 0o600 })
    const reports = await readdir(join(dir, 'reports')).catch(() => [])
    const markdown = reports.length === 1 ? await readFile(join(dir, 'reports', reports[0]!), 'utf8') : ''
    const block = markdown.match(/```json (?:termorcharness|termorch-kernel|orcharness-kernel)-bench\s*([\s\S]*?)```/)?.[1]
    const record: BenchRecord | null = block ? JSON.parse(block) : null
    const spec = matrix.providers[config.provider]!
    const verdict = judge(exit, audit.exitCode, record, { engine: job.arm === 'native' ? spec.native : spec.harness, model: config.model, effort: config.effort, effortField: spec.effortField })
    const run = record?.runs.length === 1 ? record.runs[0]! : null
    const cost = run?.costUsd ?? null
    // A run whose cost is unknown may have spent up to its budget: counted at that, never at zero.
    campaign.spentUsd += cost !== null && Number.isFinite(cost) ? cost : tier.maxRunUsd
    campaign.results.push({ ...job, attempt, outcome: verdict.outcome, reason: verdict.reason, costUsd: cost, dir,
      tokens: run?.tokens, seconds: run?.seconds, models: run?.models, finished: new Date().toISOString() })
    campaign.inFlight = null
    const stuck = providerStuck(campaign.results, all, config.provider, protocol.providerErrorStreak)
    if (stuck) {
      campaign.stoppedProviders[config.provider] = stuck
      console.log(`${config.provider} stopped: ${stuck}`)
    }
    await persist(data, campaign)
    console.log(`  ${verdict.outcome.toUpperCase()}${verdict.reason ? ` (${verdict.reason})` : ''} · ${run?.tokens ?? '?'} tokens · ${run?.seconds ?? '?'} s · ${cost === null ? 'cost unknown' : `$${cost.toFixed(4)}`}`)
  }
  const final = states(all, protocol, campaign.results, campaign.stoppedProviders)
  for (const config of all) {
    const state = final.get(config.key)!
    const where = Object.entries(state.tiers).map(([id, t]) => `${id} ${t.status}`).join(', ')
    console.log(`${config.key}: ${where}${state.stopped ? ` · stopped: ${state.stopped}` : ''}${state.next ? ' · budget exhausted before its next run' : ''}`)
  }
  console.log(`Spent ${campaign.spentUsd.toFixed(2)} USD API equivalent. Report: bun tools/bench/scripts/ladder-report.ts ${join(data, 'campaign.json')}`)
}

const { protocol, matrix } = await load()
const resume = option('--resume')
if (resume) {
  const data = resolve(resume)
  const campaign: Campaign = await read(join(data, 'campaign.json'))
  if (campaign.format !== 'orcharness-ladder/1') throw new Error('Not a ladder campaign')
  if (JSON.stringify(campaign.protocol) !== JSON.stringify(protocol) || JSON.stringify(campaign.matrix) !== JSON.stringify(matrix)) {
    throw new Error('protocol.json or matrix.json changed since this campaign started: start a new campaign')
  }
  await play(data, campaign)
} else {
  const providers = (option('--providers') ?? Object.keys(matrix.providers).join(',')).split(',')
  for (const p of providers) if (!matrix.providers[p]) throw new Error(`Unknown provider ${p}`)
  const selected: Matrix = { ...matrix, providers: Object.fromEntries(providers.map((p) => [p, matrix.providers[p]!])) }
  const all = configs(selected)
  const found = await problems(protocol, matrix, providers)
  const perTier = (t: (typeof protocol.tiers)[number]) => t.cases.length * 2
  const most = all.length * protocol.tiers.reduce((n, t) => n + perTier(t) * protocol.rounds.discriminating, 0)
  const lowest = all.filter((c) => c.lower === null).length * protocol.tiers.reduce((n, t) => n + perTier(t) * protocol.rounds.saturated, 0)
  console.log(`Ladder v${protocol.version}: ${all.length} configurations (${providers.join(', ')}), tiers ${protocol.tiers.map((t) => `${t.id} [${t.cases.join(', ')}]`).join(' · ')}.`)
  console.log(`Between ${lowest} runs (every tier saturated, higher efforts inheriting) and ${most} (every tier replayed ${protocol.rounds.discriminating} times); the campaign stops at ${protocol.maxCampaignUsd} USD API equivalent, lowest tiers and efforts first.`)
  for (const c of all) console.log(`  ${c.key}${c.lower && protocol.inheritSaturation ? ` (skips the tiers ${c.lower.split('/').pop()} saturates)` : ''}`)
  if (!argv.includes('--run')) {
    if (existsSync(binary)) {
      const probe = mkdtempSync(join(tmpdir(), 'orcharness-ladder-'))
      try {
        const found = programs(binary, probe)
        console.log(`Programs: Claude Code ${found.claude.version ?? 'not found'} (${found.claude.path}), Codex ${found.codex.version ?? 'not found'} (${found.codex.path})`)
        if (providers.includes('codex')) {
          const quota = codexStatus(probe)
          console.log('problem' in quota ? `Codex account (${codexHome}): ${quota.problem}. Log in with: ${binary} login` : `ChatGPT quota: ${quota.percent} % (stop at ${protocol.codexQuotaStopPercent} %)`)
        }
      } finally { rmSync(probe, { recursive: true, force: true }) }
    }
    console.log(found.length ? `Not ready:\n- ${found.join('\n- ')}` : 'Ready. Start with --run --data <new directory>.')
    process.exit(found.length ? 1 : 0)
  }
  if (found.length) throw new Error(`Not ready:\n- ${found.join('\n- ')}`)
  const data = resolve(option('--data') ?? join(tmpdir(), `orcharness-ladder-${new Date().toISOString().replaceAll(':', '-')}`))
  await play(data, await start(data, protocol, matrix, providers))
}
