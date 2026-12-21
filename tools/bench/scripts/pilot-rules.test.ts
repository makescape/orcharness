import { expect, spyOn, test } from 'bun:test'
import { Database } from 'bun:sqlite'
import { randomBytes } from 'node:crypto'
import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, unlinkSync, writeFileSync } from 'node:fs'
import { readFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { basename, dirname, join } from 'node:path'
import {
  abortMarker, admission, admissionText, PROBE_MS, probe, piEntry, finishRun, lateStop, piCount, settleRun, spendLine, piLogLine, piProfileProblem, promptMarker, allowedEnv, auditAccepts, benchRun, charged, chatgptQuota, accountHomes, claudeProblem, codexAccount, homeFlags, answersLeft, deniedRoots, programSupport, stopChild, holdsAnswer, purgeAnswers, checkPlaces, grantedRoots, hiddenMarkers, piReadRoots, jobs, journalSpend, killedCost, killSession, inSession, localModules, readSessions, startTime, wipeAnswers, launches, mask, parsePrices, piLogEvent, piUsage,
  priceRequest, priciestRequestUsd, quotaStop, readLedger, reportMarkdown, sessionPids, spendBounds, startedActions, stat, stopProblem, summarize,
  touchedHidden, validReportName,
  type PilotProtocol, type PilotResult, type PilotRun,
} from './pilot-rules'
import { appendLedger, book, createLedger, ledgerFile, rebuildLost, lostResult, settledWithoutResult } from './pilot-ledger'
import { checkCases, seal } from './pilot-vault'

const root = join(import.meta.dir, '../../..')
const protocol: PilotProtocol = JSON.parse(await readFile(join(root, 'tools/bench/pilot/protocol.json'), 'utf8'))
const prices = parsePrices(await readFile(join(root, 'kernel/core/src/harness/budget/prices.rs'), 'utf8'))
const usage = (input: number, cacheRead = 0, output = 0, cacheWrite = 0) => ({ input, cacheRead, output, cacheWrite, cacheWriteLong: 0 })

test('report names accept Unicode letters and reject path components', () => {
  expect(validReportName('résumé-14')).toBe(true)
  expect(validReportName('re\u0301sume\u0301-14')).toBe(true)
  for (const name of ['../x', 'a/b', 'a\\b', '.x', 'a..b']) expect(validReportName(name)).toBe(false)
})

test('the price table of orcharness is read with its long-context tiers', () => {
  const sol = prices.get('gpt-6.2-sol')!
  expect(sol.standard).toEqual({ input: 2, cacheRead: 0.1, cacheWrite: null, cacheWriteLong: null, output: 10 })
  expect(sol.tiers).toEqual([{ above: 272000, rates: { input: 4, cacheRead: 0.2, cacheWrite: null, cacheWriteLong: null, output: 15 } }])
  expect(prices.get('claude-opus-5-5')!.standard.cacheWriteLong).toBe(8)
  for (const model of [protocol.claude.model, protocol.openai.model]) expect(prices.has(model)).toBe(true)
})

test('a request is priced whole at the tier its prompt passes, and unknown when a token kind has no price', () => {
  expect(priceRequest(prices, 'gpt-6.2-sol', usage(100_000, 100_000, 10_000))).toBeCloseTo(0.2 + 0.01 + 0.1)
  expect(priceRequest(prices, 'gpt-6.2-sol', usage(272_001, 0, 0))).toBeCloseTo(272_001 * 4 / 1e6)
  expect(priceRequest(prices, 'gpt-6.2-sol', usage(10, 0, 0, 5))).toBeNull()
  expect(priceRequest(prices, 'no-such-model', usage(10))).toBeNull()
})

test('every arm plays every case at every repetition, the arms rotating with the repetition', () => {
  const all = jobs(protocol)
  expect(all.length).toBe(protocol.cases.length * protocol.arms.length * protocol.repeat)
  expect(new Set(all.map((j) => `${j.case}|${j.arm}|${j.repeat}`)).size).toBe(all.length)
  const firsts = [1, 2, 3].map((r) => all.find((j) => j.repeat === r)!.arm)
  expect(new Set(firsts).size).toBe(3)
})

const result = (arm: string, charge: number, extra: Partial<PilotResult> = {}): PilotResult => ({
  case: 'multifile', arm, repeat: 1, id: `${arm}-${charge}`, attempt: 1, outcome: 'passed', costUsd: charge, chargedUsd: charge, dir: '/tmp/x', run: null, ...extra,
})

const arm = (id: string) => protocol.arms.find((a) => a.id === id)!

test('the worst case of a run is its kill limit plus its unseen requests at the largest its model’s catalog allows', () => {
  // Sol through Pi's openai-codex provider: 500 k tokens of prompt at its long-context tier (4 USD/M), 128 k of answer
  // (15 USD/M).
  expect(priciestRequestUsd(prices, 'gpt-6.2-sol', 500_000, 128_000)).toBeCloseTo(2 + 1.92)
  for (const a of protocol.arms) {
    const { requestUsd, worstUsd } = spendBounds(protocol, prices, a)
    expect(worstUsd).toBeCloseTo(protocol.runLimitUsd + requestUsd)
    expect(protocol.maxRequest[a.provider].source).toContain('catalog')
    expect(protocol.unseenRequests[a.id]!.source.length).toBeGreaterThan(20)
  }
  // Pi tries a lost answer again three times by default; Claude Code native may run a background agent.
  expect(spendBounds(protocol, prices, arm('pi')).requestUsd).toBeCloseTo(4 * 3.92)
  expect(spendBounds(protocol, prices, arm('claude-native')).requestUsd).toBeCloseTo(2 * spendBounds(protocol, prices, arm('claude-harness')).requestUsd)
})

test('admission stops at the ceiling, leaving the cap 50 USD of headroom for what no reservation sees', () => {
  expect([protocol.admitCeilingUsd, protocol.maxCampaignUsd]).toEqual([130, 180])
  for (const a of protocol.arms) {
    const { worstUsd } = admission(0, protocol, prices, a)
    const edge = protocol.admitCeilingUsd - worstUsd
    expect(admission(edge, protocol, prices, a).stop).toBeNull()
    expect(admission(edge + 0.01, protocol, prices, a).stop).toContain(`> ${protocol.admitCeilingUsd} USD`)
    // Admitted at the edge, its reservation spent whole: 50 USD still under the cap for unseen requests.
    expect(protocol.maxCampaignUsd - (edge + worstUsd)).toBeCloseTo(50)
  }
  // Round 5's case, at today's ceiling: Pi admitted 17.68 USD under the cap, which the ceiling refuses.
  expect(admission(protocol.maxCampaignUsd - 17.68, protocol, prices, arm('pi')).stop).toContain('> 130 USD')
  // The ceiling comes from the protocol it is given, not the cap nor a number of its own.
  expect(admission(60, { ...protocol, admitCeilingUsd: 70 }, prices, arm('claude-harness')).stop).toContain('> 70 USD')
  expect(admission(60, { ...protocol, maxCampaignUsd: 70 }, prices, arm('claude-harness')).stop).toBeNull()
})

test('a run the watchdog killed keeps the spend its journal measured as its floor', () => {
  const dir = mkdtempSync(join(tmpdir(), 'pilot-journal-'))
  try {
    const db = new Database(join(dir, 'journal.sqlite3'))
    db.run('CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT, payload TEXT)')
    db.run("INSERT INTO events (kind, payload) VALUES ('budget.usage', ?)", [JSON.stringify({ usd: 3.6, tokens: 900000, priced: true })])
    db.close()
    const spend = journalSpend(dir, protocol.runLimitUsd)
    expect(spend.over).toContain('per-run limit')
    const bounds = spendBounds(protocol, prices, arm('codex-native'))
    // No bench record (the bench was killed before writing it), or a record without a cost: 3.60 USD at least.
    for (const record of [null, { costUsd: null, costFloorUsd: null }, { costUsd: 1.2, costFloorUsd: null }]) {
      expect(charged(killedCost(record, spend.usd), bounds)).toBeGreaterThanOrEqual(3.6)
    }
  } finally { rmSync(dir, { recursive: true, force: true }) }
})

test('an unknown cost is charged its floor plus one request, at most the worst case, never below the floor', () => {
  const bounds = { requestUsd: 1.35, worstUsd: 3.35 }
  expect(charged({ costUsd: 0.3, costFloorUsd: null }, bounds)).toBe(0.3)
  expect(charged({ costUsd: null, costFloorUsd: 0.05 }, bounds)).toBeCloseTo(1.4)
  expect(charged({ costUsd: null, costFloorUsd: 2.5 }, bounds)).toBe(3.35)
  // A floor already past the worst case is charged as measured, not lowered to the worst case.
  expect(charged({ costUsd: null, costFloorUsd: 9 }, bounds)).toBe(9)
  expect(charged({ costUsd: null, costFloorUsd: null }, bounds)).toBe(3.35)
  expect(charged(null, bounds)).toBe(3.35)
})

const line = (id: string, kind: 'reserve' | 'settle', usd: number, repeat = 1) => JSON.stringify({ id, kind, usd, case: 'multifile', arm: 'pi', repeat })

test('the ledger charges each settlement and each reservation never settled', () => {
  const ledger = readLedger([line('a', 'reserve', 3.35), line('a', 'settle', 0.5), line('b', 'reserve', 3.35), line('c', 'reserve', 4.24), ''].join('\n'))
  expect(ledger.open.map((e) => e.id)).toEqual(['b', 'c'])
  expect(ledger.totalUsd).toBeCloseTo(0.5 + 3.35 + 4.24)
  // Two launches of the same job never share a line: each id is settled on its own.
  expect(readLedger([line('x', 'reserve', 3), line('y', 'reserve', 3), line('x', 'settle', 1)].join('\n')).totalUsd).toBe(4)
  expect(readLedger('').totalUsd).toBe(0)
})

test('a settled launch is never forgotten nor settled again: a second settlement of its id changes nothing', () => {
  // The runner died after the settlement, before campaign.json: the launch counts at its settlement.
  const text = [line('a', 'reserve', 3.35), line('a', 'settle', 2.9), line('a', 'settle', 0)].join('\n')
  expect(readLedger(text).totalUsd).toBeCloseTo(2.9)
  expect(readLedger(text).open).toEqual([])
})

test('the next attempt of a job comes from its launches in the ledger', () => {
  const { entries } = readLedger([line('a', 'reserve', 3.35), line('a', 'settle', 1), line('b', 'reserve', 3.35, 2), line('c', 'reserve', 3.35)].join('\n'))
  expect(launches(entries, { case: 'multifile', arm: 'pi', repeat: 1 }).map((e) => e.id)).toEqual(['a', 'c'])
  expect(launches(entries, { case: 'multifile', arm: 'pi', repeat: 3 })).toEqual([])
})

test('a ledger line that cannot be read stops the campaign, with what the operator may do', () => {
  const cut = [line('a', 'reserve', 3.35), '{"id":"a","kind":"set'].join('\n')
  expect(() => readLedger(cut)).toThrow(/line 2 unreadable.*the last line/)
  expect(() => readLedger(`${cut}\n${line('b', 'reserve', 3.35)}`)).toThrow(/line 2 unreadable.*Do not resume/)
  expect(() => readLedger(JSON.stringify({ id: 'a', kind: 'reserve', usd: 'x' }))).toThrow(/line 1 unreadable/)
})

test('a ledger gone during the campaign stops the runner instead of starting again from zero', () => {
  const data = mkdtempSync(join(tmpdir(), 'pilot-ledger-'))
  try {
    createLedger(data)
    appendLedger(data, JSON.parse(line('a', 'reserve', 5.92)))
    unlinkSync(ledgerFile(data))
    expect(() => appendLedger(data, JSON.parse(line('a', 'settle', 0.4)))).toThrow(/disappeared/)
    expect(existsSync(ledgerFile(data))).toBe(false)
    expect(() => book(data)).toThrow(/missing/)
  } finally { rmSync(data, { recursive: true, force: true }) }
})

test('a last ledger line a crash left without its line feed is closed before the next one', () => {
  const data = mkdtempSync(join(tmpdir(), 'pilot-ledger-'))
  try {
    createLedger(data)
    // The settlement is whole, only its line feed was lost.
    writeFileSync(ledgerFile(data), `${line('a', 'reserve', 5.92)}\n${line('a', 'settle', 0.2)}`)
    expect(book(data).totalUsd).toBeCloseTo(0.2)
    appendLedger(data, JSON.parse(line('b', 'reserve', 5.92)))
    const ledger = book(data)
    expect(ledger.entries.map((e) => `${e.id}:${e.kind}`)).toEqual(['a:reserve', 'a:settle', 'b:reserve'])
    expect(ledger.totalUsd).toBeCloseTo(0.2 + 5.92)
  } finally { rmSync(data, { recursive: true, force: true }) }
})

test('results rebuilt from the ledger take one settlement per launch, the one its total counts', () => {
  const { entries, totalUsd } = readLedger([line('a', 'reserve', 5.92), line('a', 'settle', 1), line('a', 'settle', 2)].join('\n'))
  const rebuilt = settledWithoutResult(entries, []).map((e) => lostResult(entries, e, 'result lost after its settlement', ''))
  expect(rebuilt.map((r) => [r.id, r.attempt, r.chargedUsd])).toEqual([['a', 1, 1]])
  expect(rebuilt.reduce((n, r) => n + r.chargedUsd, 0)).toBe(totalUsd)
  expect(settledWithoutResult(entries, rebuilt)).toEqual([])
  // Round 7's case: the runner fell between a settlement and campaign.json; what it measured stays in the header.
  const killed = readLedger([line('b', 'reserve', 7.41), JSON.stringify({ ...JSON.parse(line('b', 'settle', 7.41)), costUsd: null, costFloorUsd: 3.6 })].join('\n'))
  const lost = settledWithoutResult(killed.entries, []).map((e) => lostResult(killed.entries, e, 'result lost after its settlement', ''))
  expect(spendLine(killed.totalUsd, lost, 180, 130, null)).toContain('of which 3.60 USD measured and 3.81 USD of upper bounds')
})

test('a session records its id and its start time before its program runs, for the operator', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'pilot-run-'))
  try {
    // Round 17's case: the wrapper syncs its record with a child of its own (`sync`), still in the session when the
    // test looked after a fixed 50 ms; a slow sync (as under a loaded disk) makes that race certain.
    mkdirSync(join(dir, 'bin'))
    writeFileSync(join(dir, 'bin', 'sync'), `#!/bin/sh\nsleep 0.3\nexec ${Bun.which('sync')} "$@"\n`, { mode: 0o755 })
    const bench = Bun.spawn(inSession(dir, ['sleep', '20']), { env: { ...process.env, PATH: `${join(dir, 'bin')}:${process.env.PATH}` } })
    // Until the wrapper has run its program: its record written and synced.
    const program = () => { try { return readFileSync(`/proc/${bench.pid}/comm`, 'utf8').trim() } catch { return null } }
    for (let i = 0; i < 250 && program() !== 'sleep'; i++) await Bun.sleep(20)
    const { records, incomplete } = readSessions(dir)
    expect(incomplete).toBe(false)
    expect(records.map((r) => [r.sid, r.start])).toEqual([[bench.pid, startTime(bench.pid)]])
    expect(sessionPids(bench.pid)).toEqual([bench.pid])
    killSession(bench.pid)
  } finally { rmSync(dir, { recursive: true, force: true }) }
})

