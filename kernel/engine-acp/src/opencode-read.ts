import { Effect } from "effect"

export default {
  id: "orcharness.kernel-read",
  effect(ctx) {
    return ctx.tool.transform((editor) => {
      editor.update("read", (tool) => {
        tool.description = "Read a regular text file within the task through the Orcharness kernel. Use offset and limit to select lines."
        // The default permission for native read stays denied if this replacement fails to load.
        tool.options = { permission: "kernel_read_text", codemode: false }
        tool.output = undefined
        tool.execute = (input, context) =>
          context.tool.call("kernel_read_text", { ...input, _orcharnessCallId: context.id }).pipe(
            Effect.map((result) => ({ content: result.content })),
          )
      })
    })
  },
}
