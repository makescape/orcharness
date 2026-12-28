# Going on in a conversation held outside the harness (`nativeImport`)

A client that shows a conversation of the machine's own Claude Code or Codex can start a session that goes on in it: the
engine reads the whole conversation as its own, not a summary. The original is never written. Code:
`rpc/src/native_import.rs` (contract), `kernel/host/src/native_import.rs`, `kernel/engine-claude/src/engine/adopt.rs`,
`kernel/engine-codex/src/engine/adopt.rs`, `bash/src/daemon/import.rs`, and the reader both compile, `shared/native_import.rs`.

`harness_status` announces it with `nativeImportProtocol: 1` and `nativeImportProviders`, one row per provider:
`{provider, resumable, refused?: {code, reason}}`. An older host ignores `nativeImport` and starts an empty conversation: a
client sends it only to a host that announces the protocol, for a provider it says `resumable`.

| Host | Claude Code | Codex |
| --- | --- | --- |
| Kernel | yes, unless `runtime.context` is on | yes, unless `runtime.context` is on |
| Orcharness Bash | yes | yes |

## Check, then start

```
client                                host
  │ harness_native_import_check         │  finds the file by its id, reads it once,
  │ {repo, engine, account?, instance?, │  checks digest, folder, account
  │  nativeImport: {provider,           │
  │  externalId, revision}}             │
  ├────────────────────────────────────>│
  │<────────────────────────────────────┤  {status: "ready", origin, accountBinding, sourceBytes}
  │                                     │  or {status: "refused", code, reason, taskId?}
  │ harness_start + idempotencyKey      │
  │ + nativeImport with accountBinding  │  checks everything again, keeps a copy, takes the
  ├────────────────────────────────────>│  conversation, then starts
  │<────────────────────────────────────┤  the session, or {nativeImportRefused: {code, reason, taskId?}}
```

The client names the conversation (`externalId`, a lowercase UUID) and the SHA-256 of the file it read (`revision`). It
never sends a path and never receives one of the CLI's history. The check starts nothing and asks nothing of a model.
`accountBinding` is an opaque digest of the account, to hand back in the start. A start with `nativeImport` needs a key and a
binding, and takes no goal, workers nor orchestration system.

| `code` | Meaning |
| --- | --- |
| `engine_unsupported` | This engine cannot go on in that provider's conversations here |
| `not_found` | The CLI's history has no such conversation (`~/.claude/projects`, `~/.codex`) |
| `source_changed` | The file is no longer the one the client read |
| `source_unreadable` | A link, over 64 MiB, not a whole conversation, or an item Codex would drop |
| `other_project` | It was held outside the session's project |
| `other_account` | It belongs to another account than the one signed in, or that account changed since the check |
| `account_unverified` | It names no account, or the one signed in cannot be told |
| `already_adopted` | A session goes on in it already: `taskId` |

A refusal starts nothing and leaves the key free. The host never starts with a summary instead.

## Once per conversation

The admission of the key ([start-admissions.md](start-admissions.md)) covers a repeated start, across restarts. The
conversation itself is taken by one session at a time, whatever the key: a table of the journal on Kernel
(`native_imports`), the session's record on Bash. Deleting the session frees it.

## How the engine goes on, and why the original stays as it was

The host keeps the bytes it checked (`<data>/native-imports/<task>/` on Kernel, the session's folder on Bash), and gives the
engine only that copy.

**Claude Code** (measured on 2.1.358). `--resume <id>` finds the conversation from any folder but writes in its file at
load, before any message. `--resume <copy> --fork-session --session-id <new id>` reads the copy, never writes in it, and
opens a session of its own whose `derived-from` row names the original. Nothing is written if no turn happens. The cost the
original had is subtracted from that of the fork. The next turns, a restart and a reopening resume the fork by its own id.

On the CLI login of macOS, that fork is in the machine's `~/.claude/projects`: the sign-in is bound to that folder. On Kernel it is
the only session of a task kept there. Deleting the task removes it by its exact id.

**Codex** (measured on 0.164.0, the pinned version, and 0.180.0). A resumed or forked thread takes neither `dynamicTools` nor
`experimentalRawEvents`: it would have Codex's own tools, lack the harness's, and nothing would say which ones it was given. The
host opens an ordinary thread, with the same tools and the same checks as any session, then gives it the original's items with
`thread/inject_items`, in order, without its `additional_tools` and its developer and system messages. The model reads them
between the instructions and the first message. A history that was rolled back, or compacted without its replacement, is refused
(`source_unreadable`). So is one that holds an item of a type 0.164.0 does not know: Codex answers without an error, and drops it.

- On Bash, the next turns resume that thread.
- On Kernel, threads are ephemeral and Codex writes nothing of them. Each new one starts from the kept copy again: after a
  restart or a reopening, other context limits, or a restored checkpoint. The harness's notes on the task (its folder, its
  mode, the recap of its own turns) come after the conversation, as a developer message, since they came after it. The
  copy is given word for word each time. The session's own turns come back as a recap, as in any Codex session on Kernel.
- On Kernel, a conversation whose last request held more tokens than the turn's model reads is refused before the message is
  sent, with both numbers: choose a larger context. Codex says the size itself (`token_count`). Without it, Codex decides.

The account is the workspace and the user the conversation names (`creator_account_id`, `creator_user_id`). `account/read` gives
both from a version later than 0.164.0. With 0.164.0, the user comes from the claims of the CLI's access token, when Kernel
borrows it; a sign-in of its own is then `account_unverified`.

## Afterwards

- A reopened or restarted session goes on in the same conversation, named in the journal (`engine.claude.adopted {sessionId,
  externalId}`, then `engine.claude.resume`). If the engine refuses it, the message is not sent and the error says so.
  This replaces the recap of an ordinary session ([engine-restarts.md](engine-restarts.md)).
- Another engine or account is refused: neither could read the conversation.
- A checkpoint restore goes back to the imported conversation, with a recap of the session's own turns.

## Not covered

Conversations that name no account (older CLI versions), a custom `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, sign-ins by API key
or gateway: nothing in the conversation says whose key it was held with, so nothing can be compared.

Tests: `kernel/host/tests/native_import.rs`, `kernel/engine-claude/tests/adopt.rs`, `kernel/engine-codex/tests/codex.rs`,
`kernel/engine-codex/tests/contract.rs` (the real Codex, without an account nor a model), `bash/tests/import.rs`.
