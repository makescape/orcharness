// The pilot campaign's ledger on disk (`ledger.jsonl`): created once with the campaign, appended to, never rewritten
// nor created again. Tested in pilot-rules.test.ts; the rules that read it are `readLedger` and `launches`.
import { closeSync, constants, existsSync, fstatSync, fsyncSync, openSync, readFileSync, readSync, renameSync, unlinkSync, writeSync } from 'node:fs'
import { join } from 'node:path'
import { launches, readLedger, readSessions, type LedgerEntry, type PilotResult } from './pilot-rules'

export const ledgerFile = (data: string) => join(data, 'ledger.jsonl')

/** Makes a file's content, or a folder's entries, durable. */
export function syncPath(path: string) {
  const fd = openSync(path, 'r')
  try { fsyncSync(fd) } finally { closeSync(fd) }
}

/** The empty ledger of a new campaign, durable with its folder entry before anything else of the campaign is. */
export function createLedger(data: string) {
  const fd = openSync(ledgerFile(data), 'wx', 0o600)
  try { fsyncSync(fd) } finally { closeSync(fd) }
  syncPath(data)
}

/** One line appended, synced with its folder. The ledger is opened without creating it: a ledger gone during the
 * campaign stops the runner instead of starting again from zero. A last line a crash left without its line feed is
 * closed first, so the new one stays a line of its own. */
export function appendLedger(data: string, entry: LedgerEntry) {
  let fd: number
  try { fd = openSync(ledgerFile(data), constants.O_WRONLY | constants.O_APPEND) } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
    throw new Error(`${ledgerFile(data)} a disparu pendant la campagne : sa dépense est inconnue, le runner s’arrête. Ne pas reprendre cette campagne.`)
  }
  try {
    const size = fstatSync(fd).size
    let open = false
    if (size > 0) {
      const last = Buffer.alloc(1)
      const reader = openSync(ledgerFile(data), 'r')
      try { readSync(reader, last, 0, 1, size - 1) } finally { closeSync(reader) }
      open = last[0] !== 0x0a
    }
    writeSync(fd, `${open ? '\n' : ''}${JSON.stringify({ ...entry, at: new Date().toISOString() })}\n`)
    fsyncSync(fd)
  } finally { closeSync(fd) }
  syncPath(data)
}

/** The ledger as `readLedger` reads it. A campaign without its ledger does not go on: nothing about it counts as zero. */
export function book(data: string) {
  if (!existsSync(ledgerFile(data))) throw new Error(`${ledgerFile(data)} absent : sans son registre, la dépense de cette campagne est inconnue. Ne pas la reprendre.`)
  return readLedger(readFileSync(ledgerFile(data), 'utf8'))
}

/** The result of a launch the runner lost: charged as the ledger says, with what its settlement measured, played
 * again. Its attempt is its place among the job's reservations in the ledger. */
export function lostResult(entries: LedgerEntry[], entry: LedgerEntry, reason: string, dir: string): PilotResult {
  const attempt = launches(entries, entry).findIndex((e) => e.id === entry.id) + 1
  return { case: entry.case, arm: entry.arm, repeat: entry.repeat, id: entry.id, attempt, outcome: 'invalid', reason, costUsd: entry.costUsd ?? null,
    chargedUsd: entry.usd, costFloorUsd: entry.costFloorUsd ?? null, dir, run: null }
}

/** The settled launches whose result never reached campaign.json: one each, at its first settlement, the one the
 * ledger's total counts. */
export function settledWithoutResult(entries: LedgerEntry[], results: PilotResult[]): LedgerEntry[] {
  const first = new Map<string, LedgerEntry>()
  for (const e of entries) if (e.kind === 'settle' && !first.has(e.id)) first.set(e.id, e)
  return [...first.values()].filter((e) => !results.some((r) => r.id === e.id))
}

/** The results the ledger settled that campaign.json does not hold (`settledWithoutResult`), rebuilt with what their
 * settlement kept: a manual resume's reason and renamed folder, else a result lost after its settlement. */
export const rebuildLost = (entries: LedgerEntry[], results: PilotResult[]) =>
  settledWithoutResult(entries, results).map((e) => lostResult(entries, e, e.reason ?? 'result lost after its settlement', e.dir ?? ''))

/** The folder of launch `entry` (`runs/<repeat>-<case>-<arm>-a<attempt>`), as the runner names it: its attempt is its
 * place among the job's reservations in the ledger. */
