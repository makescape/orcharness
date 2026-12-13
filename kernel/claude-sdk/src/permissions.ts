import type { CanUseTool } from '@anthropic-ai/claude-agent-sdk'
import { z } from 'zod'

export const ASK_USER_QUESTION = 'AskUserQuestion'
export const PROPOSE_PLAN = 'propose_plan'
export const PROPOSE_PLAN_ID = `mcp__kernel__${PROPOSE_PLAN}`
export const PLAN_ONLY_MESSAGE = 'propose_plan is only available in Plan mode.'

export type PermissionMode = 'default' | 'plan' | 'auto'

export function createCanUseTool(
  kernelTools: ReadonlySet<string>,
  getMode: () => PermissionMode,
  request: (permission: Record<string, unknown>) => Promise<unknown>,
  isKernelPlan: () => boolean,
): CanUseTool {
  return async (name, input, { toolUseID, signal }) => {
    const question = name === ASK_USER_QUESTION
    if (!question && !kernelTools.has(name))
      return { behavior: 'deny', message: 'Only the host kernel tools are available.' }
    if (signal.aborted) return { behavior: 'deny', message: 'The permission request was cancelled.' }
    if (name === PROPOSE_PLAN_ID && !isKernelPlan())
      return { behavior: 'deny', message: PLAN_ONLY_MESSAGE }
    if (question || getMode() === 'auto') {
      const response = z.discriminatedUnion('behavior', [
        z.object({ behavior: z.literal('allow'), toolUseID: z.literal(toolUseID),
          updatedInput: z.record(z.string(), z.unknown()).optional() }),
        z.object({ behavior: z.literal('deny'), toolUseID: z.literal(toolUseID), message: z.string() }),
      ]).parse(await request({ subtype: 'can_use_tool', tool_name: name, input, tool_use_id: toolUseID }))
      if (signal.aborted) return { behavior: 'deny', message: 'The permission request was cancelled.' }
      if (response.behavior === 'deny') return response
      if (question) {
        const updatedInput = z.object({
          questions: z.array(z.unknown()),
          answers: z.record(z.string(), z.string()),
        }).parse(response.updatedInput)
        return { behavior: 'allow', toolUseID, updatedInput }
      }
    }
    // The harness applies its policy when it receives the actual MCP call.
    return { behavior: 'allow', updatedInput: input, toolUseID }
  }
}
