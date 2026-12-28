import { EventEmitter } from 'node:events'
import { z } from 'zod'
import packageJson from '../package.json'

// 4: Orcharness bridge options use the --orcharness-sdk- prefix.
// 7: `--tools WebSearch`, for a sub-agent.
// 8: `--orcharness-sdk-resume` with `--orcharness-sdk-session` forks: a file is gone on with in that session.
export const VERSION = 8
export const SDK_VERSION = z.string().regex(/^\d+\.\d+\.\d+$/)
  .parse(packageJson.dependencies['@anthropic-ai/claude-agent-sdk'])

// orcharness's own tools, and the native MCP tools of a server with `codemode: false`
// named as OpenCode names them (`gh_get-issue`): what an API tool name takes.
export const toolDefinition = z.object({
  name: z.string().regex(/^[a-zA-Z0-9_-]{1,64}$/),
  description: z.string(),
  inputSchema: z.record(z.string(), z.unknown()),
})
export const message = z.object({ type: z.string() }).catchall(z.unknown())
export type Message = z.infer<typeof message>

const textBlock = z.object({ type: z.literal('text'), text: z.string() })
// The formats the harness checked at its RPC boundary (`ToolImage::from_data_url`).
const imageBlock = z.object({ type: z.literal('image'), source: z.object({
  type: z.literal('base64'),
  media_type: z.enum(['image/png', 'image/jpeg', 'image/gif', 'image/webp']),
  data: z.string(),
}) })
/** A user message of the host: its text alone, or the images the user joined to it as image
 * blocks, then its text. Nothing else reaches Claude Code as the user's. */
export const userMessage = z.object({
  role: z.literal('user'),
  content: z.union([z.string(), z.array(z.discriminatedUnion('type', [textBlock, imageBlock])).min(1)]),
})

export const WEB_SEARCH = 'WebSearch'

/** The bridge accepts only the flags emitted by the Rust adapter. */
export function argumentsFor(args: string[]) {
  const values = new Map<string, string>()
  const switches = new Set(['-p', '--verbose', '--no-session-persistence', '--disable-slash-commands',
    '--include-partial-messages', '--strict-mcp-config', '--exclude-dynamic-system-prompt-sections',
    '--setting-sources=', '--safe-mode', '--orcharness-sdk-harness-compaction'])
  const pairs = new Set(['--orcharness-sdk-cli', '--output-format', '--input-format', '--model', '--effort',
    '--fast-mode', '--append-system-prompt', '--system-prompt', '--tools', '--mcp-config', '--permission-mode',
    '--permission-prompt-tool', '--allowedTools', '--orcharness-sdk-resume', '--orcharness-sdk-session'])
  for (let i = 0; i < args.length; i++) {
    const key = args[i]
    if (switches.has(key)) continue
    if (!pairs.has(key) || i + 1 === args.length) throw new Error(`Unsupported SDK bridge argument: ${key}`)
    values.set(key, args[++i])
  }
  const executable = values.get('--orcharness-sdk-cli')
  if (!executable || !executable.startsWith('/') && !/^[A-Za-z]:[\\/]/.test(executable)) {
    throw new Error('An absolute Claude Code executable is required')
  }
  // Claude Code's own search, for a sub-agent whose task may search without a card; nothing else.
  const tools = values.get('--tools')
  if (tools !== '' && tools !== WEB_SEARCH) throw new Error('Built-in tools must be disabled')
  // A kept session is not one orcharness compacts: only the harness's compaction turns Claude Code's off.
  return { executable, values, search: tools === WEB_SEARCH,
    // A conversation read from a file, gone on with in a new session that keeps its own.
    fork: values.has('--orcharness-sdk-resume') && values.has('--orcharness-sdk-session'),
    persistent: !args.includes('--no-session-persistence'),
    harnessCompaction: args.includes('--orcharness-sdk-harness-compaction') }
}

/** A queue preserves user messages while a previous turn awaits tool results. */
export class InputQueue<T> implements AsyncIterable<T> {
  private values: T[] = []
  private wake?: () => void
  private closed = false
  private pushed = 0
  private taken = 0
  private waiters: { until: number; resolve: () => void }[] = []
  push(value: T) {
    if (this.closed) throw new Error('Input closed')
    this.values.push(value)
    this.pushed++
    this.wake?.()
  }
  close() {
    this.closed = true
    this.stopForwarding()
    this.wake?.()
  }
  /** Resolves once the consumer took every value pushed so far: it asked for the one after, which the
   * SDK does only once it wrote the previous one to Claude Code. A control sent after it then cannot
   * overtake it. Also resolves when the consumer stops. */
  forwarded(): Promise<void> {
    if (this.taken >= this.pushed) return Promise.resolve()
    return new Promise(resolve => { this.waiters.push({ until: this.pushed, resolve }) })
  }
  private settle() {
    this.waiters = this.waiters.filter(waiter => waiter.until > this.taken || (waiter.resolve(), false))
  }
  private stopForwarding() {
    this.taken = Infinity
    this.settle()
  }
  async *[Symbol.asyncIterator]() {
    try {
      while (!this.closed || this.values.length) {
        if (this.values.length) {
          yield this.values.shift()!
          this.taken++
          this.settle()
          continue
        }
        await new Promise<void>(resolve => { this.wake = resolve })
        this.wake = undefined
      }
    } finally {
      // The consumer stopped (or the input ended): nothing pushed will be written any more.
      this.stopForwarding()
    }
  }
}

/** Frames of the host, one JSON document per `\n`-ended line. Not `node:readline`: it also ends a line
 * on U+2028 and U+2029, which JSON allows raw inside a string, and a tool output holding one cut a
 * frame in two (Terminal-Bench, live-database-cutover, 20/11/2026). Bytes are split before decoding,
 * so a character split across two chunks stays whole. */
export function frameReader(input: NodeJS.ReadableStream, limit: number) {
  const events = new EventEmitter()
  let pending: Buffer[] = []
  let size = 0
  let closed = false
  const finish = () => { if (!closed) { closed = true; input.removeListener('data', onData); events.emit('close') } }
  const onData = (chunk: Buffer | string) => {
    let bytes = typeof chunk === 'string' ? Buffer.from(chunk) : chunk
    let end: number
    while (!closed && (end = bytes.indexOf(0x0a)) >= 0) {
      const line = Buffer.concat([...pending, bytes.subarray(0, end)]).toString('utf8')
      pending = []; size = 0
      bytes = bytes.subarray(end + 1)
      events.emit('line', line.endsWith('\r') ? line.slice(0, -1) : line)
    }
    if (closed) return
    size += bytes.length
    if (size > limit) { events.emit('error', new Error('SDK bridge frame too large')); return finish() }
    if (bytes.length) pending.push(bytes)
  }
  input.on('data', onData)
  input.on('end', () => {
    if (!closed && size > 0) events.emit('line', Buffer.concat(pending).toString('utf8'))
    finish()
  })
  return Object.assign(events, { close: finish })
}

