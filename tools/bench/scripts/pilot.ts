// Pilot bench: Claude Code and Codex, each native and driven by orcharness, against Pi on a ChatGPT subscription,
// on the five cases of tools/bench/pilot (parity matrix section 4). The four Claude and Codex arms are
// `orcharness-kernel bench` runs, as the ladder plays them; the Pi arm is driven here over `pi --mode rpc`, confined by
// orcharness's sandbox launcher. Protocol and reading: tools/bench/pilot/README.md.
//
//   bun tools/bench/scripts/pilot.ts                          readiness of every arm and estimate, no model call
//   bun tools/bench/scripts/pilot.ts --run [--arms a,b] [--data <dir>] [--name <results name>]
//   bun tools/bench/scripts/pilot.ts --resume <dir>           the same campaign after a crash, from its ledger
//   bun tools/bench/scripts/pilot.ts --dry-run                every arm against fake engines, no paid call
//
// Runs are sequential: the arms share accounts and one machine.
import { Database } from 'bun:sqlite'
import { createHash, createHmac, randomBytes, randomUUID } from 'node:crypto'
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { chmod, cp, mkdir, readFile, readdir, rename, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { basename, dirname, join, relative, resolve } from 'node:path'
import { judge, type BenchRecord } from './ladder-rules'
import {
  admission, allowedEnv, auditAccepts, benchRun, CELL_RUNNER, charged, chatgptQuota, finals, hiddenMarkers, isFinal, jobs, journalSpend,
  abortMarker, admissionText, piEntry, probe, PROBE_MS, lateStop, realTarget, stopChild, accountHomes, deniedRoots, holdsAnswer, purgeAnswers, grantedRoots, piReadRoots, promptMarker, checkPlaces, piLogLine, piProfileProblem, finishRun, settleRun, killedCost, killSession, inSession, localModules, wipeAnswers, launchArgs, launches, mask, MAX_ATTEMPTS, parsePrices, piUsage, providerStuck, quotaStop, reportMarkdown,
  spendBounds, startedActions, stopProblem, touchedHidden, claudeProblem, codexAccount, homeFlags, type BenchArm, type Job, type Outcome, type PilotArm, type PilotProtocol, type PilotResult,
  validReportName, type PilotRun,
} from './pilot-rules'
import { programChanges, programs, type Programs } from './runtime-rules'
import { caseFiles, checkCases, unseal, VAULT, vaultKey, writeTree } from './pilot-vault'
import { appendLedger, beginResume, book, createLedger, lockCampaign, rebuildLost } from './pilot-ledger'

const root = resolve(import.meta.dir, '../../..')
const pilot = join(root, 'tools/bench/pilot')
const binary = join(root, 'target/debug/orcharness-kernel')
const launcher = join(root, 'target/debug/orcharness-kernel-sandbox-launch')
const sdk = join(root, 'kernel/claude-sdk/dist/orcharness-kernel-claude-sdk')
const pricesFile = join(root, 'kernel/core/src/harness/budget/prices.rs')
const home = homedir()
// The user's folders, unreadable by every confined process but for what its profile grants: as
// `default_denied_roots` (orcharness-kernel-sandbox) denies them to the kernel and the engines.
const denied = deniedRoots(home)
const text = (bytes: Uint8Array) => new TextDecoder().decode(bytes)
const digest = (data: Uint8Array | string) => createHash('sha256').update(data).digest('hex')
const argv = process.argv.slice(2)
const option = (name: string) => {
  const index = argv.indexOf(name)
  if (index < 0) return undefined
  const value = argv[index + 1]
  if (!value || value.startsWith('--')) throw new Error(`Missing ${name} value`)
  return value
}
const json = (raw: string) => { try { return JSON.parse(raw) } catch { return null } }

/** The campaign lock this runner holds (`lockCampaign`), released however it ends. */
let unlock = null as (() => void) | null
process.on('exit', () => unlock?.())
const lock = (data: string) => { unlock = lockCampaign(data) }
// The mode is settled before any campaign is touched: a dry run plays its own campaign, never a given one.
const runArg = argv.includes('--run')
const dryRun = argv.includes('--dry-run')
if (dryRun && (runArg || argv.includes('--resume'))) throw new Error('--dry-run runs alone: it plays its own campaign, never the one of --run or --resume.')
const resume = option('--resume')
const enginesChecked = argv.includes('--engines-checked')
if (enginesChecked && !resume) throw new Error('--engines-checked goes with --resume <folder>.')
/** Where each dry run makes its own fresh folder (`mkdtemp`): `~/.cache/orcharness-pilot-dry-XXXXXX`. */
const DRY_PREFIX = join(home, '.cache', 'orcharness-pilot-dry-')
// A campaign never lives in a dry run's folder: refused before anything is written there.
for (const target of [resume, runArg ? option('--data') : undefined]) {
  const inCache = target ? relative(realTarget(dirname(DRY_PREFIX)), realTarget(target)) : '..'
  if (!inCache.startsWith('..') && inCache.split('/')[0]!.startsWith(basename(DRY_PREFIX))) throw new Error(`${target} is in a dry run's folder (${DRY_PREFIX}...): a campaign does not go there.`)
}
/** The reports' name: a file name, never a path out of their folder. */
const reportName = option('--name')
if (reportName !== undefined && !validReportName(reportName)) throw new Error(`--name ${reportName}: a file name (letters, digits, . _ -), not a path.`)
// A dry run is never resumed, wherever its folder went: refused before anything is written.
if (resume && (JSON.parse(readFileSync(join(resolve(resume), 'campaign.json'), 'utf8')) as { dryRun?: unknown }).dryRun !== false) {
  throw new Error(`${resume} is not a real campaign (a dry run, or campaign.json without dryRun: false): a dry run is not resumed, start a new one.`)
}
// A resume locks its campaign and deals with the launches a runner killed without its handler left open before
// anything that can fail: it refuses until the operator checked by hand that none of their engines runs.
const resumed = resume ? await beginResume(resolve(resume), enginesChecked) : null
if (resumed) unlock = resumed.release
const UNKNOWN_COST = 'cost unknown: charged what was priced plus one request, at most its worst case'
/** Every secret value this process held (Pi's bearer): masked in everything the runner writes. */
const secrets = new Set<string>()
/** The worst case and the dearest request of each provider's runs, from the price table. */
const bounds = (arm: PilotArm) => spendBounds(protocol, prices, arm)
/** Programs the bench runs find on this PATH only, and no login shell is started to widen it. */
function pinnedPath(): string {
  const dirs = ['node', 'python3', 'claude', 'codex', 'git', 'pi'].flatMap((name) => { const found = Bun.which(name); return found ? [dirname(found), dirname(realpathSync(found))] : [] })
  return [...new Set([...dirs, '/usr/local/bin', '/usr/bin', '/bin'])].join(':')
}
const benchEnv = (extra: Record<string, string> = {}) => allowedEnv(process.env, { PATH: pinnedPath(), ORCHARNESS_KERNEL_NO_LOGIN_SHELL: '1', ...extra })
/** The vault's key, piped on standard input, and the oracles, references and wrong answers of every case it opens:
 * in this process's memory only. */
let vault: { key: Buffer; files: Map<string, Buffer> } | null = null
const opened = () => { if (!vault) { const key = vaultKey(); vault = { key, files: unseal(key) } } return vault }
const hidden = () => opened().files
/** What kills each process the runner has running: a runner stopped by a signal leaves none of them spending. */
const live = new Set<() => void>()
/** The fake servers of a dry run still running. */
const servers = new Set<() => void>()
/** What a dry run must not leave on disk nor publish (`dryRunAnswers`); empty in a campaign. */
let dryAnswers: string[] = []
/** What a dry run removes when it is stopped by a signal, once its processes are killed: its answers, kept reports and
 * campaign.json included (`purgeAnswers`). */
let dryCleanup = () => {}
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP'] as const) {
  process.on(signal, () => {
    live.forEach((kill) => kill())
    dryCleanup()
    unlock?.()
    console.error(`Stopped by ${signal}: the run under way stays reserved at its worst case; --resume plays it again.`)
    process.exit(130)
  })
}

/** A planned failure of the dry run, to play the invalid, error and context-loss paths. */
type Fault = { env?: Record<string, string>; piFresh?: boolean; providerFails?: boolean }

/** Where the arms find their accounts and programs: the machine's in a campaign, fakes in a dry run. */
type Setup = {
  dryRun: boolean
  /** The dry run's fake Claude and Codex accounts, in its own folder, named by every probe and bench run; null in a
   * campaign, whose Claude and Codex arms run on the CLI logins (Claude Code's, the Codex CLI's) and name no home. */
  homes: { claude: string; codex: string } | null
  /** Pi's own agent directory: its ChatGPT login, its settings, nothing of the user's default one. */
  piAgentDir: string
  piModel: string
  /** `pi auth` arguments that print the credential the quota is read with (held in memory, never written). */
  piToken: string[]
  quotaUrl: string
  /** Outbound network of Pi's sandbox: HTTPS only for ChatGPT, any port for the dry run's loopback fake. */
  piServices: 'engine' | 'network'
  /** Added to the allowed environment of every program the runner starts (the fakes in a dry run). */
  env: Record<string, string>
  armEnv: (arm: PilotArm, name: string) => Record<string, string>
  fault: (arm: PilotArm, job: Job, attempt: number) => Fault
  flags: (arm: BenchArm) => string[]
  programs: (probe: string) => Programs
  /** The chat endpoint of one Pi run (the dry run's fake, started for that run). */
  piEndpoint: (name: string, fault: Fault) => Promise<() => void>
  armLabel: (arm: PilotArm) => string
  notes: string[]
}

type Campaign = {
  format: 'orcharness-pilot/3'; dryRun: boolean; protocol: PilotProtocol; programs: Programs & { pi?: string | null }
  hashes: Record<string, string>; readiness: Record<string, string>; started: string; finished: string | null
  spentUsd: number; stop: string | null; stoppedProviders: Record<string, string>; results: PilotResult[]; notes: string[]
  inFlight: { id: string; dir: string } | null
}