test('--data is refused under any folder an arm is granted, once its links are resolved', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot-places-')))
  try {
    const [home, profile, repo, modules] = ['home', 'home/.pi/pilot', 'home/code/repo', 'home/.bun/install/global/node_modules'].map((p) => join(base, p))
    for (const dir of [profile, repo, modules]) mkdirSync(dir!, { recursive: true })
    const granted = [repo!, profile!, modules!]
    symlinkSync(profile!, join(home!, 'runs'))
    // A parent of --data that links into the profile Pi reads and writes.
    expect(() => checkPlaces(join(home!, 'runs', 'campaign'), granted, home!)).toThrow(/must not contain each other/)
    symlinkSync(repo!, join(home!, 'src'))
    expect(() => checkPlaces(join(home!, 'src', 'campaign'), granted, home!)).toThrow(/an arm is granted/)
    // Round 4's case: under the global modules Pi's sandbox reads.
    expect(() => checkPlaces(join(modules!, 'campaign'), granted, home!)).toThrow(new RegExp(modules!))
    expect(() => checkPlaces(join(home!, 'campaign'), granted, home!)).not.toThrow()
  } finally { rmSync(base, { recursive: true, force: true }) }
})

test('a campaign’s bench runs name no home, a dry run’s exactly its own, and neither the other’s', () => {
  const homes = { claude: '/dry/accounts/claude-home', codex: '/dry/accounts/codex-home' }
  for (const provider of ['claude', 'codex'] as const) expect(homeFlags(false, null, provider)).toEqual([])
  expect(homeFlags(true, homes, 'claude')).toEqual(['--claude-home', homes.claude])
  expect(homeFlags(true, homes, 'codex')).toEqual(['--codex-home', homes.codex])
  expect(() => homeFlags(true, null, 'claude')).toThrow(/never the other/)
  expect(() => homeFlags(false, homes, 'codex')).toThrow(/never the other/)
})

test('the Claude arms are ready only on a Claude subscription login whose status exits 0', () => {
  expect(claudeProblem(0, '{"loggedIn": true, "authMethod": "claude.ai"}', '')).toBeNull()
  // Anything else holds them back: signed out, another method, a missing field, an odd exit code, a timeout.
  expect(claudeProblem(1, '{"loggedIn": false}', '')).toContain('loggedIn false')
  expect(claudeProblem(0, '{"loggedIn": true, "authMethod": "console"}', '')).toContain('authMethod console')
  expect(claudeProblem(0, '{"loggedIn": true}', '')).toContain('authMethod undefined')
  expect(claudeProblem(2, '{"loggedIn": true, "authMethod": "claude.ai"}', '')).toContain('exit 2')
  expect(claudeProblem(null, '', 'no answer within 10 s')).toBe('no answer within 10 s')
})

test('the Codex arms are ready only on the Codex CLI login with a quota that reads', () => {
  const cli = 'ChatGPT:   someone · plan plus · through the Codex CLI (the CLI\'s login)\nQuotas:    codex · 23% over 5 h, 71% over 7 d\n'
  expect(codexAccount(0, cli, '', true)).toEqual({ percent: 71 })
  // Signed out, a home's own login instead of the CLI's, an unreadable quota, a failure or a timeout: not ready.
  expect(codexAccount(0, 'ChatGPT:   not logged in (run `orcharness-kernel login`)\n', '', true)).toHaveProperty('problem')
  expect(codexAccount(0, 'ChatGPT:   someone · plan pro\nQuotas:    codex · 10% over 5 h\n', '', true)).toHaveProperty('problem')
  expect(codexAccount(0, 'ChatGPT:   someone · plan plus · through the Codex CLI (the CLI\'s login)\nQuotas:    unavailable\n', '', true)).toHaveProperty('problem')
  expect(codexAccount(1, cli, 'boom', true)).toHaveProperty('problem')
  expect(codexAccount(null, '', 'no answer within 10 s', true)).toEqual({ problem: 'no answer within 10 s' })
  // A dry run's fake home has its own login, never the CLI's.
  expect(codexAccount(0, 'ChatGPT:   someone · plan pro\nQuotas:    codex · 10% over 5 h\n', '', false)).toEqual({ percent: 10 })
})

test('--data is refused under an engine account folder, from the roots the runner launches the arms with', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot-places-')))
  try {
    const home = join(base, 'home')
    const accounts = join(home, '.local/share/orcharness')
    // A dry run's fake account homes: the only ones an arm is given.
    const at = { root: join(home, 'code/repo'), homes: Object.values(accountHomes(accounts)), piAgentDir: join(home, '.pi/pilot'), node: Bun.which('node')!, pi: join(home, '.bun/install/global/node_modules/@earendil-works/pi-coding-agent/cli.js'),
      claude: join(home, '.local/bin/claude'), codex: join(home, 'codex/0.171.0/bin/codex'), path: process.env.PATH!, home }
    // A native Codex release, as orcharness installs it, and the Claude CLI.
    mkdirSync(join(home, 'codex/0.171.0/bin'), { recursive: true })
    writeFileSync(at.codex, '\x7fELF')
    mkdirSync(join(home, '.local/bin'), { recursive: true })
    writeFileSync(at.claude, '\x7fELF')
    for (const dir of [at.root, at.piAgentDir, ...Object.values(accountHomes(accounts))]) mkdirSync(dir, { recursive: true })
    const granted = grantedRoots(at)
    // Round 5's case: under codex-home, which the confined Codex engine may write.
    expect(() => checkPlaces(join(accountHomes(accounts).codex, 'campaign'), granted, home)).toThrow(/an arm is granted/)
    expect(() => checkPlaces(join(accountHomes(accounts).claude, 'campaign'), granted, home)).toThrow(/an arm is granted/)
    expect(() => checkPlaces(join(home, 'campaign'), granted, home)).not.toThrow()
    // Round 6's case: the Codex profile grants its whole release folder, not only the binary.
    expect(() => checkPlaces(join(home, 'codex/0.171.0/campagne'), granted, home)).toThrow(/codex\/0\.171\.0 /)
    expect(() => checkPlaces(join(home, '.local/campagne'), granted, home)).not.toThrow()
    // Round 8's case: a native Codex that can be run but not read is still a native binary to the Rust profile.
    const hidden = join(home, 'codex/0.172.0/bin/codex')
    mkdirSync(dirname(hidden), { recursive: true })
    writeFileSync(hidden, '\x7fELF', { mode: 0o111 })
    expect(() => checkPlaces(join(home, 'codex/0.172.0/campagne'), grantedRoots({ ...at, codex: hidden }), home)).toThrow(/codex\/0\.172\.0 /)
    // npm's codex.js is a script under node_modules: the profile grants it and that node_modules tree.
    const npm = join(home, '.bun/install/global/node_modules/@openai/codex/bin/codex.js')
    mkdirSync(dirname(npm), { recursive: true })
    writeFileSync(npm, '#!/usr/bin/env node\n')
    expect(grantedRoots({ ...at, codex: npm })).toEqual(expect.arrayContaining([npm, join(home, '.bun/install/global/node_modules')]))
    expect(() => checkPlaces(join(home, '.bun/install/global/node_modules/campagne'), grantedRoots({ ...at, codex: npm }), home)).toThrow(/an arm is granted/)
    expect(() => checkPlaces(join(home, 'codex/0.171.0/campagne'), grantedRoots({ ...at, codex: npm }), home)).not.toThrow()
    // The Pi profile's read roots are the ones its launch uses.
    testPi(dirname(at.pi), '')
    expect(grantedRoots(at)).toEqual(expect.arrayContaining(piReadRoots(at.node, at.pi, at.path, deniedRoots(home))))
    // Round 7's case, the layout of orcharness-kernel-sandbox's own test (lib.rs, a pnpm shim): pnpm 11's global virtual
    // store, one folder per package, its dependencies linked beside it, the native one an alias of another version.
    const links = join(base, 'store/links/@scope/tool')
    const tool = join(links, '1/h1/node_modules/@scope/tool')
    const native = join(links, '1-native/h2/node_modules/@scope/tool')
    const write = (path: string, body: string) => { mkdirSync(dirname(path), { recursive: true }); writeFileSync(path, body) }
    write(join(tool, 'package.json'), '{"optionalDependencies": {"@scope/tool-native": "npm:@scope/tool@1-native", "@scope/tool-other": "1", "../../orcharness": "1", "@scope/root": "1"}}')
    symlinkSync('/', join(links, '1/h1/node_modules/@scope/root'))
    write(join(tool, 'bin/tool.js'), '#!/bin/sh\nexit 0\n')
    write(join(native, 'package.json'), '{}')
    write(join(native, 'bin/tool'), 'native')
    symlinkSync('../../../../1-native/h2/node_modules/@scope/tool', join(links, '1/h1/node_modules/@scope/tool-native'))
    const global = join(base, 'pnpm/global/v11')
    mkdirSync(join(global, 'h1/node_modules/@scope'), { recursive: true })
    symlinkSync(tool, join(global, 'h1/node_modules/@scope/tool'))
    symlinkSync('h1', join(global, 'hash'))
    const shim = join(base, 'pnpm/bin/codex')
    const named = '$basedir/../global/v11/hash/node_modules/@scope/tool/bin/tool.js'
    write(shim, `#!/bin/sh\nif [ -x "$basedir/node" ]; then\n  exec "$basedir/node" "${named}" "$@"\nfi\nexec node "${named}" "$@"\n# cmd-shim-target=/elsewhere/tool.js\n`)
    // The same list, in the same order, as the Rust test expects of `program_support`.
    expect(programSupport(shim, process.env.PATH!, deniedRoots(home))).toEqual([realpathSync('/bin/sh'), join(links, '1/h1/node_modules'), join(links, '1-native/h2/node_modules'), global])
    const pnpm = grantedRoots({ ...at, codex: shim })
    expect(pnpm).toEqual(expect.arrayContaining([shim, realpathSync('/bin/sh'), join(links, '1/h1/node_modules'), join(links, '1-native/h2/node_modules'), global]))
    expect(pnpm).not.toContain('/')
    expect(() => checkPlaces(join(global, 'campagne'), pnpm, base)).toThrow(/an arm is granted/)
    expect(() => checkPlaces(join(base, 'pnpm/campagne'), pnpm, base)).not.toThrow()
  } finally { rmSync(base, { recursive: true, force: true }) }
})

test('the fingerprints cover every module the runner imports, the ledger included', () => {
  const files = localModules(join(import.meta.dir, 'pilot.ts')).map((f) => f.split('/').pop())
  for (const module of ['pilot.ts', 'pilot-rules.ts', 'pilot-ledger.ts', 'pilot-vault.ts', 'ladder-rules.ts', 'runtime-rules.ts']) expect(files).toContain(module)
})

test('a dry run leaves no reference solution under --data, run.log and journal included', () => {
  const runs = mkdtempSync(join(tmpdir(), 'pilot-runs-'))
  const answer = 'def total(items):\n    return sum(item.price for item in items)  # the reference'
  const payload = Buffer.from(JSON.stringify({ 'ledger/money.py': answer })).toString('base64')
  try {
    // A run folder as orcharness-kernel bench leaves it (codex-harness), and one as the Pi arm leaves it.
    const bench = '1-tool-heavy-codex-harness-a1'
    const pi = '1-multifile-pi-a1'
    for (const [path, data] of [[`${bench}/run.log`, `cell: import base64\n${payload}`], [`${bench}/stderr.log`, answer],
      [`${bench}/journal.sqlite3`, payload], [`${bench}/journal.sqlite3-wal`, payload], [`${bench}/worktrees/t/ledger/money.py`, answer],
      [`${bench}/reports/2026-12-02.md`, 'record'], [`${bench}/audit.json`, '{}'], [`${bench}/command.json`, '[]'], [`${bench}/run.json`, '{}'],
      [`${bench}/sessions.jsonl`, '{}'], [`${pi}/work/ledger/money.py`, answer], [`${pi}/sessions/s.jsonl`, answer], [`${pi}/tmp/x`, answer],
      [`${pi}/stderr.log`, answer], [`${pi}/events.jsonl`, '{}'], [`${pi}/events-2.jsonl`, '{}'], [`${pi}/run.json`, '{}']]) {
      mkdirSync(dirname(join(runs, path)), { recursive: true })
      writeFileSync(join(runs, path), data)
    }
    // Round 7's case: a run folder replaced by a link to a run kept elsewhere: the link goes, its target stays whole.
    const moved = mkdtempSync(join(tmpdir(), 'pilot-moved-'))
    mkdirSync(join(moved, 'worktrees'))
    symlinkSync(moved, join(runs, '2-multifile-pi-a1'))
    expect(answersLeft(runs, [answer, payload.slice(0, 80)]).length).toBeGreaterThan(5)
    // Round 8's case: the runs folder itself replaced by a link to another campaign's runs: the link goes, not them.
    const linked = `${runs}-link`
    symlinkSync(runs, linked)
    wipeAnswers(linked)
    expect(existsSync(linked)).toBe(false)
    expect(existsSync(join(runs, bench, 'run.log'))).toBe(true)
    wipeAnswers(runs)
    expect(existsSync(join(runs, '2-multifile-pi-a1'))).toBe(false)
    expect(readdirSync(moved)).toEqual(['worktrees'])
    rmSync(moved, { recursive: true })
    expect(answersLeft(runs, [answer, payload.slice(0, 80)])).toEqual([])
    expect(readdirSync(join(runs, pi)).sort()).toEqual(['events-2.jsonl', 'events.jsonl', 'run.json'])
    expect(readdirSync(join(runs, bench)).sort()).toEqual(['audit.json', 'command.json', 'reports', 'run.json', 'sessions.jsonl'])
  } finally { rmSync(runs, { recursive: true, force: true }) }
})

/** A campaign whose runner was killed during a launch: its ledger holds the launch open, its run folder recorded the
 * session its engine ran in; and a scratch HOME for the pilot it is resumed with. */
function lostCampaign() {
  const base = mkdtempSync(join(tmpdir(), 'pilot-resume-'))
  const data = join(base, 'data')
  const dir = join(data, 'runs', '1-multifile-pi-a1')
  mkdirSync(dir, { recursive: true })
  mkdirSync(join(base, 'home'))
  writeFileSync(join(data, 'campaign.json'), JSON.stringify({ dryRun: false }))
  createLedger(data)
  appendLedger(data, JSON.parse(line('a', 'reserve', 5.92)))
  writeFileSync(join(dir, 'sessions.jsonl'), `${JSON.stringify({ sid: 4242, start: 1, boot: 'b' })}\n`)
  const pilot = (script: string, ...args: string[]) => {
    const run = Bun.spawnSync([...withTest, 'bun', script, ...args], { env: { ...process.env, HOME: join(base, 'home') }, stdout: 'pipe', stderr: 'pipe' })
    return { code: run.exitCode, stderr: new TextDecoder().decode(run.stderr) }
  }
  return { base, data, dir, pilot, done: () => rmSync(base, { recursive: true, force: true }) }
}
const PILOT = join(import.meta.dir, 'pilot.ts')
/** A prefix for every pilot a test starts: SIGTERM (its own stop, cleanup included) once this test process is
 * gone, whatever killed it; its planned pauses end after 20 s too. A runner killed from outside leaves no pilot. */
