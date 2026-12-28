import { constants, Database, SQLiteError } from 'bun:sqlite'
import { lstatSync, realpathSync, statSync } from 'node:fs'
import { pathToFileURL } from 'node:url'

type Row = { seq: number; task_id: string; turn: number | null; kind: string; payload: string }
type Fields = Record<string, unknown>
type Job = { cell: number | undefined; waited: boolean; completedWait: boolean; durationMs?: number }
type Task = {
  cells: number
  active: { seq: number; turn: number | null; toolId: unknown } | undefined
  pendingWait: Job | undefined
  jobs: Map<string, Job>
  cards: number
  jobCards: number
  notices: number
}

const finishedStatuses = new Set([
  'succeeded', 'failed', 'launch_failed', 'timed_out', 'interrupted', 'cancelled',
  'memory_limit', 'cpu_limit',
])

function object(value: unknown): Fields | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value) ? value as Fields : undefined
}

function durations(jobs: Job[]) {
  const values = jobs.flatMap(job => job.durationMs === undefined ? [] : [job.durationMs]).sort((a, b) => a - b)
  const middle = Math.floor(values.length / 2)
  const median = values.length === 0 ? null
    : values.length % 2 === 0 ? (values[middle - 1] + values[middle]) / 2 : values[middle]
  return {
    count: values.length,
    min: values[0] ?? null,
    median,
    max: values.at(-1) ?? null,
    total: values.reduce((sum, value) => sum + value, 0),
  }
}

function fields(row: Row): Fields {
  try {
    return object(JSON.parse(row.payload)) ?? {}
  } catch {
    throw new Error(`Invalid journal payload at event ${row.seq}`)
  }
}

function collect(rows: Iterable<Row>) {
  const tasks = new Map<string, Task>()
  for (const row of rows) {
    const payload = fields(row)
    let task = tasks.get(row.task_id)
    if (!task) {
      task = { cells: 0, active: undefined, pendingWait: undefined, jobs: new Map(), cards: 0, jobCards: 0, notices: 0 }
      tasks.set(row.task_id, task)
    }
    const active = task.active?.turn === row.turn ? task.active : undefined
    switch (row.kind) {
      case 'turn.started':
      case 'turn.finished':
      case 'turn.failed':
      case 'turn.interrupted':
        task.active = undefined
        task.pendingWait = undefined
        break
      case 'kernel.exec':
        task.cells++
        task.active = { seq: row.seq, turn: row.turn, toolId: payload.toolId }
        task.pendingWait = undefined
        break
      case 'kernel.result':
        if (active && (active.toolId === undefined || payload.toolId === undefined || active.toolId === payload.toolId)) {
          task.active = undefined
          task.pendingWait = undefined
        }
        break
      case 'kernel.job_started':
        if (typeof payload.id === 'string' && !task.jobs.has(payload.id)) {
          task.jobs.set(payload.id, { cell: active?.seq, waited: false, completedWait: false })
        }
        break
      case 'kernel.job_finished': {
        const job = typeof payload.id === 'string' ? task.jobs.get(payload.id) : undefined
        if (job && typeof payload.durationMs === 'number' && Number.isFinite(payload.durationMs) && payload.durationMs >= 0) {
          job.durationMs = payload.durationMs
        }
        break
      }
      case 'host.call': {
        task.pendingWait = undefined
        const id = object(payload.params)?.id
        if (active && payload.method === 'rlm.job_wait' && typeof id === 'string') {
          const job = task.jobs.get(id)
          if (job?.cell === active.seq) {
            job.waited = true
            task.pendingWait = job
          }
        }
        break
      }
      case 'host.result': {
        if (payload.method !== 'rlm.job_wait') break
        const result = object(payload.summary) ?? object(payload.result)
        const status = result?.status
        if (active && task.pendingWait && payload.ok === true
          && (result?.id === undefined || (typeof result.id === 'string' && task.jobs.get(result.id) === task.pendingWait))
          && typeof status === 'string' && finishedStatuses.has(status)) {
          task.pendingWait.completedWait = true
        }
        task.pendingWait = undefined
        break
      }
      case 'permission.card':
        task.cards++
        if (payload.name === 'rlm.job_start' || payload.key === 'host:rlm.job_start') task.jobCards++
        break
      case 'kernel.jobs_noticed':
        task.notices++
        break
    }
  }
  return [...tasks].map(([taskId, task]) => {
    const jobs = [...task.jobs.values()]
    const waited = jobs.filter(job => job.waited)
    const completed = jobs.filter(job => job.completedWait)
    const containing = (set: Job[]) => new Set(set.flatMap(job => job.cell === undefined ? [] : [job.cell])).size
    return {
      taskId,
      cells: task.cells,
      cellsWithStarts: containing(jobs),
      cellsWithSameCellWait: containing(waited),
      jobsStarted: jobs.length,
      startsWithoutKnownCell: jobs.filter(job => job.cell === undefined).length,
      sameCellWaited: waited.length,
      sameCellWaitedShare: jobs.length === 0 ? null : waited.length / jobs.length,
      sameCellWaitConfirmed: completed.length,
      jobDurationMs: durations(jobs),
      sameCellWaitedDurationMs: durations(waited),
      permissionCards: task.cards,
      jobStartCards: task.jobCards,
      completionNotices: task.notices,
    }
  })
}

function readJobs(db: Database) {
  try {
    const rows = db.query<Row, []>(`
      SELECT seq, task_id, turn, kind, payload FROM events
      WHERE kind IN ('turn.started','turn.finished','turn.failed','turn.interrupted',
        'kernel.exec','kernel.result','kernel.job_started','kernel.job_finished','kernel.jobs_noticed',
        'host.call','host.result','permission.card')
      ORDER BY seq`).iterate()
    return collect(rows)
  } finally {
    db.close()
  }
}

// A live journal must go through SQLite's locking and WAL, including when opened through a symlink.
function standaloneVersion(path: string) {
  const file = statSync(path, { bigint: true })
  // Another hard link can have a live WAL next to its own name.
  if (!file.isFile() || file.nlink !== 1n) return
  if (['-wal', '-shm', '-journal'].some(s => lstatSync(path + s, { throwIfNoEntry: false }))) return
  return [file.dev, file.ino, file.size, file.mtimeNs, file.ctimeNs].join(':')
}

/** Only reads the SQLite journal, and returns counts and durations instead of command or prompt text. */
export function measureJobs(path: string) {
  const file = realpathSync(path)
  try {
    return readJobs(new Database(file, { readonly: true }))
  } catch (error) {
    // macOS SQLite can refuse a closed WAL database when its empty sidecars are gone.
    if (!(error instanceof SQLiteError) || error.code !== 'SQLITE_CANTOPEN') throw error
    const before = standaloneVersion(file)
    if (!before) throw error
    const url = pathToFileURL(file)
    url.searchParams.set('immutable', '1')
    const report = readJobs(new Database(url.href, constants.SQLITE_OPEN_READONLY | constants.SQLITE_OPEN_URI))
    if (standaloneVersion(file) !== before) throw new Error('Journal changed while reading it. Retry the report.')
    return report
  }
}

if (import.meta.main) {
  const journals = process.argv.slice(2)
  if (journals.length === 0) throw new Error('Usage: bun tools/bench/scripts/jobs-report.ts <journal.sqlite3> [...]')
  console.log(JSON.stringify(journals.map(journal => ({ journal, tasks: measureJobs(journal) })), null, 2))
}