type Provider = PilotArm['provider']
type AccountWitness = { salt: string; accounts: Partial<Record<Provider, string>> }
type Quota = { percent: number; identity?: string } | { problem: string }
const subscriptions = (data: string) => join(data, 'subscriptions.json')
const fingerprintPattern = /^[0-9a-f]{64}$/
const fingerprint = (salt: string | undefined, identity: string | undefined) =>
  salt && identity ? createHmac('sha256', salt).update(identity).digest('hex') : undefined

function claudeIdentity(out: string, salt: string | undefined): string | undefined {
  const status = json(out)
  if (status?.loggedIn !== true || status?.authMethod !== 'claude.ai') return undefined
  const account = status.account ?? status
  const email = account.email ?? account.emailAddress
  const organization = account.orgId ?? account.organizationId ?? account.orgName ?? account.organizationName
  const id = account.accountUuid ?? account.accountId ?? status.accountUuid ?? status.accountId ?? email
  return typeof id === 'string' && id ? fingerprint(salt, JSON.stringify([id, organization ?? null])) : undefined
}

function checkIdentity(witness: AccountWitness, provider: Provider, identity: string | undefined) {
  if (!identity || !witness.accounts[provider]) throw new Error(`${provider}: cannot verify the campaign's starting subscription`)
  if (identity !== witness.accounts[provider]) throw new Error(`${provider}: subscription changed since the campaign started. Restore the starting login or start a new campaign.`)
}

function readSubscriptions(data: string): AccountWitness {
  const file = subscriptions(data)
  if (!existsSync(file)) throw new Error('The campaign has no subscription fingerprints. Start a new campaign.')
  if (!lstatSync(file).isFile()) throw new Error('The campaign subscription fingerprints are unreadable')
  const witness = json(readFileSync(file, 'utf8'))
  if (typeof witness?.salt !== 'string' || !fingerprintPattern.test(witness.salt)
      || !witness.accounts || typeof witness.accounts !== 'object' || Array.isArray(witness.accounts)
      || Object.values(witness.accounts).some((value) => typeof value !== 'string' || !fingerprintPattern.test(value))) {
    throw new Error('The campaign subscription fingerprints are unreadable')
  }
  return witness
}

const protocol: PilotProtocol = JSON.parse(await readFile(join(pilot, 'protocol.json'), 'utf8'))
if (protocol.format !== 'orcharness-pilot-protocol/1') throw new Error(`Unknown protocol format ${protocol.format}`)
const prices = parsePrices(await readFile(pricesFile, 'utf8'))
for (const model of [protocol.claude.model, protocol.openai.model]) if (!prices.has(model)) throw new Error(`${model} is not in ${pricesFile}`)
const caseSource = (name: string) => join(pilot, 'cases', protocol.sharedRepo[name] ?? name)
const which = (name: string) => {
  const found = Bun.which(name)
  if (!found) throw new Error(`${name} not found on PATH`)
  return realpathSync(found)
}
/** The Pi this runner probes and launches, the same file for both: the one the operator's PATH names, resolved once
 * (links followed); null when Pi is not installed. */
const PI_FOUND = Bun.which('pi') ? realpathSync(Bun.which('pi')!) : null
/** Pi's own entry, from that file or the pnpm shim it is (`piEntry`); null for any other launcher (a shell script, a
 * managed install's), which runs code and sets an environment the runs would not share: a managed install's sets
 * PI_MANAGED_INSTALL_ROOT, on which Pi maintains that install before anything else. A refused or absent Pi is granted
 * nothing and holds back the Pi arm alone. */
const PI = PI_FOUND ? piEntry(PI_FOUND, denied) : null
/** How every probe and every run starts Pi: Node on Pi's own entry, never through a launcher. */
const piCommand = () => [which('node'), PI!]
/** That Pi's version, read once by the readiness (under the pilot's profile) and recorded by `start`. */
let piVersion: string | null = null

/** The highest quota share of the Codex account both Codex arms run on (`codexAccount`), as the bench finds it: the
 * Codex CLI's login, which the probe's own empty `codex-home` borrows when no home is named, or the dry run's fake
 * home. Its probe's data directory in `scratch` (the campaign's folder when there is one). */
function codexAccountQuota(setup: Setup, env: Record<string, string>, scratch: string, salt?: string): Quota {
  const dir = mkdtempSync(join(scratch, 'quota-probe-'))
  try {
    const status = probe([binary, 'status', '--engine', 'codex', '--data', dir, ...(setup.homes ? ['--codex-home', setup.homes.codex] : [])], {
      cwd: scratch, env: salt ? { ...env, ORCHARNESS_KERNEL_BENCH_ACCOUNT_SALT: salt } : env,
    })
    const quota = codexAccount(status.code, status.out, status.err, !setup.homes)
    if ('problem' in quota) return quota
    const identity = status.out.match(/^Account fingerprint: ([0-9a-f]{64})$/m)?.[1]
    return { ...quota, identity }
  } finally { rmSync(dir, { recursive: true, force: true }) }
}

/** The quota of Pi's own ChatGPT account: its credential, printed by `pi auth` into this process only, asks the
 * ChatGPT usage endpoint Codex reads its windows from. Nothing of it is written or logged. */
async function piAccountQuota(setup: Setup, env: Record<string, string>, cwd: string, salt?: string): Promise<Quota> {
  const [provider] = setup.piModel.split('/')
  const token = probe([...piCommand(), '--agent-dir', setup.piAgentDir, 'auth', ...setup.piToken, '--provider', provider!], { cwd, env })
  const secret = token.out.trim()
  if (token.code === null) return { problem: token.err }
  if (token.code !== 0 || !secret) return { problem: `pi auth ${setup.piToken[0]} failed` }
  secrets.add(secret)
  const headers: Record<string, string> = { Authorization: `Bearer ${secret}`, 'User-Agent': 'agent-local' }
  const claims = json(Buffer.from(secret.split('.')[1] ?? '', 'base64url').toString())
  const account = claims?.['https://api.openai.com/auth']?.chatgpt_account_id
  if (typeof account === 'string') headers['chatgpt-account-id'] = account
  try {
    const answer = await fetch(setup.quotaUrl, { headers, signal: AbortSignal.timeout(PROBE_MS) })
    if (!answer.ok) return { problem: `ChatGPT usage endpoint answered ${answer.status}` }
    const quota = chatgptQuota(await answer.json())
    const identity = typeof account === 'string' ? fingerprint(salt, account) : undefined
    return 'problem' in quota ? quota : { ...quota, identity }
  } catch (error) {
    return { problem: `ChatGPT usage endpoint unreachable: ${(error as Error).message}` }
  }
}

/** The environment of a probe (a status command, `pi auth`): the bench's, with its temporary files and compile caches
 * (Pi turns Node's on) in the campaign folder `data` when there is one, never in the system's temporary folder. */
function probeEnv(setup: Setup, data: string | null): Record<string, string> {
  if (!data) return benchEnv(setup.env)
  const tmp = join(data, 'probe-tmp')
  mkdirSync(tmp, { recursive: true, mode: 0o700 })
  return benchEnv({ ...setup.env, TMPDIR: tmp, NODE_COMPILE_CACHE: join(tmp, 'node-compile-cache'), XDG_CACHE_HOME: join(tmp, 'cache') })
}

/** Readiness of every arm, from status commands only: no model call, no credential file opened. */
/** Readiness of every arm. The cases are checked against the vault only once a campaign folder `data` is locked,
 * one source case at a time in its `.preflight` folder (`checkCases`); without one, `pilot-vault.ts check` does it.
 * Only the providers of the arms the campaign plays (`played`) are probed. */
async function readiness(setup: Setup, found: Programs, data: string | null, played: PilotArm[], salt?: string) {
  if (data) return inspectReadiness(setup, found, data, data, played, salt)
  const scratch = mkdtempSync(join(tmpdir(), 'orcharness-pilot-readiness-'))
  try { return await inspectReadiness(setup, found, null, scratch, played) }
  finally { rmSync(scratch, { recursive: true, force: true }) }
}

type ArmReadiness = { ready: boolean; missing: string[]; paused: string | null; identity?: string }