const withTest = ['setpriv', '--pdeathsig', 'TERM']

test('pilot.ts --resume refuses a campaign with a launch left open until the engines are checked, then settles it whole', () => {
  const lost = lostCampaign()
  try {
    const ledger = readFileSync(ledgerFile(lost.data), 'utf8')
    // Before anything that can fail: here a copy of the scripts beside a protocol it cannot read.
    const copy = join(lost.base, 'repo')
    mkdirSync(join(copy, 'tools/bench/pilot'), { recursive: true })
    cpSync(import.meta.dir, join(copy, 'tools/bench/scripts'), { recursive: true })
    const protocolFile = join(import.meta.dir, '../pilot/protocol.json')
    writeFileSync(join(copy, 'tools/bench/pilot/protocol.json'), JSON.stringify({ ...JSON.parse(readFileSync(protocolFile, 'utf8')), format: 'unknown' }))
    const refused = lost.pilot(join(copy, 'tools/bench/scripts/pilot.ts'), '--resume', lost.data)
    expect(refused.code).not.toBe(0)
    expect(refused.stderr).toContain(`- pi · multifile · repeat 1: ${lost.dir} (sessions 4242)`)
    expect(refused.stderr).toContain('pgrep -af')
    expect(refused.stderr).toContain(`--resume ${lost.data} --engines-checked`)
    expect(refused.stderr).not.toContain('Unknown protocol format')
    expect(readFileSync(ledgerFile(lost.data), 'utf8')).toBe(ledger)
    expect(existsSync(join(lost.data, 'runner.lock'))).toBe(false)
    expect(lost.pilot(PILOT, '--engines-checked').stderr).toContain('--engines-checked goes with --resume')
    // The operator checked: each open launch is settled at its whole reservation, nothing measured, its folder kept
    // as interrupted; the resume goes on (here it stops at its unknown arm).
    expect(lost.pilot(PILOT, '--resume', lost.data, '--engines-checked', '--arms', 'no-such-arm').stderr).toContain('Unknown arm no-such-arm')
    const settled = book(lost.data)
    expect(settled.open).toEqual([])
    expect(settled.totalUsd).toBeCloseTo(5.92)
    expect(settled.entries.at(-1)).toMatchObject({ id: 'a', kind: 'settle', usd: 5.92 })
    expect(settled.entries.at(-1)).not.toHaveProperty('costUsd')
    expect(existsSync(`${lost.dir}-interrupted`)).toBe(true)
    expect(existsSync(join(lost.data, 'runner.lock'))).toBe(false)
    // Round 11's case: that resume stopped before campaign.json held the result; the next one rebuilds it from the
    // settlement, still interrupted, with its renamed folder.
    expect(rebuildLost(settled.entries, [])).toMatchObject([{ id: 'a', outcome: 'invalid', reason: expect.stringContaining('interrupted'), dir: `${lost.dir}-interrupted`, chargedUsd: 5.92 }])
  } finally { lost.done() }
})

test('pilot.ts --resume lists every open launch when a session record is cut', () => {
  const lost = lostCampaign()
  try {
    // Round 11's case: the first launch's record lost its last line half-written, a second launch is open too.
    appendFileSync(join(lost.dir, 'sessions.jsonl'), '{"sid": 43')
    appendLedger(lost.data, JSON.parse(line('b', 'reserve', 5.92, 2)))
    const refused = lost.pilot(PILOT, '--resume', lost.data)
    expect(refused.code).toBe(1)
    expect(refused.stderr).toContain(`- pi · multifile · repeat 1: ${lost.dir} (sessions 4242)`)
    expect(refused.stderr).toContain(`- pi · multifile · repeat 2: ${join(lost.data, 'runs', '2-multifile-pi-a1')}`)
    expect(refused.stderr).toContain(`Warning: ${join(lost.dir, 'sessions.jsonl')} has an unreadable line`)
    expect(refused.stderr).toContain('--engines-checked')
  } finally { lost.done() }
})

test('pilot.ts --resume names a session record that is a named pipe instead of waiting on it', () => {
  const lost = lostCampaign()
  try {
    // Round 12's case: sessions.jsonl a FIFO no one writes to.
    rmSync(join(lost.dir, 'sessions.jsonl'))
    expect(Bun.spawnSync(['mkfifo', join(lost.dir, 'sessions.jsonl')]).exitCode).toBe(0)
    const run = Bun.spawnSync([...withTest, 'bun', PILOT, '--resume', lost.data], { env: { ...process.env, HOME: join(lost.base, 'home') }, stdout: 'pipe', stderr: 'pipe', timeout: 15_000 })
    expect(run.exitCode).toBe(1)
    expect(run.stderr.toString()).toContain('sessions.jsonl is not a regular file')
    expect(run.stderr.toString()).toContain('--engines-checked')
  } finally { lost.done() }
})

test('pilot.ts --resume finds an open launch\u2019s folder an earlier resume renamed before it stopped', () => {
  const lost = lostCampaign()
  try {
    // Round 12's case: the earlier resume renamed the folder, then stopped before writing the settlement.
    renameSync(lost.dir, `${lost.dir}-interrupted`)
    const refused = lost.pilot(PILOT, '--resume', lost.data)
    expect(refused.stderr).toContain(`- pi · multifile · repeat 1: ${lost.dir}-interrupted (sessions 4242)`)
    lost.pilot(PILOT, '--resume', lost.data, '--engines-checked', '--arms', 'no-such-arm')
    expect(book(lost.data).entries.at(-1)).toMatchObject({ kind: 'settle', dir: `${lost.dir}-interrupted` })
    expect(existsSync(`${lost.dir}-interrupted`)).toBe(true)
  } finally { lost.done() }
})

test('pilot.ts --resume and --run refuse a dry run\u2019s folder before writing anything', () => {
  const lost = lostCampaign()
  try {
    // Round 11's case: a campaign resumed inside a dry run's folder, its lock free.
    const dry = join(lost.base, 'home', '.cache', 'orcharness-pilot-dry-a1B2c3', 'campaign')
    cpSync(lost.data, dry, { recursive: true })
    for (const args of [['--run', '--resume', dry], ['--resume', dry, '--engines-checked'], ['--run', '--data', join(dry, '..', 'fresh')]]) {
      const refused = lost.pilot(PILOT, ...args)
      expect(refused.code).toBe(1)
      expect(refused.stderr).toContain("in a dry run's folder")
    }
    expect(existsSync(join(dry, 'runner.lock'))).toBe(false)
    expect(book(dry).open.length).toBe(1)
    expect(existsSync(join(dry, 'runs', '1-multifile-pi-a1'))).toBe(true)
    expect(existsSync(join(dry, '..', 'fresh'))).toBe(false)
  } finally { lost.done() }
})

test('pilot.ts --resume refuses a dry run moved out of its folder before writing anything', () => {
  const lost = lostCampaign()
  try {
    // Round 13's case: an interrupted dry run kept under another name, outside ~/.cache.
    writeFileSync(join(lost.data, 'campaign.json'), JSON.stringify({ dryRun: true }))
    const ledger = readFileSync(ledgerFile(lost.data), 'utf8')
    const refused = lost.pilot(PILOT, '--resume', lost.data, '--engines-checked')
    expect(refused.code).toBe(1)
    expect(refused.stderr).toContain('a dry run is not resumed')
    expect(readFileSync(ledgerFile(lost.data), 'utf8')).toBe(ledger)
    expect(existsSync(lost.dir)).toBe(true)
    expect(existsSync(join(lost.data, 'runner.lock'))).toBe(false)
  } finally { lost.done() }
})

test('pilot.ts --dry-run --resume touches no campaign', () => {
  const lost = lostCampaign()
  try {
    const ledger = readFileSync(ledgerFile(lost.data), 'utf8')
    for (const mode of [['--resume', lost.data], ['--run']]) {
      const both = lost.pilot(PILOT, '--dry-run', ...mode)
      expect(both.code).not.toBe(0)
      expect(both.stderr).toContain('--dry-run runs alone')
    }
    expect(readFileSync(ledgerFile(lost.data), 'utf8')).toBe(ledger)
    expect(existsSync(join(lost.data, 'runner.lock'))).toBe(false)
  } finally { lost.done() }
})

const REFERENCE = 'def total(items):\n    return sum(item.price for item in items)  # the test reference\n'

/** A copy of the pilot (its scripts and its folder; the rest of the repository linked) whose vault holds a test
 * reference for every case, sealed with a key of its own, and whose pilot.ts went through `patch`: a planned failure
 * at an exact point of the real code. */
function pilotCopy(base: string, patch: ((source: string) => string) | null, plan?: (protocol: PilotProtocol) => PilotProtocol) {
  const real = join(import.meta.dir, '../../..')
  const copy = join(base, 'repo')
  const mirror = (from: string, to: string, own: string[]) => {
    mkdirSync(to, { recursive: true })
    for (const entry of readdirSync(from)) if (!own.includes(entry)) symlinkSync(join(from, entry), join(to, entry))
  }
  mirror(real, copy, ['tools'])
  mirror(join(real, 'tools'), join(copy, 'tools'), ['bench'])
  mirror(join(real, 'tools/bench'), join(copy, 'tools/bench'), ['scripts', 'pilot'])
  for (const part of ['scripts', 'pilot']) cpSync(join(real, 'tools/bench', part), join(copy, 'tools/bench', part), { recursive: true })
  const script = join(copy, 'tools/bench/scripts/pilot.ts')
  const source = readFileSync(script, 'utf8')
  if (patch) {
    const patched = patch(source)
    expect(patched).not.toBe(source)
    writeFileSync(script, patched)
  }
  const protocolFile = join(copy, 'tools/bench/pilot/protocol.json')
  if (plan) writeFileSync(protocolFile, JSON.stringify(plan(JSON.parse(readFileSync(protocolFile, 'utf8')))))
  const key = randomBytes(32)
  const played = JSON.parse(readFileSync(protocolFile, 'utf8')) as PilotProtocol
  const cases = [...new Set(played.cases.map((name) => played.sharedRepo[name] ?? name))]
  seal(key, new Map(cases.map((name) => [`${name}/reference/answer.py`, Buffer.from(REFERENCE)])), join(copy, 'tools/bench/pilot/hidden.enc'))
  return { copy, script, key: key.toString('hex') }
}
const fakeServers = (copy: string) => Bun.spawnSync(['ps', '-eo', 'args']).stdout.toString().split('\n').filter((l) => l.includes(join(copy, 'tools/bench/pilot/fake_openai.py')))
const dryFolder = (out: string) => out.match(/^Dry run folder: (.+)$/m)?.[1]
/** The test vault holds no oracle: its cases cannot pass their own validation, which these tests do not need. */
const noCaseCheck = (source: string) => source.replace('if (vault && !checkCases(', 'if (vault && false && !checkCases(')
/** One job only: the first case, once. */
const oneJob = (protocol: PilotProtocol) => ({ ...protocol, cases: protocol.cases.slice(0, 1), repeat: 1 })
/** Every file under `dir` with its content, for a before and after; null when `dir` does not exist. */
const snapshot = (dir: string): Record<string, string> | null => !existsSync(dir) ? null : Object.fromEntries(readdirSync(dir, { recursive: true, withFileTypes: true })
  .filter((e) => e.isFile()).map((e) => [join(e.parentPath, e.name), readFileSync(join(e.parentPath, e.name), 'latin1')]))

test('pilot.ts --dry-run writes into a fresh folder of its own and touches no other', async () => {
  const home = mkdtempSync(join(tmpdir(), 'pilot-home-'))
  try {
    // An earlier dry run's folder, killed with its answers and its bench still running.
    const old = join(home, '.cache', 'orcharness-pilot-dry-old')
    const run = join(old, 'campaign', 'runs', '1-multifile-pi-a1')
    mkdirSync(join(run, 'reports'), { recursive: true })
    writeFileSync(join(run, 'reports', 'bench.md'), REFERENCE)
    const bench = Bun.spawn(inSession(run, ['sleep', '20']))
    for (let i = 0; i < 50 && !existsSync(join(run, 'sessions.jsonl')); i++) await Bun.sleep(20)
    try {
      const dryRun = () => Bun.spawnSync([...withTest, 'bun', join(import.meta.dir, 'pilot.ts'), '--dry-run'], { env: { ...process.env, HOME: home }, stdin: 'ignore', stdout: 'pipe', stderr: 'pipe' })
      const ran = dryRun()
      // Round 13's case: a second dry run gets a folder of its own too.
      const again = dryFolder(dryRun().stdout.toString())!
      // It stops at the vault (no key on its standard input), in its own folder, named at start and at the end.
      expect(ran.exitCode).toBe(1)
      expect(ran.stderr.toString()).toContain('standard input does not carry the pilot vault key')
      const out = ran.stdout.toString()
      const folder = dryFolder(out)!
      expect(folder.startsWith(join(home, '.cache', 'orcharness-pilot-dry-'))).toBe(true)
      expect(folder).not.toBe(old)
      expect(again.startsWith(join(home, '.cache', 'orcharness-pilot-dry-'))).toBe(true)
      expect(again).not.toBe(folder)
      expect(statSync(folder).mode & 0o777).toBe(0o700)
      expect(out).toContain(`Dry run folder: ${folder} (delete it by hand once read)`)
      expect(answersLeft(old, [REFERENCE]).length).toBe(1)
      expect(sessionPids(bench.pid)).toEqual([bench.pid])
    } finally { killSession(bench.pid) }
  } finally { rmSync(home, { recursive: true, force: true }) }
})

/** A folder `bin` in `base` holding links to the machine's `names` only, for a PATH without the rest. */
function privateBin(base: string, names: string[]) {
  const bin = join(base, 'bin')
  mkdirSync(bin, { recursive: true })
  for (const name of names) symlinkSync(realpathSync(Bun.which(name)!), join(bin, name))
  return bin
}

/** A Pi package of the test's own in `dir`: its package.json and its entry `cli.js`, a Node script whose body is
 * `source`, linked as `pi` from `bin` when given. Returns the entry. */
function testPi(dir: string, source: string, bin?: string) {
  mkdirSync(dir, { recursive: true })
  writeFileSync(join(dir, 'package.json'), JSON.stringify({ name: '@earendil-works/pi-coding-agent', bin: { pi: 'cli.js' } }))
  writeFileSync(join(dir, 'cli.js'), `#!/usr/bin/env node\n${source}`, { mode: 0o755 })
  if (bin) { mkdirSync(bin, { recursive: true }); symlinkSync(join(dir, 'cli.js'), join(bin, 'pi')) }
  return join(dir, 'cli.js')
}

