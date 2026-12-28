import { query, type Query, type SDKUserMessage } from '@anthropic-ai/claude-agent-sdk'
import { z } from 'zod'
import { CallToolResultSchema } from '@modelcontextprotocol/sdk/types.js'
import { ASK_USER_QUESTION, createCanUseTool, PLAN_ONLY_MESSAGE, PROPOSE_PLAN, PROPOSE_PLAN_ID, type PermissionMode } from './permissions'
import { argumentsFor, frameReader, InputQueue, message, SDK_VERSION, toolDefinition, userMessage, VERSION, WEB_SEARCH, type Message } from './protocol'
import { kernelServer } from './kernel'
import { CACHE_TTL_ENV, CacheLifetime } from './cache'

const args = argumentsFor(process.argv.slice(2))
const input = new InputQueue<SDKUserMessage>()
let session: Query | undefined
const cache = new CacheLifetime(process.env[CACHE_TTL_ENV], args.values.has('--orcharness-sdk-resume'))
let permissionMode: PermissionMode = 'default'
let kernelPlan = false
let serial = 0
let closing = false
const pending = new Map<string, { resolve: (value: unknown) => void; reject: (error: Error) => void }>()
// Every write is counted until the stream has taken it: `finish` waits for them, so a reply or
// a diagnostic the host has not read yet is never cut by the exit.
let pendingWrites = 0
let onDrained: (() => void) | undefined
// Output the host never got (a failed write, a closed pipe): the exit says so.
let lost = false
function write(stream: NodeJS.WriteStream, text: string) {
  pendingWrites++
  stream.write(text, error => { if (error) lost = true; if (--pendingWrites === 0) onDrained?.() })
}
process.stdout.on('error', () => { lost = true })
process.stderr.on('error', () => { lost = true })
function send(value: unknown) { write(process.stdout, JSON.stringify(value) + '\n') }
function reply(id: unknown, value: unknown) {
  send({ type: 'control_response', response: { subtype: 'success', request_id: id, response: value } })
}
class ModelSelectionRefused extends Error {
  constructor(cause: unknown) { super(cause instanceof Error ? cause.message : String(cause)) }
}
function request(makeRequest: (id: string) => Record<string, unknown>): Promise<unknown> {
  const id = `sdk-${++serial}`
  const response = new Promise((resolve, reject) => { pending.set(id, { resolve, reject }) })
  send({ type: 'control_request', request_id: id, request: makeRequest(id) })
  return response
}
async function mcpRequest(method: string, params = {}) {
  const response = await request(id => ({ subtype: 'mcp_message', server_name: 'kernel',
    message: { jsonrpc: '2.0', id, method, params } }))
  return z.object({ mcp_response: z.unknown() }).parse(response).mcp_response
}
async function initialize() {
  if (session) throw new Error('SDK bridge already initialized')
  const response = z.object({ result: z.object({ tools: z.array(toolDefinition) }) }).parse(await mcpRequest('tools/list'))
  // A shutdown read with the tools list: no Claude Code to start any more.
  if (closing) throw new Error('SDK bridge closed')
  async function callTool(name: string, arguments_: Record<string, unknown>) {
    const result = z.object({ result: z.object({ content: z.array(z.unknown()), isError: z.boolean().optional() }) })
      .parse(await mcpRequest('tools/call', { name, arguments: arguments_ }))
    // The SDK validates MCP content, including image blocks.
    return CallToolResultSchema.parse(result.result)
  }
  const { kernel, names } = kernelServer(response.result.tools, callTool, text => write(process.stderr, text))
  const kernelTools = new Set(names.map(name => `mcp__kernel__${name}`))
  // Keep the advertised definitions stable across permission modes for the prompt cache.
  kernel.instance.registerTool(PROPOSE_PLAN, {
    description: 'Show the final plan to the user. Call once in Plan mode, after any AskUserQuestion call.',
    inputSchema: { plan: z.string().describe('The complete Markdown plan, starting with its title, without a greeting or closing remark.') },
  }, arguments_ => kernelPlan
    ? callTool(PROPOSE_PLAN, arguments_)
    : { isError: true, content: [{ type: 'text', text: PLAN_ONLY_MESSAGE }] })
  kernelTools.add(PROPOSE_PLAN_ID)
  const search = args.search ? [WEB_SEARCH] : []
  session = query({ prompt: input, options: {
    pathToClaudeCodeExecutable: args.executable,
    cwd: process.cwd(),
    env: { ...process.env, CLAUDE_CODE_DISABLE_AUTO_MEMORY: '1', CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1',
      ENABLE_TOOL_SEARCH: 'false', CLAUDE_CODE_DISABLE_ADVISOR_TOOL: '1', ...cache.env() },
    tools: [ASK_USER_QUESTION, ...search],
    allowedTools: [...names.filter(name => name !== 'run_code').map(name => `mcp__kernel__${name}`), ...search],
    permissionMode,
    mcpServers: { kernel },
    strictMcpConfig: true, settingSources: [], settings: { disableAllHooks: true, ...(args.harnessCompaction ? { autoCompactEnabled: false, precomputeCompactionEnabled: false, idleCompaction: false } : {}) },
    includePartialMessages: true, persistSession: args.persistent,
    resume: args.values.get('--orcharness-sdk-resume'),
    forkSession: args.fork,
    sessionId: args.values.get('--orcharness-sdk-session'),
    model: args.values.get('--model'),
    // Without the display flag Claude Code sends thinking blocks empty, and with them what the
    // model says between two calls (`events.rs`, thinking_update). It changes what is shown, not
    // what is thought nor billed, and leaves the configured thinking mode alone.
    extraArgs: { 'safe-mode': null, 'disable-slash-commands': null, 'thinking-display': 'summarized' },
    systemPrompt: args.values.get('--system-prompt') ?? { type: 'preset', preset: 'claude_code', excludeDynamicSections: true, append: args.values.get('--append-system-prompt') ?? '' },
    canUseTool: createCanUseTool(kernelTools,
      () => permissionMode, permission => request(() => permission), () => kernelPlan),
    stderr: text => write(process.stderr, text),
  } })
  const current = session
  void (async () => {
    try { for await (const event of current) { cache.heard(event, performance.now()); send(event) } }
    catch (error) { if (!closing) fatal(error) }
    // Claude Code is gone. Closing, the bridge ends now; otherwise Claude Code stopped on its
    // own, which the host must learn now rather than at its turn limit.
    if (closing) finish()
    else fatal(new Error('Claude Code ended the session'))
  })()
  const initialized = await current.initializationResult()
  try {
    if (args.values.has('--effort')) await current.applyFlagSettings({ effortLevel: z.enum(['low', 'medium', 'high', 'xhigh', 'max']).parse(args.values.get('--effort')) })
    if (args.values.get('--fast-mode') === 'on') await current.applyFlagSettings({ fastMode: true })
  } catch (error) { throw new ModelSelectionRefused(error) }
  return { ...initialized, bridgeVersion: VERSION, sdkVersion: SDK_VERSION }
}
async function control(frame: Message) {
  const req = z.object({ subtype: z.string() }).catchall(z.unknown()).parse(frame.request)
  let result: unknown
  if (req.subtype === 'initialize') result = await initialize()
  else {
    if (!session) throw new Error('SDK bridge not initialized')
    // Frames reach Claude Code in the host's order: the SDK writes a control at once but a prompt
    // a few ticks later, so an interrupt read with the prompt before it would overtake it.
    await input.forwarded()
    switch (req.subtype) {
      case 'set_model': await session.setModel(z.string().parse(req.model)); result = {}; break
      case 'set_permission_mode': {
        const mode = z.enum(['default', 'plan', 'auto']).parse(req.mode)
        const planning = z.boolean().default(false).parse(req.kernelPlan)
        await session.setPermissionMode(mode)
        permissionMode = mode
        kernelPlan = planning && mode === 'default'
        result = {}
        break
      }
      case 'apply_flag_settings':
        await session.applyFlagSettings(z.record(z.string(), z.unknown()).parse(req.settings)); result = {}; break
      case 'get_context_usage': result = await session.getContextUsage({ detail: 'summary' }); break
      case 'get_usage': result = await session.usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET({ skipBehaviors: true }); break
      case 'interrupt': {
        // The pinned SDK implements the wire option but omits it from Query's declaration.
        const interrupt = session.interrupt as (options?: { cancelQueued?: boolean }) => ReturnType<Query['interrupt']>
        result = await interrupt.call(session, { cancelQueued: req.cancel_queued === true })
        break
      }
      default: throw new Error(`Unsupported SDK bridge control: ${req.subtype}`)
    }
  }
  reply(frame.request_id, result)
}
// The SDK keeps the event loop alive after its session closed, so the bridge ends itself: once
// Claude Code is gone (its session's stream ends), or EXIT_GRACE_MS after closing. The host then
// kills the bridge's process group, so a Claude Code that would not stop never outlives it.
const EXIT_GRACE_MS = 1000
// What the host has not read yet (a reply, the fatal diagnostic) gets this long to reach it:
// EXIT_GRACE_MS and FLUSH_MS together stay within the host's own 2 s grace period.
const FLUSH_MS = 700
let finishing = false
let shuttingDown = false
const controls = new Set<Promise<void>>()
/** The only way out: once, after every write drained (bounded), with the status set so far. */
function finish() {
  if (finishing) return
  finishing = true
  // The replies of controls that closing just rejected are written by handlers that run after
  // this call: let them run first, then wait for every write.
  setImmediate(() => {
    const drained = new Promise<boolean>(resolve => {
      if (pendingWrites === 0) resolve(true)
      else onDrained = () => resolve(true)
    })
    const bound = new Promise<boolean>(resolve => setTimeout(() => resolve(false), FLUSH_MS))
    void Promise.race([drained, bound]).then(complete => {
      // Output the host may not have: never a clean exit (a fatal frame's 1 stays 1).
      if (!complete || lost) process.exitCode = 1
      process.exit(process.exitCode ?? 0)
    })
  })
}
function close(grace = EXIT_GRACE_MS) {
  if (closing) return
  closing = true
  input.close()
  for (const handler of pending.values()) handler.reject(new Error('SDK bridge closed'))
  pending.clear()
  if (!session) return finish()
  session.close()
  setTimeout(finish, grace)
}
function shutdown() {
  if (shuttingDown) return
  shuttingDown = true
  if (!session || controls.size === 0) return close()
  // Earlier controls may still be waiting for prompts to reach the SDK. Let them reach
  // Claude Code and settle, while retaining the shutdown bound if Claude Code is stuck.
  const until = performance.now() + EXIT_GRACE_MS
  const complete = () => {
    clearTimeout(timer)
    close(Math.max(0, until - performance.now()))
  }
  const timer = setTimeout(complete, EXIT_GRACE_MS)
  void Promise.all(controls).then(complete)
}
function fatal(error: unknown) {
  write(process.stderr, `SDK bridge: ${error instanceof Error ? error.message : String(error)}\n`)
  process.exitCode = 1
  close()
  reader.close()
}
const reader = frameReader(process.stdin, 64 * 1024 * 1024)
reader.on('line', line => {
  try {
    const frame = message.parse(JSON.parse(line))
    if (frame.type === 'control_response') {
      const response = z.object({ request_id: z.string(), subtype: z.string(), response: z.unknown().optional(), error: z.string().optional() }).parse(frame.response)
      const handler = pending.get(response.request_id)
      if (!handler) throw new Error('SDK response without a pending request')
      pending.delete(response.request_id)
      if (response.subtype === 'success') handler.resolve(response.response)
      else handler.reject(new Error(response.error ?? 'Host request failed'))
    } else if (frame.type === 'shutdown') {
      shutdown()
    } else if (shuttingDown) {
      return
    } else if (frame.type === 'user') {
      const user = userMessage.parse(frame.message)
      const uuid = z.custom<NonNullable<SDKUserMessage['uuid']>>(value => z.uuid().safeParse(value).success)
        .optional().parse(frame.uuid)
      const steering = frame.steer === true ? { priority: 'next' as const, client_composed: true as const } : {}
      // Before the message: the SDK writes a control at once, a prompt a few ticks later.
      const env = cache.message(performance.now())
      if (env) session?.applyFlagSettings({ env }).catch(error => {
        cache.refused()
        write(process.stderr, `prompt cache lifetime not changed: ${String(error)}\n`)
      })
      input.push({ type: 'user', message: user, parent_tool_use_id: null, session_id: '', uuid, ...steering })
    } else if (frame.type === 'control_request') {
      const active = control(frame).catch(error => {
        send({ type: 'control_response', response: { subtype: 'error', request_id: frame.request_id,
          ...(error instanceof ModelSelectionRefused ? { errorKind: 'model_selection' } : {}),
          error: error instanceof Error ? error.message : String(error) } })
      })
      controls.add(active)
      void active.then(() => controls.delete(active))
    } else throw new Error(`Unsupported SDK frame: ${frame.type}`)
  } catch (error) { fatal(error) }
})
reader.on('error', fatal)
reader.on('close', shutdown)
process.on('SIGTERM', () => { close(); finish() })
process.on('SIGINT', () => { close(); finish() })