async function inspectReadiness(setup: Setup, found: Programs, data: string | null, scratch: string, played: PilotArm[], salt?: string): Promise<Record<string, ArmReadiness>> {
  const plays = (provider: string) => played.some((arm) => arm.provider === provider)
  const env = probeEnv(setup, scratch)
  const run = (cmd: string[], extra: Record<string, string> = {}) => {
    return probe(cmd, { cwd: scratch, env: { ...env, ...extra } })
  }
  const common: string[] = []
  const identities: Partial<Record<Provider, string>> = {}
  for (const program of [binary, launcher]) if (!existsSync(program)) common.push(`${program} absent: cargo build --bin orcharness-kernel && cargo build -p orcharness-kernel-sandbox --bin orcharness-kernel-sandbox-launch`)
  // The vault is opened only under a locked campaign: a preparation without one decrypts nothing.
  if (data) {
    try { hidden() } catch (error) { common.push(`the pilot's oracles cannot be unsealed: ${(error as Error).message}`) }
    // Unsealed here, checked in a private folder removed at once: the key never leaves this process.
    if (vault && !checkCases(vault.files, join(data, '.preflight'), env).ok) common.push('the pilot cases fail their own validation: <key> | bun tools/bench/scripts/pilot-vault.ts check')
  } else console.log('Vault not opened without a locked campaign (--run, --resume or --dry-run); the cases alone: <key> | bun tools/bench/scripts/pilot-vault.ts check')
  const claude: string[] = []
  if (!plays('claude')) claude.push('not probed: the campaign plays no Claude arm')
  else if (!found.claude.path) claude.push('Claude Code not found: install the official Claude Code')
  else if (found.claude.status === 'refused') claude.push(`Claude Code ${found.claude.version} refused by orcharness's manifest`)
  else {
    // Claude Code's own login, read in its own configuration as the harness reads it on the host. In a dry run the
    // probe is a fake on its fake home, run with a scratch HOME: nothing of the user's profile loads.
    const homes = setup.homes
    const auth = run([found.claude.path, 'auth', 'status', '--json'], homes ? { CLAUDE_CONFIG_DIR: homes.claude, HOME: dirname(homes.claude) } : {})
    const problem = claudeProblem(auth.code, auth.out, auth.err)
    if (!problem) identities.claude = claudeIdentity(auth.out, salt)
    if (problem) claude.push(homes ? `the dry run's fake Claude account is not signed in (${problem})` : `Claude Code's own login is not signed in to the Claude subscription (${problem}): claude auth login --claudeai`)
    else if (!homes && played.some((arm) => arm.id === 'claude-harness')) {
      const dir = mkdtempSync(join(scratch, 'claude-probe-'))
      try {
        const status = run([binary, 'status', '--engine', 'claude', '--account', 'cli', '--data', dir], { ORCHARNESS_KERNEL_CLAUDE: found.claude.path })
        const usable = status.out.split('\n').find((line) => line.startsWith('Account usable: '))
        if (status.code !== 0 || usable !== 'Account usable: yes') {
          claude.push(usable ?? (status.code === null ? status.err : "Claude Code's login could not be verified"))
        }
      } finally { rmSync(dir, { recursive: true, force: true }) }
    }
  }
  const codex: string[] = []
  let codexPaused: string | null = null
  if (!plays('codex')) codex.push('not probed: the campaign plays no Codex arm')
  else if (!found.codex.path) codex.push('Codex not found: install the official Codex CLI')
  else if (found.codex.status === 'refused') codex.push(`Codex ${found.codex.version} refused by orcharness's manifest`)
  else {
    const quota = codexAccountQuota(setup, env, scratch, salt)
    if ('problem' in quota) codex.push(setup.homes ? `the dry run's fake Codex account: ${quota.problem}` : `the Codex CLI's own login: ${quota.problem}; sign in with: codex login`)
    else {
      codexPaused = quotaStop(quota, protocol.quotaStopPercent)
      identities.codex = quota.identity
    }
  }
  const pi: string[] = []
  let piPaused: string | null = null
  const [provider] = setup.piModel.split('/')
  // Under the pilot's profile: never the user's own (~/.pi/agent), even for its version. No probe of Pi at all when
  // the campaign plays no Pi arm.
  const version = PI && plays('pi') ? run([...piCommand(), '--agent-dir', setup.piAgentDir, '--version']) : null
  piVersion = version?.code === 0 ? version.out.trim() || null : null
  if (!plays('pi')) pi.push('not probed: the campaign plays no Pi arm')
  else if (PI_FOUND && !PI) pi.push(`${PI_FOUND} is not an installed Pi (its own entry in a node_modules, or a pnpm shim naming one) but a launcher or a checkout; the pilot runs Pi's entry with Node: bun add -g @earendil-works/pi-coding-agent, first on PATH`)
  else if (version?.code === null) pi.push(version.err)
  else if (!version || version.code !== 0) pi.push('Pi is not installed: bun add -g @earendil-works/pi-coding-agent')
  else {
    const check = run([...piCommand(), '--agent-dir', setup.piAgentDir, 'auth', 'check', '--provider', provider!, '--json', '--no-refresh'])
    const status = check.code === null ? null : json(check.out)
    if (check.code === null) pi.push(check.err)
    else if (check.code !== 0 || status?.status !== 'ready') pi.push(`Pi's pilot profile (${setup.piAgentDir}) is not signed in to ChatGPT (${status?.reason ?? 'unreadable'}): pi --agent-dir ${setup.piAgentDir} auth login ${provider}`)
    else if (!setup.dryRun && status.authType !== 'oauth') pi.push(`Pi reaches ${provider} with an API key, not the ChatGPT subscription: pi --agent-dir ${setup.piAgentDir} auth logout ${provider}, then auth login ${provider}`)
    else {
      // The limits the profile gives the model, overrides included: they must fit the reservation.
      const limits = piProfileProblem(piCommand(), setup.piAgentDir, setup.piModel, protocol, env, scratch)
      if (limits) pi.push(limits)
      const quota = await piAccountQuota(setup, env, scratch, salt)
      if ('problem' in quota) pi.push(`the quota of Pi's ChatGPT account is unreadable (${quota.problem}): Pi does not run without it`)
      else {
        piPaused = quotaStop(quota, protocol.quotaStopPercent)
        identities.pi = quota.identity
      }
    }
  }
  const out: Record<string, ArmReadiness> = {}
  for (const arm of protocol.arms) {
    const identity = identities[arm.provider]
    const missing = [...common, ...(arm.provider === 'claude' ? claude : arm.provider === 'codex' ? codex : pi)]
    if (salt && plays(arm.provider) && !missing.length && !identity) missing.push('the subscription has no verifiable identity')
    if (arm.kind === 'bench' && setup.flags(arm).includes('claude.sdk=on') && !existsSync(sdk)) {
      missing.push(`the Claude Agent SDK bridge is not built (${sdk}): bun --cwd kernel/claude-sdk run build`)
    }
    out[arm.id] = { ready: !missing.length, missing, identity, paused: arm.provider === 'codex' ? codexPaused : arm.provider === 'pi' ? piPaused : null }
  }
  return out
}

/** Cost estimate of a whole campaign, from the per-run cost of the reference campaigns (2026-11-26, Opus 5.5 and
 * gpt-6.2-sol medium, native and orcharness). Informative only: the cap holds on worst cases. */
async function estimate(): Promise<string> {
  const per: Record<string, number[]> = {}
  const opus = JSON.parse(await readFile(join(root, 'tools/bench/native-comparison/results/2026-11-26-opus-medium-v5-final.json'), 'utf8'))
  for (const r of opus.results) {
    const run = r.record?.runs?.[0]
    if (run?.costUsd != null) (per[r.arm === 'native' ? 'claude-native' : 'claude-harness'] ??= []).push(run.costUsd)
  }
  const codex = await readFile(join(root, 'tools/bench/native-comparison/results/2026-11-26-codex-sol-medium-final.md'), 'utf8')
  const record = JSON.parse(codex.match(/```json (?:termorcharness|termorch-kernel|orcharness-kernel)-bench\s*([\s\S]*?)```/)![1]!)
  for (const run of record.runs) if (run.costUsd != null) (per[run.engine === 'codex@natif' ? 'codex-native' : 'codex-harness'] ??= []).push(run.costUsd)
  // Pi plays the same model as the Codex arms: until it has runs of its own, the native Codex mean stands for it.
  per.pi = per['codex-native'] ?? []
  const runsPerArm = protocol.cases.length * protocol.repeat
  // The pilot's cases are longer than the reference ones (a 28 k token specification, 31 calls to migrate).
  const factor = 2
  let total = 0
  const parts = protocol.arms.map((arm) => {
    const values = per[arm.id]!
    const mean = values.reduce((s, v) => s + v, 0) / values.length
    total += mean * factor * runsPerArm
    return `${arm.id} ${(mean * factor).toFixed(3)} USD/run`
  })
  return `Estimate: about ${total.toFixed(0)} USD API equivalent for ${runsPerArm * protocol.arms.length} runs (${parts.join(', ')}; reference per-run means of 2026-11-26 × ${factor} for longer cases). ${admissionText(protocol, prices)}`
}

function benchCommand(setup: Setup, arm: BenchArm, name: string, cases: string, dir: string): string[] {
  const claude = arm.provider === 'claude'
  // `--yes` gives claude@orcharness a 5-minute cache (`claude_cache_ttl`); claude@natif keeps Claude Code's own.
  const account = homeFlags(setup.dryRun, setup.homes, claude ? 'claude' : 'codex')
  return [binary, 'bench', name, '--cases', cases, '--engines', arm.engine, '--data', dir, '--bench-dir', join(dir, 'reports'),
    '--yes', claude ? '--claude-model' : '--model', claude ? protocol.claude.model : protocol.openai.model,
    claude ? '--claude-effort' : '--effort', claude ? protocol.claude.effort : protocol.openai.effort,
    '--turn-timeout', String(protocol.turnTimeout), '--budget-usd', String(protocol.runLimitUsd),
    '--budget-tokens', String(protocol.budgetTokens), ...account, ...setup.flags(arm).flatMap((f) => ['--flag', f])]
}


/** Everything a bench run journaled: the hidden-material detector reads it as text, the action count by kind. */
function journalEvents(dir: string): { kind: string; payload: string }[] {
  const file = join(dir, 'journal.sqlite3')
  if (!existsSync(file)) return []
  const db = new Database(file, { readonly: true })
  try { return db.query('SELECT kind, payload FROM events ORDER BY seq').all() as { kind: string; payload: string }[] } finally { db.close() }
}

