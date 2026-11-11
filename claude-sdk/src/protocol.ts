import { z } from 'zod'
import packageJson from '../package.json'

export const VERSION = 1
export const SDK_VERSION = z.string().regex(/^\d+\.\d+\.\d+$/)
  .parse(packageJson.dependencies['@anthropic-ai/claude-agent-sdk'])

export const toolDefinition = z.object({
  name: z.string().regex(/^[a-z][a-z0-9_]*$/),
  description: z.string(),
  inputSchema: z.record(z.string(), z.unknown()),
})
export const message = z.object({ type: z.string() }).catchall(z.unknown())
export type Message = z.infer<typeof message>

/** The bridge accepts only the flags emitted by the Rust adapter. */
export function argumentsFor(args: string[]) {
  const values = new Map<string, string>()
  const switches = new Set(['-p', '--verbose', '--no-session-persistence', '--disable-slash-commands',
    '--include-partial-messages', '--strict-mcp-config', '--exclude-dynamic-system-prompt-sections',
    '--setting-sources=', '--safe-mode'])
  const pairs = new Set(['--escape-sdk-cli', '--output-format', '--input-format', '--model', '--effort',
    '--fast-mode', '--append-system-prompt', '--tools', '--mcp-config', '--permission-mode',
    '--permission-prompt-tool', '--allowedTools', '--escape-sdk-resume', '--escape-sdk-session'])
  for (let i = 0; i < args.length; i++) {
    const key = args[i]
    if (switches.has(key)) continue
    if (!pairs.has(key) || i + 1 === args.length) throw new Error(`Unsupported SDK bridge argument: ${key}`)
    values.set(key, args[++i])
  }
  const executable = values.get('--escape-sdk-cli')
  if (!executable || !executable.startsWith('/') && !/^[A-Za-z]:[\\/]/.test(executable)) {
    throw new Error('An absolute Claude Code executable is required')
  }
  if (values.get('--tools') !== '') throw new Error('Built-in tools must be disabled')
  return { executable, values, persistent: !args.includes('--no-session-persistence') }
}

/** A queue preserves user messages while a previous turn awaits tool results. */
export class InputQueue<T> implements AsyncIterable<T> {
  private values: T[] = []
  private wake?: () => void
  private closed = false
  push(value: T) {
    if (this.closed) throw new Error('Input closed')
    this.values.push(value)
    this.wake?.()
  }
  close() { this.closed = true; this.wake?.() }
  async *[Symbol.asyncIterator]() {
    while (!this.closed || this.values.length) {
      if (this.values.length) { yield this.values.shift()!; continue }
      await new Promise<void>(resolve => { this.wake = resolve })
      this.wake = undefined
    }
  }
}
