import { query, createSdkMcpServer, tool, type Query, type SDKUserMessage } from '@anthropic-ai/claude-agent-sdk'
import { z } from 'zod'
import { CallToolResultSchema } from '@modelcontextprotocol/sdk/types.js'
import { ASK_USER_QUESTION, createCanUseTool, type PermissionMode } from './permissions'
import { argumentsFor, frameReader, InputQueue, message, SDK_VERSION, toolDefinition, userMessage, VERSION, type Message } from './protocol'

const args = argumentsFor(process.argv.slice(2))
const input = new InputQueue<SDKUserMessage>()
let session: Query | undefined
let permissionMode: PermissionMode = 'default'
let setPlanTool: ((enabled: boolean) => void) | undefined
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
function objectSchema(definition: z.infer<typeof toolDefinition>) {
  try {
    const schema = z.fromJSONSchema(definition.inputSchema)
    if (schema instanceof z.ZodObject) return schema
  } catch {}
  return new Error(`Object schema required: ${definition.name}`)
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
  const tools = response.result.tools.flatMap(definition => {
    const schema = objectSchema(definition)
    // A native MCP tool (`codemode: false`) whose schema zod cannot read is left out, said
    // on stderr: its server stays reachable from run_code. run_code itself must read.
    if (schema instanceof Error) {
      if (definition.name === 'run_code') throw schema
      write(process.stderr, `[termorcharness] ${schema.message}\n`)
      return []
    }
    return [tool(definition.name, definition.description, schema.shape,
      arguments_ => callTool(definition.name, arguments_))]
  })
  const kernel = createSdkMcpServer({ name: 'kernel', version: '1', tools })
  const kernelTools = new Set(tools.map(t => `mcp__kernel__${t.name}`))
  const plan = 'propose_plan'
  const planId = `mcp__kernel__${plan}`
  const planTool = kernel.instance.registerTool(plan, {
    description: 'Show the final plan to the user. Call once at the end of a Plan turn, after any AskUserQuestion call.',
    inputSchema: { plan: z.string().describe('The complete Markdown plan, starting with its title, without a greeting or closing remark.') },
  }, arguments_ => callTool(plan, arguments_))
  planTool.disable()
  setPlanTool = enabled => {
    if (enabled) { planTool.enable(); kernelTools.add(planId) }
    else { planTool.disable(); kernelTools.delete(planId) }
  }
  session = query({ prompt: input, options: {
    pathToClaudeCodeExecutable: args.executable,
    cwd: process.cwd(),
    env: { ...process.env, CLAUDE_CODE_DISABLE_AUTO_MEMORY: '1', CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1',
      ENABLE_TOOL_SEARCH: 'false', CLAUDE_CODE_DISABLE_ADVISOR_TOOL: '1' },
    tools: [ASK_USER_QUESTION],
    allowedTools: tools.filter(t => t.name !== 'run_code').map(t => `mcp__kernel__${t.name}`),
    permissionMode,
    mcpServers: { kernel },
    strictMcpConfig: true, settingSources: [], settings: { disableAllHooks: true, ...(args.harnessCompaction ? { autoCompactEnabled: false, precomputeCompactionEnabled: false, idleCompaction: false } : {}) },
    includePartialMessages: true, persistSession: args.persistent,
    resume: args.values.get('--termorcharness-sdk-resume'),
    sessionId: args.values.get('--termorcharness-sdk-session'),
    model: args.values.get('--model'),
    // A display flag alone preserves Claude Code's configured thinking mode.
    extraArgs: { 'safe-mode': null, 'disable-slash-commands': null },
    systemPrompt: { type: 'preset', preset: 'claude_code', excludeDynamicSections: true, append: args.values.get('--append-system-prompt') ?? '' },
    canUseTool: createCanUseTool(kernelTools,
      () => permissionMode, permission => request(() => permission)),
    stderr: text => write(process.stderr, text),
  } })
  const current = session
  void (async () => {
    try { for await (const event of current) send(event) }
    catch (error) { if (!closing) fatal(error) }
    // Claude Code is gone. Closing, the bridge ends now; otherwise Claude Code stopped on its
    // own, which the host must learn now rather than at its turn limit.
    if (closing) finish()
    else fatal(new Error('Claude Code ended the session'))
  })()
  const initialized = await current.initializationResult()
  if (args.values.has('--effort')) await current.applyFlagSettings({ effortLevel: z.enum(['low', 'medium', 'high', 'xhigh', 'max']).parse(args.values.get('--effort')) })
  if (args.values.get('--fast-mode') === 'on') await current.applyFlagSettings({ fastMode: true })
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
        const kernelPlan = z.boolean().default(false).parse(req.kernelPlan)
        await session.setPermissionMode(mode)
        permissionMode = mode
        setPlanTool?.(kernelPlan)
        result = {}
        break
      }
      case 'apply_flag_settings':
        await session.applyFlagSettings(z.record(z.string(), z.unknown()).parse(req.settings)); result = {}; break
      case 'get_context_usage': result = await session.getContextUsage({ detail: 'summary' }); break
      case 'get_usage': result = await session.usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET({ skipBehaviors: true }); break
      case 'interrupt': result = await session.interrupt(); break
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
function close() {
  if (closing) return
  closing = true
  input.close()
  for (const handler of pending.values()) handler.reject(new Error('SDK bridge closed'))
  pending.clear()
  if (!session) return finish()
  session.close()
  setTimeout(finish, EXIT_GRACE_MS)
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
      close(); reader.close()
    } else if (frame.type === 'user') {
      const user = userMessage.parse(frame.message)
      const uuid = z.custom<NonNullable<SDKUserMessage['uuid']>>(value => z.uuid().safeParse(value).success)
        .optional().parse(frame.uuid)
      const steering = frame.steer === true ? { priority: 'next' as const, client_composed: true as const } : {}
      input.push({ type: 'user', message: user, parent_tool_use_id: null, session_id: '', uuid, ...steering })
    } else if (frame.type === 'control_request') {
      void control(frame).catch(error => {
        send({ type: 'control_response', response: { subtype: 'error', request_id: frame.request_id,
          error: error instanceof Error ? error.message : String(error) } })
      })
    } else throw new Error(`Unsupported SDK frame: ${frame.type}`)
  } catch (error) { fatal(error) }
})
reader.on('error', fatal)
reader.on('close', close)
process.on('SIGTERM', () => { close(); finish() })
process.on('SIGINT', () => { close(); finish() })