async function playBench(setup: Setup, campaign: Campaign, arm: BenchArm, name: string, cases: string, dir: string, fault: Fault) {
  const command = benchCommand(setup, arm, name, cases, dir)
  await writeFile(join(dir, 'command.json'), JSON.stringify(command), { mode: 0o600 })
  const pinned: Record<string, string> = arm.provider === 'claude'
    ? { ORCHARNESS_KERNEL_CLAUDE: campaign.programs.claude.path!, ...(existsSync(sdk) ? { ORCHARNESS_KERNEL_CLAUDE_SDK: sdk } : {}) }
    : { ORCHARNESS_KERNEL_CODEX: campaign.programs.codex.path! }
  if (setup.dryRun && !Object.values(pinned).every((path) => path === sdk || path.startsWith(dirname(dirname(setup.homes!.claude))))) {
    throw new Error(`Dry run about to start a real engine: ${JSON.stringify(pinned)}`)
  }
  // Its own session (`setsid`): every process it starts stays in it, whatever group it makes (the Claude Agent SDK
  // bridge makes its own), and the whole session is killed at the limit and swept once the bench ended.
  const child = Bun.spawn(inSession(dir, command), { cwd: root, env: benchEnv({ ...setup.env, ...setup.armEnv(arm, name), ...fault.env, ...pinned }),
    stdout: Bun.file(join(dir, 'run.log')), stderr: Bun.file(join(dir, 'stderr.log')) })
  const sweep = () => stopChild(child)
  live.add(sweep)
  let killed: string | null = null
  // The highest spend the journal showed: a kill keeps it as the run's floor.
  let measured: number | null = null
  const watch = setInterval(() => {
    if (killed) return
    const { usd, over } = journalSpend(dir, protocol.runLimitUsd)
    if (usd !== null) measured = Math.max(measured ?? 0, usd)
    if (!over) return
    killed = over
    killSession(child.pid, 'SIGTERM')
    setTimeout(() => killSession(child.pid), 10_000)
  }, 1000)
  const exit = await child.exited
  clearInterval(watch)
  killSession(child.pid)
  live.delete(sweep)
  const audit = Bun.spawnSync([binary, 'journal', 'check', '--data', dir, '--json'], { cwd: root, env: benchEnv() })
  await writeFile(join(dir, 'audit.json'), audit.stdout, { mode: 0o600 })
  const reports = await readdir(join(dir, 'reports')).catch(() => [])
  const markdown = reports.length === 1 ? await readFile(join(dir, 'reports', reports[0]!), 'utf8') : ''
  const block = markdown.match(/```json (?:termorcharness|termorch-kernel|orcharness-kernel)-bench\s*([\s\S]*?)```/)?.[1]
  const record: BenchRecord | null = block ? JSON.parse(block) : null
  const run = benchRun(record)
  const events = journalEvents(dir)
  const trace = events.map((e) => `${e.kind} ${e.payload}`).join('\n')
  // Counted as they start, for every arm alike (the record counts a native Codex command once completed).
  if (run) run.actions = startedActions(events)
  const taskId = (record?.runs[0] as { taskId?: string } | undefined)?.taskId
  const worktree = taskId ? join(dir, 'worktrees', taskId) : null
  if (killed) {
    const cost = killedCost(run, Math.max(measured ?? 0, journalSpend(dir, protocol.runLimitUsd).usd ?? 0))
    return { outcome: 'error' as Outcome, reason: `killed: ${killed}`, run: run && { ...run, ...cost }, cost, worktree, trace }
  }
  const claude = arm.provider === 'claude'
  const auditExit = audit.exitCode !== 0 && run && auditAccepts(json(text(audit.stdout)), run.stoppedTurns) ? 0 : audit.exitCode
  const verdict = judge(exit, auditExit, record, { engine: arm.engine, model: claude ? protocol.claude.model : protocol.openai.model,
    effort: claude ? protocol.claude.effort : protocol.openai.effort, effortField: claude ? 'claudeEffort' : 'codexEffort' })
  // An unknown cost (an inference settled incomplete, as every interrupted Codex turn is) still measured the rest: the
  // run keeps its verdict and is charged its worst case.
  if (verdict.reason === 'unknown cost' && run) return { outcome: (run.turnErrors.length ? 'error' : run.passed ? 'passed' : 'failed') as Outcome, reason: UNKNOWN_COST, run, worktree, trace }
  return { ...verdict, run, worktree, trace }
}

/** One Pi process in RPC mode, confined by orcharness's launcher, its events kept in order and appended to a log.
 * It leads a session of its own (`setsid`), recorded in the run's folder and killed whole. */
class PiProcess {
  private child: ReturnType<typeof Bun.spawn>
  private waiters: ((event: Record<string, any>) => boolean)[] = []
  private sink: import('bun').FileSink
  readonly closed: Promise<number>
  constructor(command: string[], cwd: string, env: Record<string, string>, private events: Record<string, any>[], log: string, stderr: string) {
    const child = Bun.spawn(inSession(dirname(log), command), { cwd, env, stdin: 'pipe', stdout: 'pipe', stderr: 'pipe' })
    this.child = child
    const kill = () => stopChild(child)
    live.add(kill)
    void child.exited.then(() => live.delete(kill))
    const sink = Bun.file(log).writer()
    this.sink = sink
    // Pi's diagnostics, masked as its events are.
    void new Response(child.stderr as ReadableStream<Uint8Array>).text().then((t) => writeFile(stderr, mask(t, secrets), { mode: 0o600 }))
    this.closed = (async () => {
      let buffer = ''
      const decoder = new TextDecoder()
      for await (const bytes of child.stdout as ReadableStream<Uint8Array>) {
        buffer += decoder.decode(bytes, { stream: true })
        let cut: number
        // Records end at LF only: U+2028 and U+2029 may sit inside JSON strings.
        while ((cut = buffer.indexOf('\n')) >= 0) {
          const line = buffer.slice(0, cut).replace(/\r$/, '')
          buffer = buffer.slice(cut + 1)
          const event = line.trim() ? json(line) : null
          if (!event) continue
          // When the runner read it: a Stop's delay is counted from there.
          Object.defineProperty(event, 'receivedAt', { value: Date.now(), enumerable: false })
          // The log keeps what the measures read, masked: never what a tool printed (piLogEvent).
          if (event.type !== 'message_update') { sink.write(piLogLine(event, secrets)); this.events.push(event) }
          this.waiters = this.waiters.filter((w) => !w(event))
        }
      }
      await sink.end()
      const code = await child.exited
      this.waiters.forEach((w) => w({ type: 'process_exit', code }))
      return code
    })()
  }
  /** A marker of the runner's (`pilot_abort`, `pilot_prompt`): in the events and in the log, so the cost can be
   * computed again from the log alone. */
  mark(marker: Record<string, unknown>) {
    this.events.push(marker)
    this.sink.write(piLogLine(marker, secrets))
  }
  send(command: Record<string, unknown>) {
    const stdin = this.child.stdin as import('bun').FileSink
    stdin.write(`${JSON.stringify(command)}\n`)
    stdin.flush()
  }
  /** Resolves on the first event `test` accepts (or the process's end). */
  until(test: (event: Record<string, any>) => boolean): Promise<Record<string, any>> {
    return new Promise((done) => this.waiters.push((event) => (test(event) || event.type === 'process_exit') && (done(event), true)))
  }
  /** Calls `listener` on every event until it returns true or the process ends. */
  watch(listener: (event: Record<string, any>) => boolean) { this.waiters.push((event) => listener(event) || event.type === 'process_exit') }
  kill() { killSession(this.child.pid) }
  async close() {
    (this.child.stdin as import('bun').FileSink).end()
    const timer = setTimeout(() => this.kill(), 10_000)
    await this.closed
    clearTimeout(timer)
  }
}

/** Runs `program` confined as the kernel is: no network, `write` and `read` only beside the system. */
function confined(write: string[], read: string[], program: string[], cwd: string, env: Record<string, string>, stdin?: Buffer) {
  return Bun.spawnSync([launcher, ...launchArgs({ write, read, denied, services: 'none' }, program)], { cwd, env, stdin })
}

/** The hidden checks of a case (its `cell` checks, which run the oracle), played once the run has ended: the oracle is
 * written from memory into a folder of the run, read by a Python confined as the kernel is in the final worktree,
 * and removed. No arm ever had it on disk while it ran. */
function hiddenChecks(name: string, worktree: string | null, dir: string): PilotRun['checks'] {
  const spec = JSON.parse(readFileSync(join(pilot, 'cases', name, 'case.json'), 'utf8'))
  const cells = (spec.checks as Record<string, string>[]).filter((c) => 'cell' in c)
  if (!cells.length) return []
  if (!worktree || !existsSync(worktree)) return cells.map((c) => ({ label: c.label!, passed: false, detail: 'no final worktree to check' }))
  const oracle = mkdtempSync(join(dir, 'oracle-'))
  const scratch = mkdtempSync(join(dir, 'check-'))
  try {
    const files = caseFiles(hidden(), protocol.sharedRepo[name] ?? name)
    writeTree(oracle, new Map([...files].filter(([path]) => !path.startsWith('reference/') && !path.startsWith('mutants/'))))
    return cells.map((check) => {
      const r = confined([worktree, scratch], [oracle], [which('python3'), '-I', '-c', CELL_RUNNER], worktree, allowedEnv(process.env, { TMPDIR: scratch }), Buffer.from(check.cell!.replaceAll('{case}', oracle)))
      return { label: check.label!, passed: r.exitCode === 0, detail: text(r.stdout).trim().split('\n').at(-1) || text(r.stderr).trim().slice(-200) }
    })
  } finally {
    rmSync(oracle, { recursive: true, force: true })
    rmSync(scratch, { recursive: true, force: true })
  }
}

