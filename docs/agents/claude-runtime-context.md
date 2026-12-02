# Claude OAuth and context control

Status verified on 09/11/2026. This note preserves research conclusions about Anthropic, OpenCode and Hermes,
compares them with the current code and describes a possible evolution. It does not mean that this evolution is
implemented or that Anthropic has approved our product.

Claude Code connected to a subscription can serve as an engine for our app, through the CLI or Agent SDK. We can also
own our history and compaction without directly calling the API with its token. Claude Code's native loop remains
distinct from our orchestration and tool execution.

## What Anthropic confirms

The article [Use the Claude Agent SDK with your Claude plan](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan)
lists two dated changes: on June 15, 2026, Anthropic suspends the previously announced billing separation; on October 7,
it confirms that the SDK and `claude -p`, when connected to a Claude plan, still consume the plan limits. This suspension
is not a guarantee that it will remain in place permanently.

The [Agent SDK](https://code.claude.com/docs/en/agent-sdk/overview) launches the Claude Code binary. It retains its
native loop and context, with programmable checkpoints. The `anthropic` Client SDK calls the API: the application then
writes its own loop. Driving `claude -p` from Rust remains a documented interface; adding a Python or TypeScript
intermediary is not necessary to use the CLI's authentication.

The [legal page](https://code.claude.com/docs/en/legal-and-compliance) explicitly allows the user to sign in to the
unmodified binary with their subscription, including when hosted by a platform. It notably requires the Commercial
Terms for a host product, an intact binary, preserved authentication methods and an identity with its own billing for
each user. It prohibits the developer from collecting, storing or intermediating Claude.ai credentials and tokens.
This framework does not provide direct API access with the CLI's OAuth.

The SDK presentation nevertheless maintains a restriction on offering Claude.ai login or subscription limits in a
third-party product without prior approval. [SDK issue 512](https://github.com/anthropics/claude-agent-sdk-typescript/issues/512),
opened October 19, reports this ambiguity for an intact binary and native login; no visible official response resolved
it during the research. Do not present our architecture as approved by Anthropic.

[Official authentication](https://code.claude.com/docs/en/authentication) distinguishes native login from
`claude setup-token` for scripts/CI. The latter is technically supported, but our rule remains not to collect a Claude
token: the binary manages its connection. One exception (decision of 02/12/2026): the CLI account under the engine
sandbox on Linux and Windows gets the CLI login's current access token, read from the CLI's own file at each start,
never stored and never renewed by termorcharness (`engine-accounts.md`). Beware of an inherited API key: in `-p` mode it can take priority over login
and change billing. `--bare` does not use subscription authentication.

Three counters remain distinct: plan limits, Claude extra usage and API credits in the Console. The [monthly API
credits](https://support.claude.com/en/articles/17154008-monthly-api-credits-for-max-ultra-and-team-plans) of some
plans are used with the key for the linked Console organization; they do not cover Claude Code extra usage. An
API-equivalent cost shown is not a subscription bill.

## OpenCode demonstrates external context control

[Version 2.2.3 on October 30, 2026](https://github.com/anomalyco/opencode/releases/tag/v2.2.3) ships the Claude Agent
provider. The user signs into their CLI with `claude auth login`, then chooses it in `/connect`. In [PR
58782](https://github.com/anomalyco/opencode/pull/58782), its author says they obtained Anthropic's agreement. This is
an OpenCode statement; that agreement does not automatically extend to our product.

The [specification](https://github.com/anomalyco/opencode/blob/dev/specs/v2/claude-agent-provider.md) describes the
public SDK driving the installed binary, without reading its login or intercepting its HTTP requests. OpenCode history
is the source of truth. Claude retains a synchronized native session; exchanges it has not seen arrive in a
`<conversation-checkpoint>` message, without reasoning. Edits or cancellations require a branch or reconstruction.
This does not allow arbitrary reproduction of the entire native conversation from simple displayed messages.

[Launch options](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/plugin/provider/claude-agent/claude/query-options.ts)
disable built-in tools and automatic compaction. OpenCode supplies its MCP tools and manages its permissions.
[Session management](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/plugin/provider/claude-agent/claude/sessions.ts)
keeps Claude waiting at the tool boundary, then releases their results. The native process continues its loop; it is not
recreated for each inference. OpenCode manages compaction and synchronization of both histories.

## Hermes has two different integrations

| Path | Mechanism | Reported usage |
| --- | --- | --- |
| Provider `anthropic`, alias `claude` / `claude-code` | HTTP messages from Hermes; OAuth possibly borrowed | Max with extra usage; Pro unsupported |
| Claude Subscription DirectSDK Experimental | Connected official binary, stream-json and local relay | Pro/Max reported; rights and extra usage depend on the account |

The first row comes from [Hermes providers](https://github.com/NousResearch/hermes-agent/blob/main/website/docs/integrations/providers.md).
The second comes from the [official Nous Research plugin](https://raw.githubusercontent.com/NousResearch/hermes-official-plugins/main/claude-subscription-directsdk/README.md).
Despite its name, this plugin does not use the Python Agent SDK package. It remains experimental; "official" does not
mean approved by Anthropic. No Anthropic agreement specific to this integration was found.

Its [transport](https://raw.githubusercontent.com/NousResearch/hermes-official-plugins/main/claude-subscription-directsdk/directsdk.py)
creates a process per request, replays canonical history, disables native compaction and lets Hermes execute tools. It
preserves signed reasoning blocks when their projection is compatible. Its [HTTP relay](https://raw.githubusercontent.com/NousResearch/hermes-official-plugins/main/claude-subscription-directsdk/admission.py)
limits generations and adjusts some context/cache items; authorization headers pass through it in memory. This mechanism
is more intrusive than the public SDK used by OpenCode. It depends on version-sensitive interfaces. The [changelog](https://raw.githubusercontent.com/NousResearch/hermes-official-plugins/main/claude-subscription-directsdk/CHANGELOG.md)
also contains unreleased changes: distinguish the code on `main` from the plugin pinned in the catalog.

## What we already have

Paths below are relative to the repository root, as seen in the working tree on 09/11/2026.

| Responsibility | Current code | Consequence |
| --- | --- | --- |
| Official CLI and identity | `crates/termorcharness-engine-claude/src/lib.rs`, `crates/termorcharness-engine-claude/src/auth.rs` | Claude retains and renews its login; our instances choose its folder |
| Tools and permissions | `crates/termorcharness-engine-claude/src/engine/control.rs`, `crates/termorcharness-core/src/harness/turn/mod.rs` | We already run our tools; Claude waits for their result |
| Active conversation | `crates/termorcharness-engine-claude/src/engine/mod.rs` | The same process receives successive messages and retains its context |
| Durable history | `crates/termorcharness-store/src/transcript/`, journal | Redacted audit source; transcript is a projection with capped blocks |
| Restart and reopen | `crates/termorcharness-core/src/harness/resume/recap.rs`, `host/termorcharness-host/src/engine_restart.rs` | Since 01/12/2026, Claude Code resumes its kept session (`--resume`); the recap after an engine switch, a restore or a refused resume ([task-runtime.md](task-runtime.md#history-and-resume)) |
| Context measurement | `crates/termorcharness-engine-claude/src/engine/mod.rs`, `docs/agents/context-usage.md` | Reads native context; not a message selection policy |
| End of turn | `crates/termorcharness-core/src/harness/turn/mod.rs` | `EngineStep::Done` ends the turn without independently checking the whole objective |

Our command already uses `--tools ""`, a controlled MCP server, `--strict-mcp-config`, `--setting-sources=` and
`--safe-mode`. Since 01/12/2026 a task's session is kept on disk, in termorcharness's folder of the account, and
removed with the task; `--no-session-persistence` stays for the CLI account (the machine's `~/.claude`), sub-agents,
auxiliary sessions and web searches. That flag prevents native persistence on disk, not context retention in the active
process.

The current recap notably keeps requests and latest answers, failures, interruptions and changed files, with a budget
of 12,000 characters and excerpts capped at 2,000. It does not replay the entire tool chain. It remains a useful fallback,
but it is neither exhaustive memory nor continuous compaction. See also [engine restarts](engine-restarts.md) and
[accounts](engine-accounts.md).

## Proposed evolution for our harness

The lesson from OpenCode is to strengthen our context layer around the existing CLI. Our tool execution is already close
to the pause/resume mechanism described above. Replacing this adapter with an SDK is not enough by itself to improve
memory.

1. **Shared durable context.** Define a versioned representation of messages, tool calls/results, attachments, engine
   changes and interruptions. The journal remains the audit source; the context projection must respect masking, taint
   and image limits. Do not blindly reuse displayable JSONL as a replayable native payload.
2. **Native Claude resume.** Done on 01/12/2026: private persistence in the account's folder under the data folder,
   the session ID journaled with the task, deleted with it (and by a factory reset), never on the CLI account; a fork
   does not reuse it; a refused resume switches to the recap. A task whose message held a masked value, or that is
   tainted, never resumes natively and loses its transcripts when it closes. Not settled: retention of the transcripts of
   a task kept for a long time, and backups of the data folder, which hold them unredacted.
3. **Our own compaction.** Choose thresholds based on measured context, keep recent exchanges and summarize objectives,
   decisions, evidence, errors and remaining work. Save the new context before switching. Disable native compaction only
   when this path is reliable. Use documented controls and native branch/resume operations; do not manually rewrite
   internal transcripts.
4. **End verification.** Distinguish end of turn from objective achieved. For a verifiable task, associate criteria and
   evidence; any automatic continuation must remain bounded by budget, cancellation and lack of progress. This check is
   independent of the CLI/SDK choice and is not universal proof of success.

`termorcharness-core` remains the owner of shared rules, `termorcharness-engine-claude` of Claude sessions and their synchronization,
and the host resolves instances and programs. Any experimental feature follows existing dev mode. The details of
Claude resume are not applied to Codex or ACP without checking their contracts.

## Checks needed before a validated implementation

- Interruption after a tool action and before its result is returned: do not replay a side-effecting action whose success
  is ambiguous; keep the known result or report that verification remains to be done.
- Interrupted compaction: keep the old context, without a summary loop or journal deletion.
- Resume: same instance and task, compatible programs, paired calls and results, no copying secrets from a native cache
  into the journal or another engine.
- Restore or engine change: report that the folder and kernel variables may differ from retained memory; preserve
  isolation between tasks and accounts.
- Contract tests on the real CLI, resume/cancellation cases, then app verification. Cost and quota checks must observe
  the real account; a cost at catalog rates does not prove the billed amount.

This note does not change runtime behavior. The next proposed technical step is a bounded prototype of native Claude
resume and context projection, before automatic compaction. The authorization scope of our distribution still needs to
be qualified against Anthropic's terms; the agreement reported by OpenCode does not settle it.

## Experimental implementation on 09/11/2026

The first public Agent SDK path and shared task loop are now implemented behind flags. Since 12/11/2026 the SDK path
(`claude.sdk`) is on by default; the task loop flags stay off. The default changes the transport, not the open question
above about Anthropic's terms.
Operational details, limitations and evidence are in [task-runtime.md](task-runtime.md). The SDK retains the official
binary and its authentication; the harness owns context projection, compaction, declared criteria, independent review
and bounded corrections. Codex 0.164.0 reconstructs its context after restart: native resume does not retain the tool
attestation required by our contract. Do not confuse these checkpoints with ownership of the provider's inference loop.
