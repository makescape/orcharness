import { expect, mock, test } from 'bun:test'
import { createCanUseTool, type PermissionMode } from '../src/permissions'

const runCode = 'mcp__kernel__run_code'
const input = { code: 'print(3 + 5)' }

test('default allows registered kernel tools and denies all others locally', async () => {
  const request = mock(async () => { throw new Error('Unexpected host permission request') })
  const canUseTool = createCanUseTool(new Set([runCode]), () => 'default', request)
  const options = { requestId: 'req1', toolUseID: 'tu1', signal: new AbortController().signal }

  expect(await canUseTool(runCode, input, options)).toEqual({
    behavior: 'allow', updatedInput: input, toolUseID: 'tu1',
  })
  for (const name of ['Bash', 'mcp__other__run_code', 'mcp__kernel__unknown']) {
    expect(await canUseTool(name, {}, options)).toMatchObject({ behavior: 'deny' })
  }
  expect(request).not.toHaveBeenCalled()
})

test('switching to auto forwards can_use_tool and honors the host decision', async () => {
  let mode: PermissionMode = 'default'
  const denial = { behavior: 'deny', toolUseID: 'tu1', message: 'Permission denied' } as const
  const request = mock(async (_permission: Record<string, unknown>) => denial)
  const canUseTool = createCanUseTool(new Set([runCode]), () => mode, request)
  const options = { requestId: 'req1', toolUseID: 'tu1', signal: new AbortController().signal }

  mode = 'auto'
  expect(await canUseTool(runCode, input, options)).toEqual(denial)
  expect(request).toHaveBeenCalledTimes(1)
  expect(request).toHaveBeenCalledWith({
    subtype: 'can_use_tool', tool_name: runCode, input, tool_use_id: 'tu1',
  })
})
