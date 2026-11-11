import { describe, expect, test } from 'bun:test'
import { argumentsFor, InputQueue } from '../src/protocol'

describe('SDK transport boundaries', () => {
  test('rejects native tools and unknown flags', () => {
    expect(() => argumentsFor(['--escape-sdk-cli', '/bin/claude', '--tools', 'Bash'])).toThrow()
    expect(() => argumentsFor(['--escape-sdk-cli', '/bin/claude', '--tools', '', '--settings', 'x'])).toThrow()
    expect(() => argumentsFor(['--escape-sdk-cli', 'claude', '--tools', ''])).toThrow()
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
