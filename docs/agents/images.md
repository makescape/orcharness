<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Images sent to the model

A cell shows an image to the model (DEV-ESC-34, 07/11/2026): `termorcharness.show(chemin_ou_figure)` (path, PNG, JPEG, GIF or WebP bytes, matplotlib figure or axes, PIL image, object with `_repr_png_`), matplotlib figures still open at the end of a cell, or passed to `plt.show()` (like a notebook; `MPLBACKEND=Agg` by default, `plt.show` set when pyplot is imported), and images from an `mcp.call` result. The image travels as base64 in the `image.show` HostCall frame (bytes, not a shared file: frame is at most 8 MiB, image at most 2 MiB), read-only, allowed in every mode. Sole owner of the rule, `termorcharness-core`: `image.rs` decides from bytes alone (format from signature, size from header, complete structure: PNG chunks through IEND, JPEG EOI, WebP RIFF size, without decoding), because an image refused by a provider would remain in the conversation and make every following request fail; `harness/images.rs` stores the image by its sha256 in `scratch/<task>/images/` (outside the kernel HOME, deleted with the task), journals `kernel.image` (`sha256`, `mimeType`, size, `label`, `source` `show` or `mcp`, `toolId`) and attaches it to the cell's `ToolResult` (`images`). **Limits** (`MAX_IMAGE_EDGE`, `MAX_IMAGE_BYTES` from `termorcharness-protocol`, copied into `termorcharness_kernel.py` and checked by a test): 1568 px on the longest side, 2 MiB encoded, 4 images per cell and 10 per turn (`MAX_IMAGES_PER_CELL`, `MAX_IMAGES_PER_TURN`); beyond this, the model sees why (`HostError` in the cell, line `[figure 2 not shown to the model: …]` for a figure, `termorcharnessImages` from an MCP result). The kernel resizes an image that is too large and converts another format with Pillow if installed (PNG, then JPEG if the PNG exceeds the limit); without Pillow, it sends it as is and reports the refusal. A figure is rendered at its dpi, bounded to fit within 1568 px, without Pillow. Engine format: Codex receives an `inputImage` after the text, with `imageUrl` as a base64 `data:` URL (`DynamicToolCallOutputContentItem` in app-server schema 0.164, verified by contract test), and a line tells it to pass the image to `image(...)` when it called `run_code` from `exec` (Code Mode); Claude receives an MCP `ImageContent` block (`type: image`, base64 `data`, `mimeType`) in the `run_code` result, and an ACP agent gets the same block through the `run_code` bridge (`bridge::tool_result` in `termorcharness-engine-acp`). Text rendered to the model lists attached images (`--- images attached (n) ---`). **Never base64 in the journal**: `host.call` for `image.show` keeps `base64Chars`, `mcp.call` its summary, and `Journal::append` removes a `data:image/…;base64,` URL and the `data` of any `image` part from every event (`strip_images` in `termorcharness-store`). The transcript represents a cell's images by their sha256 (`ToolResult.images`), and the console says "1 image envoyée au modèle" (1 image sent to the model), without a thumbnail: the image cannot yet be read from the window. A sub-agent does not send images (`image.show` refused, its report is text). An image is neither redacted nor read; since 08/11/2026 (DEV-ESC-88), its origin taints the task: `termorcharness.show` of a file marked secret or stored in a secret store (the kernel sends `path`), an `termorcharness.show` image from a cell that encountered a secret, an MCP image whose parameters name a file marked secret (`TaintSource::Image`, `CellImages`; details in `docs/agents/taint.md`, "Images"). The model reads this at the end of the cell output; a secret in an image from elsewhere is still sent to the provider without tainting the task. The container bench prompt (`TOOL_DESCRIPTION`) does not announce `termorcharness.show` (decision from 07/11/2026): its measurements remain comparable, and only termorcharness mode learns about it through `INSTRUCTIONS`. Not verified without a real turn: that Claude Code passes the image to the model, and that Codex Code Mode shows it to the model.

## Images the user joins to a message