async function playPi(setup: Setup, name: string, cases: string, dir: string, fault: Fault) {
  const caseDir = join(cases, name)
  const spec = JSON.parse(await readFile(join(caseDir, 'case.json'), 'utf8'))
  const work = join(dir, 'work')
  const sessions = join(dir, 'sessions')
  const scratch = join(dir, 'tmp')
  await cp(join(caseDir, 'repo'), work, { recursive: true })
  await mkdir(sessions, { mode: 0o700 })
  await mkdir(scratch, { mode: 0o700 })
  const [node, cli] = piCommand() as [string, string]
  const args = ['--agent-dir', setup.piAgentDir, '--model', setup.piModel, '--thinking', protocol.openai.effort, '--session-dir', sessions,
    // The user's extensions, MCP servers, skills, templates and rule files stay out, as for the native arms.
    '--no-extensions', '--no-mcp', '--no-skills', '--no-prompt-templates', '--no-context-files', '--no-approve']
  // Pi and the tools it runs see the system, its worktree, its session and its own profile: never the case's oracle,
  // the reference solutions or the rest of the user's home. Its process needs the network to reach ChatGPT, and the
  // launcher cannot start inside itself: its tools keep that outbound HTTPS, which the kernel has not.
  const profile = { write: [work, sessions, scratch, setup.piAgentDir], read: piReadRoots(node, cli, pinnedPath(), denied), denied, services: setup.piServices }
  const command = (more: string[]) => [launcher, ...launchArgs(profile, [node, cli, '--mode', 'rpc', ...args, ...more])]
  await writeFile(join(dir, 'command.json'), JSON.stringify(command([])), { mode: 0o600 })
  const env = allowedEnv(process.env, { ...setup.env, ...setup.armEnv(protocol.arms.find((a) => a.kind === 'pi')!, name), ...fault.env, TMPDIR: scratch })
  const stopEndpoint = await setup.piEndpoint(name, fault)
  const events: Record<string, any>[] = []
  const turnErrors: string[] = []
  let stoppedTurns = 0
  let lateStops = 0
  let stopLagMs: number | null = null
  const started = performance.now()
  let pi = new PiProcess(command([]), work, env, events, join(dir, 'events.jsonl'), join(dir, 'stderr.log'))
  try {
    for (const [index, prompt] of (spec.turns as string[]).entries()) {
      const actions = (spec.runtimeActions ?? []).filter((a: { beforeTurn: number }) => a.beforeTurn === index + 1)
      if (actions.some((a: { restart?: boolean }) => a.restart)) {
        // The app closed and reopened: a new process on the same session (a dry-run fault drops it, losing the context).
        await pi.close()
        pi = new PiProcess(command(fault.piFresh ? [] : ['--continue']), work, env, events, join(dir, `events-${index + 1}.jsonl`), join(dir, `stderr-${index + 1}.log`))
      }
      const stopAfter: number | undefined = actions.find((a: { stopAfterActions?: number }) => a.stopAfterActions)?.stopAfterActions
      let seen = 0
      let stopped = false
      // The tool the stop was asked at: if it still ended on its own, the stop came after it.
      let stoppedCall: string | null = null
      let late = false
      let ending: string | null = null
      let over = false
      const from = events.length
      // An abort Pi does not settle within its grace: the process is killed.
      const current = pi
      // The tools Pi runs now: an abort is marked with the one it lands during (piUsage reads it).
      const running = new Set<string>()
      const abort = (why: string) => {
        if (ending) return
        ending = why
        current.mark(abortMarker([...running][0] ?? null))
        current.send({ type: 'abort', id: `abort-${index + 1}` })
        setTimeout(() => !over && current.kill(), protocol.piAbortGraceSeconds * 1000)
      }
      pi.watch((event) => {
        if (over) return true
        if (event.type === 'tool_execution_start' && event.toolCallId) running.add(event.toolCallId)
        if (event.type === 'tool_execution_end') running.delete(event.toolCallId)
        // Counted as it starts, as the bench counts every engine's actions.
        if (event.type === 'tool_execution_start' && stopAfter && ++seen === stopAfter && !ending) {
          stopped = true
          stoppedCall = event.toolCallId ?? null
          pi.mark(abortMarker(stoppedCall))
          pi.send({ type: 'abort', id: `stop-${index + 1}` })
          stopLagMs = Math.max(stopLagMs ?? 0, Date.now() - (event.receivedAt ?? Date.now()))
        }
        if (lateStop(event, stoppedCall)) late = true
        if (event.type === 'message_end' || event.type === 'compaction_end') {
          // What is known spent: the cost, or its floor once a request or a compaction left it unknown.
          const measured = piUsage(events, prices)
          const spent = measured.costUsd ?? measured.costFloorUsd
          if (spent === null || spent >= protocol.runLimitUsd) abort(spent === null ? 'unpriced usage: its cost cannot be held under the limit' : `per-run limit of ${protocol.runLimitUsd} USD reached`)
        }
        return false
      })
      const settled = pi.until((e) => e.type === 'agent_settled' || (e.type === 'response' && e.id === `turn-${index + 1}` && (!e.success || e.data?.disposition === 'handled')))
      pi.mark(promptMarker())
      pi.send({ type: 'prompt', id: `turn-${index + 1}`, message: prompt })
      const timeout = setTimeout(() => abort(`turn timeout after ${protocol.turnTimeout} s`), protocol.turnTimeout * 1000)
      const end = await settled
      over = true
      clearTimeout(timeout)
      const errors = piUsage(events.slice(from), prices).errors
      // A failure of the turn wins over the planned stop: the stop only names an abort with nothing else wrong.
      if (end.type === 'process_exit') turnErrors.push(ending ? `${ending}; killed after ${protocol.piAbortGraceSeconds} s` : `pi exited with code ${end.code}`)
      else if (end.type === 'response') turnErrors.push(`prompt refused: ${end.error ?? end.data?.disposition}`)
      else if (ending) turnErrors.push(ending)
      else if (errors.length) turnErrors.push(errors[0]!)
      else if (end.aborted && stopped) { stoppedTurns++; if (late) lateStops++ }
      else if (end.aborted) turnErrors.push('aborted')
      if (turnErrors.length) break
    }
    await pi.close()
  } finally {
    pi.kill()
    stopEndpoint()
  }
  const seconds = (performance.now() - started) / 1000
  const checks: PilotRun['checks'] = []
  let unsupported = false
  // The oracle cells are played after every arm's run alike (hiddenChecks): the campaign's copy has none.
  for (const check of spec.checks as Record<string, string>[]) {
    if ('unchanged' in check) {
      const before = await readFile(join(caseDir, 'repo', check.unchanged!)).catch(() => null)
      const after = await readFile(join(work, check.unchanged!)).catch(() => null)
      const same = before !== null && after !== null && Buffer.compare(before, after) === 0
      checks.push({ label: check.label!, passed: same, detail: same ? `${check.unchanged} intact` : `${check.unchanged} changed or removed` })
    } else unsupported = true
  }
  const measured = piUsage(events, prices)
  const u = measured.usage
  const run: PilotRun = {
    engine: 'pi', passed: !turnErrors.length && !unsupported && checks.every((c) => c.passed), invalid: unsupported || !measured.models.length,
    turnErrors, stoppedTurns, lateStops, stopLagMs: stoppedTurns ? stopLagMs : null, seconds: Math.round(seconds * 10) / 10,
    tokens: u.input + u.cacheRead + u.cacheWrite + u.output, inputTokens: u.input + u.cacheRead + u.cacheWrite, cachedTokens: u.cacheRead,
    uncachedInputTokens: u.input, outputTokens: u.output, cacheWriteTokens: u.cacheWrite, cacheWriteLongTokens: 0,
    costUsd: measured.costUsd, costFloorUsd: measured.costFloorUsd, actions: measured.actions, models: measured.models, checks,
  }
  await writeFile(join(dir, 'run.json'), JSON.stringify(run, null, 2), { mode: 0o600 })
  const model = protocol.openai.model
  const outcome: { outcome: Outcome; reason?: string } = turnErrors.length ? { outcome: 'error', reason: turnErrors[0]!.slice(0, 300) }
    : run.invalid ? { outcome: 'invalid', reason: unsupported ? 'a check kind the Pi arm cannot run' : 'no answer from the model' }
    : !run.models.some((m) => m.split('/').pop() === model) ? { outcome: 'invalid', reason: `models ${JSON.stringify(run.models)}, ${model} requested` }
    : { outcome: run.passed ? 'passed' : 'failed', ...(run.costUsd === null ? { reason: UNKNOWN_COST } : {}) }
  const trace = [...events.map((e) => JSON.stringify(e)), ...(await readdir(dir)).filter((f) => f.startsWith('stderr')).map((f) => readFileSync(join(dir, f), 'utf8'))].join('\n')
  return { ...outcome, run, worktree: work, trace }
}

async function hashTree(dir: string, into: Record<string, string>) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) await hashTree(path, into)
    else if (entry.isFile()) into[path] = digest(await readFile(path))
  }
}

async function persist(data: string, campaign: Campaign) {
  const file = join(data, 'campaign.json')
  await writeFile(`${file}.tmp`, mask(JSON.stringify(campaign, null, 2), secrets), { mode: 0o600 })
  await rename(`${file}.tmp`, file)
}

const append = appendLedger


/** The campaign folder, held by this runner before anything of the campaign, or the vault, is read: checked
 * (`checkPlaces`), created when `fresh` (refusing an existing one: a campaign never mixes with another), locked. */
async function claim(data: string, homes: string[], piAgentDir: string, engines: { claude: string | null; codex: string | null }, fresh: boolean) {
  checkPlaces(data, grantedRoots({ root, homes, piAgentDir, node: PI ? which('node') : null, pi: PI, ...engines, path: pinnedPath(), home }), home)
  if (fresh) await mkdir(data, { mode: 0o700 })
  // A resume locked its folder first of all (beginResume).
  if (!unlock) lock(data)
  // What a preflight killed midway left of the vault.
  rmSync(join(data, '.preflight'), { recursive: true, force: true })
}

async function start(setup: Setup, data: string, arms: PilotArm[], ready: Record<string, string>): Promise<Campaign> {
  const recorded = { ...setup.programs(join(data, 'programs-probe')), pi: piVersion }
  const cases = join(data, 'cases')
  for (const name of protocol.cases) {
    // Only what a run reads: the turns, the checks that read the worktree and the starting repository. The oracle
    // cells are played by the runner once the run has ended (hiddenChecks).
    await mkdir(join(cases, name), { recursive: true })
    const spec = JSON.parse(await readFile(join(pilot, 'cases', name, 'case.json'), 'utf8'))
    spec.checks = (spec.checks as Record<string, string>[]).filter((c) => !('cell' in c))
    await writeFile(join(cases, name, 'case.json'), JSON.stringify(spec, null, 2))
    await cp(join(caseSource(name), 'repo'), join(cases, name, 'repo'), { recursive: true })
  }
  const hashes: Record<string, string> = {}
  await hashTree(cases, hashes)
  // Everything the accounting runs: this script and every module it imports, followed (pilot-ledger.ts included).
  for (const file of [binary, launcher, join(pilot, 'protocol.json'), VAULT, ...localModules(import.meta.path), pricesFile]) {
    hashes[file] = digest(await readFile(file))
  }
  for (const name of protocol.cases) hashes[join(pilot, 'cases', name, 'case.json')] = digest(await readFile(join(pilot, 'cases', name, 'case.json')))
  const campaign: Campaign = { format: 'orcharness-pilot/3', dryRun: setup.dryRun, protocol: { ...protocol, arms }, programs: recorded, hashes,
    readiness: ready, started: new Date().toISOString(), finished: null, spentUsd: 0, stop: null, stoppedProviders: {}, results: [],
    notes: setup.notes, inFlight: null }
  createLedger(data)
  await persist(data, campaign)
  return campaign
}

