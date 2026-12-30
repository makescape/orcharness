<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Images sent to the model

A cell shows an image to the model (DEV-ESC-34, 07/11/2026): `orcharness.show(chemin_ou_figure)` (path, PNG, JPEG, GIF or WebP bytes, matplotlib figure or axes, PIL image, object with `_repr_png_`), matplotlib figures still open at the end of a cell, or passed to `plt.show()` (like a notebook; `MPLBACKEND=Agg` by default, `plt.show` set when pyplot is imported), and images from an `mcp.call` result. The image travels as base64 in the `image.show` HostCall frame (bytes, not a shared file: frame is at most 8 MiB, image at most 2 MiB), read-only, allowed in every mode. Sole owner of the rule, `orcharness-kernel-core`: `image.rs` decides from bytes alone (format from signature, size from header, complete structure: PNG chunks through IEND, JPEG EOI, WebP RIFF size, without decoding), because an image refused by a provider would remain in the conversation and make every following request fail; `harness/images.rs` stores the image by its sha256 in `scratch/<task>/images/` (outside the kernel HOME, deleted with the task), journals `kernel.image` (`sha256`, `mimeType`, size, `label`, `source` `show` or `mcp`, `toolId`, and since 0.6.8 `path`, where it was kept, which the transcript's `ImageRef` repeats so that a client of the same machine shows it to the user) and attaches it to the cell's `ToolResult` (`images`). **Limits** (`MAX_IMAGE_EDGE`, `MAX_IMAGE_BYTES` from `orcharness-kernel-frames`, copied into `orcharness_kernel_python.py` and checked by a test): 1568 px on the longest side, 2 MiB encoded, 4 images per cell and 10 per turn (`MAX_IMAGES_PER_CELL`, `MAX_IMAGES_PER_TURN`); beyond this, the model sees why (`HostError` in the cell, line `[figure 2 not shown to the model: …]` for a figure, `orcharnessImages` from an MCP result). The kernel resizes an image that is too large and converts another format with Pillow if installed (PNG, then JPEG if the PNG exceeds the limit); without Pillow, it sends it as is and reports the refusal. A figure is rendered at its dpi, bounded to fit within 1568 px, without Pillow. Engine format: Codex receives an `inputImage` after the text, with `imageUrl` as a base64 `data:` URL (`DynamicToolCallOutputContentItem` in app-server schema 0.164, verified by contract test), and a line tells it to pass the image to `image(...)` when it called `run_code` from `exec` (Code Mode); Claude receives an MCP `ImageContent` block (`type: image`, base64 `data`, `mimeType`) in the `run_code` result, and an ACP agent gets the same block through the `run_code` bridge (`bridge::tool_result` in `orcharness-kernel-engine-acp`). Text rendered to the model lists attached images (`--- images attached (n) ---`). **Never base64 in the journal**: `host.call` for `image.show` keeps `base64Chars`, `mcp.call` its summary, and `Journal::append` removes a `data:image/…;base64,` URL and the `data` of any `image` part from every event (`strip_images` in `orcharness-kernel-store`). The transcript represents a cell's images by their sha256 (`ToolResult.images`), and the console says "1 image envoyée au modèle" (1 image sent to the model), without a thumbnail: the image cannot yet be read from the window. A sub-agent does not send images (`image.show` refused, its report is text). An image is neither redacted nor read; since 08/11/2026 (DEV-ESC-88), its origin taints the task: `orcharness.show` of a file marked secret or stored in a secret store (the kernel sends `path`), an `orcharness.show` image from a cell that encountered a secret, an MCP image whose parameters name a file marked secret (`TaintSource::Image`, `CellImages`; details in `docs/agents/taint.md`, "Images"). The model reads this at the end of the cell output; a secret in an image from elsewhere is still sent to the provider without tainting the task. The container bench prompt (`TOOL_DESCRIPTION`) does not announce `orcharness.show` (decision from 07/11/2026): its measurements remain comparable, and only orcharness mode learns about it through `INSTRUCTIONS`. Not verified without a real turn: that Claude Code passes the image to the model, and that Codex Code Mode shows it to the model.

## Images the user joins to a message

A message may carry images (01/12/2026, parity gap 3): the optional `images` field of `harness_start`, `harness_resume`
and `harness_send` (`ImageInput` in `packages/harness-client`: `content`, a `data:image/png|jpeg|gif|webp;base64,` URL,
and an optional `name`). The field alone needs no `PROTOCOL_VERSION` bump: a client that sends none is unchanged, and a host
older than this field ignores it (the bump to 2 the same day is for removed methods, `rpc/src/lib.rs`). They are checked once, at the RPC boundary (`ToolImage::from_data_url` in `image.rs`, called by
`attachments::decode_images` in `orcharness-kernel-host`): the claimed type must be one of the four formats, then the bytes
alone decide (`ToolImage::joined`, also for a message read back from its line): complete structure and 10 per
message (`MAX_IMAGES_PER_TURN`). A user attachment must fit 3,750,000 bytes
(`MAX_USER_IMAGE_BYTES`) and 3000 px on its longest side (`MAX_USER_IMAGE_EDGE`).
Smaller images keep their exact bytes. Larger pastes are decoded with a 256 MiB
allocation limit and resized proportionally. Alpha images stay PNG, others use JPEG.
For animated images that require resizing, only the first frame is sent.
The input is capped at 32 MiB before decoding. Resizing stops at 40 million
source pixels or 16,384 px per side. Unreadable or unsafe oversized images
fail admission for the whole message. Kernel figures keep their 1568 px and
2 MiB limits. A 5120 x 2880 screenshot becomes at most 3000 x 1688.
The indexed refusal names the failing field and omits the input. All RPC
errors additionally pass through `public_error` to suppress echoed data.
A message may hold only images. Its text is then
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
(`userMessage` in `kernel/claude-sdk/src/protocol.ts`). An ACP agent, through the kernel driver or the native one (`agy`), whose `initialize` announces
`agentCapabilities.promptCapabilities.image` (OpenCode 2.2.6 does) gets ACP `image` blocks (`mimeType`, base64 `data`)
after the text of its `session/prompt`; one that does not refuses the turn before anything is sent ("<agent> takes no
image attached to a message (its initialize does not announce promptCapabilities.image)"). Any other engine (OpenRouter,
the API engines) refuses a turn with images ("this engine does not take an image attached to a message"). The journal keeps `engine.user_images` in the turn (each image
by `sha256`, `mimeType`, size and `label`, never its bytes, through `ToolImage`'s serialization and `strip_images`),
which the transcript shows as "Images attached: capture.png.". Not verified without a real turn: that either provider
shows the image to the model.

## A sound joined to a message

A recording is an attachment like another: a file of the task folder, named in the text. When the model listens, it also gets
the sound itself.

- **Which models listen.** `harness_models` gives `inputModalities` for Codex, on the Kernel and on Bash (`text`, `image`,
  `audio`), as Codex's catalog says. The field is absent when an engine does not say: nothing is to be assumed then.
- **What counts as a sound** (`shared/sound.rs`): `.wav`, `.mp3`, `.m4a`, `.ogg` and `.webm`, whose first bytes are those of that
  format. Any other file stays a file, since a provider would refuse the whole message for it.
- **Codex** gets an `audio` `UserInput` item with a `url` data URL, after the text and the images, in `turn/start`. The engine
  looks at the model of the turn first: one that does not listen takes the item without an error and answers as if nothing was
  there. It gets the text alone.
- **The bytes are those the user sent.** The Kernel keeps them from the request (`Engine::attach_sounds`). The run of Bash reads
  the file again (`--sound <sha256>:<path>`), never through a link, and fails the turn when its sha256 is another one.
- Every other engine reads the file, or not. A message added to a running turn (`turn/steer`) carries no attachment.

Checked with Codex 0.180.0 on a real account: `gpt-6.3-astra` wrote down a spoken sentence word for word in the five formats;
`gpt-6.2-astra` took the same item without an error and heard nothing.
