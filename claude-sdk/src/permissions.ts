import type { CanUseTool } from '@anthropic-ai/claude-agent-sdk'
import { z } from 'zod'

export type PermissionMode = 'default' | 'plan' | 'auto'

export function createCanUseTool(
  kernelTools: ReadonlySet<string>,
  getMode: () => PermissionMode,
  request: (permission: Record<string, unknown>) => Promise<unknown>,
): CanUseTool {
  return async (name, input, { toolUseID, signal }) => {
    if (!kernelTools.has(name))
      return { behavior: 'deny', message: 'Only the host kernel tools are available.' }
    if (signal.aborted) return { behavior: 'deny', message: 'The permission request was cancelled.' }
    if (getMode() === 'auto') {
      const response = z.discriminatedUnion('behavior', [
        z.object({ behavior: z.literal('allow'), toolUseID: z.literal(toolUseID) }),
        z.object({ behavior: z.literal('deny'), toolUseID: z.literal(toolUseID), message: z.string() }),
      ]).parse(await request({ subtype: 'can_use_tool', tool_name: name, input, tool_use_id: toolUseID }))
      if (signal.aborted) return { behavior: 'deny', message: 'The permission request was cancelled.' }
      if (response.behavior === 'deny') return response
    }
    // The harness applies its policy when it receives the actual MCP call.
    return { behavior: 'allow', updatedInput: input, toolUseID }
  }
}