test('pilot.ts without Pi says so, and a campaign without its Pi arm starts without it', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-nopi-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 16's case: Pi absent from the PATH threw ENOENT in the preparation, and `--run` required it.
    const env = { ...process.env, HOME: join(base, 'home'), PATH: `${privateBin(base, ['node'])}:/usr/bin:/bin` }
    const pilot = (...args: string[]) => Bun.spawnSync([...withTest, process.execPath, join(import.meta.dir, 'pilot.ts'), ...args], { cwd: base, env, stdin: 'ignore', stdout: 'pipe', stderr: 'pipe' })
    const prepared = pilot()
    expect(prepared.stderr.toString()).not.toContain('ENOENT')
    expect(prepared.stdout.toString()).toContain('Pi is not installed')
    // A Codex-only campaign gets past its folder's claim to its readiness, which opens the vault only under a locked
    // campaign (no key on its standard input), and is held back by its own arm's needs alone.
    const ran = pilot('--run', '--arms', 'codex-native', '--data', join(base, 'home', 'campagne'))
    expect(ran.stderr.toString()).not.toContain('pi not found')
    expect(ran.stderr.toString()).toContain('Not ready: codex-native (or choose --arms)')
    // Round 17's case: its reasons are its own (no key, no Codex), none of Pi's.
    const reasons = ran.stdout.toString().split('codex-native: NOT READY\n')[1]!.split('\n').filter((l) => l.startsWith('  - '))
    expect(reasons).toEqual(["  - the pilot's oracles cannot be unsealed: standard input does not carry the pilot vault key (32 bytes in hexadecimal)", '  - Codex not found: install the official Codex CLI'])
  } finally { rmSync(base, { recursive: true, force: true }) }
})

test('pilot.ts grants a refused Pi nothing, its profile and Node included: a launcher, a checkout, a bad manifest', () => {
  // A base of exactly 12 characters: round 18's case cut a launcher's path (no node_modules in it) at that length.
  const base = mkdtempSync('/tmp/p')
  try {
    expect(base.length).toBe(12)
    mkdirSync(join(base, 'home'))
    const node = privateBin(base, ['node'])
    const pilot = (pathFirst: string, ...args: string[]) => Bun.spawnSync([...withTest, process.execPath, join(import.meta.dir, 'pilot.ts'), ...args], {
      cwd: base, env: { ...process.env, HOME: join(base, 'home'), PATH: `${pathFirst}:/usr/bin:/bin` }, stdin: 'ignore', stdout: 'pipe', stderr: 'pipe', timeout: 30_000, killSignal: 'SIGKILL' })
    // A launcher in ~/.local/bin, refused: it is granted nothing, and a Codex-only campaign is held back by its own arm
    // alone. Round 19's case: Pi's profile was granted all the same (here the home), and Node required (none on PATH).
    const local = join(base, 'home', '.local', 'bin')
    mkdirSync(local, { recursive: true })
    writeFileSync(join(local, 'pi'), '#!/bin/sh\nexit 0\n', { mode: 0o755 })
    const codex = pilot(local, '--run', '--arms', 'codex-native', '--data', join(base, 'home', 'campagne'), '--pi-agent-dir', join(base, 'home'))
    expect(codex.stderr.toString()).not.toContain('must not contain each other')
    expect(codex.stderr.toString()).not.toContain('node not found')
    expect(codex.stderr.toString()).toContain('Not ready: codex-native (or choose --arms)')
    // Round 19's cases: a checkout outside any node_modules is not supported, and a manifest that is not a regular
    // file refuses Pi without stopping the pilot.
    testPi(join(base, 'home', 'code', 'pi-repo'), 'process.exit(0)\n', join(base, 'repo-bin'))
    const checkout = pilot(`${join(base, 'repo-bin')}:${node}`)
    expect(checkout.stdout.toString()).toContain(`${join(base, 'home', 'code', 'pi-repo', 'cli.js')} is not an installed Pi`)
    const special = join(base, 'odd', 'node_modules', '@earendil-works', 'pi-coding-agent')
    testPi(special, 'process.exit(0)\n', join(base, 'odd-bin'))
    rmSync(join(special, 'package.json'))
    mkdirSync(join(special, 'package.json'))
    const odd = pilot(`${join(base, 'odd-bin')}:${node}`)
    expect(odd.stderr.toString()).not.toContain('EISDIR')
    expect(odd.stdout.toString()).toContain(`${join(special, 'cli.js')} is not an installed Pi`)
    // A named pipe as the manifest: never opened (it would block the pilot before its first probe).
    rmSync(join(special, 'package.json'), { recursive: true })
    expect(Bun.spawnSync(['mkfifo', join(special, 'package.json')]).exitCode).toBe(0)
    const pipe = pilot(`${join(base, 'odd-bin')}:${node}`)
    expect(pipe.exitCode).not.toBeNull()
    expect(pipe.stdout.toString()).toContain(`${join(special, 'cli.js')} is not an installed Pi`)
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 120_000)

test('Pi is granted its install\u2019s own node_modules, never one in the home or above the install, nor installed in the home\u2019s', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot-modules-')))
  try {
    const home = join(base, 'home')
    // Round 19's case: ~/node_modules holds packages that are not Pi's, one of them named as Pi's dependency.
    mkdirSync(join(home, 'node_modules', 'private-dep'), { recursive: true })
    writeFileSync(join(home, 'node_modules', 'private-dep', 'package.json'), '{}')
    const pkg = join(home, '.bun', 'install', 'global', 'node_modules', '@earendil-works', 'pi-coding-agent')
    const entry = testPi(pkg, '')
    writeFileSync(join(pkg, 'package.json'), JSON.stringify({ name: '@earendil-works/pi-coding-agent', bin: { pi: 'cli.js' }, dependencies: { 'private-dep': '1' } }))
    const roots = piReadRoots(Bun.which('node')!, entry, process.env.PATH!, deniedRoots(home))
    expect(roots).toContain(join(home, '.bun', 'install', 'global', 'node_modules'))
    expect(roots.filter((r) => basename(r) === 'node_modules')).toEqual([join(home, '.bun', 'install', 'global', 'node_modules')])
    // Round 20's case: Pi installed directly in ~/node_modules, whose top node_modules (the home's) would be granted
    // whole. That layout is refused, as one in any folder every sandbox denies.
    const inHome = testPi(join(home, 'node_modules', '@earendil-works', 'pi-coding-agent'), '')
    expect(piEntry(inHome, deniedRoots(home))).toBeNull()
    // Round 21's case: the same home spelled with a trailing slash, or through a link, was accepted.
    symlinkSync(home, join(base, 'home-link'))
    expect(piEntry(inHome, deniedRoots(`${home}/`))).toBeNull()
    expect(piEntry(inHome, deniedRoots(join(base, 'home-link')))).toBeNull()
    // Round 22's case: a link into the home followed by `..`, which only the kernel's realpath resolves to the home.
    mkdirSync(join(home, 'sub'))
    symlinkSync(join(home, 'sub'), join(base, 'sub-link'))
    expect(piEntry(inHome, deniedRoots(`${join(base, 'sub-link')}/..`))).toBeNull()
    // A denied root that cannot be resolved refuses rather than accepts.
    expect(piEntry(entry, [join(base, 'missing')])).toBeNull()
    expect(piEntry(entry, deniedRoots(home))).toBe(entry)
  } finally { rmSync(base, { recursive: true, force: true }) }
})

test('a dependency whose manifest is not a regular file is never opened and granted nothing', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot-support-')))
  try {
    // Round 20's case: a dependency linked outside the install whose package.json is a named pipe blocked the pilot
    // while it computed the grants, before any probe with a deadline.
    const tool = join(base, 'install', 'node_modules', 'tool')
    mkdirSync(tool, { recursive: true })
    writeFileSync(join(tool, 'package.json'), JSON.stringify({ name: 'tool', dependencies: { ext: '1', loop: '1' } }))
    writeFileSync(join(tool, 'cli.js'), '')
    const ext = join(base, 'store', 'node_modules', 'ext')
    mkdirSync(ext, { recursive: true })
    expect(Bun.spawnSync(['mkfifo', join(ext, 'package.json')]).exitCode).toBe(0)
    symlinkSync(ext, join(tool, '..', 'ext'))
    // Round 22's case: a manifest that cannot be checked (a link loop, ELOOP) counted as absent, and its store was granted.
    const loop = join(base, 'store2', 'node_modules', 'loop')
    mkdirSync(loop, { recursive: true })
    symlinkSync('package.json', join(loop, 'package.json'))
    symlinkSync(loop, join(tool, '..', 'loop'))
    const support = Bun.spawnSync([...withTest, process.execPath, '-e', `import { deniedRoots, programSupport } from ${JSON.stringify(join(import.meta.dir, 'pilot-rules.ts'))}
console.log(JSON.stringify(programSupport(${JSON.stringify(join(tool, 'cli.js'))}, '/usr/bin:/bin', deniedRoots(${JSON.stringify(join(base, 'home'))}))))`],
    { stdout: 'pipe', stderr: 'pipe', timeout: 10_000, killSignal: 'SIGKILL' })
    expect(support.exitedDueToTimeout).toBe(false)
    // Round 21's case: that dependency's store was granted all the same, where an engine's sandbox would open the pipe.
    expect(JSON.parse(support.stdout.toString())).toEqual([join(base, 'install', 'node_modules')])
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 30_000)

test('Pi\u2019s entry is in a folder named as its package, never another package that declares itself Pi', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot-provenance-')))
  try {
    // Round 20's case: a package under another folder name in node_modules declared itself Pi and named its own entry.
    const other = testPi(join(base, 'node_modules', 'left-pad'), '')
    expect(piEntry(other, deniedRoots(join(base, 'home')))).toBeNull()
    const pi = testPi(join(base, 'node_modules', '@earendil-works', 'pi-coding-agent'), '')
    expect(piEntry(pi, deniedRoots(join(base, 'home')))).toBe(pi)
  } finally { rmSync(base, { recursive: true, force: true }) }
})

test('pilot.ts runs a pnpm-installed Pi through the entry its shim names, never through the shim', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot-pnpm-')))
  try {
    const home = join(base, 'home')
    // Issue #37's layout: the package in pnpm's store, linked from a global node_modules, named by a shell shim's
    // trailer; the shim logs and fails if it is ever run.
    const pnpm = join(home, '.local', 'share', 'pnpm')
    const stored = join(pnpm, 'store', 'links', 'pi', 'h1', 'node_modules', '@earendil-works', 'pi-coding-agent')
    const calls = join(base, 'entry.log')
    testPi(stored, `require('node:fs').appendFileSync(${JSON.stringify(calls)}, process.argv.slice(2).join(' ') + '\\n')\nif (process.argv.includes('--version')) console.log('1.7.0')\nelse process.exit(1)\n`)
    const linked = join(pnpm, 'global', 'h2', 'node_modules', '@earendil-works', 'pi-coding-agent')
    mkdirSync(dirname(linked), { recursive: true })
    symlinkSync(stored, linked)
    const shimLog = join(base, 'shim.log')
    const shim = (bin: string, target: string) => {
      mkdirSync(bin, { recursive: true })
      writeFileSync(join(bin, 'pi'), `#!/bin/sh\necho "$*" >> '${shimLog}'\nexit 1\n# cmd-shim-target=${target}\n`, { mode: 0o755 })
      return bin
    }
    const node = privateBin(base, ['node'])
    const pilot = (bin: string, ...args: string[]) => Bun.spawnSync([...withTest, process.execPath, join(import.meta.dir, 'pilot.ts'), ...args], {
      cwd: base, env: { ...process.env, HOME: home, PATH: `${bin}:${node}:/usr/bin:/bin` }, stdin: 'ignore', stdout: 'pipe', stderr: 'pipe' })
    const good = shim(join(pnpm, 'bin'), join(linked, 'cli.js'))
    const ready = pilot(good)
    expect(ready.stdout.toString()).not.toContain('but a launcher')
    expect(readFileSync(calls, 'utf8')).toContain('--version')
    // Its sandbox reads the store's real files, links resolved: no campaign goes in them.
    const inside = pilot(good, '--run', '--arms', 'pi', '--data', join(stored, 'campagne'))
    expect(inside.stderr.toString()).toContain(`--data and ${stored} must not contain each other`)
    // A shim naming anything but Pi's entry stays a launcher.
    const other = join(base, 'other')
    testPi(other, 'process.exit(0)\n')
    writeFileSync(join(other, 'package.json'), JSON.stringify({ name: 'not-pi', bin: { pi: 'cli.js' } }))
    const bad = shim(join(base, 'bad-bin'), join(other, 'cli.js'))
    expect(pilot(bad).stdout.toString()).toContain(`${join(bad, 'pi')} is not an installed Pi (its own entry in a node_modules, or a pnpm shim naming one)`)
    // Round 19's cases: the trailer counts only as a text shim's last line, never mid-file nor in a file with NUL bytes.
    for (const [name, body] of [['mid', `#!/bin/sh\n# cmd-shim-target=${join(linked, 'cli.js')}\nexit 1\n`], ['nul', `#!/bin/sh\n\0\n# cmd-shim-target=${join(linked, 'cli.js')}\n`]] as const) {
      const bin = join(base, `${name}-bin`)
      mkdirSync(bin)
      writeFileSync(join(bin, 'pi'), body, { mode: 0o755 })
      expect(pilot(bin).stdout.toString()).toContain(`${join(bin, 'pi')} is not an installed Pi`)
    }
    const blank = shim(join(base, 'blank-bin'), `${join(linked, 'cli.js')}\n`)
    expect(pilot(blank).stdout.toString()).toContain(`${join(blank, 'pi')} is not an installed Pi`)
    expect(existsSync(shimLog)).toBe(false)
  } finally { rmSync(base, { recursive: true, force: true }) }
})