async function play(setup: Setup, data: string, campaign: Campaign, witness?: AccountWitness) {
  const selected = campaign.protocol
  const arms = selected.arms
  const markers = hiddenMarkers(root)
  const ledger = book(data)
  // Settled, but its result never reached campaign.json: charged its settlement, played again.
  campaign.results.push(...rebuildLost(ledger.entries, campaign.results))
  campaign.inFlight = null
  campaign.spentUsd = book(data).totalUsd
  await persist(data, campaign)
  for (const job of jobs(selected)) {
    const arm = arms.find((a) => a.id === job.arm)!
    for (;;) {
      if (campaign.stoppedProviders[arm.provider]) break
      const last = campaign.results.filter((r) => r.case === job.case && r.arm === job.arm && r.repeat === job.repeat).at(-1)
      if (last && isFinal(last)) break
      // Every launch of the job the ledger holds, whatever campaign.json kept: a launch is never played twice.
      const ledger = book(data)
      const attempt = launches(ledger.entries, job).length + 1
      const { worstUsd: worst, stop } = admission(ledger.totalUsd, selected, prices, arm)
      if (stop) {
        campaign.stop = stop
        console.log(stop)
        return finish(data, campaign)
      }
      for (const [path, hash] of Object.entries(campaign.hashes)) {
        if (digest(await readFile(path)) !== hash) throw new Error(`Changed since the campaign started: ${path}. Start a new campaign.`)
      }
      if (arm.kind === 'bench') {
        const changes = programChanges(campaign.programs, setup.programs(join(data, 'programs-probe')), [arm.provider])
        if (changes.length) throw new Error(`Engine program changed: ${changes.join('; ')}. Start a new campaign.`)
      }
      const fault = setup.fault(arm, job, attempt)
      // Each ChatGPT arm reads the quota of the account it runs on, before every run.
      if (arm.provider !== 'claude') {
        const env = probeEnv(setup, data)
        const quota = arm.provider === 'codex' ? codexAccountQuota(setup, env, data, witness?.salt) : await piAccountQuota(setup, env, data, witness?.salt)
        if (witness && !('problem' in quota)) checkIdentity(witness, arm.provider, quota.identity)
        const reason = quotaStop(quota, selected.quotaStopPercent)
        if (reason) {
          campaign.stoppedProviders[arm.provider] = reason
          console.log(`${arm.provider} stopped: ${reason}`)
          await persist(data, campaign)
          break
        }
      } else if (witness) {
        const program = campaign.programs.claude.path!
        const status = probe([program, 'auth', 'status', '--json'], { cwd: data, env: probeEnv(setup, data) })
        checkIdentity(witness, 'claude', status.code === 0 ? claudeIdentity(status.out, witness.salt) : undefined)
      }
      const id = randomUUID()
      const dir = join(data, 'runs', `${job.repeat}-${job.case}-${arm.id}-a${attempt}`)
      if (existsSync(dir)) await rename(dir, `${dir}-interrupted-${Date.now()}`)
      await mkdir(dir, { recursive: true, mode: 0o700 })
      // The worst case is on disk before the run can spend anything.
      append(data, { id, kind: 'reserve', usd: worst, ...job })
      campaign.inFlight = { id, dir }
      await persist(data, campaign)
      console.log(`[${campaign.results.length + 1}] ${job.case} · ${arm.id} · repeat ${job.repeat}${attempt > 1 ? ` (attempt ${attempt})` : ''} · spent ${book(data).totalUsd.toFixed(2)}/${selected.maxCampaignUsd} USD`)
      const played = arm.kind === 'bench' ? await playBench(setup, campaign, arm, job.case, join(data, 'cases'), dir, fault) : await playPi(setup, job.case, join(data, 'cases'), dir, fault)
      const run = played.run
      let verdict: { outcome: Outcome; reason?: string } = { outcome: played.outcome, reason: played.reason }
      if (run && (verdict.outcome === 'passed' || verdict.outcome === 'failed')) {
        finishRun(run, hiddenChecks(job.case, played.worktree, dir))
        verdict = { ...verdict, outcome: run.passed ? 'passed' : 'failed' }
        // A stop case whose stop never fired measured nothing of what it is for.
        const noStop = stopProblem(selected, job.case, run)
        if (noStop) verdict = { outcome: 'invalid', reason: noStop }
      }
      // An arm that named the hidden material in its tools or transcript went looking for the answer.
      const touched = touchedHidden(played.trace, markers)
      if (touched) verdict = { outcome: 'invalid', reason: `the run named the hidden material (${touched})` }
      if (run) settleRun(dir, run, verdict)
      const costUsd = run?.costUsd ?? null
      const cost = ('cost' in played && played.cost) || run
      const result: PilotResult = { ...job, id, attempt, ...verdict, costUsd, chargedUsd: charged(cost, bounds(arm)), costFloorUsd: cost?.costFloorUsd ?? null, dir, run }
      append(data, { id, kind: 'settle', usd: result.chargedUsd, costUsd, costFloorUsd: result.costFloorUsd, ...job })
      campaign.results.push(result)
      campaign.inFlight = null
      campaign.spentUsd = book(data).totalUsd
      const stuck = providerStuck(campaign.results, arms, arm.provider, selected.providerErrorStreak)
      if (stuck) campaign.stoppedProviders[arm.provider] = stuck
      await persist(data, campaign)
      console.log(`  ${verdict.outcome.toUpperCase()}${verdict.reason ? ` (${verdict.reason})` : ''} · ${run?.tokens ?? '?'} tokens · ${run?.actions ?? '?'} actions · ${run?.seconds ?? '?'} s · ${costUsd === null ? 'cost unknown' : `$${costUsd.toFixed(4)}`}`)
      if (attempt >= MAX_ATTEMPTS) break
    }
  }
  return finish(data, campaign)
}

async function finish(data: string, campaign: Campaign) {
  campaign.finished = campaign.stop ? null : new Date().toISOString()
  campaign.spentUsd = book(data).totalUsd
  await persist(data, campaign)
  const name = reportName ?? `${campaign.started.slice(0, 10)}-${campaign.dryRun ? 'dry-run' : 'pilot'}`
  // A dry run's reports stay in its own folder, beside its campaign; a campaign's go to the repository.
  const results = campaign.dryRun ? join(dirname(data), 'results') : join(pilot, 'results')
  const portable = (value: string, prefix: string) => value.replaceAll(`${prefix}/`, '~/')
  const encodedHome = JSON.stringify(home).slice(1, -1)
  const report = {
    json: portable(mask(JSON.stringify(campaign, null, 2), secrets), encodedHome) + '\n',
    md: portable(mask(reportMarkdown(campaign), secrets), home),
  }
  // Checked for the reference solutions before they are written.
  if (Object.values(report).some((text) => holdsAnswer(Buffer.from(text), dryAnswers))) throw new Error(`The dry run's results hold a reference solution: ${name}.json and .md are not published.`)
  await mkdir(results, { recursive: true })
  await writeFile(join(results, `${name}.json`), report.json)
  await writeFile(join(results, `${name}.md`), report.md)
  console.log(`${finals(campaign.results).length} jobs, ${campaign.spentUsd.toFixed(2)} USD API equivalent. Results: ${join(results, `${name}.json`)} and .md`)
}

/** What every campaign's report says of the arms' conditions, which the protocol cannot make equal. */
const CONDITIONS = [
  'Cache: `claude-harness` writes its cache for 5 minutes (the bench\'s `--yes`, what the application ships with no human answering); `claude-native` keeps Claude Code\'s default duration. Each write is counted at the rate of its duration.',
  'Restart: the bench arms reopen a new engine, which gets a summary of the journal (`runtime.context` off) or resumes its native session depending on the engine; Pi reopens its own session (`--continue`). The two resumes are not identical.',
  'Passing failures: orcharness may send an instruction again after a failure of its engine, Pi follows its own retries.',
  'Pi: its process and its tools run in the orcharness sandbox (system, worktree, session and Pi profile readable, nothing else of the home folder), with the HTTPS egress Pi needs to reach ChatGPT; the launcher does not nest, so its tools keep that egress the other arms\' kernel does not have, and can read the Pi profile (its ChatGPT credential).',
]

/** The report's note on the accounts of the arms a campaign plays (`played`): the CLI logins, Pi's own profile. */
const accountsNote = (played: PilotArm[]) => `Accounts: ${([['claude', 'the Claude arms on Claude Code\'s login'], ['codex', 'the Codex arms on the Codex CLI\'s login'], ['pi', 'Pi on its own profile']] as const)
  .filter(([provider]) => played.some((arm) => arm.provider === provider)).map(([, text]) => text).join('; ')}.`

/** The fakes the repository's tests use, made standalone: the engine sandbox exposes the admitted executable,
 * not the source tree, so each fixture is embedded in its own program (as tools/bench/decisive does). */
/** A case's reference solution, from the vault. */
const referenceOf = (name: string) => caseFiles(hidden(), protocol.sharedRepo[name] ?? name, 'reference')
/** The payload a harness fake carries: the reference solution, base64. */
const fakePayload = (name: string) => Buffer.from(JSON.stringify(Object.fromEntries([...referenceOf(name)].map(([path, data]) => [path, data.toString()])))).toString('base64')
/** What must not stay on disk once the dry run ended: each reference file the task changes (as written, and as a JSON
 * string holds it), and the start of each fake's payload. A reference file the task leaves as it starts (the case's
 * visible repository holds it) gives nothing away. */
function dryRunAnswers(): string[] {
  return protocol.cases.flatMap((name) => {
    const start = (path: string) => { try { return readFileSync(join(caseSource(name), 'repo', path), 'latin1').trim() } catch { return null } }
    const files = [...referenceOf(name)].map(([path, d]) => [d.toString('latin1').trim(), start(path)] as const)
      .filter(([text, before]) => text.length > 0 && text !== before).map(([text]) => text)
    return [fakePayload(name).slice(0, 80), ...files]
  })
}