export const launchDir = (data: string, entries: LedgerEntry[], entry: LedgerEntry) =>
  join(data, 'runs', `${entry.repeat}-${entry.case}-${entry.arm}-a${launches(entries, entry).findIndex((e) => e.id === entry.id) + 1}`)

/** Where an open launch's folder is now: its own name, or the `-interrupted` one a resume stopped after renaming it
 * (before its settlement) gave it. */
function lostDir(data: string, entries: LedgerEntry[], entry: LedgerEntry) {
  const dir = launchDir(data, entries, entry)
  return !existsSync(dir) && existsSync(`${dir}-interrupted`) ? `${dir}-interrupted` : dir
}

/** What a resume does with the reservations the ledger holds open (launches a runner lost: it died without its signal
 * handler, and their engines may still run). Without `enginesChecked` it refuses, naming each launch, its folder and
 * the sessions it recorded, and how to check by hand that none runs. With it (the operator checked), each is settled
 * at its whole reservation, its folder marked interrupted, and returned as an interrupted result: nothing measured,
 * all of it counted as a bound. */
export async function settleLost(data: string, enginesChecked: boolean): Promise<PilotResult[]> {
  const { entries, open } = book(data)
  if (!open.length) return []
  if (!enginesChecked) {
    // Every launch is listed, whatever its record holds: a record cut or unreadable is named, not fatal.
    const warnings: string[] = []
    const listed = open.map((e) => {
      const dir = lostDir(data, entries, e)
      let sids: number[] = []
      try {
        const read = readSessions(dir)
        sids = read.records.map((s) => s.sid)
        if (read.incomplete) warnings.push(`Attention : ${join(dir, 'sessions.jsonl')} a une ligne illisible (coupée par l’arrêt ?), une session peut manquer à la liste.`)
      } catch (error) { warnings.push(`Attention : ${(error as Error).message}`) }
      return `- ${e.arm} · ${e.case} · relance ${e.repeat} : ${dir}${sids.length ? ` (sessions ${sids.join(', ')})` : ''}`
    })
    throw new Error([`La campagne ${data} a ${open.length} passage(s) lancé(s) qu’aucun règlement ne clôt : le runner s’est arrêté pendant leur passage, leur moteur peut encore tourner.`, ...listed, ...warnings,
      'Vérifier qu’aucun moteur ne tourne encore, par exemple avec pgrep -af "termorcharness|claude|codex|pi" et ps -s <session> pour chaque session listée, arrêter ce qui reste,',
      `puis relancer avec --resume ${data} --engines-checked : chaque passage listé sera compté à sa réservation entière (borne haute) et marqué interrompu.`].join('\n'))
  }
  const lost: PilotResult[] = []
  for (const e of open) {
    const dir = lostDir(data, entries, e)
    const kept = dir.endsWith('-interrupted') ? dir : existsSync(dir) ? `${dir}-interrupted` : ''
    if (kept && kept !== dir) renameSync(dir, kept)
    const settle: LedgerEntry = { id: e.id, kind: 'settle', usd: e.usd, case: e.case, arm: e.arm, repeat: e.repeat,
      reason: 'interrupted: the runner stopped during the run; settled at its reservation once the operator checked no engine ran', dir: kept }
    appendLedger(data, settle)
    lost.push(lostResult(entries, settle, settle.reason!, kept))
  }
  return lost
}

/** One runner per campaign: `runner.lock`, created exclusively; the function returned removes it. A lock left by a
 * runner that died is the operator's to remove, once no runner plays the campaign: never this one. */
export function lockCampaign(data: string): () => void {
  const file = join(data, 'runner.lock')
  let fd: number
  try { fd = openSync(file, 'wx', 0o600) } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
    throw new Error(`${file} exists (${readFileSync(file, 'utf8').trim()}): another runner plays this campaign, or one died. Check that no pilot.ts runs on it, then remove the file yourself.`)
  }
  try { writeSync(fd, `${JSON.stringify({ pid: process.pid, started: new Date().toISOString() })}\n`); fsyncSync(fd) } finally { closeSync(fd) }
  syncPath(data)
  let held = true
  return () => { if (held) { held = false; unlinkSync(file); syncPath(data) } }
}

/** The first thing a resume does, before anything that can fail: lock its campaign, then deal with the launches the
 * ledger holds open (`settleLost`). The lock is released if it refuses. */
export async function beginResume(data: string, enginesChecked: boolean): Promise<{ release: () => void; lost: PilotResult[] }> {
  const release = lockCampaign(data)
  try { return { release, lost: await settleLost(data, enginesChecked) } } catch (error) { release(); throw error }
}
