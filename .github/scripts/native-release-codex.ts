// Native executable fixture for the Codex app-server protocol. It never uses the network.
import { createInterface } from 'node:readline'

declare const CODEX_VERSION: string

if (process.argv.includes('--version')) {
  console.log(`codex-cli ${CODEX_VERSION}`)
} else if (process.argv.includes('debug') && process.argv.includes('models')) {
  console.log(JSON.stringify({ models: [{ slug: 'gpt-test' }] }))
} else if (process.argv.includes('app-server')) {
  const send = (message: object) => console.log(JSON.stringify(message))
  const threadId = 'fixture-thread'
  const turnId = 'fixture-turn'
  const turn = { id: turnId, status: 'inProgress', items: [] }

  for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
    const { id, method, params } = JSON.parse(line)
    if (id === undefined) continue
    switch (method) {
      case 'initialize':
        send({ id, result: { userAgent: `fixture/${CODEX_VERSION} (native release)` } })
        break
      case 'account/read':
        send({ id, result: { account: { type: 'apiKey' }, requiresOpenaiAuth: false } })
        break
      case 'thread/start':
        send({ id, result: { thread: { id: threadId }, model: 'gpt-test' } })
        break
      case 'turn/start':
        if (params.input?.[0]?.text !== 'Check the native release package.') {
          throw new Error('Unexpected release smoke prompt')
        }
        send({ id, result: { turn } })
        send({ method: 'rawResponseItem/completed', params: { threadId, turnId, item: {
          type: 'additional_tools', id: 'fixture-tools', role: 'developer', tools: [{
            type: 'namespace', name: 'functions', description: '', tools: [{
              type: 'custom', name: 'exec', description: 'Run JavaScript code.\n### `run_code`\nA tool.\n',
            }],
          }],
        } } })
        send({ method: 'item/completed', params: { threadId, turnId, item: {
          type: 'agentMessage', id: 'fixture-message', text: 'ORCLI_NATIVE_RELEASE_OK',
        } } })
        send({ method: 'turn/completed', params: { threadId, turn: { ...turn, status: 'completed' } } })
        break
      default:
        send({ id, error: { code: -32601, message: `Unexpected fixture RPC: ${method}` } })
    }
  }
} else {
  throw new Error('Expected --version, debug models, or app-server')
}
