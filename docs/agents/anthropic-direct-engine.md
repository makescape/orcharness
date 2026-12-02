<!-- Design note, 2026-11-23. Nothing here is implemented. -->

## A direct Anthropic engine: design note

### Decision (24/11/2026)

The owner set the direct engine aside. An Anthropic Console API key is pay-per-use. The only other path identified in
this study for reaching `/v1/messages` with a subscription requires identifying as Claude Code. Unharnessed does this
with the `claude-code-20250219` and `oauth-2025-04-20` headers, `user-agent: claude-cli`, and Claude Code's system
prompt and tool names. Unharnessed's own login warning says the account can be restricted or banned. termorcharness will
keep using the official Claude Code integration for subscriptions.

Status: proposal, not implemented. Written to decide whether to build it.

### Why

Every Claude task goes through Claude Code (`termorcharness-engine-claude`, the SDK bridge or `claude -p`). Claude Code owns the
conversation, so the harness cannot keep what Claude Code drops. The case that costs Terminal-Bench tasks: a response cut at
the 128,000 output-token limit while the model was still reasoning. Claude Code discards that reasoning and asks again; the
model starts from nothing, reasons as long, and never acts. The harness's answer today (commit 795bb1a) is to interrupt and
continue with `CONTINUE_TASK_AFTER_CUT`, once since commit d66e0cb (it was four), without the reasoning: replaying the signed thinking block is
the only documented way to keep it, and neither Claude Code nor the Agent SDK allows it. A harness that calls the Messages API
itself (Unharnessed does) keeps the block in its history and goes on: observed on `photonic-waveguide-routing`, passed in 21
turns on our server with our account.

Two smaller gains come with it: no second permission layer (Claude Code's auto-mode classifier, see
`permission-modes.md`), and no dependency on Claude Code's own prompt, tools list and updates.

### What exists to build on

- `host/termorcharness-host/src/engines/openrouter/` (`direct.rs` 712 lines, `transport.rs` 345, `response.rs` 309, plus
  `openrouter.rs` 181): the only engine where the harness keeps the history (`history: Vec<Value>`) and runs the tool loop
  through `Engine::next`. OpenAI chat protocol only (`PROTOCOL = "openai-chat"`), `reqwest::blocking`. `providers.declarative`
  reuses it.
- The `Engine` trait (`crates/termorcharness-core/src/engine.rs`): three required methods (`name`, `start_turn`, `next`), the rest
  optional. `EngineStep::{Say, Delta, UseTool, Usage, Event, Done}` is all a direct engine needs.
- `--claude-api-key-file` (bench binary only) already reads an API key from a file it deletes at once, masks it and
  journals only that a key file was given. It still drives Claude Code.

### Shape

A second direct engine beside OpenRouter's, `anthropic@termorcharness`, speaking the Messages API:

1. Transport: `POST /v1/messages`, streaming (SSE), the same blocking client and cancellation points as `transport.rs`.
2. History in the harness, as content blocks. Thinking blocks are stored whole, signature included, and sent back unchanged
   in the next request: this is the point of the engine. A response cut by `max_tokens` keeps its blocks and is continued
   by a new request, not restarted.
3. Request parameters: adaptive thinking with summarized display, effort from the session, `max_tokens` at the model's limit,
   prompt caching with breakpoints on the system prompt, the tool list and the last stable turn.
4. Tools: `run_code` and the other kernel tools as ordinary tool definitions; results go back as `tool_result` blocks,
   images included (the kernel already produces MCP image content).
5. Usage and budget: `usage` of each response mapped to `TokenUsage`, cost from the declared prices, the same journal events
   as the other engines (`engine.anthropic.request`, `.usage`).
6. Refusals and overload: `stop_reason` `refusal` ends the turn as today's `engine.claude.refusal`; 429 and 529 follow the
   retry rules of `transport.rs`.
7. Context: compaction is the harness's (`runtime.context`), since no CLI does it for us.

Not in scope of a first version: sub-agents through this engine, web search (the engine has no CLI to borrow one from: the
server-side search tool of the API would be the equivalent), native-mode sessions.

### Account, and what it changes for users

The Messages API takes an API key. A Claude subscription login does not authorize it, and the harness must not use
subscription tokens outside the official programs. So this engine is opt-in, for a user who has an Anthropic Console key,
kept in the machine's vault like a declarative provider's. The subscription path through Claude Code stays the default.

### Cost to build

| Part | Estimate |
|---|---|
| Transport and SSE parsing, blocks, cut continuation | 900 to 1,200 lines |
| Engine (`start_turn`, `next`, history, caching, usage) | 600 to 800 lines |
| Catalog, prices, account storage, host and CLI wiring | 300 to 400 lines |
| Tests: a scripted HTTP server (the OpenRouter tests' pattern), cut-with-thinking, refusal, cache breakpoints | 700 to 900 lines |

Roughly the size of the OpenRouter engine and its tests again. A contract test against the real API, ignored by default,
is needed for the thinking-block replay: it is the one behaviour a scripted server cannot prove.

### How to know it was worth it

On the server, with an API key, the four tasks Unharnessed passes and we do not (`atrx-vep-crispr`, `formal-crypto`,
`photonic-waveguide-routing`, `live-database-cutover`), then a full one-attempt run out of 66 beside the Claude Code engine's.
Unverified until then: that the replayed thinking block is accepted after a `max_tokens` cut on Opus 5.5 with adaptive
thinking, and what the run costs against Claude Code's cache behaviour.