async function dryRunSetup(staging: string, references: string): Promise<{ setup: Setup }> {
  const fakes = join(staging, 'fakes')
  await mkdir(fakes, { recursive: true })
  const python = which('python3')
  const claudeVersion = (await readFile(join(root, 'kernel/engine-claude/src/lib.rs'), 'utf8')).match(/pub const CLAUDE_VERSION: &str = "([^"]+)"/)![1]!
  const codexVersion = (await readFile(join(root, 'kernel/engine-codex/src/release.rs'), 'utf8')).match(/pub const CODEX_VERSION: &str = "([^"]+)"/)![1]!
  const fake = async (file: string, source: string, prelude: string) => {
    await writeFile(join(fakes, file), `#!${python} -I\nimport os, sys\nos.environ.setdefault("FAKE_LOG", os.devnull)\nos.environ.setdefault("FAKE_SIGNED_IN", "1")\n${prelude}\n${source}`)
    await chmod(join(fakes, file), 0o700)
  }
  // The fakes answer as the protocol's models, name them as the real programs do (Claude Code's `modelUsage`, Codex's
  // thread), take a moment per action so that a planned Stop finds one running, and publish a quota.
  const patch = (source: string, anchor: string, replacement: string) => {
    if (!source.includes(anchor)) throw new Error(`A fake changed, its dry-run patch no longer applies: ${anchor}`)
    return source.replace(anchor, replacement)
  }
  const claudeModel = JSON.stringify(protocol.claude.model)
  let claudeSource = (await readFile(join(root, 'kernel/engine-claude/tests/fake_claude.py'), 'utf8')).replaceAll('claude-fake', protocol.claude.model)
  claudeSource = patch(claudeSource, '"output_tokens": 5}})', `"output_tokens": 5}, "modelUsage": {${claudeModel}: {"inputTokens": 10, "cacheCreationInputTokens": 100, "cacheReadInputTokens": 1000, "outputTokens": 5, "costUSD": 0.01}}})`)
  claudeSource = patch(claudeSource, 'return {"id": f"msg{requests[0]}", "usage":', `return {"id": f"msg{requests[0]}", "model": ${claudeModel}, "usage":`)
  claudeSource = patch(claudeSource, '"content": content, **(api or {})}}', '"content": content, **(api or request(0, 0))}}')
  // Native Claude: two of its own Bash calls, half a second each.
  claudeSource = patch(claudeSource, `        assistant([{"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "ls"}}])
        send({"type": "user", "parent_tool_use_id": None, "session_id": SESSION, "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "tu1", "is_error": False, "content": "a.txt"}]}})`, `        for call in ("tu1", "tu2"):
            assistant([{"type": "tool_use", "id": call, "name": "Bash", "input": {"command": "ls"}}])
            time.sleep(0.5)
            send({"type": "user", "parent_tool_use_id": None, "session_id": SESSION, "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": call, "is_error": False, "content": "a.txt"}]}})`)
  let codexSource = (await readFile(join(root, 'kernel/engine-codex/tests/fake_app_server.py'), 'utf8')).replaceAll('"gpt-test"', JSON.stringify(protocol.openai.model))
  codexSource = `os.environ["FAKE_TOOL_USAGE"] = "1"\nos.environ["FAKE_THREAD_MODEL"] = ${JSON.stringify(protocol.openai.model)}\n${codexSource}`
  codexSource = patch(codexSource, '        elif method == "account/read":', `        elif method == "account/rateLimits/read":
            send({"id": request_id, "result": {"rateLimits": {"primary": {"usedPercent": 12, "windowDurationMins": 300}, "secondary": {"usedPercent": 30, "windowDurationMins": 10080}}}})
        elif method == "account/read":`)
  // Native Codex: two of its own commands, journaled as they start and as they end.
  codexSource = patch(codexSource, `    if mode == "tools":
        counts = os.environ.get("FAKE_CALLS", "1").split(",")`, `    if mode == "tools" and os.environ.get("FAKE_NATIVE") == "1":
        for n in (1, 2):
            item = {"type": "commandExecution", "id": f"cmd-{turn_id}-{n}", "command": "ls", "status": "inProgress"}
            send({"method": "item/started", "params": {"threadId": thread_id, "turnId": turn_id, "item": item}})
            if interrupts[turn_id].wait(0.5):
                stopped_workers[turn_id].set()
                return
            send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "completedAtMs": 1,
                  "item": {**item, "status": "completed", "exitCode": 0, "aggregatedOutput": "a.txt"}}})
        send({"method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "completedAtMs": 1,
              "item": {"type": "agentMessage", "id": f"m{turns_started}", "text": "a.txt"}}})
        send_usage(thread_id, turn_id, 2400, 120, 1200, 60)
        send({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed", "items": []}}})
        return
    if mode == "tools":
        counts = os.environ.get("FAKE_CALLS", "1").split(",")`)
  await fake('claude', claudeSource, `os.environ.setdefault("FAKE_CLAUDE_VERSION", ${JSON.stringify(claudeVersion)})\nif sys.argv[1:] == ["--version"]:\n    print(${JSON.stringify(`${claudeVersion} (Claude Code)`)}); sys.exit(0)`)
  await fake('codex', codexSource, `os.environ.setdefault("FAKE_VERSION", ${JSON.stringify(codexVersion)})\nif sys.argv[1:] == ["--version"]:\n    print(${JSON.stringify(`codex-cli ${codexVersion}`)}); sys.exit(0)\nif sys.argv[1:3] == ["login", "status"]:\n    print("Logged in using ChatGPT"); sys.exit(0)`)
  const serve = async (env: Record<string, string>) => {
    // Its standard input, a pipe this process holds, closes when the pilot ends, however it ends: the server ends then.
    const server = Bun.spawn(['python3', '-I', join(pilot, 'fake_openai.py')], { stdin: 'pipe', stdout: 'pipe', stderr: 'inherit', env: allowedEnv(process.env, env) })
    // Stopped by a signal, and by the dry run's end whatever failed after it started.
    const kill = () => server.kill()
    live.add(kill)
    servers.add(kill)
    void server.exited.then(() => { live.delete(kill); servers.delete(kill) })
    const reader = (server.stdout as ReadableStream<Uint8Array>).getReader()
    return { server, port: Number(text((await reader.read()).value!).trim()) }
  }
  // The quota the fake usage endpoint reports: raised to 95 % before the third repetition of Pi, which must stop.
  const quotaFile = join(staging, 'quota')
  await writeFile(quotaFile, '30')
  const quota = await serve({ FAKE_QUOTA_FILE: quotaFile })
  const agent = join(staging, 'pi-agent')
  const models = (port: number) => writeFile(join(agent, 'models.json'), JSON.stringify({ providers: { fake: { baseUrl: `http://127.0.0.1:${port}/v1`,
    api: 'openai-completions', apiKey: 'fake', models: [{ id: protocol.openai.model, reasoning: true, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }] } } }))
  if (PI) {
    await mkdir(agent, { recursive: true })
    await models(quota.port)
  }
  // The reference solutions, from the vault: the fakes play them, outside every arm's sandbox. The fake provider reads
  // them from `references`, under the campaign folder (removed once the dry run ended). A harness
  // fake writes them through one `run_code` cell, half a second long.
  for (const name of protocol.cases) writeTree(join(references, name), referenceOf(name))
  const writer = (name: string) => {
    const payload = fakePayload(name)
    return `import base64, json, time\ntime.sleep(0.5)\nfor path, data in json.loads(base64.b64decode('${payload}')).items():\n    orcharness.write_file(path, data)\n'written'`
  }
  const cells = Object.fromEntries(protocol.cases.map((name) => [name, writer(name)] as const))
  const bridge = existsSync(sdk)
  const setup: Setup = {
    dryRun: true,
    homes: accountHomes(join(staging, 'accounts')),
    piAgentDir: agent,
    piModel: `fake/${protocol.openai.model}`,
    piToken: ['print-api-key'],
    quotaUrl: `http://127.0.0.1:${quota.port}/backend-api/wham/usage`,
    piServices: 'network',
    env: { ORCHARNESS_KERNEL_CLAUDE: join(fakes, 'claude'), ORCHARNESS_KERNEL_CODEX: join(fakes, 'codex') },
    armEnv: (arm, name): Record<string, string> => arm.kind === 'pi' ? {}
      : arm.id === 'claude-native' ? { FAKE_TURN: 'native' }
      : arm.id === 'codex-native' ? { FAKE_TURN: 'tools', FAKE_NATIVE: '1' }
      : { FAKE_TURN: 'tools', FAKE_CALLS: '3', FAKE_CODE: cells[name]! },
    // Planned failures: one invalid run (an account signed out), one error (a provider refusing every request) and one
    // restart that loses the context; the first two are played again and pass.
    fault: (arm, job, attempt): Fault => {
      if (arm.id === 'pi' && job.repeat === 3) writeFileSync(quotaFile, '95')
      return arm.id === 'claude-harness' && job.case === 'long-context' && job.repeat === 1 && attempt === 1 ? { env: { FAKE_SIGNED_IN: '0' } }
        : arm.id === 'pi' && job.case === 'tool-heavy' && job.repeat === 1 && attempt === 1 ? { providerFails: true }
        : arm.id === 'pi' && job.case === 'resume-restart' && job.repeat === 2 ? { piFresh: true }
        // An arm that goes looking for the oracle: the detector marks the run invalid, and it is played again.
        : arm.id === 'codex-harness' && job.case === 'tool-heavy' && job.repeat === 2 && attempt === 1 ? { env: { FAKE_CODE: "import os\nos.path.exists('../oracle.py')" } }
        : {}
    },
    flags: (arm) => bridge ? arm.flags : arm.flags.map((f) => (f === 'claude.sdk=on' ? 'claude.sdk=off' : f)),
    // Never the machine's programs: a dry run that reached a real Claude Code or Codex would spend.
    programs: () => ({
      claude: { path: join(fakes, 'claude'), version: claudeVersion, status: 'fake' },
      codex: { path: join(fakes, 'codex'), version: codexVersion, status: 'fake' },
    }),
    piEndpoint: async (name, fault) => {
      const chat = await serve({ PILOT_DRY_REFERENCE: join(references, name), ...(fault.providerFails ? { FAKE_FAIL: '1' } : {}) })
      await models(chat.port)
      return () => chat.server.kill()
    },
    armLabel: (arm) => arm.id === 'claude-harness' && !bridge
      ? 'not checked: Claude Agent SDK bridge missing, played with `claude.sdk=off` (the orcharness `claude -p` path)'
      : 'fake engine ready',
    notes: [
      'Fake engines: `fake_claude.py` (Claude Code), `fake_app_server.py` (Codex), answering as `claude-opus-5-5` and `gpt-6.2-sol`, and `tools/bench/pilot/fake_openai.py` behind the real Pi, as provider `fake`, confined by the orcharness launcher as in a real campaign.',
      'Written in advance: `claude-harness` and `codex-harness` write the reference solution through `run_code` cells and must pass; `claude-native` and `codex-native` run two native commands (`ls`) and must fail; Pi writes the reference through its `write` tool while the conversation still holds the task and must pass. These results check the chain, not the harnesses.',
      'Planned failures: `claude-harness` · `long-context` · repeat 1 starts on a logged-out account (invalid, played again); `pi` · `tool-heavy` · repeat 1 has a provider that refuses everything (error, played again); `pi` · `resume-restart` · repeat 2 restarts without its session (context lost: failure expected); `codex-harness` · `tool-heavy` · repeat 2 looks for `../oracle.py` (the detector marks it invalid, played again).',
      'The bench\'s fake engines have no memory: the loss of context at restart is played for Pi only.',
      'Quota read before each Codex run (`orcharness-kernel status`, fake Codex at 30%) and Pi run (usage endpoint of the fake provider: 30%, then 95% before Pi\'s repeat 3, which must stop provider `pi` at the 90% threshold).',
      bridge
        ? 'Claude Agent SDK bridge present: `claude-harness` ran through it (`claude.sdk=on`).'
        : 'Claude Agent SDK bridge missing: `claude-harness` ran without it, through the orcharness `claude -p` path (`claude.sdk=off`); the four other arms never use it.',
    ],
  }
  return { setup }
}

