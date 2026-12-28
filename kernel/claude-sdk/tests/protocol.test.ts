import { describe, expect, test } from 'bun:test'
import { PassThrough } from 'node:stream'
import { argumentsFor, frameReader, InputQueue, toolDefinition, userMessage } from '../src/protocol'

describe('SDK transport boundaries', () => {
  test('takes a native MCP tool named as OpenCode names it, and no other name', () => {
    const tool = (name: string) => toolDefinition.safeParse({ name, description: '', inputSchema: { type: 'object' } }).success
    for (const name of ['run_code', 'gh_get-issue', 'GitHub_search_Issues', 'a'.repeat(64)]) expect(tool(name)).toBe(true)
    for (const name of ['', 'gh.get', 'gh get', 'é', 'a'.repeat(65)]) expect(tool(name)).toBe(false)
  })

  test('accepts the Orcharness bridge arguments emitted by the Rust adapter', () => {
    const base = ['--orcharness-sdk-cli', '/bin/claude', '--tools', '']
    for (const option of ['--orcharness-sdk-session', '--orcharness-sdk-resume']) {
      const args = argumentsFor([...base, option, 'session-id'])
      expect(args.executable).toBe('/bin/claude')
      expect(args.values.get(option)).toBe('session-id')
    }
  })

  test('forks only a conversation given with the session that goes on in it', () => {
    const base = ['--orcharness-sdk-cli', '/bin/claude', '--tools', '']
    const [resume, session] = [['--orcharness-sdk-resume', '/data/copy.jsonl'], ['--orcharness-sdk-session', 'new']]
    expect(argumentsFor([...base, ...resume, ...session]).fork).toBe(true)
    for (const alone of [[], resume, session]) expect(argumentsFor([...base, ...alone]).fork).toBe(false)
  })

  test('keeps a session without turning off Claude Code compaction unless the harness compacts', () => {
    const base = ['--orcharness-sdk-cli', '/bin/claude', '--tools', '']
    expect(argumentsFor(base)).toMatchObject({ persistent: true, harnessCompaction: false })
    expect(argumentsFor([...base, '--no-session-persistence'])).toMatchObject({ persistent: false, harnessCompaction: false })
    expect(argumentsFor([...base, '--orcharness-sdk-harness-compaction'])).toMatchObject({ persistent: true, harnessCompaction: true })
  })

  test('offers no built-in tool but the web search of a sub-agent', () => {
    const base = ['--orcharness-sdk-cli', '/bin/claude', '--tools']
    expect(argumentsFor([...base, '']).search).toBe(false)
    expect(argumentsFor([...base, 'WebSearch']).search).toBe(true)
    for (const tools of ['WebFetch', 'WebSearch,Bash', 'default']) expect(() => argumentsFor([...base, tools])).toThrow()
  })

  test('rejects native tools and unknown flags', () => {
    expect(() => argumentsFor(['--orcharness-sdk-cli', '/bin/claude', '--tools', 'Bash'])).toThrow()
    expect(() => argumentsFor(['--orcharness-sdk-cli', '/bin/claude', '--tools', '', '--settings', 'x'])).toThrow()
    expect(() => argumentsFor(['--orcharness-sdk-cli', 'claude', '--tools', ''])).toThrow()
  })
  test('passes the images of a user message as image blocks before its text', () => {
    const sent: unknown = { role: 'user', content: [
      { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'iVBORw0KGgo=' } },
      { type: 'text', text: 'Look at the capture' },
    ] }
    expect(userMessage.parse(sent) as unknown).toEqual(sent)
    expect(userMessage.parse({ role: 'user', content: 'hello' })).toEqual({ role: 'user', content: 'hello' })
  })

  test('rejects a user message with another kind of block or image', () => {
    const image = (source: Record<string, unknown>) =>
      ({ role: 'user', content: [{ type: 'image', source }, { type: 'text', text: 'x' }] })
    expect(() => userMessage.parse(image({ type: 'base64', media_type: 'image/svg+xml', data: 'PHN2Zz4=' }))).toThrow()
    expect(() => userMessage.parse(image({ type: 'url', url: 'https://example.test/a.png' }))).toThrow()
    expect(() => userMessage.parse({ role: 'user', content: [{ type: 'tool_result', tool_use_id: 'x' }] })).toThrow()
    expect(() => userMessage.parse({ role: 'user', content: [] })).toThrow()
  })

  test('preserves messages queued during a tool call and closes', async () => {
    const queue = new InputQueue<string>()
    queue.push('first'); queue.push('second'); queue.close()
    const read = []
    for await (const value of queue) read.push(value)
    expect(read).toEqual(['first', 'second'])
    expect(() => queue.push('late')).toThrow()
  })

  test('closing releases a forwarding wait when the SDK abandons its iterator', async () => {
    for (const started of [false, true]) {
      const queue = new InputQueue<string>()
      queue.push('first')
      const iterator = queue[Symbol.asyncIterator]()
      if (started) await iterator.next()
      const forwarded = queue.forwarded()
      queue.close()
      await forwarded
      await queue.forwarded()
    }
  }, 1000)
})

describe('frameReader', () => {
  const read = async (chunks: Buffer[], limit = 1024) => {
    const input = new PassThrough()
    const reader = frameReader(input, limit)
    const lines: string[] = []
    const errors: string[] = []
    reader.on('line', line => lines.push(line))
    reader.on('error', error => errors.push(error.message))
    const closed = new Promise(resolve => reader.on('close', resolve))
    for (const chunk of chunks) input.write(chunk)
    input.end()
    await closed
    return { lines, errors }
  }

  test('a line separator inside a JSON string does not end the frame', async () => {
    const frame = JSON.stringify({ output: 'a b c' })
    const { lines } = await read([Buffer.from(`${frame}\n{"b":1}\n`)])
    expect(lines.map(line => JSON.parse(line))).toEqual([{ output: 'a b c' }, { b: 1 }])
  })

  test('a character split across two chunks stays whole', async () => {
    const bytes = Buffer.from('{"t":"é€"}\n')
    const { lines } = await read([bytes.subarray(0, 8), bytes.subarray(8)])
    expect(JSON.parse(lines[0]!)).toEqual({ t: 'é€' })
  })

  test('a frame over the limit is refused', async () => {
    const { lines, errors } = await read([Buffer.alloc(40, 0x61)], 16)
    expect(lines).toEqual([])
    expect(errors).toEqual(['SDK bridge frame too large'])
  })
})