A message may carry images (01/12/2026, parity gap 3): the optional `images` field of `harness_start`, `harness_resume`
and `harness_send` (`ImageInput` in `packages/harness-client`: `content`, a `data:image/png|jpeg|gif|webp;base64,` URL,
and an optional `name`). The field alone needs no `PROTOCOL_VERSION` bump: a client that sends none is unchanged, and a host
older than this field ignores it (the bump to 2 the same day is for removed methods, `host/termorcharness-rpc/src/lib.rs`). They are checked once, at the RPC boundary (`ToolImage::from_data_url` in `image.rs`, called by
`attachments::decode_images` in `termorcharness-host`): the claimed type must be one of the four formats, then the bytes
alone decide (`ToolImage::joined`, also for a message read back from its line): complete structure and 10 per
message (`MAX_IMAGES_PER_TURN`) as a cell's images, but 3,750,000 bytes (`MAX_USER_IMAGE_BYTES`) and 3000 px on the longest side (`MAX_USER_IMAGE_EDGE`), not 1568
(02/12/2026). 1568 px is the size Claude reads unscaled, the one the kernel shrinks a cell's figure to; the harness has no
image codec to shrink a joined one, and need not: Anthropic takes up to 8000x8000 px and OpenAI any size within its
patch limits, both downscaling themselves. 3000 px because Anthropic refuses larger images once a request holds more
than 20, earlier turns included, and names 3000 px as safe on every platform
(https://platform.claude.com/docs/en/build-with-claude/vision, "Request limits";
https://developers.openai.com/api/docs/guides/images-vision, "Image input requirements"). A 2880x1800 screenshot of a
high-density screen passes. The bytes are not a cell's 2 MiB either, which a PNG screenshot often exceeds: 3,750,000,
5 MB in base64, the per-image limit of Amazon Bedrock and Google-managed Vertex, the lowest a provider sets (the Claude
API takes 10 MB; same page). A 3 MB PNG passes; one of 3,760,000 bytes is refused (« 3760000 octets, au-delà de la limite
de 3750000 octets »). A message that fails is refused whole, in French, before anything is admitted, its error naming the element and never
repeating what the client sent (« images[0] refusée : 4000x10 px, au-delà de 3000 px sur son plus grand côté »; a
malformed element: « images[1].content : une chaîne est attendue »). Every RPC parameter error follows the same rule
(`invalid_params` in `rpc.rs`): the kind of error and what was expected, never the value. A message may hold only images: its text is then
empty. Unlike `attachments`, they are never written to the task folder. A keyed admission (`message-queue.md`) stages
their bytes beside its files (`queued-turns/<id>/image-<n>`, reference marked `image: true` with its size and sha256)
and recovers them as images.

The host gives them to the engine before each turn (`Engine::attach_images`, an empty list too, so that images a turn
never sent are not sent by the next one), and takes them back when the turn fails, whether before reaching the engine
or after (`run_with_images` in `session.rs`). The next `start_turn` or `continue_turn` takes them before anything that
can fail, sends them and forgets them. The
signatures of `start_turn` and `continue_turn` are unchanged: every engine and every caller of the harness turn stays
as it was. Codex gets an `image` `UserInput` item with a `url` data URL after the text in `turn/start` (app-server schema
0.171; not checked against 0.164 by a real turn). Claude Code gets the images first, as base64 `image` blocks, then the
text, in the `content` of its `user` frame; the SDK bridge passes those two block kinds and refuses any other
(`userMessage` in `claude-sdk/src/protocol.ts`). An ACP agent, through the kernel driver or the native one (`agy`), whose `initialize` announces
`agentCapabilities.promptCapabilities.image` (OpenCode 2.2.6 does) gets ACP `image` blocks (`mimeType`, base64 `data`)
after the text of its `session/prompt`; one that does not refuses the turn before anything is sent (« <agent> ne prend
pas d’image jointe à un message (son initialize n’annonce pas promptCapabilities.image) »). Any other engine (OpenRouter,
the API engines) refuses a turn with images (« ce moteur ne prend pas d’image jointe à un message »). The journal keeps `engine.user_images` in the turn (each image
by `sha256`, `mimeType`, size and `label`, never its bytes, through `ToolImage`'s serialization and `strip_images`),
which the transcript shows as « Images jointes : capture.png. ». Not verified without a real turn: that either provider
shows the image to the model.
