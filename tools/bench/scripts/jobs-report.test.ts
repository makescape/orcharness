import { Database } from 'bun:sqlite'
import { expect, test } from 'bun:test'
import { mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { measureJobs } from './jobs-report'

test('historical inline code and job replies count without reading their content into the report', () => {
  const dir = mkdtempSync(join(tmpdir(), 'orcharness-jobs-report-'))
  const journal = join(dir, 'journal.sqlite3')
  try {
    const db = new Database(journal)
    db.exec('CREATE TABLE events(seq INTEGER PRIMARY KEY, ts_ms INTEGER NOT NULL, task_id TEXT NOT NULL, turn INTEGER, kind TEXT NOT NULL, payload TEXT NOT NULL)')
    const insert = db.query('INSERT INTO events(ts_ms, task_id, turn, kind, payload) VALUES (0, ?, ?, ?, ?)')
    const event = (kind: string, value: unknown, task = 'historical', turn = 1) => insert.run(task, turn, kind, JSON.stringify(value))
    event('kernel.exec', { toolId: 'old', code: 'fixture-content-absent-from-report' })
    event('permission.card', { name: 'rlm.job_start' })
    event('permission.card', { key: 'host:rlm.job_start' })
    event('permission.card', { name: 'run_code' })
    event('kernel.job_started', { id: 'one' })
    event('kernel.job_started', { id: 'two' })
    event('host.call', { method: 'rlm.job_wait', params: { id: 'one' } })
    event('kernel.job_finished', { id: 'one', durationMs: 100 })
    event('host.result', { method: 'rlm.job_wait', ok: true, result: { id: 'one', status: 'succeeded' } })
    event('host.call', { method: 'rlm.job_wait', params: { id: 'two' } })
    event('host.result', { method: 'rlm.job_wait', ok: true, summary: { id: 'two', status: 'running' } })
    event('kernel.result', { toolId: 'old' })
    event('kernel.exec', { toolId: 'next', requestSeq: 13 }, 'historical', 2)
    event('host.call', { method: 'rlm.job_wait', params: { id: 'two' } }, 'historical', 2)
    event('kernel.job_finished', { id: 'two', durationMs: 300 })
    event('host.result', { method: 'rlm.job_wait', ok: true, summary: { id: 'two', status: 'succeeded' } }, 'historical', 2)
    event('kernel.result', { toolId: 'next' }, 'historical', 2)
    event('kernel.jobs_noticed', { ids: ['two'] })
    event('kernel.job_started', { id: 'one' }, 'partial')
    db.close()

    const before = readFileSync(journal)
    const files = readdirSync(dir).sort()
    const result = measureJobs(journal)
    expect(readFileSync(journal)).toEqual(before)
    expect(readdirSync(dir).sort()).toEqual(files)
    expect(result).toHaveLength(2)
    expect(result[0]).toMatchObject({
      taskId: 'historical', cells: 2, cellsWithStarts: 1, cellsWithSameCellWait: 1, jobsStarted: 2,
      startsWithoutKnownCell: 0, sameCellWaited: 2, sameCellWaitedShare: 1, sameCellWaitConfirmed: 1,
      jobDurationMs: { count: 2, min: 100, median: 200, max: 300, total: 400 },
      sameCellWaitedDurationMs: { count: 2, min: 100, median: 200, max: 300, total: 400 },
      permissionCards: 3, jobStartCards: 2, completionNotices: 1,
    })
    expect(result[1]).toMatchObject({
      taskId: 'partial', startsWithoutKnownCell: 1, sameCellWaited: 0,
      jobDurationMs: { count: 0, min: null, median: null, max: null, total: 0 },
    })
    expect(JSON.stringify(result)).not.toContain('fixture-content-absent-from-report')

    const damaged = new Database(journal)
    damaged.query('UPDATE events SET payload = ? WHERE seq = 1').run('fixture-unreadable-payload')
    damaged.close()
    expect(() => measureJobs(journal)).toThrow('Invalid journal payload at event 1')
  } finally {
    rmSync(dir, { recursive: true })
  }
})
