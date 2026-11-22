import { describe, expect, test } from 'bun:test'
import { PassThrough } from 'node:stream'
import { argumentsFor, frameReader, InputQueue } from '../src/protocol'

describe('SDK transport boundaries', () => {
  test('rejects native tools and unknown flags', () => {
    expect(() => argumentsFor(['--escape-sdk-cli', '/bin/claude', '--tools', 'Bash'])).toThrow()
    expect(() => argumentsFor(['--escape-sdk-cli', '/bin/claude', '--tools', '', '--settings', 'x'])).toThrow()
    expect(() => argumentsFor(['--escape-sdk-cli', 'claude', '--tools', ''])).toThrow()
  })
  test('forwards only a validated thinking display', () => {
    const required = ['--escape-sdk-cli', '/bin/claude', '--tools', '']
    const base = { 'safe-mode': null, 'disable-slash-commands': null }
    expect(argumentsFor(required).extraArgs).toEqual(base)
    for (const display of ['summarized', 'omitted'] as const) {
      const parsed = argumentsFor([...required, '--thinking-display', display])
      expect(parsed.extraArgs).toEqual({ ...base, 'thinking-display': display })
    }
    expect(() => argumentsFor([...required, '--thinking-display', 'adaptive'])).toThrow()
    expect(() => argumentsFor([...required, '--thinking', 'adaptive'])).toThrow()
  })
  test('preserves messages queued during a tool call and closes', async () => {
    const queue = new InputQueue<string>()
    queue.push('first'); queue.push('second'); queue.close()
    const read = []
    for await (const value of queue) read.push(value)
    expect(read).toEqual(['first', 'second'])
    expect(() => queue.push('late')).toThrow()
  })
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