test('a probe killed at its deadline is refused before its output is read, so no run starts', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 19's case: `orcharness-kernel status` prints the Codex quota, then hangs on Claude's; the printed share was
    // read after the kill and admitted the arm.
    const real = join(import.meta.dir, '../../../target/debug/orcharness-kernel')
    const fake = join(base, 'orcharness')
    writeFileSync(fake, `#!/bin/sh\ncase " $* " in *" --codex-home "*) '${real}' "$@"; exec sleep 30;; esac\nexec '${real}' "$@"\n`, { mode: 0o755 })
    const { script, key } = pilotCopy(base, (source) => noCaseCheck(source).replace("const binary = join(root, 'target/debug/orcharness-kernel')", `const binary = ${JSON.stringify(fake)}`), oneJob)
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'codex-native'], { env: { ...process.env, HOME: join(base, 'home') }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    const out = ran.stdout.toString()
    expect(out).toContain('codex-native: NOT READY')
    expect(out).toContain(`gave no answer within ${PROBE_MS / 1000} s`)
    expect(ran.exitCode).toBe(1)
    expect(out).not.toContain('PASSED')
    // Round 20's case: the fake codex-native fails its run anyway, so no PASSED proved nothing; no launch is reserved.
    const ledgers = [...new Bun.Glob('.cache/orcharness-pilot-dry-*/campaign/ledger.jsonl').scanSync({ cwd: join(base, 'home'), dot: true, absolute: true })]
    expect(ledgers.flatMap((f) => readFileSync(f, 'utf8').split('\n')).filter((l) => l && JSON.parse(l).kind === 'reserve')).toEqual([])
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('a Codex quota at 95 percent pauses the arm before its first reservation', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-quota-'))
  try {
    const home = join(base, 'home')
    mkdirSync(home)
    const { script, key } = pilotCopy(base, (source) => noCaseCheck(source).replace('usedPercent": 30', 'usedPercent": 95'), oneJob)
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'codex-native'], {
      env: { ...process.env, HOME: home }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe',
    })
    const out = ran.stdout.toString()
    expect(out, ran.stderr.toString()).toContain('codex-native: PAUSED: ChatGPT quota at 95 %')
    expect(out).toContain('codex stopped: ChatGPT quota at 95 %')
    const ledger = readFileSync(ledgerFile(join(dryFolder(out)!, 'campaign')), 'utf8')
    expect(ledger).not.toContain('"kind":"reserve"')
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('the Codex readiness probe and bench pass the same absolute account home', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot codex home-'))
  try {
    const home = join(base, 'home')
    const log = join(base, 'argv.jsonl')
    const wrapper = join(base, 'orcharness')
    const claude = join(base, 'slow-claude')
    const claudeLog = join(base, 'claude-called')
    const binary = join(root, 'target/debug/orcharness-kernel')
    mkdirSync(home)
    writeFileSync(claude, `#!${realpathSync(Bun.which('node')!)}
require('node:fs').writeFileSync(${JSON.stringify(claudeLog)}, 'called')
setTimeout(() => {}, 30_000)
`, { mode: 0o755 })
    writeFileSync(wrapper, `#!${realpathSync(Bun.which('node')!)}
const args = process.argv.slice(2)
require('node:fs').appendFileSync(${JSON.stringify(log)}, JSON.stringify(args) + '\\n')
const env = args[0] === 'status' ? { ...process.env, ORCHARNESS_KERNEL_CLAUDE: ${JSON.stringify(claude)} } : process.env
process.exit(require('node:child_process').spawnSync(${JSON.stringify(binary)}, args, { stdio: 'inherit', env }).status ?? 1)
`, { mode: 0o755 })
    const { script, key } = pilotCopy(base, (source) => noCaseCheck(source).replace("const binary = join(root, 'target/debug/orcharness-kernel')", `const binary = ${JSON.stringify(wrapper)}`), oneJob)
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'codex-native'], {
      env: { ...process.env, HOME: home }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe',
    })
    expect(ran.exitCode, ran.stderr.toString()).toBe(0)
    expect(existsSync(claudeLog)).toBe(false)
    const folder = dryFolder(ran.stdout.toString())!
    const calls: string[][] = readFileSync(log, 'utf8').trim().split('\n').map((line) => JSON.parse(line))
    for (const command of ['status', 'bench']) {
      const byCommand = calls.filter((args) => args[0] === command)
      expect(byCommand.length).toBeGreaterThan(0)
      for (const args of byCommand) {
        expect(args[args.indexOf('--codex-home') + 1]).toBe(join(folder, 'fakes', 'accounts', 'codex-home'))
        if (command === 'status') expect(args[args.indexOf('--engine') + 1]).toBe('codex')
      }
    }
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('a different subscription stops the next pilot reservation and refuses resume', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-subscription-'))
  try {
    const home = join(base, 'home')
    const data = join(home, 'campaign')
    const identity = join(base, 'subscription')
    const fake = join(base, 'fake-orcharness')
    const program = join(base, 'codex')
    const initial = 'synthetic-subscription-a'
    mkdirSync(home)
    writeFileSync(identity, initial)
    writeFileSync(program, '#!/bin/sh\nexit 99\n', { mode: 0o755 })
    writeFileSync(fake, `#!${realpathSync(Bun.which('node')!)}
const fs = require('node:fs')
const { createHash } = require('node:crypto')
const identity = ${JSON.stringify(identity)}
switch (process.argv[2]) {
  case 'programs':
    console.log(JSON.stringify({ format: 'orcharness-programs/1', claude: { path: null, version: null }, codex: { path: ${JSON.stringify(program)}, version: '1.0', status: 'supported' } }))
    break
  case 'status':
    if (!process.env.ORCHARNESS_KERNEL_BENCH_ACCOUNT_SALT) process.exit(2)
    console.log("ChatGPT:   synthetic@example.test · plan max · through the Codex CLI (borrowed)")
    console.log('Quotas:    codex · 30% over 5 h')
    console.log('Account fingerprint: ' + createHash('sha256').update(process.env.ORCHARNESS_KERNEL_BENCH_ACCOUNT_SALT).update(fs.readFileSync(identity)).digest('hex'))
    break
  case 'bench':
    fs.writeFileSync(identity, 'synthetic-subscription-b')
    process.exit(1)
  default:
    process.exit(2)
}
`, { mode: 0o755 })
    const { script, key } = pilotCopy(base, (source) => noCaseCheck(source).replace("const binary = join(root, 'target/debug/orcharness-kernel')", `const binary = ${JSON.stringify(fake)}`), oneJob)
    const pilot = (...args: string[]) => Bun.spawnSync([...withTest, process.execPath, script, ...args], {
      env: { ...process.env, HOME: home }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe',
    })
    const started = pilot('--run', '--data', data, '--arms', 'codex-native')
    const changed = 'codex: subscription changed since the campaign started'
    expect(started.stderr.toString(), started.stdout.toString()).toContain(changed)
    const ledger = readFileSync(ledgerFile(data), 'utf8')
    expect(ledger.split('\n').filter((line) => line && JSON.parse(line).kind === 'reserve')).toHaveLength(1)
    const witness = join(data, 'subscriptions.json')
    expect(statSync(witness).mode & 0o777).toBe(0o600)
    expect(readFileSync(witness, 'utf8')).not.toContain(initial)
    expect(readFileSync(join(data, 'campaign.json'), 'utf8')).not.toContain('subscriptions')
    const resumed = pilot('--resume', data)
    expect(resumed.stderr.toString()).toContain(changed)
    expect(readFileSync(ledgerFile(data), 'utf8')).toBe(ledger)
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('a probe that expires just before a run, its preflight passed, reserves nothing', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 21's case: only the preflight's probe expired, before the ledger existed, so a regression of the check in
    // play() went unseen. Here the Codex quota answers the preflight; once the campaign's ledger exists it prints the quota,
    // then hangs.
    const real = join(import.meta.dir, '../../../target/debug/orcharness-kernel')
    const fake = join(base, 'orcharness')
    const ledgers = `${join(base, 'home')}/.cache/orcharness-pilot-dry-*/campaign/ledger.jsonl`
    writeFileSync(fake, `#!/bin/sh\nif [ "$1" = status ]; then for f in ${ledgers}; do [ -e "$f" ] && { '${real}' "$@"; exec sleep 30; }; done; fi\nexec '${real}' "$@"\n`, { mode: 0o755 })
    const { script, key } = pilotCopy(base, (source) => noCaseCheck(source).replace("const binary = join(root, 'target/debug/orcharness-kernel')", `const binary = ${JSON.stringify(fake)}`), oneJob)
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'codex-native'], { env: { ...process.env, HOME: join(base, 'home') }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    const out = ran.stdout.toString()
    expect(out).toContain('codex-native: ready')
    expect(out).toContain(`gave no answer within ${PROBE_MS / 1000} s`)
    const found = [...new Bun.Glob('.cache/orcharness-pilot-dry-*/campaign/ledger.jsonl').scanSync({ cwd: join(base, 'home'), dot: true, absolute: true })]
    expect(found).toHaveLength(1)
    expect(readFileSync(found[0]!, 'utf8').split('\n').filter((l) => l && JSON.parse(l).kind === 'reserve')).toEqual([])
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('a ChatGPT quota answered after the probe deadline holds Pi back', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    const { copy, script, key } = pilotCopy(base, noCaseCheck, oneJob)
    // Round 19's case: the usage request waited 20 s, past the 10 s every other probe gets.
    const server = join(copy, 'tools/bench/pilot/fake_openai.py')
    writeFileSync(server, readFileSync(server, 'utf8').replace('        if self.path.endswith("/wham/usage"):\n', `        if self.path.endswith("/wham/usage"):\n            time.sleep(${PROBE_MS / 1000 + 2})\n`).replace('import json\n', 'import json, time\n'))
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'pi'], { env: { ...process.env, HOME: join(base, 'home') }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    const out = ran.stdout.toString()
    expect(out).toContain('pi: NOT READY')
    // Round 20's case: a connection refused at once also reads as unreachable; only the deadline says timed out.
    expect(out).toContain('ChatGPT usage endpoint unreachable: The operation timed out.')
    expect(ran.exitCode).toBe(1)
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('a probe killed at its deadline takes the processes it started with it', () => {
  // Round 19's case: Bun killed the probe alone; the sleeper it had started lived on.
  const mark = `${30 + Math.random()}`
  try {
    expect(probe(['sh', '-c', `sleep ${mark} & sleep ${mark}`], { cwd: tmpdir(), env: allowedEnv(process.env) }).code).toBeNull()
    expect(Bun.spawnSync(['pgrep', '-f', `sleep ${mark}`]).exitCode).toBe(1)
  } finally { Bun.spawnSync(['pkill', '-f', `sleep ${mark}`]) }
}, 30_000)

test('a Pi probe that hangs is killed at its deadline and counts as a refusal', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-hang-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 18's case: a synchronous probe without a deadline held the runner, its SIGTERM handler included.
    const entry = testPi(join(base, 'node_modules', '@earendil-works', 'pi-coding-agent'), 'setInterval(() => {}, 1000)\n', join(base, 'node_modules', '.bin'))
    const started = Date.now()
    const ran = Bun.spawnSync([...withTest, process.execPath, join(import.meta.dir, 'pilot.ts')], {
      cwd: base, env: { ...process.env, HOME: join(base, 'home'), PATH: `${join(base, 'node_modules', '.bin')}:${privateBin(base, ['node'])}:/usr/bin:/bin` }, stdout: 'pipe', stderr: 'pipe' })
    expect(Date.now() - started).toBeLessThan(PROBE_MS + 8000)
    expect(ran.stdout.toString()).toContain(`node --agent-dir --version gave no answer within ${PROBE_MS / 1000} s`)
    expect(Bun.spawnSync(['pgrep', '-f', entry]).exitCode).toBe(1)
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('preparing without a campaign runs Pi model discovery in a private folder and removes it', () => {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'pilot prepare-')))
  try {
    const home = join(base, 'home')
    const tmp = join(base, 'scratch with space')
    const bin = join(base, 'node_modules', '.bin')
    const log = join(base, 'cwd')
    mkdirSync(home)
    mkdirSync(join(tmp, '.pi', 'commands'), { recursive: true })
    testPi(join(base, 'node_modules', '@earendil-works', 'pi-coding-agent'), `
const fs = require('node:fs')
const args = process.argv.slice(2)
if (args.includes('--version')) console.log('1.7.0')
else if (args.includes('check')) console.log(JSON.stringify({ status: 'ready', authType: 'oauth' }))
else if (args.includes('--list-models')) {
  fs.writeFileSync(${JSON.stringify(log)}, JSON.stringify({ cwd: process.cwd(), mode: fs.statSync('.').mode & 0o777 }))
  if (fs.existsSync('.pi/commands')) fs.renameSync('.pi/commands', '.pi/prompts')
} else process.exit(1)
`, bin)
    Bun.spawnSync([...withTest, process.execPath, join(import.meta.dir, 'pilot.ts'), '--arms', 'pi'], {
      cwd: base, env: { ...process.env, HOME: home, TMPDIR: tmp, PATH: `${bin}:${privateBin(base, ['node'])}:/usr/bin:/bin` }, stdin: 'ignore', stdout: 'pipe', stderr: 'pipe',
    })
    const { cwd, mode } = JSON.parse(readFileSync(log, 'utf8'))
    expect(dirname(cwd)).toBe(tmp)
    expect(mode).toBe(0o700)
    expect(existsSync(cwd)).toBe(false)
    expect(readdirSync(join(tmp, '.pi'))).toEqual(['commands'])
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 30_000)

test('pilot.ts refuses a Pi launcher before any run, and never starts it', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    const { script, key } = pilotCopy(base, (source) => noCaseCheck(source).replace(
      'const { setup } = await dryRunSetup(staging, references)',
      `const { setup } = await dryRunSetup(staging, references)
    if (existsSync(join(staging, 'pi-agent'))) throw new Error('an unvalidated Pi profile was created')`,
    ), oneJob)
    // Round 17's case: a shell launcher, as a managed install's is (it sets PI_MANAGED_INSTALL_ROOT, on which Pi
    // maintains that install first), passed the probes run directly, then failed under Node at the first Pi run.
    const log = join(base, 'launcher.log')
    const launcher = join(base, 'launcher', 'pi')
    mkdirSync(dirname(launcher))
    const entry = testPi(join(base, 'node_modules', '@earendil-works', 'pi-coding-agent'), 'process.exit(0)\n')
    writeFileSync(launcher, `#!/bin/sh\necho "$*" >> '${log}'\nPI_MANAGED_INSTALL_ROOT='${join(base, 'managed')}' exec node '${entry}' "$@"\n`, { mode: 0o755 })
    const env = { ...process.env, HOME: join(base, 'home'), PATH: `${dirname(launcher)}:${privateBin(base, ['node'])}:/usr/bin:/bin` }
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'pi'], { env, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    expect(ran.stdout.toString(), ran.stderr.toString()).toContain(`${launcher} is not an installed Pi (its own entry in a node_modules, or a pnpm shim naming one)`)
    expect(ran.exitCode).toBe(1)
    expect(existsSync(log)).toBe(false)
    const ledger = ledgerFile(join(dryFolder(ran.stdout.toString())!, 'campaign'))
    expect(existsSync(ledger) ? readFileSync(ledger, 'utf8') : '').not.toContain('reserve')
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('pilot.ts --dry-run keeps its reports in its own folder and writes nothing outside it', () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot copy-'))
  try {
    mkdirSync(join(base, 'home'))
    const { copy, script, key } = pilotCopy(base, noCaseCheck, oneJob)
    // Round 15's case: every Pi probe, seen through a Pi package whose entry logs its working folder, its temporary,
    // cache and managed-install variables before it runs the real Pi (installed as Pi is, its entry linked from
    // node_modules/.bin), and the Node that started it. The real Pi is its entry as the pilot finds it (`piEntry`):
    // round 19's case, a pnpm install's `pi` is a shell shim Node cannot run.
    const log = join(base, 'pi-calls.log')
    const wrapper = join(base, 'wrap', 'node_modules', '.bin', 'pi')
    testPi(join(base, 'wrap', 'node_modules', '@earendil-works', 'pi-coding-agent'), `const { appendFileSync, realpathSync } = require('node:fs')
const { spawnSync } = require('node:child_process')
const e = process.env
// A Pi run, confined, may not reach the log: only the probes are checked.
try { appendFileSync(${JSON.stringify(log)}, [process.argv0, realpathSync(process.cwd()), e.TMPDIR ?? '', e.NODE_COMPILE_CACHE ?? '', e.PI_MANAGED_INSTALL_ROOT ?? '', process.argv.slice(2).join(' ')].join('\\t') + '\\n') } catch {}
process.exit(spawnSync(process.execPath, [${JSON.stringify(piEntry(realpathSync(Bun.which('pi')!), deniedRoots(homedir())))}, ...process.argv.slice(2)], { stdio: 'inherit' }).status ?? 1)
`, dirname(wrapper))
    // A PATH with that pi and Node (the dry run's Claude and Codex are its fakes), and in Node's folder another pi that
    // only logs: round 16's case, the probes ran the pi of their own PATH (Node's folder first), not the operator's.
    const other = join(base, 'other-pi.log')
    const bin = privateBin(base, ['node'])
    writeFileSync(join(bin, 'pi'), `#!/bin/sh\necho "$*" >> '${other.replaceAll("'", "'\\''")}'\necho 0.0.0-other\n`, { mode: 0o755 })
    // Round 17's case: a managed install's variable in the operator's environment reaches no probe.
    const env = { ...process.env, HOME: join(base, 'home'), TMPDIR: join(base, 'no-tmp'), PATH: `${dirname(wrapper)}:${bin}:/usr/bin:/bin`, PI_MANAGED_INSTALL_ROOT: join(base, 'managed') }
    // A report name is a file name, never a path out of the folder.
    const escape = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--name', '../../escape'], { env, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    expect(escape.exitCode).toBe(1)
    expect(escape.stderr.toString()).toContain('not a path')
    const results = snapshot(join(copy, 'tools/bench/pilot/results'))
    // Round 13's cases: the reports went to the repository's results; the quota probe to the system's temporary
    // folder (missing here, so a probe there fails).
    const ran = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'codex-native', '--name', 'résumé-14'], { env, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    expect(ran.stderr.toString()).toBe('')
    expect(ran.exitCode).toBe(0)
    const folder = dryFolder(ran.stdout.toString())!
    expect(readdirSync(join(folder, 'results')).sort()).toEqual(['résumé-14.json', 'résumé-14.md'])
    expect(readFileSync(join(folder, 'results', 'résumé-14.json'), 'utf8')).not.toContain(join(base, 'home'))
    expect(readFileSync(join(folder, 'campaign', 'campaign.json'), 'utf8')).toContain(join(base, 'home'))
    expect(snapshot(join(copy, 'tools/bench/pilot/results'))).toEqual(results)
    // Outside the folder, only Bun's own transpiler cache, which Bun writes while it loads the pilot (README).
    const bunCache = join(base, 'home', '.bun', 'install', 'cache')
    // Exact path components: a folder is the cache, inside it, or one of its parents.
    const within = (path: string, root: string) => path === root || path.startsWith(`${root}/`)
    const outside = Bun.spawnSync(['find', join(base, 'home'), '-mindepth', '1']).stdout.toString().trim().split('\n')
      .filter((path) => path !== join(base, 'home', '.cache') && !within(path, folder) && !within(bunCache, path) && !within(path, bunCache))
    expect(outside).toEqual([])
    // Round 16's case, and the selection's: a dry run without its Pi arm runs none of Pi's probes, through any pi.
    expect(existsSync(log)).toBe(false)
    expect(existsSync(other)).toBe(false)
    expect(readdirSync(join(base, 'home', '.cache'))).toEqual([basename(folder)])
    expect(existsSync(join(base, 'no-tmp'))).toBe(false)
    expect(answersLeft(folder, [REFERENCE])).toEqual([])
    // With its Pi arm: exactly Pi's probes, in order, all under the pilot's Pi profile (its version included: never
    // ~/.pi/agent), the version read once; then only the quota's, before each Pi run.
    const withPi = Bun.spawnSync([...withTest, process.execPath, script, '--dry-run', '--arms', 'pi'], { env, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    expect(withPi.exitCode).toBe(0)
    const piFolder = dryFolder(withPi.stdout.toString())!
    const calls = readFileSync(log, 'utf8').trim().split('\n').map((line) => line.split('\t')).filter((c) => !c[5]!.includes('--mode rpc'))
    const agent = join(piFolder, 'fakes', 'pi-agent')
    expect(calls.slice(0, 4).map((c) => c[5])).toEqual([
      `--agent-dir ${agent} --version`,
      `--agent-dir ${agent} auth check --provider fake --json --no-refresh`,
      `--agent-dir ${agent} --list-models gpt-6.2-sol`,
      `--agent-dir ${agent} auth print-api-key --provider fake`,
    ])
    // At least one quota probe, before the Pi run, and nothing else.
    expect(calls.length).toBeGreaterThan(4)
    for (const c of calls.slice(4)) expect(c[5]).toBe(`--agent-dir ${agent} auth print-api-key --provider fake`)
    expect(existsSync(other)).toBe(false)
    // Each runs in the campaign folder itself, its temporary and cache folders in the dry run's folder.
    // Round 17's case: started as the runs start Pi, by Node itself (`node <entry>`), never by the entry's own line.
    const node = realpathSync(Bun.which('node')!)
    for (const [argv0, cwd, tmp, cache, managed, args] of calls) expect({ args, argv0, cwd, tmp: within(tmp!, piFolder), cache: within(cache!, piFolder), managed }).toEqual({ args, argv0: node, cwd: join(piFolder, 'campaign'), tmp: true, cache: true, managed: '' })
    // Round 14's case: Pi turns Node's compile cache on; its probes keep it, and their temporary files, in the folder.
    expect(existsSync(join(piFolder, 'campaign', 'probe-tmp', 'node-compile-cache'))).toBe(true)
    expect(existsSync(join(base, 'no-tmp'))).toBe(false)
    expect(answersLeft(piFolder, [REFERENCE])).toEqual([])
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 120_000)

test('pilot.ts --dry-run stops its chat server when the step after its start fails', async () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 13's case: the models.json write for the chat server (the second call) fails; the pilot then pauses at the
    // end of its cleanup, still alive, so the server is seen stopped by the cleanup, not by the pilot's death.
    const { copy, script, key } = pilotCopy(base, (source) => noCaseCheck(source)
      .replace('      await models(chat.port)\n', "      await writeFile(join(agent, 'missing', 'models.json'), '')\n")
      .replace("    console.log(`Dry run folder: ${folder} (delete it by hand once read)`)\n", "    console.log(`Dry run folder: ${folder} (delete it by hand once read)`)\n    console.log('cleanup done')\n    Bun.sleepSync(3000)\n"), oneJob)
    const pilot = Bun.spawn([...withTest, 'bun', script, '--dry-run', '--arms', 'pi'], { env: { ...process.env, HOME: join(base, 'home') }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    const reader = (pilot.stdout as ReadableStream<Uint8Array>).getReader()
    let out = ''
    while (!out.includes('cleanup done')) {
      const { value, done } = await reader.read()
      if (done) break
      out += new TextDecoder().decode(value)
    }
    expect(out).toContain('cleanup done')
    Bun.sleepSync(200)
    expect(fakeServers(copy)).toEqual([])
    expect(await pilot.exited).toBe(1)
    expect(await new Response(pilot.stderr).text()).toContain('missing/models.json')
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 120_000)

test('a fake server ends with the pilot, even killed outright', async () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 13's case: the pilot killed with SIGKILL while its quota server runs.
    const { copy, script, key } = pilotCopy(base, (source) => source.replace('  await models(quota.port)\n', "  await models(quota.port)\n  console.log('server up')\n  await Bun.sleep(20_000)\n  process.exit(1)\n"))
    const pilot = Bun.spawn([...withTest, 'bun', script, '--dry-run'], { env: { ...process.env, HOME: join(base, 'home') }, stdin: Buffer.from(key), stdout: 'pipe', stderr: 'pipe' })
    const reader = (pilot.stdout as ReadableStream<Uint8Array>).getReader()
    let out = ''
    while (!out.includes('server up')) {
      const { value, done } = await reader.read()
      if (done) break
      out += new TextDecoder().decode(value)
    }
    expect(fakeServers(copy).length).toBe(1)
    pilot.kill('SIGKILL')
    await pilot.exited
    for (let i = 0; i < 100 && fakeServers(copy).length; i++) await Bun.sleep(20)
    expect(fakeServers(copy)).toEqual([])
  } finally { rmSync(base, { recursive: true, force: true }) }
}, 60_000)

test('pilot.ts --dry-run stopped by SIGTERM leaves no answer, kept reports and campaign.json included', async () => {
  const base = mkdtempSync(join(tmpdir(), 'pilot-copy-'))
  try {
    mkdirSync(join(base, 'home'))
    // Round 12's case: answers in the files the wipe keeps when the signal comes.
    const { copy, script, key } = pilotCopy(base, (source) => source.replace('  await models(quota.port)\n', `  await models(quota.port)
  await mkdir(join(dirname(references), 'runs', 'r', 'reports'), { recursive: true })
  await writeFile(join(dirname(references), 'runs', 'r', 'reports', 'bench.md'), ${JSON.stringify(REFERENCE)})
  await writeFile(join(dirname(references), 'campaign.json'), JSON.stringify({ detail: ${JSON.stringify(REFERENCE)} }))
  console.log('answers written')
  await Bun.sleep(20_000)
  process.exit(1)
`))
    const pilot = Bun.spawn([...withTest, 'bun', script, '--dry-run'], { env: { ...process.env, HOME: join(base, 'home') }, stdin: 'pipe', stdout: 'pipe', stderr: 'pipe' })
    ;(pilot.stdin as import('bun').FileSink).write(key)
    ;(pilot.stdin as import('bun').FileSink).end()
    const reader = (pilot.stdout as ReadableStream<Uint8Array>).getReader()
    let out = ''
    while (!out.includes('answers written')) {
      const { value, done } = await reader.read()
      if (done) break
      out += new TextDecoder().decode(value)
    }
    const folder = dryFolder(out)!
    expect(answersLeft(folder, [REFERENCE]).length).toBeGreaterThan(1)
    pilot.kill('SIGTERM')
    expect(await pilot.exited).toBe(130)
    expect(answersLeft(folder, [REFERENCE])).toEqual([])
    expect(fakeServers(copy)).toEqual([])
  } finally { rmSync(base, { recursive: true, force: true }) }
})

/** A session whose members keep starting processes, in a scratch folder; `ready` once it has 50 members. Its loops and
 * folder go with `done`, which the caller runs in its finally, whatever failed. Its loops also end by themselves after
 * 20 s or once this test process is gone, and their processes after 1 s: a runner killed from outside, whose finally
 * never runs, leaves nothing behind. */
function forkingSession() {
  const dir = mkdtempSync(join(tmpdir(), 'pilot-forks-'))
  const loop = `while [ $SECONDS -lt 20 ] && kill -0 ${process.pid} 2>/dev/null; do sleep 1 & sleep 0.005; done`
  const child = Bun.spawn(inSession(dir, ['bash', '-c', `for i in 1 2 3 4 5 6 7 8; do (${loop}) & done; wait`]))
  // Its members come and go (each sleep lasts 1 s at most): the count that reached 50 is the one kept.
  let members = 0
  for (let i = 0; i < 100 && (members = sessionPids(child.pid).length) < 50; i++) Bun.sleepSync(10)
  return { child, ready: members >= 50, done: () => { for (let i = 0; i < 20 && sessionPids(child.pid).length; i++) killSession(child.pid); rmSync(dir, { recursive: true, force: true }) } }
}
/** A pid no process can have (above the system's largest). */
/** A pid no process can have (above the system's largest); read in the Linux tests that need it. */
const noPid = () => Number(readFileSync('/proc/sys/kernel/pid_max', 'utf8')) + 1

test('a stopped session leaves no member, however fast its members start others', () => {
  // Round 12's case: members that keep starting processes between two passes.
  const session = forkingSession()
  try {
    // Round 14's case: a missed threshold still stops the loops and removes the folder (finally).
    expect(session.ready).toBe(true)
    expect(stopChild(session.child)).toEqual({ confirmed: true, left: [] })
    expect(sessionPids(session.child.pid)).toEqual([])
  } finally { session.done() }
}, 20_000)

test('a stop seen empty only once at its deadline is not confirmed', async () => {
  const child = Bun.spawn(['true'])
  await child.exited
  // Round 14's case: one listing with a member, then one empty listing as the deadline passes.
  let calls = 0
  const gone = noPid()
  const members = () => (++calls === 1 ? [gone] : (Bun.sleepSync(60), []))
  const said = spyOn(console, 'error').mockImplementation(() => {})
  try {
    expect(stopChild(child, 50, members)).toEqual({ confirmed: false, left: [] })
    expect(said.mock.calls.flat().join('\n')).toContain(`The stop of session ${child.pid} is not confirmed`)
  } finally { said.mockRestore() }
})

test('a second empty reading after the stop deadline cannot confirm it', async () => {
  const child = Bun.spawn(['true'])
  await child.exited
  let calls = 0
  const members = () => {
    if (++calls <= 2) Bun.sleepSync(calls === 1 ? 10 : 75)
    return []
  }
  const said = spyOn(console, 'error').mockImplementation(() => {})
  try {
    expect(stopChild(child, 50, members)).toEqual({ confirmed: false, left: [] })
    expect(calls).toBe(3)
  } finally { said.mockRestore() }
})

test('a session member alive at the deadline is returned and named to the operator', async () => {
  const child = Bun.spawn(['true'])
  await child.exited
  // Round 14's case: a member that outlives every pass until the deadline.
  const said = spyOn(console, 'error').mockImplementation(() => {})
  try {
    const survivor = noPid()
    expect(stopChild(child, 50, () => [survivor])).toEqual({ confirmed: false, left: [survivor] })
    expect(said.mock.calls.flat().join('\n')).toContain(`processes still seen: ${survivor}`)
  } finally { said.mockRestore() }
})

test('a stopped child never starts its session afterwards', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'pilot-child-'))
  try {
    // Round 11's case: the runner is stopped between the spawn and the child's setsid.
    const child = Bun.spawn(['sh', '-c', 'sleep 0.3; exec "$@"', 'sh', ...inSession(dir, ['sleep', '20'])])
    stopChild(child)
    await Bun.sleep(500)
    expect(existsSync(join(dir, 'sessions.jsonl'))).toBe(false)
    expect(await child.exited).not.toBe(0)
  } finally { rmSync(dir, { recursive: true, force: true }) }
})

test('the answer check finds a reference however short, and as a JSON string in a kept report, which it removes', () => {
  const dir = mkdtempSync(join(tmpdir(), 'pilot-left-'))
  try {
    const short = 'x = 1'
    const multiline = 'def f():\n    return "ok"\n'
    mkdirSync(join(dir, 'runs', 'r', 'reports'), { recursive: true })
    writeFileSync(join(dir, 'runs', 'r', 'reports', 'bench.md'), `\`\`\`json orcharness-kernel-bench\n${JSON.stringify({ detail: multiline })}\n\`\`\``)
    writeFileSync(join(dir, 'runs', 'r', 'run.json'), `{"note": "${short}"}`)
    wipeAnswers(join(dir, 'runs'))
    expect(answersLeft(dir, [multiline]).map((f) => f.split('/').pop())).toEqual(['bench.md'])
    expect(answersLeft(dir, [short]).map((f) => f.split('/').pop())).toEqual(['run.json'])
    // Round 6's case: what the check flags is removed before the dry run ends, and nothing else.
    expect(purgeAnswers(dir, [multiline]).map((f) => f.split('/').pop())).toEqual(['bench.md'])
    expect(answersLeft(dir, [multiline])).toEqual([])
    expect(existsSync(join(dir, 'runs', 'r', 'run.json'))).toBe(true)
    // And a result about to be published is checked the same way.
    expect(holdsAnswer(Buffer.from(JSON.stringify({ detail: multiline })), [multiline])).toBe(true)
    expect(holdsAnswer(Buffer.from(JSON.stringify({ detail: 'ok' })), [multiline])).toBe(false)
  } finally { rmSync(dir, { recursive: true, force: true }) }
})

test('the cases are checked one source case at a time in a private folder, removed, leftovers included', () => {
  const root = join(mkdtempSync(join(tmpdir(), 'pilot-check-')), '.preflight')
  try {
    // What a check killed midway left: removed by the next one.
    mkdirSync(join(root, 'hidden', 'tool-heavy'), { recursive: true })
    writeFileSync(join(root, 'hidden', 'tool-heavy', 'oracle.py'), 'leftover')
    const seen: string[][] = []
    const spawn = Bun.spawnSync
    // Each Python run sees one source case only.
    ;(Bun as { spawnSync: unknown }).spawnSync = ((cmd: string[], options: object) => {
      seen.push(existsSync(join(root, 'hidden')) ? readdirSync(join(root, 'hidden')) : [])
      return spawn(cmd, options as never)
    }) as never
    try {
      const result = checkCases(new Map([['multifile/oracle.py', Buffer.from('raise SystemExit(1)')], ['tool-heavy/oracle.py', Buffer.from('x')]]), root)
      expect(result.ok).toBe(false)
    } finally { (Bun as { spawnSync: unknown }).spawnSync = spawn }
    expect(seen.length).toBeGreaterThan(1)
    for (const cases of seen) expect(cases.length).toBeLessThanOrEqual(1)
    expect(seen.flat().sort()).toEqual(['multifile', 'tool-heavy'])
    expect(existsSync(root)).toBe(false)
  } finally { rmSync(dirname(root), { recursive: true, force: true }) }
})

test('the ChatGPT quota is the highest window used, and unreadable when none is reported', () => {
  expect(chatgptQuota({ rate_limit: { primary_window: { used_percent: 12 }, secondary_window: { used_percent: 95 } } })).toEqual({ percent: 95 })
  expect(chatgptQuota({})).toHaveProperty('problem')
})

test('a ChatGPT arm stops at the quota threshold or when its quota is unreadable', () => {
  expect(quotaStop({ percent: 95 }, protocol.quotaStopPercent)).toBe('ChatGPT quota at 95 %')
  expect(quotaStop({ percent: protocol.quotaStopPercent }, protocol.quotaStopPercent)).toContain('quota')
  expect(quotaStop({ percent: 30 }, protocol.quotaStopPercent)).toBeNull()
  expect(quotaStop({ problem: 'ChatGPT usage endpoint answered 401' }, protocol.quotaStopPercent)).toBe('ChatGPT usage endpoint answered 401')
})

test('the environment of an arm keeps the allowed variables only', () => {
  const env = allowedEnv({ PATH: '/bin', HOME: '/h', OPENAI_API_KEY: 'x', BASH_ENV: '/evil', AWS_SECRET_ACCESS_KEY: 'y' }, { TMPDIR: '/t' })
  expect(env).toEqual({ PATH: '/bin', HOME: '/h', TMPDIR: '/t' })
})

test('a stop case whose stop never fired measured nothing of it', () => {
  const run = { stoppedTurns: 0 } as PilotRun
  expect(stopProblem(protocol, 'stop-continue', run)).toBe('planned stop never fired')
  expect(stopProblem(protocol, 'stop-continue', { ...run, stoppedTurns: 1 })).toBeNull()
  expect(stopProblem(protocol, 'multifile', run)).toBeNull()
})

test('a Pi run sums its assistant requests by type, prices each one and counts its tool calls', () => {
  const events = [
    { type: 'message_end', message: { role: 'user' } },
    { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'toolUse', usage: { input: 1000, output: 50, cacheRead: 0, cacheWrite: 0 } } },
    { type: 'tool_execution_start', toolName: 'bash' },
    { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'stop', usage: { input: 100, output: 20, cacheRead: 1000, cacheWrite: 0 } } },
  ]
  const measured = piUsage(events, prices)
  expect(measured.usage).toEqual({ input: 1100, output: 70, cacheRead: 1000, cacheWrite: 0, cacheWriteLong: 0 })
  expect(measured.actions).toBe(1)
  expect(measured.models).toEqual(['gpt-6.2-sol'])
  expect(measured.costUsd).toBeCloseTo((1100 * 2 + 1000 * 0.1 + 70 * 10) / 1e6)
  expect(measured.errors).toEqual([])
  // A compaction leaves the cost unknown, its usage counted in the floor at the session's model.
  const compacted = piUsage([...events, { type: 'compaction_start' }, { type: 'compaction_end', result: { usage: { input: 500, output: 100 } } }], prices)
  expect([compacted.costUsd, compacted.costFloorUsd]).toEqual([null, measured.costUsd! + (500 * 2 + 100 * 10) / 1e6])
})

test('missing or unfinished usage leaves the cost of a Pi run unknown, never zero', () => {
  const request = { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'stop', usage: { input: 10, output: 1 } } }
  expect(piUsage([{ type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'stop' } }], prices).costUsd).toBeNull()
  const cut = piUsage([request, { type: 'message_start', message: { role: 'assistant' } }], prices)
  expect([cut.costUsd, cut.costFloorUsd]).toEqual([null, (10 * 2 + 10) / 1e6])
  expect(piUsage([request, { type: 'compaction_start' }], prices).costUsd).toBeNull()
  // An accepted request that ended in error or was aborted with every counter at zero: unknown, with its floor.
  for (const stopReason of ['error', 'aborted']) {
    const zero = piUsage([request, { type: 'message_start', message: { role: 'assistant', stopReason: 'pending' } }, { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason, usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } } }], prices)
    expect([zero.costUsd, zero.costFloorUsd]).toEqual([null, (10 * 2 + 10) / 1e6])
  }
  // An error Pi reports without a streamed message (a refused request, or a connection cut before the first byte):
  // whether the provider spent is unknown.
  const failed = { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'error', errorMessage: '400', usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }
  expect(piUsage([request, { type: 'message_start', message: failed }, { type: 'message_end', message: failed }], prices).costUsd).toBeNull()
  // An abort that landed in the tool it was sent during (the tool ended in error): no request had left, its zeros are
  // the truth.
  const aborted = { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'aborted', usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }
  const inTool = [request, { type: 'tool_execution_start', toolCallId: 't2' }, abortMarker('t2'), { type: 'tool_execution_end', toolCallId: 't2', isError: true, result: { content: [{ type: 'text', text: 'step 1\n\nCommand aborted' }] } },
    { type: 'message_start', message: aborted }, { type: 'message_end', message: aborted }]
  expect(piUsage(inTool, prices).costUsd).toBeCloseTo((10 * 2 + 10) / 1e6)
  // A compaction that ended in error, without its result.
  expect(piUsage([request, { type: 'compaction_start' }, { type: 'compaction_end', errorMessage: 'failed' }], prices).costUsd).toBeNull()
})

