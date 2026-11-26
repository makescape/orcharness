import { expect, test } from 'bun:test'
import { chmodSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

// The bridge must end promptly however it is told to stop. With a live Claude Code session it used to
// outlive `shutdown` (last test): the host then waited its whole 2 s grace period on every task.
const main = join(import.meta.dir, '../src/main.ts')

async function run(input: string | null): Promise<{ code: number; ms: number; stderr: string }> {
  const started = performance.now()
  const child = Bun.spawn([process.execPath, main, '--codeharness-sdk-cli', '/bin/true', '--tools', '', '--no-session-persistence'],
    { stdin: 'pipe', stdout: 'ignore', stderr: 'pipe' })
  if (input !== null) child.stdin.write(input)
  child.stdin.end()
  const timer = setTimeout(() => child.kill('SIGKILL'), 5000)
  const code = await child.exited
  clearTimeout(timer)
  return { code, ms: performance.now() - started, stderr: await new Response(child.stderr).text() }
}

test('a shutdown frame ends the bridge', async () => {
  const result = await run(`${JSON.stringify({ type: 'shutdown' })}\n`)
  expect(result.code).toBe(0)
  expect(result.ms).toBeLessThan(2000)
})

test('the end of its input ends the bridge', async () => {
  const result = await run(null)
  expect(result.code).toBe(0)
  expect(result.ms).toBeLessThan(2000)
})

test('a refused frame ends the bridge with an error the host can read', async () => {
  // A user message whose uuid is not one: what codeharness 0.2.0 sent on every turn.
  const frame = { type: 'user', uuid: 'task-5ac-416e-419a-acf0-8d6d21156e05', parent_tool_use_id: null, session_id: '',
    message: { role: 'user', content: 'hello' } }
  const result = await run(`${JSON.stringify(frame)}\n`)
  expect(result.code).toBe(1)
  expect(result.stderr).toContain('SDK bridge:')
  expect(result.ms).toBeLessThan(2000)
})

// With a live session: Claude Code is the engine's fake CLI (stream-json and the control protocol).
const fake = join(import.meta.dir, '../../crates/codeharness-engine-claude/tests/fake_claude.py')
function fakeCli(): { cli: string; log: string } {
  const dir = mkdtempSync(join(tmpdir(), 'bridge-lifecycle-'))
  const cli = join(dir, 'claude')
  writeFileSync(cli, `#!/bin/sh\nexec python3 -B ${JSON.stringify(fake)} "$@"\n`)
  chmodSync(cli, 0o755)
  return { cli, log: join(dir, 'log') }
}

test('a shutdown ends the bridge as soon as its Claude Code session is closed', async () => {
  const { cli, log } = fakeCli()
  const child = Bun.spawn([process.execPath, main, '--codeharness-sdk-cli', cli, '--tools', '', '--no-session-persistence'],
    { stdin: 'pipe', stdout: 'pipe', stderr: 'pipe', env: { ...process.env, FAKE_SIGNED_IN: '1', FAKE_LOG: log } })
  const send = (value: unknown) => { child.stdin.write(`${JSON.stringify(value)}\n`); child.stdin.flush() }
  const timer = setTimeout(() => child.kill('SIGKILL'), 10_000)
  send({ type: 'control_request', request_id: 'h1', request: { subtype: 'initialize' } })
  let buffer = '', initialized = false
  const reader = child.stdout.getReader()
  while (!initialized) {
    const { value, done } = await reader.read()
    if (done) break
    buffer += new TextDecoder().decode(value)
    let end
    while ((end = buffer.indexOf('\n')) >= 0) {
      const frame = JSON.parse(buffer.slice(0, end)); buffer = buffer.slice(end + 1)
      if (frame.type === 'control_request' && frame.request.subtype === 'mcp_message') {
        send({ type: 'control_response', response: { subtype: 'success', request_id: frame.request_id,
          response: { mcp_response: { jsonrpc: '2.0', id: frame.request.message.id, result: { tools: [] } } } } })
      } else if (frame.type === 'control_response' && frame.response.request_id === 'h1') {
        expect(frame.response.error ?? frame.response.subtype).toBe('success')
        initialized = true
      }
    }
  }
  expect(initialized).toBe(true)
  reader.releaseLock()
  const started = performance.now()
  send({ type: 'shutdown' })
  const code = await child.exited
  clearTimeout(timer)
  expect(code).toBe(0)
  expect(performance.now() - started).toBeLessThan(1500)
}, 15_000)
