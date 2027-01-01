// A run of the memory campaign (memory.ts) through the daemons of a package, as a window plays it: a session of
// orcharness-kerneld, or one of orcharness-bash with orcharness-kerneld beside it, which keeps the notes and answers
// what Bash asks (docs/agents/memory.md). What a run measured is read in the journal of its harness.
import { constants, Database } from 'bun:sqlite'
import { createHash } from 'node:crypto'
import { realpathSync } from 'node:fs'
import { cp, mkdir, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import type { BenchRun } from './memory-rules'

export type HarnessId = 'kernel' | 'bash'
export type Usage = { input: number; cacheRead: number; cacheWrite: number; output: number }
export type Notes = { user: string[]; project: string[] }
export type Played = { run: BenchRun | undefined; given: number; missing: number; questions?: number; usage?: Usage; error?: string }
export type Session = {
  harness: HarnessId
  /** `bin/` of the package. */
  bin: string
  /** The folder of the run: nothing in it, nor its path, tells the arm. */
  dir: string
  /** `case.json`, `oracle.py` and `repo/` of the case, as the arm plays it. */
  from: string
  claude: string
  model: string
  effort: string
  /** Of the Kernel, `memory.notes` aside. */
  flags: string[]
  notes: Notes
  timeoutMs: number
}
type Json = Record<string, any>
type Event = { kind: string; payload: Json }

const TIMEOUT = Symbol('timeout')

/** All calls of a run share one monotonic deadline, including those made by the relay. */
async function until<T>(deadline: number, work: Promise<T>): Promise<T | typeof TIMEOUT> {
  let timer: Timer
  const timeout = new Promise<typeof TIMEOUT>((resolve) => {
    timer = setTimeout(() => resolve(TIMEOUT), Math.max(0, deadline - performance.now()))
  })
  try { return await Promise.race([work, timeout]) }
  finally { clearTimeout(timer!) }
}

/** A daemon on its standard streams: one JSON value per line, answers by id, events in between. */
export class Daemon {
  private next = 0
  private waiting = new Map<number, { done: (value: any) => void; failed: (error: Error) => void }>()
  private readonly child
  private failure?: Error
  readonly ended: Promise<Error>
  onEvent: (event: Json) => void = () => {}

  constructor(argv: string[], env: Record<string, string>, log: string, private readonly deadline: number) {
    this.child = Bun.spawn(argv, { env: { ...process.env, ...env }, stdin: 'pipe', stdout: 'pipe', stderr: Bun.file(log) })
    this.ended = this.read().catch((cause) => new Error(`${argv[0]}: ${cause}`, { cause })).then((error) => {
      this.failure = error
      for (const call of this.waiting.values()) call.failed(error)
      this.waiting.clear()
      return error
    })
  }

  private async read(): Promise<never> {
    const decoder = new TextDecoder()
    let buffer = ''
    for await (const chunk of this.child.stdout) {
      buffer += decoder.decode(chunk, { stream: true })
      const lines = buffer.split('\n')
      buffer = lines.pop()!
      for (const line of lines.filter(Boolean)) {
        const frame = JSON.parse(line)
        if (frame.event) { this.onEvent(frame.event); continue }
        const call = this.waiting.get(frame.id)
        this.waiting.delete(frame.id)
        if (frame.error) call?.failed(new Error(String(frame.error)))
        else call?.done(frame.result)
      }
    }
    throw new Error('daemon output ended')
  }

  async call(method: string, params: unknown = null, deadline = this.deadline): Promise<any> {
    if (this.failure) throw this.failure
    const timeout = new Error(`${method} timed out`)
    if (performance.now() >= deadline) throw timeout
    const id = ++this.next
    const answer = new Promise<unknown>((done, failed) => {
      this.waiting.set(id, { done, failed })
      const written = this.child.stdin.write(JSON.stringify({ id, method, params }) + '\n')
      void Promise.resolve(written).catch(failed)
      void Promise.resolve(this.child.stdin.flush()).catch(failed)
    })
    try {
      const result = await until(deadline, answer)
      if (result === TIMEOUT) throw timeout
      return result
    } finally { this.waiting.delete(id) }
  }

  async finish(session: Pick<Session, 'harness' | 'dir' | 'timeoutMs'>, taskId: string, settled: Promise<void>, result?: string | Error) {
    // Losing the companion Kernel still leaves Bash able to stop and report its usage.
    if (result instanceof Error && result === this.failure) throw result
    let error = result instanceof Error ? result.message : result
    const grace = Math.min(session.timeoutMs, 2_000)
    let journalBy = Math.min(this.deadline + grace, performance.now() + 30_000)
    if (error) {
      // Bash waits up to 35 s for usage. Kernel acknowledges Stop before Claude drains
      // its result (up to 30 s), so both need time to settle beyond the turn deadline.
      const stopBy = performance.now() + 36_000
      const stopped = await this.call('harness_stop', { taskId }, stopBy).then(
        () => until(stopBy, Promise.race([settled, this.ended])), (failure: Error) => failure,
      )
      if (stopped instanceof Error) error += ` (${stopped.message})`
      if (stopped === TIMEOUT) error += ' (timed out waiting for the turn to stop)'
      journalBy = Math.max(journalBy, performance.now() + 2_000)
    }
    const journal: Event[] = session.harness === 'bash'
      ? await this.call('harness_journal', { taskId }, journalBy)
      : written(join(session.dir, 'kernel'), taskId)
    return { journal, error }
  }

  async close() {
    const deadline = Math.min(this.deadline, performance.now() + 2_000)
    try {
      await until(deadline, Promise.all([this.child.stdin.end(), this.child.exited]))
    } finally {
      if (this.child.exitCode === null && this.child.signalCode === null) this.child.kill('SIGKILL')
    }
  }
}

const git = (repo: string, args: string[], env: Record<string, string> = {}) => {
  const done = Bun.spawnSync(['git', '-C', repo, '-c', 'core.hooksPath=/dev/null', '-c', 'commit.gpgsign=false', ...args], { env: {
    ...process.env, GIT_AUTHOR_NAME: 'orcharness', GIT_AUTHOR_EMAIL: 'orcharness@localhost', GIT_COMMITTER_NAME: 'orcharness',
    GIT_COMMITTER_EMAIL: 'orcharness@localhost', ...env,
  } })
  if (done.exitCode !== 0) throw new Error(`git ${args[0]}: ${done.stderr.toString()}`)
  return done.stdout.toString()
}

/** The repository of a case, committed once, as the bench of the Kernel prepares it. What Python leaves beside the
 * sources is ignored: Bash's commands write it, the cells of the Kernel do not. */
async function repository(from: string, repo: string) {
  await cp(join(from, 'repo'), repo, { recursive: true })
  git(repo, ['init', '-q', '-b', 'main'])
  await Bun.write(join(repo, '.git/info/exclude'), '__pycache__/\n')
  git(repo, ['add', '-A'])
  git(repo, ['commit', '-q', '-m', 'Use case fixture'])
}

/** A rename changes both the protected source and the destination. */
export const PATH_DIFF = ['--no-renames', '--name-only', '-z']

/** The paths that differ from the first commit, untracked ones included, whatever the agent did to the index. */
function changed(repo: string, index: string): string[] {
  const env = { GIT_INDEX_FILE: index }
  git(repo, ['read-tree', 'HEAD'], env)
  git(repo, ['add', '-A'], env)
  const base = git(repo, ['rev-list', '--max-parents=0', 'HEAD']).trim()
  return git(repo, ['diff', '--cached', ...PATH_DIFF, base], env).split('\0').filter(Boolean)
}

/** The last line of a check is its answer, as in a cell. */
const CELL = `
import ast, sys
tree = ast.parse(sys.argv[1])
last = tree.body.pop()
space = {"__name__": "__main__"}
exec(compile(tree, "check", "exec"), space)
sys.exit(0 if eval(compile(ast.Expression(last.value), "check", "eval"), space) is True else 1)
`
/** A check runs code the agent wrote: it reaches no network and writes in the repository alone, where one of them
 * generates a file again. */
const confined = (repo: string) => `(version 1)(allow default)(deny network*)(deny file-write*)
(allow file-write* (literal "/dev/null") (subpath ${JSON.stringify(realpathSync(repo))}))`

/** Whether the work passes every check of the case; those of these cases are cells and lists of files. */
async function passes(from: string, repo: string, index: string): Promise<boolean> {
  const { checks } = JSON.parse(await readFile(join(from, 'case.json'), 'utf8')) as { checks: Json[] }
  const files = changed(repo, index)
  return checks.every((check) => {
    if (check.unchanged) return !files.includes(check.unchanged)
    if (check.onlyChanged) return files.length > 0 && files.every((file) => check.onlyChanged.some((glob: string) => new Bun.Glob(glob).match(file)))
    if (!check.cell) throw new Error(`a check this bench does not know: ${check.label}`)
    const cell = check.cell.replaceAll('{case}', from)
    return Bun.spawnSync(['sandbox-exec', '-p', confined(repo), 'python3', '-B', '-c', CELL, cell], { cwd: repo, timeout: 60_000 }).exitCode === 0
  })
}

/** The user's approval of each note, by the harness itself: their ids. */
async function keep(kernel: Daemon, notes: Notes, repo: string): Promise<string[]> {
  const add = async (scope: string, text: string) => {
    const key = `bench-${createHash('sha256').update(text).digest('hex').slice(0, 16)}`
    const note = await kernel.call('harness_memory_add', { key, scope, text, ...(scope === 'project' ? { folder: repo } : {}) })
    if (note.state !== 'active') throw new Error(`a note was not kept: ${note.state}`)
    return note.id as string
  }
  const ids: string[] = []
  for (const text of notes.project) ids.push(await add('project', text))
  for (const text of notes.user) ids.push(await add('user', text))
  return ids
}

/** The journal of the Kernel as it wrote it: `harness_journal` cuts a long event, such as the list of a full memory. */
function written(data: string, task: string): Event[] {
  const url = pathToFileURL(join(data, 'journal.sqlite3'))
  const journal = new Database(url.href, constants.SQLITE_OPEN_READONLY | constants.SQLITE_OPEN_URI)
  try {
    const rows = journal.query('SELECT kind, payload FROM events WHERE task_id = ? ORDER BY seq').all(task) as { kind: string; payload: string }[]
    return rows.map(({ kind, payload }) => ({ kind, payload: JSON.parse(payload) }))
  } finally { journal.close() }
}

const count = (value: unknown) => (typeof value === 'number' ? value : 0)
/** What the session itself used: its title is another request, of another model. */
function usage(events: Event[]): Usage {
  const total = { input: 0, cacheRead: 0, cacheWrite: 0, output: 0 }
  for (const { kind, payload } of events) {
    if (kind !== 'budget.usage' || payload.source === 'session_title') continue
    for (const model of payload.models ?? []) {
      total.input += count(model.input)
      total.cacheRead += count(model.cacheRead)
      total.cacheWrite += count(model.cacheWrite) + count(model.cacheWriteLong)
      total.output += count(model.output)
    }
  }
  return total
}

export async function play(session: Session): Promise<Played> {
  const { harness, bin, dir, from, notes } = session
  const repo = join(dir, 'repo'), config = join(dir, 'config'), task = 'desk-memory'
  await mkdir(config, { recursive: true, mode: 0o700 })
  await repository(from, repo)
  // Neither the hooks, the skills nor the servers the user added to orcharness: every arm has none.
  const env = { XDG_CONFIG_HOME: config, DISABLE_AUTOUPDATER: '1' }
  const kept = notes.user.length + notes.project.length > 0
  const deadline = performance.now() + session.timeoutMs
  const kernel = new Daemon([join(bin, 'orcharness-kerneld'), '--data', join(dir, 'kernel'), '--stdio'], {
    ...env, ORCHARNESS_KERNEL_CLAUDE: session.claude,
    // Its Python packages would be fetched again in each new data folder, and none of these cases needs one.
    ORCHARNESS_KERNEL_FLAGS: [...session.flags, 'kernel.python_env=off', `memory.notes=${kept ? 'on' : 'off'}`].join(),
  }, join(dir, 'kernel.log'), deadline)
  let host = kernel
  try {
    const ids = await keep(kernel, notes, repo)
    if (harness === 'bash') {
      host = new Daemon([join(bin, 'orcharness-bash'), '--data', join(dir, 'bash'), '--stdio'],
        { ...env, ORCHARNESS_BASH_CLAUDE: session.claude }, join(dir, 'bash.log'), deadline)
    }
    let started = false, questions = 0, idle = () => {}
    const settled = new Promise<void>((resolve) => { idle = resolve })
    const over = new Promise<string | undefined>((resolve) => {
      host.onEvent = (event) => {
        if (event.type === 'mcpRequest') void relay(kernel, host, event)
        // Nobody approves it either: the work goes no further, and what it cost is counted.
        if (event.type === 'card') resolve('a permission was asked')
        // Nobody is there: as `orcli -p`, the question is passed without a word, so nothing tells the fact.
        if (event.type === 'question') {
          questions++
          void host.call('harness_answer_question', { questionId: event.question.id, answers: {} }).catch(() => {})
        }
        if (event.type !== 'status' || event.taskId !== task) return
        if (event.state === 'running') started = true
        else if (event.error) resolve(String(event.error))
        else if (started && event.state === 'idle') resolve(undefined)
        if (started && event.state !== 'running') idle()
      }
    })
    await host.call('subscribe')
    if (harness === 'bash') await host.call('harness_mcp_serve')
    const { turns } = JSON.parse(await readFile(join(from, 'case.json'), 'utf8')) as { turns: string[] }
    if (turns.length !== 1) throw new Error('a case of this bench is one message')
    await host.call('harness_start', {
      taskId: task, repo, engine: harness === 'bash' ? 'claude-bash' : 'claude', placement: 'folder', permissionMode: 'auto',
      model: session.model, effort: session.effort, consigne: turns[0], attachments: [],
    })
    const result = await until(deadline, Promise.race([over, kernel.ended, host.ended]))
    const { journal, error } = await host.finish(session, task, settled, result === TIMEOUT ? 'timeout' : result)
    const given = journal.filter((event) => event.kind === 'memory.given')
    const named = new Set(given.flatMap((event) => (event.payload.notes as { id: string }[]).map((note) => note.id)))
    const used = usage(journal)
    const run: BenchRun = {
      invalid: false, passed: !error && await passes(from, repo, join(dir, 'final.index')), turnErrors: error ? [error] : [],
      tokens: used.input + used.cacheRead + used.cacheWrite + used.output || null,
      actions: journal.filter((event) => event.kind === 'tool.requested' || event.kind === 'engine.claude.tool').length,
    }
    return { run, given: given.length, missing: ids.filter((id) => !named.has(id)).length, questions, usage: used, error }
  } finally {
    await Promise.all(host === kernel ? [kernel.close()] : [host.close(), kernel.close()])
  }
}

/** What a window does for Bash: the notes come from the Kernel beside it, and this bench has no server nor skill. */
async function relay(kernel: Daemon, bash: Daemon, event: Json) {
  const { id, request } = event
  const nothing: Json = { servers: { servers: [] }, skills: { skills: [] } }
  const answer = nothing[request.op] ? { result: nothing[request.op] }
    : await kernel.call('harness_mcp_gateway', request).then((result) => ({ result }), (error: Error) => ({ error: error.message }))
  await bash.call('harness_mcp_reply', { id, ...answer }).catch(() => {})
}
