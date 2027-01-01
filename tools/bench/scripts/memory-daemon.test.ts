import { expect, test } from 'bun:test'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Daemon, PATH_DIFF } from './memory-daemon'

test('a silent daemon cannot outlive the shared RPC and shutdown deadline', async () => {
  const start = performance.now()
  const daemon = new Daemon(['sh', '-c', 'trap "" TERM; exec sleep 10'], {}, '/dev/null', start + 150)
  try {
    await expect(daemon.call('subscribe')).rejects.toThrow('subscribe timed out')
    await expect(daemon.call('harness_start')).rejects.toThrow('harness_start timed out')
    const cleanup = performance.now() + 100
    await expect(daemon.call('harness_stop', {}, cleanup)).rejects.toThrow('harness_stop timed out')
    await expect(daemon.call('harness_journal', {}, cleanup)).rejects.toThrow('harness_journal timed out')
  } finally { await daemon.close() }
  await daemon.ended
  expect(performance.now() - start).toBeLessThan(2_000)
})

test('a timed-out Bash turn records usage before the journal is read', async () => {
  const script = `
    const journal = []
    for await (const line of console) {
      const { id, method } = JSON.parse(line)
      if (method === 'harness_stop') setTimeout(() => {
        journal.push({ kind: 'budget.usage', payload: { models: [{ input: 12 }] } })
        console.log(JSON.stringify({ event: { state: 'idle' } }))
        console.log(JSON.stringify({ id, result: true }))
      }, 3_000)
      if (method === 'harness_journal') console.log(JSON.stringify({ id, result: journal }))
    }`
  const daemon = new Daemon([process.execPath, '-e', script], {}, '/dev/null', performance.now())
  try {
    const settled = new Promise<void>((resolve) => {
      daemon.onEvent = (event) => { if (event.state === 'idle') resolve() }
    })
    const session = { harness: 'bash', dir: '.', timeoutMs: 300_000 } as const
    const { journal, error } = await daemon.finish(session, 'task', settled, 'timeout')
    expect(journal[0]?.payload.models[0].input).toBe(12)
    expect(error).toBe('timeout')
  } finally { await daemon.close() }
})

test('a timed-out Kernel turn records usage after Stop acknowledges it', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'memory-stop-'))
  await mkdir(join(dir, 'kernel'))
  const script = `
    import { Database } from 'bun:sqlite'
    const db = new Database(process.env.JOURNAL)
    db.run('CREATE TABLE events (seq INTEGER, task_id TEXT, kind TEXT, payload TEXT)')
    for await (const line of console) {
      const { id, method } = JSON.parse(line)
      if (method !== 'harness_stop') continue
      console.log(JSON.stringify({ id, result: true }))
      await Bun.sleep(1_500)
      db.run("INSERT INTO events VALUES (1, 'task', 'budget.usage', ?)", JSON.stringify({ models: [{ input: 12 }] }))
      console.log(JSON.stringify({ event: { state: 'idle' } }))
    }`
  const env = { JOURNAL: join(dir, 'kernel/journal.sqlite3') }
  const daemon = new Daemon([process.execPath, '-e', script], env, '/dev/null', performance.now())
  try {
    const settled = new Promise<void>((resolve) => {
      daemon.onEvent = (event) => { if (event.state === 'idle') resolve() }
    })
    const session = { harness: 'kernel', dir, timeoutMs: 300_000 } as const
    const { journal, error } = await daemon.finish(session, 'task', settled, 'timeout')
    expect(journal[0]?.payload.models[0].input).toBe(12)
    expect(error).toBe('timeout')
  } finally {
    await daemon.close()
    await rm(dir, { recursive: true, force: true })
  }
})

test('Bash still journals usage when the companion Kernel exits', async () => {
  const script = `read stop; echo '{"id":1,"result":true}'; echo '{"event":{"state":"idle"}}'
    read journal; echo '{"id":2,"result":[{"kind":"budget.usage","payload":{"models":[{"input":12}]}}]}'`
  const deadline = performance.now() + 3_000
  const bash = new Daemon(['sh', '-c', script], {}, '/dev/null', deadline)
  const kernel = new Daemon(['sh', '-c', 'exit 1'], {}, '/dev/null', deadline)
  try {
    const settled = new Promise<void>((resolve) => {
      bash.onEvent = (event) => { if (event.state === 'idle') resolve() }
    })
    const session = { harness: 'bash', dir: '.', timeoutMs: 3_000 } as const
    const result = await Promise.race([kernel.ended, bash.ended])
    const { journal, error } = await bash.finish(session, 'task', settled, result)
    expect(journal[0]?.payload.models[0].input).toBe(12)
    expect(error).toBe(result.message)
    expect(error).toContain('daemon output ended')
  } finally { await Promise.all([bash.close(), kernel.close()]) }
})

test('a late reply cannot answer the next call during cleanup', async () => {
  const script = `read first; read second; echo '{"id":1,"result":"late"}'; echo '{"id":2,"result":"journal"}'`
  const daemon = new Daemon(['sh', '-c', script], {}, '/dev/null', performance.now() + 1_000)
  try {
    await expect(daemon.call('harness_stop', {}, performance.now() + 100)).rejects.toThrow('timed out')
    expect(await daemon.call('harness_journal')).toBe('journal')
  } finally { await daemon.close() }
})

test('broken daemon output rejects pending calls and later ones', async () => {
  for (const [reply, reason] of [['echo malformed', 'JSON'], ['exit', 'ended']] as const) {
    const daemon = new Daemon(['sh', '-c', `read first; read second; ${reply}`], {}, '/dev/null', performance.now() + 3_000)
    try {
      const calls = [daemon.call('subscribe'), daemon.call('harness_start')]
      for (const result of await Promise.allSettled(calls)) {
        expect(result.status).toBe('rejected')
        if (result.status === 'rejected') expect(result.reason.message).toContain(reason)
      }
      await expect(daemon.call('harness_stop')).rejects.toThrow(reason)
      const session = { harness: 'kernel', dir: '.', timeoutMs: 3_000 } as const
      await expect(daemon.finish(session, 'task', Promise.resolve(), await daemon.ended)).rejects.toThrow(reason)
    } finally { await daemon.close() }
  }
})

test('the path comparison includes the protected source of a renamed test', async () => {
  const cwd = await mkdtemp(join(tmpdir(), 'memory-rename-'))
  try {
    await mkdir(join(cwd, 'before'))
    await mkdir(join(cwd, 'after'))
    await Bun.write(join(cwd, 'before/test_invoice.py'), 'assert True\n')
    await Bun.write(join(cwd, 'after/test_other.py'), 'assert True\n')
    const paths = (flags: string[]) => {
      const diff = Bun.spawnSync(['git', 'diff', '--no-index', '--find-renames', ...flags, 'before', 'after'], { cwd })
      expect(diff.exitCode).toBe(1)
      return diff.stdout.toString().split('\0').filter(Boolean)
    }
    // With --no-index the deletion is named /dev/null. A detected rename lists only the destination.
    expect(paths(['--name-only', '-z'])).toEqual(['after/test_other.py'])
    const changes = paths(PATH_DIFF)
    expect(changes).toHaveLength(2)
    expect(changes).toContain('after/test_other.py')
  } finally { await rm(cwd, { recursive: true, force: true }) }
})