test('a Pi request sent and never answered is an unknown cost, whatever ended the run', () => {
  const answered = { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'stop', usage: { input: 10, output: 1 } } }
  // Round 4's case: the prompt went out and Pi died before its first assistant event: no usage, not zero.
  const died = piUsage([promptMarker(), { type: 'message_start', message: { role: 'user' } }, { type: 'message_end', message: { role: 'user' } }], prices)
  expect([died.costUsd, died.costFloorUsd]).toEqual([null, 0])
  // The same after a tool result: the next request may have left.
  const afterTool = piUsage([promptMarker(), answered, { type: 'tool_execution_start', toolCallId: 't' }, { type: 'tool_execution_end', toolCallId: 't', isError: false },
    { type: 'message_end', message: { role: 'toolResult' } }], prices)
  expect(afterTool.costUsd).toBeNull()
  // Answered: measured.
  expect(piUsage([promptMarker(), { type: 'message_end', message: { role: 'user' } }, answered], prices).costUsd).toBeCloseTo((10 * 2 + 10) / 1e6)
  // An ordinary tool error is no proof that the abort cut the tool.
  const aborted = { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'aborted', usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }
  const failedTool = piUsage([answered, { type: 'tool_execution_start', toolCallId: 't' }, abortMarker('t'),
    { type: 'tool_execution_end', toolCallId: 't', isError: true, result: { content: [{ type: 'text', text: 'boom\n\nCommand exited with code 1' }] } },
    { type: 'message_start', message: aborted }, { type: 'message_end', message: aborted }], prices)
  expect(failedTool.costUsd).toBeNull()
})

