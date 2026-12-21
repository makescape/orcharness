<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Text streaming

Text appears while the model writes it: `EngineStep::Delta` (`stream_event` via `--include-partial-messages` for Claude,
`item/agentMessage/delta`, `item/plan/delta` and `item/reasoning/summaryTextDelta` for Codex), `EventSink::delta`, `Update::Delta`. This is the
only exception to "nothing reaches the window before the journal": a delta is never journaled; the following entry replaces
it (`settled`, `harness-runs.ts`). A delta is masked as a stream before `EventSink::delta` (known values and known formats, each
stream's end held back while it may be the start of a secret, bounded): see "Live deltas" in [taint.md](taint.md). What
reaches the window may therefore come in pieces other than the engine's, never other bytes when nothing is masked. The sent message appears immediately (`pending`), until its entry arrives. orcharness mode
instructions (`INSTRUCTIONS`) prohibit em dashes in responses (request from 06/11/2026); what the model reads (instructions,
mode notes, rules block, refusals) never puts "orcharness" and "sandbox" in the same sentence (DEV-ESC-60, tested by
`orcharness_kernel_beside_sandbox`): it says an isolated kernel, without the product name; bench prompts (container, native) stay as
they are so measurements remain comparable.


## Nested tool activity

The existing `activity` stream supplies `kernel.exec` (the tool ID and request sequence),
`host.call` and `host.result` in commit order. A cell belongs to the `tool.requested` entry
with that sequence and tool ID. Its tool result closes the branch. Host operations do
not add top-level transcript entries or count as extra model tool requests.

The live view contains a known method name, the HTTP origin for a web fetch, success,
and the numeric result count or HTTP status when reported. Arguments, URL paths and
queries, raw outputs and error bodies stay out of these updates. For a reopened task,
the same boundaries can be read from its journal and matched to its visible tool entries.

## Plans

A completed Codex plan item or Claude SDK `propose_plan` call commits `engine.plan` with `{ "text": "<Markdown>" }`.
The projector emits one assistant entry with `{ "type": "plan", "text": "<Markdown>" }` in its content, both live
and in the stored transcript. While Claude's main-thread `propose_plan` tool input streams, the adapter decodes the
`plan` string from `input_json_delta` frames and emits text deltas. It waits for complete JSON escapes, including
Unicode surrogate pairs. The client replaces the preview with the committed plan entry. Both engines use the completed
item or call as the source of the final text. Their preview deltas are never journaled or saved as a text block.
