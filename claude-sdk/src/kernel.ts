import { createSdkMcpServer } from '@anthropic-ai/claude-agent-sdk'
import { z } from 'zod'
import type { toolDefinition } from './protocol'

type Definition = z.infer<typeof toolDefinition>
type Call = (name: string, arguments_: Record<string, unknown>) => Promise<unknown>

/** The schema of a tool as zod reads it whole, or why not: an object's schema is required. */
function objectSchema(definition: Definition) {
  try {
    const schema = z.fromJSONSchema(definition.inputSchema)
    if (schema instanceof z.ZodObject) return schema
  } catch {}
  return new Error(`Object schema required: ${definition.name}`)
}

/** The in-process `kernel` server: each tool the host listed, registered with its whole schema, so
 * properties the schema leaves free (`additionalProperties`) reach the host as the model wrote them;
 * a shape alone would be rebuilt as an object that drops them. A native MCP tool (`codemode: false`)
 * whose schema zod cannot read is left out and said through `warn`: its server stays reachable from
 * run_code. run_code itself must read. Returns the server and the tools registered. */
export function kernelServer(definitions: Definition[], call: Call, warn: (text: string) => void) {
  const kernel = createSdkMcpServer({ name: 'kernel', version: '1', tools: [] })
  const names: string[] = []
  for (const definition of definitions) {
    const schema = objectSchema(definition)
    if (schema instanceof Error) {
      if (definition.name === 'run_code') throw schema
      warn(`[termorcharness] ${schema.message}\n`)
      continue
    }
    kernel.instance.registerTool(definition.name, { description: definition.description, inputSchema: schema },
      (arguments_: Record<string, unknown>) => call(definition.name, arguments_) as never)
    names.push(definition.name)
  }
  return { kernel, names }
}