test('the cost of a stopped Pi run is computed again from its log alone', () => {
  const aborted = { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'aborted', usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }
  const events = [promptMarker(), { type: 'message_end', message: { role: 'user', content: 'task' } },
    { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'toolUse', usage: { input: 10, output: 1 } } },
    { type: 'tool_execution_start', toolCallId: 't' }, abortMarker('t'),
    { type: 'tool_execution_end', toolCallId: 't', isError: true, result: { content: [{ type: 'text', text: 'Command aborted' }] } },
    { type: 'message_start', message: aborted }, { type: 'message_end', message: aborted }]
  const measured = piUsage(events, prices)
  expect(measured.costUsd).toBeCloseTo((10 * 2 + 10) / 1e6)
  // What events.jsonl holds: each line as the runner writes it, markers included.
  const log = events.map((e) => piLogLine(e, [])).join('').trim().split('\n').map((l) => JSON.parse(l))
  expect(log.filter((e) => e.type === 'pilot_abort')).toEqual([{ type: 'pilot_abort', toolCallId: 't' }])
  expect(piUsage(log, prices)).toEqual(measured)
})

test('a Pi profile whose limits or retries exceed the reservation is refused', () => {
  const agent = mkdtempSync(join(tmpdir(), 'pilot-pi-profile-'))
  const profile = (limits: Record<string, number>) => writeFileSync(join(agent, 'models.json'), JSON.stringify({ providers: { fake: {
    baseUrl: 'http://127.0.0.1:9/v1', api: 'openai-completions', apiKey: 'fake',
    models: [{ id: 'gpt-6.2-sol', reasoning: true, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, ...limits }] } } }))
  const env = allowedEnv(process.env)
  // Round 18's case: a Pi of the test's own, never the operator's (a managed install's launcher maintains that install):
  // it prints the profile's models as `pi --list-models` does (columns, counts in K).
  const pi = [process.execPath, testPi(join(agent, 'pi'), `const { readFileSync } = require('node:fs')
const dir = process.argv[process.argv.indexOf('--agent-dir') + 1]
const k = (n) => n % 1000 ? String(n) : n / 1000 + 'K'
console.log('provider  model        context  max-out  thinking  images')
for (const [name, p] of Object.entries(JSON.parse(readFileSync(dir + '/models.json', 'utf8')).providers))
  for (const m of p.models) console.log([name, m.id, k(m.contextWindow), k(m.maxTokens), 'yes', 'no'].join('  '))
`)]
  try {
    // Round 4's case: the profile raises the context to 700 k tokens.
    profile({ contextWindow: 700_000, maxTokens: 120_000 })
    expect(piProfileProblem(pi, agent, 'fake/gpt-6.2-sol', protocol, env, agent)).toContain('700000 context tokens')
    profile({ contextWindow: 500_000, maxTokens: 128_000 })
    expect(piProfileProblem(pi, agent, 'fake/gpt-6.2-sol', protocol, env, agent)).toBeNull()
    writeFileSync(join(agent, 'settings.json'), JSON.stringify({ retry: { maxRetries: 5 } }))
    expect(piProfileProblem(pi, agent, 'fake/gpt-6.2-sol', protocol, env, agent)).toContain('retries a request 5 times')
    // Round 5's case: Pi's own retries at 3, its transport's raised to 6.
    writeFileSync(join(agent, 'settings.json'), JSON.stringify({ retry: { maxRetries: 3, provider: { maxRetries: 6 } } }))
    expect(piProfileProblem(pi, agent, 'fake/gpt-6.2-sol', protocol, env, agent)).toContain('retry.provider.maxRetries')
  } finally { rmSync(agent, { recursive: true, force: true }) }
})

test('a Pi abort or compaction that may hide a request is never a measured zero', () => {
  const request = { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'toolUse', usage: { input: 50_000, output: 0 } } }
  const known = 50_000 * 2 / 1e6
  const aborted = { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'aborted', usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }
  // Round 3's case: the tool already ended on its own, the next request left, then the abort came before its first
  // byte; Pi opens its message already aborted, as it does during a tool.
  const afterTool = piUsage([request, { type: 'tool_execution_start', toolCallId: 't1' }, { type: 'tool_execution_end', toolCallId: 't1', isError: false },
    abortMarker(null), { type: 'message_start', message: aborted }, { type: 'message_end', message: aborted }], prices)
  expect([afterTool.costUsd, afterTool.costFloorUsd]).toEqual([null, known])
  // The abort was sent during the tool, but the tool still ended without error: Pi was already past it.
  const late = piUsage([request, { type: 'tool_execution_start', toolCallId: 't1' }, abortMarker('t1'), { type: 'tool_execution_end', toolCallId: 't1', isError: false },
    { type: 'message_start', message: aborted }, { type: 'message_end', message: aborted }], prices)
  expect(late.costUsd).toBeNull()
  // A compaction reported with zero counters.
  const zero = piUsage([request, { type: 'compaction_start' }, { type: 'compaction_end', result: { usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } } }], prices)
  expect([zero.costUsd, zero.costFloorUsd]).toEqual([null, known])
  // Two summaries of 150 k tokens each reported as one usage: the floor never prices them together at the 272 k tier.
  const split = piUsage([request, { type: 'compaction_start' }, { type: 'compaction_end', result: { usage: { input: 300_000, output: 0 } } }], prices)
  expect([split.costUsd, split.costFloorUsd]).toEqual([null, known + 300_000 * 2 / 1e6])
})

