import { expect, test } from 'bun:test'
import { Client } from '@modelcontextprotocol/sdk/client/index.js'
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js'
import { kernelServer } from '../src/kernel'

/** The bridge's `kernel` server, reached as Claude Code reaches it: each call's arguments as the host gets them. */
async function served(tools: { name: string; description: string; inputSchema: Record<string, unknown> }[]) {
  const calls: [string, Record<string, unknown>][] = []
  const warnings: string[] = []
  const { kernel, names } = kernelServer(tools, async (name, arguments_) => {
    calls.push([name, arguments_])
    return { content: [{ type: 'text', text: 'ok' }] }
  }, text => warnings.push(text))
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair()
  await kernel.instance.connect(serverSide)
  const client = new Client({ name: 'test', version: '1' })
  await client.connect(clientSide)
  return { client, calls, names, warnings }
}

test('a native MCP tool gets the properties its schema leaves free', async () => {
  const { client, calls, names } = await served([
    { name: 'run_code', description: '', inputSchema: { type: 'object', properties: { code: { type: 'string' } }, required: ['code'] } },
    { name: 'gh_search', description: 'Search', inputSchema: { type: 'object', additionalProperties: true } },
    { name: 'gh_get-issue', description: '', inputSchema: { type: 'object', properties: { number: { type: 'integer' } } } },
  ])
  expect(names).toEqual(['run_code', 'gh_search', 'gh_get-issue'])
  await client.callTool({ name: 'gh_search', arguments: { query: 'abc', page: 2 } })
  await client.callTool({ name: 'gh_get-issue', arguments: { number: 3 } })
  expect(calls).toEqual([['gh_search', { query: 'abc', page: 2 }], ['gh_get-issue', { number: 3 }]])
})

test('a native tool whose schema is no object is left out and said; run_code is not', async () => {
  const { names, warnings } = await served([
    { name: 'run_code', description: '', inputSchema: { type: 'object', properties: { code: { type: 'string' } } } },
    { name: 'gh_odd', description: '', inputSchema: { type: 'string' } },
  ])
  expect(names).toEqual(['run_code'])
  expect(warnings.join('')).toContain('gh_odd')
  expect(() => kernelServer([{ name: 'run_code', description: '', inputSchema: { type: 'string' } }],
    async () => ({}), () => {})).toThrow('Object schema required: run_code')
})