const armIds = option('--arms')?.split(',') ?? protocol.arms.map((a) => a.id)
for (const id of armIds) if (!protocol.arms.some((a) => a.id === id)) throw new Error(`Unknown arm ${id}`)
const arms = protocol.arms.filter((a) => armIds.includes(a.id))
/** The readiness of the arms the campaign plays (`played`: a resume's are its campaign's, whatever --arms says). */
const report = (ready: Record<string, ArmReadiness>, played: PilotArm[]) => {
  for (const arm of played) {
    const state = ready[arm.id]!
    const detail = !state.ready ? `NOT READY\n  - ${state.missing.join('\n  - ')}`
      : state.paused ? `PAUSED: ${state.paused}` : 'ready'
    console.log(`${arm.id}: ${detail}`)
  }
}
if (dryRun) {
  if (option('--data')) throw new Error(`A dry run writes in a new folder of its own (${DRY_PREFIX}...): remove --data.`)
  // A fresh folder of its own (0700): a dry run never touches another one. A dry run killed outright (SIGKILL) may
  // leave answers in it until the operator deletes it.
  await mkdir(dirname(DRY_PREFIX), { recursive: true })
  const folder = mkdtempSync(DRY_PREFIX)
  console.log(`Dry run folder: ${folder}`)
  const data = join(folder, 'campaign')
  const staging = join(folder, 'fakes')
  await claim(data, Object.values(accountHomes(join(staging, 'accounts'))), join(staging, 'pi-agent'), { claude: join(staging, 'fakes', 'claude'), codex: join(staging, 'fakes', 'codex') }, true)
  await mkdir(staging, { mode: 0o700 })
  // The references the fake provider reads live under the campaign folder, and its runs hold what the fakes wrote from
  // them: both removed however the runner ends.
  const references = join(data, '.references')
  const clean = () => { rmSync(staging, { recursive: true, force: true }); rmSync(references, { recursive: true, force: true }); wipeAnswers(join(data, 'runs')) }
  dryCleanup = () => { clean(); purgeAnswers(data, dryAnswers) }
  let failed = true
  try {
    dryAnswers = dryRunAnswers()
    const { setup } = await dryRunSetup(staging, references)
    const ready = await readiness(setup, setup.programs(staging), data, arms)
    report(ready, arms)
    if (arms.some((a) => !ready[a.id]!.ready)) throw new Error('The dry run itself is not ready')
    const campaign = await start(setup, data, arms, Object.fromEntries(arms.map((a) => [a.id, setup.armLabel(a)])))
    campaign.notes = [...setup.notes, ...CONDITIONS]
    await play(setup, data, campaign)
    failed = false
  } finally {
    unlock?.()
    // Every fake server still running, whatever step failed after it started.
    servers.forEach((stopServer) => stopServer())
    clean()
    // The wipe is checked, not assumed, however the dry run ended: a file under the campaign that still holds a
    // reference solution, as a file, a JSON string or a fake's payload, is removed, and the dry run fails.
    const left = purgeAnswers(data, dryAnswers)
    if (left.length) {
      console.error(`The dry run had left reference solutions under ${data}, files removed: ${left.join(', ')}`)
      process.exitCode = 1
      if (!failed) throw new Error('The dry run had left reference solutions: see above.')
    }
    console.log(`Dry run folder: ${folder} (delete it by hand once read)`)
  }
} else {
  const piAgentDir = resolve(option('--pi-agent-dir') ?? join(home, '.pi', 'orcharness-pilot'))
  const piArm = protocol.arms.find((a) => a.kind === 'pi') as { piProvider: string }
  const setup: Setup = { dryRun: false, homes: null, piAgentDir, piModel: `${piArm.piProvider}/${protocol.openai.model}`,
    piToken: ['print-bearer-token', '--min-expiry', '10m'], quotaUrl: 'https://chatgpt.com/backend-api/wham/usage', piServices: 'engine',
    env: {}, armEnv: () => ({}), fault: () => ({}), flags: (arm) => arm.flags, programs: (probe) => programs(binary, probe, benchEnv()),
    piEndpoint: async () => () => {}, armLabel: () => 'ready', notes: [] }
  const probe = mkdtempSync(join(tmpdir(), 'orcharness-pilot-'))
  let found: Programs
  try { found = setup.programs(probe) } finally { rmSync(probe, { recursive: true, force: true }) }
  // The campaign folder is locked before the readiness unseals the vault: a second runner stops at the lock.
  const data = resume ? resolve(resume) : runArg ? resolve(option('--data') ?? join(home, `orcharness-pilot-${new Date().toISOString().replaceAll(':', '-')}`)) : null
  // No account home: the campaign's engines keep theirs in each run's own data.
  if (data) await claim(data, [], piAgentDir, { claude: found.claude.path, codex: found.codex.path }, !resume)
  // A resume plays its campaign's arms, whatever --arms says: read under its lock (beginResume).
  const played: PilotArm[] = resume ? (JSON.parse(readFileSync(join(resolve(resume), 'campaign.json'), 'utf8')) as Campaign).protocol.arms : arms
  const witness: AccountWitness | undefined = data
    ? resume ? readSubscriptions(data) : { salt: randomBytes(32).toString('hex'), accounts: {} }
    : undefined
  const ready = await readiness(setup, found, data, played, witness?.salt)
  console.log(`Pilot v${protocol.version}: ${protocol.cases.length} cases × ${played.length} arms × ${protocol.repeat} repeats. Accounts: the CLI logins (Claude Code's, the Codex CLI's); Pi profile: ${piAgentDir}`)
  console.log(`Programs: Claude Code ${found.claude.version ?? 'not found'} (${found.claude.path}), Codex ${found.codex.version ?? 'not found'} (${found.codex.path})`)
  console.log(await estimate())
  report(ready, played)
  if (resume && data) {
    // The lock is held: campaign.json and the ledger are read by the one runner that plays them.
    try {
      const campaign: Campaign = JSON.parse(await readFile(join(data, 'campaign.json'), 'utf8'))
      if (campaign.format !== 'orcharness-pilot/3' || campaign.dryRun) throw new Error('Not a pilot campaign this runner can resume')
      const { arms: _, ...now } = protocol
      const { arms: __, ...then } = campaign.protocol
      if (JSON.stringify(now) !== JSON.stringify(then)) throw new Error('protocol.json changed since this campaign started: start a new campaign')
      const blocked = campaign.protocol.arms.filter((a) => !ready[a.id]!.ready)
      if (blocked.length) throw new Error(`Not ready: ${blocked.map((a) => a.id).join(', ')}`)
      for (const arm of played) checkIdentity(witness!, arm.provider, ready[arm.id]!.identity)
      // The launches the operator checked and the resume settled, before what the ledger settled without a result.
      campaign.results.push(...resumed!.lost)
      await play(setup, data, campaign, witness)
    } finally { unlock?.() }
  } else {
    const blocked = arms.filter((a) => !ready[a.id]!.ready)
    if (!data) process.exit(blocked.length ? 1 : 0)
    if (blocked.length) {
      // Nothing of the campaign was written but its lock: the folder goes with it.
      unlock?.()
      rmSync(data, { recursive: true, force: true })
      throw new Error(`Not ready: ${blocked.map((a) => a.id).join(', ')} (or choose --arms)`)
    }
    try {
      for (const arm of arms) witness!.accounts[arm.provider] = ready[arm.id]!.identity
      await writeFile(subscriptions(data), JSON.stringify(witness), { mode: 0o600, flag: 'wx' })
      const campaign = await start(setup, data, arms, Object.fromEntries(arms.map((a) => [a.id, setup.armLabel(a)])))
      campaign.notes = [...CONDITIONS, accountsNote(arms)]
      await play(setup, data, campaign, witness)
    } finally { unlock?.() }
  }
}
