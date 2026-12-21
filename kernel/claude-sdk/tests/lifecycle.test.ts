import { expect, test } from 'bun:test'
import { chmodSync, existsSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

// The bridge must end promptly however it is told to stop. With a live Claude Code session it used to
// outlive `shutdown` (last test): the host then waited its whole 2 s grace period on every task.
const main = join(import.meta.dir, '../src/main.ts')

async function run(input: string | null): Promise<{ code: number; ms: number; stderr: string }> {
  const started = performance.now()
  const child = Bun.spawn([process.execPath, main, '--orcharness-sdk-cli', '/bin/true', '--tools', '', '--no-session-persistence'],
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
  // A user message whose uuid is not one: what orcharness 0.2.0 sent on every turn.
  const frame = { type: 'user', uuid: 'task-5ac-416e-419a-acf0-8d6d21156e05', parent_tool_use_id: null, session_id: '',
    message: { role: 'user', content: 'hello' } }
  const result = await run(`${JSON.stringify(frame)}\n`)
  expect(result.code).toBe(1)
  expect(result.stderr).toContain('SDK bridge:')
  expect(result.ms).toBeLessThan(2000)
})

// With a live session: Claude Code is the engine's fake CLI (stream-json and the control protocol), behind a
// wrapper that records its process id and marks that it started.
const fake = join(import.meta.dir, '../../engine-claude/tests/fake_claude.py')

test('the fake CLI refuses an empty MCP initialize result', async () => {
  const probe = `
import runpy, sys
initialize = runpy.run_path(sys.argv[1])['mcp_initialize']
initialize.__globals__['mcp'] = lambda _: {
    'subtype': 'success', 'response': {'mcp_response': {'result': {}}}}
initialize()
`
  const child = Bun.spawn(['python3', '-I', '-c', probe, fake],
    { env: { ...process.env, FAKE_LOG: '/dev/null' }, stderr: 'pipe' })
  expect(await child.exited).toBe(3)
  expect(await new Response(child.stderr).text()).toContain('MCP initialize refused')
})
type Fake = { cli: string; log: string; pidFile: string; started: string }
function fakeCli(): Fake {
  const dir = mkdtempSync(join(tmpdir(), 'bridge-lifecycle-'))
  const cli = join(dir, 'claude'), pidFile = join(dir, 'pid'), started = join(dir, 'started')
  writeFileSync(cli, `#!/bin/sh\necho $$ > ${JSON.stringify(pidFile)}\ntouch ${JSON.stringify(started)}\nexec python3 -B ${JSON.stringify(fake)} "$@"\n`)
  chmodSync(cli, 0o755)
  return { cli, log: join(dir, 'log'), pidFile, started }
}

/** A bridge on the fake CLI, initialized as the host does: it answers the tools list. `withToolsList` can send
 * more frames in the same write as that answer. */
async function bridge(fake: Fake, env: Record<string, string> = {}, withToolsList: unknown[] = [], args: string[] = []) {
  const child = Bun.spawn([process.execPath, main, '--orcharness-sdk-cli', fake.cli, '--tools', '', '--no-session-persistence', ...args],
    { stdin: 'pipe', stdout: 'pipe', stderr: 'pipe', env: { ...process.env, FAKE_SIGNED_IN: '1', FAKE_LOG: fake.log, ...env } })
  const send = (...values: unknown[]) => {
    child.stdin.write(values.map(value => `${JSON.stringify(value)}\n`).join('')); child.stdin.flush()
  }
  const timer = setTimeout(() => child.kill('SIGKILL'), 10_000)
  send({ type: 'control_request', request_id: 'h1', request: { subtype: 'initialize' } })
  let buffer = '', initialized: string | null = null
  let errorKind: string | undefined
  const reader = child.stdout.getReader()
  while (initialized === null) {
    const { value, done } = await reader.read()
    if (done) break
    buffer += new TextDecoder().decode(value)
    let end
    while ((end = buffer.indexOf('\n')) >= 0) {
      const frame = JSON.parse(buffer.slice(0, end)); buffer = buffer.slice(end + 1)
      if (frame.type === 'control_request' && frame.request.subtype === 'mcp_message') {
        send({ type: 'control_response', response: { subtype: 'success', request_id: frame.request_id,
          response: { mcp_response: { jsonrpc: '2.0', id: frame.request.message.id, result: { tools: [] } } } } },
        ...withToolsList)
      } else if (frame.type === 'control_response' && frame.response.request_id === 'h1') {
        initialized = frame.response.error ?? frame.response.subtype
        errorKind = frame.response.errorKind
      }
    }
  }
  reader.releaseLock()
  return { child, send, initialized, errorKind, done: () => clearTimeout(timer) }
}

const alive = (pid: number) => { try { process.kill(pid, 0); return true } catch { return false } }

test('the bridge identifies a cold effort refusal in its initialize reply', async () => {
  const fake = fakeCli()
  const { child, send, initialized, errorKind, done } = await bridge(
    fake, { FAKE_REFUSE_EFFORT: '1' }, [], ['--effort', 'max'])
  send({ type: 'shutdown' })
  expect(await child.exited).toBe(0)
  done()
  expect(initialized).toContain('effort not available')
  expect(errorKind).toBe('model_selection')
}, 15_000)

test('a shutdown ends the bridge as soon as its Claude Code session is closed, and Claude Code with it', async () => {
  const fake = fakeCli()
  const { child, send, initialized, done } = await bridge(fake)
  expect(initialized).toBe('success')
  const pid = Number(readFileSync(fake.pidFile, 'utf8'))
  const started = performance.now()
  send({ type: 'shutdown' })
  const code = await child.exited
  done()
  expect(code).toBe(0)
  expect(performance.now() - started).toBeLessThan(1500)
  expect(alive(pid)).toBe(false)
}, 15_000)

test('a set_model read with shutdown reaches Claude Code first', async () => {
  const fake = fakeCli()
  const { child, send, initialized, done } = await bridge(fake)
  expect(initialized).toBe('success')
  send({ type: 'control_request', request_id: 'model', request: { subtype: 'set_model', model: 'sonnet' } },
    { type: 'shutdown' })
  expect(await child.exited).toBe(0)
  done()
  const frames = readFileSync(fake.log, 'utf8').trim().split('\n').map(line => JSON.parse(line))
  expect(frames.find(frame => frame.received?.request?.subtype === 'set_model')
    ?.received.request.model).toBe('sonnet')
}, 15_000)

test('Claude Code ending on its own, even cleanly, ends the bridge with an error the host can read', async () => {
  const fake = fakeCli()
  const { child, send, initialized, done } = await bridge(fake, { FAKE_TURN: 'exit' })
  expect(initialized).toBe('success')
  send({ type: 'user', message: { role: 'user', content: 'hello' } })
  const code = await child.exited
  done()
  expect(code).toBe(1)
  expect(await new Response(child.stderr).text()).toContain('SDK bridge:')
}, 15_000)

test('a shutdown read with the tools list starts no Claude Code', async () => {
  const fake = fakeCli()
  const { child, initialized, done } = await bridge(fake, {}, [{ type: 'shutdown' }])
  const code = await child.exited
  done()
  expect(initialized).not.toBe('success')
  expect(code).toBe(0)
  // A Claude Code started at the last moment marks it a little later, even past the bridge's exit.
  await Bun.sleep(500)
  expect(existsSync(fake.started)).toBe(false)
}, 15_000)

test('an initialize cut by a shutdown still gets its reply', async () => {
  const fake = fakeCli()
  const child = Bun.spawn([process.execPath, main, '--orcharness-sdk-cli', fake.cli, '--tools', '', '--no-session-persistence'],
    { stdin: 'pipe', stdout: 'pipe', stderr: 'ignore', env: { ...process.env, FAKE_SIGNED_IN: '1', FAKE_LOG: fake.log } })
  child.stdin.write(`${JSON.stringify({ type: 'control_request', request_id: 'h1', request: { subtype: 'initialize' } })}\n`)
  child.stdin.flush()
  // The bridge asks for the tools list; the host shuts it down instead of answering.
  const reader = child.stdout.getReader()
  let seen = ''
  while (!seen.includes('tools/list')) {
    const { value, done } = await reader.read()
    if (done) break
    seen += new TextDecoder().decode(value)
  }
  child.stdin.write(`${JSON.stringify({ type: 'shutdown' })}\n`)
  child.stdin.end()
  while (true) {
    const { value, done } = await reader.read()
    if (done) break
    seen += new TextDecoder().decode(value)
  }
  expect(await child.exited).toBe(0)
  const replies = seen.split('\n').filter(Boolean).map(line => JSON.parse(line))
    .filter(frame => frame.type === 'control_response' && frame.response.request_id === 'h1')
  expect(replies.map(frame => frame.response.subtype)).toEqual(['error'])
  expect(existsSync(fake.started)).toBe(false)
}, 15_000)

// A host with a plain pipe (Bun's own spawn reads its children eagerly): a 4 MiB reply, far beyond the
// pipe's buffer, read after `delay` seconds. Prints the bridge's exit code and the bytes received.
const lateHost = `
import json, subprocess, sys, time
bun, main, delay = sys.argv[1], sys.argv[2], float(sys.argv[3])
p = subprocess.Popen([bun, main, '--orcharness-sdk-cli', '/bin/true', '--tools', '', '--no-session-persistence'],
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
p.stdin.write((json.dumps({'type': 'control_request', 'request_id': 'x' * (4 * 1024 * 1024),
                           'request': {'subtype': 'get_usage'}}) + '\\n').encode())
p.stdin.close()
time.sleep(delay)
data = p.stdout.read()
print(json.dumps({'code': p.wait(), 'bytes': len(data), 'whole': data.endswith(b'\\n')}))
`
async function lateRead(delay: number) {
  const host = Bun.spawn(['python3', '-I', '-c', lateHost, process.execPath, main, String(delay)], { stdout: 'pipe', stderr: 'inherit' })
  return JSON.parse(await new Response(host.stdout).text()) as { code: number; bytes: number; whole: boolean }
}

test('a large reply reaches a host that reads a little late, whole', async () => {
  const result = await lateRead(0.3)
  expect(result).toEqual({ code: 0, bytes: 4 * 1024 * 1024 + 112, whole: true })
}, 15_000)

test('output the host never read in time is a failure, not a clean exit', async () => {
  const result = await lateRead(2)
  expect(result.whole).toBe(false)
  expect(result.code).toBe(1)
}, 15_000)

test('a prompt and the interrupt read with it reach Claude Code in their order', async () => {
  const fake = fakeCli()
  const { child, send, initialized, done } = await bridge(fake, { FAKE_TURN: 'stall_once' })
  expect(initialized).toBe('success')
  // One write: the host's prompt, then the Stop that followed it at once.
  send({ type: 'user', uuid: crypto.randomUUID(), message: { role: 'user', content: 'hello' } },
    { type: 'control_request', request_id: 'stop', request: { subtype: 'interrupt' } })
  const reader = child.stdout.getReader()
  let seen = ''
  while (!seen.includes('"request_id":"stop"')) {
    const { value, done: ended } = await reader.read()
    if (ended) break
    seen += new TextDecoder().decode(value)
  }
  reader.releaseLock()
  send({ type: 'shutdown' })
  await child.exited
  done()
  const received = readFileSync(fake.log, 'utf8').split('\n').filter(Boolean).map(line => JSON.parse(line))
    .flatMap(entry => entry.received?.type === 'user' ? ['user']
      : entry.received?.request?.subtype === 'interrupt' ? ['interrupt'] : [])
  expect(received).toEqual(['user', 'interrupt'])
}, 15_000)

test('a steering frame reaches Claude Code as the next verbatim user message', async () => {
  const fake = fakeCli()
  const { child, send, initialized, done } = await bridge(fake, { FAKE_TURN: 'stall_once' })
  expect(initialized).toBe('success')
  const uuid = crypto.randomUUID()
  send({ type: 'user', uuid: crypto.randomUUID(), message: { role: 'user', content: 'hello' } },
    { type: 'user', uuid, steer: true, message: { role: 'user', content: 'Focus on the tests.' } },
    { type: 'control_request', request_id: 'stop', request: { subtype: 'interrupt' } })
  const reader = child.stdout.getReader()
  let seen = ''
  while (!seen.includes('"request_id":"stop"')) {
    const { value, done: ended } = await reader.read()
    if (ended) break
    seen += new TextDecoder().decode(value)
  }
  reader.releaseLock()
  send({ type: 'shutdown' })
  await child.exited
  done()
  const received = readFileSync(fake.log, 'utf8').split('\n').filter(Boolean)
    .map(line => JSON.parse(line).received)
    .find(frame => frame?.uuid === uuid)
  expect(received).toMatchObject({
    type: 'user', priority: 'next', client_composed: true,
    message: { role: 'user', content: 'Focus on the tests.' }
  })
}, 15_000)

async function stopQueuedPrompt(turn: string) {
  const fake = fakeCli()
  const { child, send, initialized, done } = await bridge(fake, { FAKE_TURN: turn })
  expect(initialized).toBe('success')
  const uuid = crypto.randomUUID()
  send({ type: 'user', uuid, message: { role: 'user', content: 'Do not run' } },
    { type: 'control_request', request_id: 'stop', request: { subtype: 'interrupt', cancel_queued: true } })
  const reader = child.stdout.getReader()
  let seen = ''
  while (!seen.includes('"request_id":"stop"')) {
    const { value, done: ended } = await reader.read()
    if (ended) break
    seen += new TextDecoder().decode(value)
  }
  send({ type: 'shutdown' })
  while (true) {
    const { value, done: ended } = await reader.read()
    if (ended) break
    seen += new TextDecoder().decode(value)
  }
  reader.releaseLock()
  expect(await child.exited).toBe(0)
  done()
  const frames = seen.split('\n').filter(Boolean).map(line => JSON.parse(line))
  const reply = frames.find(frame => frame.response?.request_id === 'stop')
  expect(frames.some(frame => frame.type === 'system' && frame.subtype === 'init')).toBe(false)
  expect(frames.some(frame => frame.type === 'result' && frame.user_message_uuid === uuid)).toBe(false)
  return { receipt: reply?.response.response, uuid }
}

test('Stop cancels a queued prompt before it can run', async () => {
  const { receipt, uuid } = await stopQueuedPrompt('queue_prompt')
  expect(receipt).toMatchObject({ still_queued: [], cancelled: [uuid] })
}, 15_000)

test('a surviving queued UUID reaches the host before shutdown without starting its turn', async () => {
  const { receipt, uuid } = await stopQueuedPrompt('queue_survives')
  expect(receipt).toMatchObject({ still_queued: [uuid] })
  expect(receipt.cancelled ?? []).not.toContain(uuid)
}, 15_000)