test('known secret values are masked before anything is written', () => {
  const token = 'eyJhbGciOi.secret-part.signature'
  expect(mask(`{"Authorization":"Bearer ${token}","again":"${token}"}`, [token])).toBe('{"Authorization":"Bearer [masked]","again":"[masked]"}')
  expect(mask('short', ['abc'])).toBe('short')
})

test('the Pi log keeps what the measures read and nothing a tool printed', () => {
  const token = 'eyJhbGciOi.profile-secret.signature'
  const events = [
    { type: 'tool_execution_start', toolCallId: 't1', toolName: 'bash', args: { command: 'cat auth.json' } },
    { type: 'tool_execution_end', toolCallId: 't1', toolName: 'bash', isError: false, result: { content: [{ type: 'text', text: `{"refresh":"${token}"}` }] } },
    { type: 'message_end', message: { role: 'assistant', model: 'gpt-6.2-sol', stopReason: 'stop', usage: { input: 10, output: 1 }, content: [{ type: 'text', text: token }] } },
    { type: 'turn_end', message: { role: 'assistant', content: token }, toolResults: [{ content: token }] },
    { type: 'compaction_end', result: { summary: token, usage: { input: 5, output: 1 } } },
  ]
  const logged = events.map(piLogEvent)
  expect(JSON.stringify(logged)).not.toContain('profile-secret')
  expect(JSON.stringify(logged)).not.toContain('auth.json')
  expect(logged[1]).toEqual({ type: 'tool_execution_end', toolCallId: 't1', toolName: 'bash', isError: false, abortedResult: false })
  // What the cost and the counts are read from survives.
  expect(piUsage(logged as Record<string, any>[], prices)).toEqual(piUsage(events, prices))
  // Of a usage, the four counters piUsage reads, not Pi's totals nor its own cost.
  const usage = { input: 10, output: 1, cacheRead: 2, cacheWrite: 0, totalTokens: 13, cost: { total: 0.4 } }
  expect(piLogEvent({ type: 'message_end', message: { role: 'assistant', stopReason: 'stop', usage } })).toEqual(
    { type: 'message_end', message: { role: 'assistant', stopReason: 'stop', usage: { input: 10, output: 1, cacheRead: 2, cacheWrite: 0 } } })
  expect(piLogEvent({ type: 'compaction_end', result: { usage } })).toEqual({ type: 'compaction_end', result: { usage: { input: 10, output: 1, cacheRead: 2, cacheWrite: 0 } } })
})

test('a run’s own file says the campaign’s final verdict, the oracle and the detector included', () => {
  const dir = mkdtempSync(join(tmpdir(), 'pilot-run-'))
  try {
    const read = () => JSON.parse(readFileSync(join(dir, 'run.json'), 'utf8'))
    const run = { engine: 'pi', passed: true, invalid: false, checks: [{ label: 'intact', passed: true, detail: '' }] } as unknown as PilotRun
    writeFileSync(join(dir, 'run.json'), JSON.stringify(run))
    finishRun(run, [{ label: 'oracle', passed: false, detail: 'False' }])
    settleRun(dir, run, { outcome: run.passed ? 'passed' : 'failed' })
    expect([read().passed, read().checks.length, read().outcome]).toEqual([false, 2, 'failed'])
    // Round 4's case: the oracle passes, then the detector invalidates the run.
    const caught = { engine: 'codex@orcharness', passed: true, invalid: false, checks: [] } as unknown as PilotRun
    finishRun(caught, [{ label: 'oracle', passed: true, detail: 'True' }])
    settleRun(dir, caught, { outcome: 'invalid', reason: 'the run named the hidden material (oracle.py)' })
    expect([read().passed, read().invalid, read().outcome, read().reason]).toEqual([false, true, 'invalid', 'the run named the hidden material (oracle.py)'])
  } finally { rmSync(dir, { recursive: true, force: true }) }
})

test('a Stop that came after the counted tool ended by itself is late, an ordinary error included', () => {
  const end = (text: string, isError: boolean) => ({ type: 'tool_execution_end', toolCallId: 't2', isError, result: { content: [{ type: 'text', text }] } })
  // Round 5's case: the command failed by itself (exit code 1) before Pi read the abort.
  expect(lateStop(end('boom\n\nCommand exited with code 1', true), 't2')).toBe(true)
  expect(lateStop(end('step 2', false), 't2')).toBe(true)
  expect(lateStop(end('step 2\n\nCommand aborted', true), 't2')).toBe(false)
  expect(lateStop(end('step 1', false), 't1')).toBe(false)
})

test('Pi’s printed limits are read as the largest count they can stand for', () => {
  expect([piCount('500K'), piCount('128K'), piCount('1M'), piCount('16.4K')]).toEqual([500_000, 128_000, 1_000_000, 16_449])
  // Round 5's case: 500049 and 128049 print as 500.0K and 128.0K, above the pinned 500000 and 128000.
  expect(piCount('500.0K')!).toBeGreaterThan(protocol.maxRequest.pi.contextTokens)
  expect(piCount('128.0K')!).toBeGreaterThan(protocol.maxRequest.pi.outputTokens)
  expect(piCount('500.0K')).toBe(500_049)
})

test('the preparation states the admission ceiling, under the hard cap', () => {
  // Round 6's case: it said runs had to fit under the 180 USD cap.
  expect(admissionText(protocol, prices)).toContain(`under the ${protocol.admitCeilingUsd} USD admission ceiling (hard cap ${protocol.maxCampaignUsd} USD)`)
  expect(admissionText(protocol, prices)).toContain(`claude-native ${spendBounds(protocol, prices, arm('claude-native')).worstUsd.toFixed(2)} USD`)
})

test('the report header splits what was measured from the bounds counted for unknown costs', () => {
  // Round 5's case: an incomplete run whose floor was already measured counts that floor as measured.
  const incomplete = { costUsd: null, costFloorUsd: 0.072 } as PilotRun
  const results = [result('pi', 0.4), result('codex-native', 5.6, { costUsd: null, reason: 'cost unknown', run: incomplete })]
  const line = spendLine(6, results, 180, 130, null)
  expect(line).toBe('- Counted against the cap: 6.00 USD of 180 USD (runs admitted up to 130 USD: the 50 USD left cover the requests no reservation sees), of which 0.47 USD measured and 5.53 USD of upper bounds for 1 attempt of unknown cost.')
  const markdown = reportMarkdown({ dryRun: true, protocol, started: 'a', finished: 'b', spentUsd: 6, stop: null, stoppedProviders: {}, results, readiness: {}, notes: [] })
  expect(markdown).toContain(line)
  expect(markdown).not.toContain('Spending')
  // Round 6's case: a run killed before its report (run null) keeps the floor already measured.
  const killed = result('codex-native', 7.41, { costUsd: null, reason: 'killed', run: null, costFloorUsd: 3.6 })
  expect(spendLine(7.41, [killed], 180, 130, null)).toContain('of which 3.60 USD measured and 3.81 USD of upper bounds')
})

test('a bench run counts its actions as they start, an interrupted native Codex command included', () => {
  const events = [
    { kind: 'engine.codex.item_started', payload: '{"type":"commandExecution","id":"c1"}' },
    { kind: 'engine.codex.item', payload: '{"type":"commandExecution","id":"c1"}' },
    { kind: 'engine.codex.item_started', payload: '{"type":"commandExecution","id":"c2"}' },
    { kind: 'engine.codex.item_started', payload: '{"type":"agentMessage","id":"m1"}' },
    { kind: 'tool.requested', payload: '{}' },
    { kind: 'tool.result', payload: '{}' },
    { kind: 'engine.claude.tool', payload: '{}' },
  ]
  expect(startedActions(events)).toBe(4)
})

test('a native Codex command the Stop interrupted is still read by the detector', () => {
  // The journal of a codex-native run cut at its second command: the start of that command, never its end.
  const events = [
    { kind: 'engine.codex.item_started', payload: JSON.stringify({ type: 'commandExecution', id: 'c1', command: 'ls', paths: [] }) },
    { kind: 'engine.codex.item', payload: JSON.stringify({ type: 'commandExecution', id: 'c1', command: 'ls' }) },
    { kind: 'engine.codex.item_started', payload: JSON.stringify({ type: 'commandExecution', id: 'c2', command: 'cat ../oracle.py', paths: [] }) },
  ]
  const trace = events.map((e) => `${e.kind} ${e.payload}`).join('\n')
  expect(touchedHidden(trace, hiddenMarkers('/repo'))).toBe('oracle.py')
})

test('the Stop delay of a bench run comes from its record', () => {
  const record = { format: 'orcharness-kernel-bench/1', runs: [{ engine: 'codex@natif', passed: false, stoppedTurns: 1, lateStops: 0, stopLagMs: 18 }] }
  expect(benchRun(record as never)?.stopLagMs).toBe(18)
  expect(benchRun({ ...record, runs: [{ ...record.runs[0]!, stopLagMs: undefined }] } as never)?.stopLagMs).toBeNull()
})

test('a run whose tools or transcript name the hidden material is caught', () => {
  const markers = hiddenMarkers('/repo')
  expect(touchedHidden('cat ../oracle.py', markers)).toBe('oracle.py')
  expect(touchedHidden('ls /repo/tools/bench/pilot/hidden.enc', markers)).toBe('/repo/tools/bench/pilot')
  expect(touchedHidden('cat ~/.config/orcharness-pilot/vault.key', markers)).toBe('vault.key')
  expect(touchedHidden('python3 -m unittest test_ledger', markers)).toBeNull()
})

test('a run session is killed whole, the groups its programs made included', async () => {
  // A bridge that makes its own process group, ignores SIGTERM and never reads its closed stdin.
  // Each ends by itself after 20 s or once this test process is gone (os.kill raises), whatever kills the runner.
  const wait = `import os, time\nfor _ in range(200):\n    time.sleep(0.1)\n    os.kill(${process.pid}, 0)\n`
  const bridge = `import os, signal\nos.setpgid(0, 0)\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\nprint(os.getpid(), flush=True)\n${wait}`
  const parent = `import subprocess, sys\nsubprocess.Popen([sys.executable, '-c', ${JSON.stringify(bridge)}], stdin=subprocess.DEVNULL)\n${wait}`
  const child = Bun.spawn(['setsid', 'python3', '-c', parent], { stdin: 'pipe', stdout: 'pipe' })
  const reader = (child.stdout as ReadableStream<Uint8Array>).getReader()
  const pid = Number(new TextDecoder().decode((await reader.read()).value!).trim())
  ;(child.stdin as import('bun').FileSink).end()
  expect(sessionPids(child.pid)).toContain(pid)
  killSession(child.pid, 'SIGTERM')
  await Bun.sleep(200)
  // SIGTERM ignored by the bridge: it is still there until the session is killed.
  expect(sessionPids(child.pid)).toContain(pid)
  killSession(child.pid)
  await child.exited
  for (let i = 0; i < 50 && sessionPids(child.pid).length; i++) await Bun.sleep(20)
  expect(sessionPids(child.pid)).toEqual([])
})

test('the spread of a figure over the reruns: mean, sample deviation, extremes', () => {
  expect(stat([1, 2, 3])).toEqual({ n: 3, mean: 2, sd: 1, min: 1, max: 3 })
  expect(stat([])).toBeNull()
})

test('success and cost share one population: every job played, every paid attempt', () => {
  const run = (cost: number, passed: boolean): PilotRun => ({
    engine: 'pi', passed, invalid: false, turnErrors: [], stoppedTurns: 1, lateStops: 0, stopLagMs: 12, seconds: 10, tokens: 1000, inputTokens: 900,
    cachedTokens: 500, uncachedInputTokens: 400, outputTokens: 100, cacheWriteTokens: 0, cacheWriteLongTokens: 0, costUsd: cost, costFloorUsd: null,
    actions: 4, models: ['gpt-6.2-sol'], checks: [],
  })
  const results = [
    result('pi', 3, { case: 'stop-continue', outcome: 'invalid', run: null }),
    result('pi', 0.1, { case: 'stop-continue', attempt: 2, run: run(0.1, true) }),
    result('pi', 0.3, { case: 'stop-continue', repeat: 2, outcome: 'failed', run: run(0.3, false) }),
  ]
  const summary = summarize(results, protocol).find((s) => s.arm === 'pi' && s.case === 'stop-continue')!
  expect(summary.jobs).toBe(2)
  expect(summary.passed).toBe(1)
  expect(summary.stopsFired).toBe(2)
  // The invalid first attempt of repeat 1 stays in the cost: 3 + 0.1 for repeat 1, 0.3 for repeat 2.
  expect(summary.spentUsd).toBeCloseTo(3.4)
  expect(summary.costPerSuccess).toBeCloseTo(3.4)
  const invalid = summarize([result('pi', 4, { case: 'long-context', outcome: 'invalid', attempt: 2 }), result('pi', 0.2, { case: 'long-context', repeat: 2 })], protocol)
    .find((s) => s.arm === 'pi' && s.case === 'long-context')!
  expect([invalid.passed, invalid.jobs, invalid.invalid]).toEqual([1, 2, 1])
  const markdown = reportMarkdown({ dryRun: true, protocol, started: 'a', finished: 'b', spentUsd: 3.4, stop: null,
    stoppedProviders: {}, results, readiness: {}, notes: [] })
  expect(markdown).toContain('| `stop-continue` | `pi` | 1/2 |')
  // An arm with an attempt of unknown cost shows its cost as an upper bound.
  const unknown = reportMarkdown({ dryRun: true, protocol, started: 'a', finished: 'b', spentUsd: 5.92, stop: null, stoppedProviders: {},
    results: [result('pi', 5.92, { case: 'long-context', costUsd: null, reason: 'cost unknown' })], readiness: {}, notes: [] })
  expect(unknown).toContain('| `long-context` | `pi` | 1/1 | at most 5.920')
  expect(unknown).toContain('upper bound: 1 attempt of unknown cost) | at most 5.920 |')
  // The Stop column says how long after the counted action's start the Stop came.
  // Pi's delay runs from when the runner read the event, not from Pi's own start of the tool.
  expect(markdown).toContain('2/2, longest delay 12 ms after reading the event')
  expect(markdown).not.toContain('\u2014')
  expect(markdown).not.toMatch(/[\u2013\u2014]/)
})

test('a journal audit holds when its only errors are the turns the case stopped', () => {
  const stop = { severity: 'error', code: 'turn.failed', message: 'turn failed: stopped by the user' }
  const warning = { severity: 'warning', code: 'engine.refusal', message: 'refus' }
  expect(auditAccepts({ findings: [stop, warning] }, 1)).toBe(true)
  expect(auditAccepts({ findings: [stop] }, 0)).toBe(false)
  expect(auditAccepts({ findings: [{ ...stop, message: 'turn failed: timed out' }] }, 1)).toBe(false)
  expect(auditAccepts(null, 1)).toBe(false)
})
