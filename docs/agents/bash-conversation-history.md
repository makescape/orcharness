# Bash conversation edits with project files kept

The Bash session daemon can take back one whole turn and put it back until it accepts a new
message. Each edit keeps every project file, including later manual changes. It never runs Git,
asks an engine a question, or creates a checkpoint. Commands and their effects outside the
conversation remain in effect. The original task, folder, permissions and login stay in place.

## Check the session host

Read the RPC 4 session host's `harness_status`. Version 1 announces
`conversationHistoryProtocol: 1` and `conversationHistoryEngines: [{"engine":"claude-bash","conversation":"recap"}]`.
Use these three Bash methods only for an engine in that list and a session carrying
`conversationHistoryRevision`. It is on the task in `subscribe`, the `task.created` payload
and the acknowledgement of an eligible message. The revision counts successful edits,
starting at zero. Messages have their own physical turn numbers.

New Claude Code sessions qualify. Legacy sessions, engine or login changes, attachments in
an unverified folder and uncertain recovery can make editing unavailable. An unfinished title or a running turn
holds the session. A sub-agent copy can contain work awaiting delivery, so the daemon checks
for it without marking it delivered. Check the latest view before enabling a button.
The [Kernel's checkpoint contract](turn-history.md) is independent.

The daemon passes `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` and `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`
to Claude Code and its title process from the first eligible turn. Bash still loads explicit
user and project instructions through [its own rules](../../bash/src/rules.rs). The adapter
records the launch policy and checks the native session ID and start mode. The CLI does
not attest to its internal memory settings. These flags neither erase provider data nor
prevent the model from reading files allowed by the session.

## Read, edit and reconcile

`harness_conversation_history` takes `{taskId, preview?, idempotencyKey?}`. A file preview has
no effect. For example, before taking back turn 2 the view can be

```json
{"busy":false,"turns":[1,2],"undo":{"turn":2,"prompt":"Remember MANGUE."},"redo":null,"files":["keep"],"revision":0}
```

With `files: []` this session cannot be edited. The two edit methods take the same fields.
For `harness_undo_conversation_turn`, take `expectedTurn` from `undo.turn`.

```json
{"taskId":"t","expectedTurn":2,"expectedRevision":0,"files":"keep","idempotencyKey":"undo-2-a"}
```

A committed edit answers with its receipt.

```json
{"status":"done","action":"undo","turn":2,"prompt":"Remember MANGUE.","turns":[1],"files":"kept","changedFiles":[],"conversation":"recap","seq":82,"revision":1}
```

`harness_redo_conversation_turn` takes the new revision and `redo.turn`, with a new key.
All steering messages of a turn and its answer move with it in their original order.
A repeated key with identical parameters returns the original receipt even after later edits.
Another request using that key fails. Keys must contain 1 to 256 bytes.

A refusal returns `{status:"refused",code,reason,top}` without consuming the key. A stale
revision or turn yields `top_changed`, including when the same turn has since been restored.
Other codes are `busy`, `turn_running`, `engine_not_stopped`, `unsupported` and `redo_expired`.
Malformed requests, including missing `files` or `"restore"`, are RPC errors.

After a lost answer, call `harness_conversation_history` with that key first. Its `receipt`
is the original `done` or `{"status":"none"}`. Keep the session's outgoing queue paused
while the read fails. Reusing the exact same edit and key is safe. Every applied edit emits
`transcriptChanged` with `taskId`, `turn`, `reverted`, `seq` and `conversationHistoryRevision`.
Reload the whole `harness_transcript` after an edit or reconnection. Position-based row
numbers can now refer to other messages.

## Start a separate conversation after a reply

On the local RPC 4 Bash host, require `conversationForkProtocol: 1`, `verifiedSessionFolderProtocol: 1`
and the conversation history eligibility above. Ask for explicit confirmation that **both
conversations share the same folder**. A change by either is visible in both. This action
does not copy, restore or release files. The source must use the original project in place.
Scratch sessions, linked copies, unverifiable projects and nested conversation forks are
ineligible. The Kernel’s separate `variantForkProtocol` is independent.

Read `harness_conversation_history` and `harness_session_folder({taskId, verified:true})`.
Match the verified creation sequence, timestamp, project and folder to `task.created`.
Use the final visible assistant text of the chosen physical turn, including that response.
Send `harness_fork_conversation` with the following fields.

- `taskId` names the source and `forkId` is a new task ID. Generate and persist a fresh
  `idempotencyKey` before sending.
- `anchorTurn` selects the response. `expectedTurn` is the current last visible turn, and
  `expectedRevision` is the current conversation revision.
- `expectedCreated`, `expectedCreatedMs` and `expectedFolderIdentity` come from the verified
  folder reply. `responseDigest` is the lowercase hexadecimal SHA-256 of the response’s
  exact UTF-8 bytes. `files` must be `"shared"`. The call takes neither a path nor a prompt.

The host checks the active projection, response and folder again before creating a closed
session with a fresh native identity, Plan mode and no inherited grants. A `done` reply identifies the source,
anchor, creation identities and new task. Check the child’s verified folder as well.
The source transcript and its draft stay intact. The child has revision zero, a
`conversation.forked` notice carrying the anchor and no physical messages. Nothing is sent
until the user explicitly resumes that task with the same engine and login, a permission mode
and `expectedConversationRevision: 0`. An older client missing that revision is refused.

For navigation the first system row may include a `forkSource` object beside its content.
It gives the child’s `taskId`, `created` and `createdMs`, the original conversation’s `source` ID,
`sourceCreated` and `sourceCreatedMs`, and the selected `anchorTurn`. The notice text remains
the number alone. Match both creations to the current host’s verified folders and journals,
including the same project and physical folder, before offering or following a link. If
the field or either proof is missing, keep the summary and shared-folder warning without
a link. Never choose a conversation by title or path.

Only a bounded quoted recap of visible messages up to the reply is retained in the child.
The limits below apply. Confirmed steering text is eligible, attachment bytes and generated
attachment paths are omitted. User and assistant text can itself contain private information.
The recap is independent of later edits or deletion of the source. It is included once on
the first user request and remains the prefix when rebuilding after a child edit. The
recap distinguishes a new branch from an edit and labels the selected assistant response
as the last reply before branching. Messages are quoted historical context. The model
can still misinterpret them. A child can undo only its own turns. Keep a version 3 history
reader when continuing such sessions.

After a lost reply use `harness_conversation_fork_receipt({taskId, forkId, idempotencyKey})`.
This reads the original receipt without starting a conversation. `none` means no reservation
was found. `retired` means the key was reserved but the child can no longer be confirmed,
including after deletion or interrupted creation. Do not retry automatically. An altered
request cannot reuse that key. The durable reservation holds digests only. The session
record holds the quoted prefix and the checks required to resume it safely.

## Returning original attachments

On a session host advertising `turnAttachmentsProtocol: 1`, a client that handles attachment
recovery sets `returnAttachments: true` on both undo and redo of a message with files. Without
this opt-in, the host refuses that edit as `unsupported` without consuming the key. A text-only
turn needs no opt-in. Omit the field on earlier hosts. Retries use exactly the original fields.

Read `harness_turn_attachments({taskId, turn})` before an undo, using the positive physical
turn number. After a lost reply, confirm the edit by key first, then use its turn. The result
is the complete ordered list of `{name, size, base64}`. The client can warn and ask the user to
reattach unavailable files. An edit never writes a file or includes any file bytes in its
receipt. The receipt and the undo and redo references carry the exact text the user entered.
The transcript keeps the engine's list of paths for display.

At admission Bash saves that text and a manifest of safe names, allocated paths, lengths
and SHA-256 digests in the start event. A user quoting a list cannot authorize a read.
The host checks the original session folder identity, one batch, one regular file per path,
no links, at most 20 files and 64 MiB total before encoding. A missing, changed or unverifiable
file fails the entire read. The caller cannot supply a path. Account or project history is
never scanned for replacements.

Text-only histories keep their original on-disk format. The first eligible attachment turn
uses version 2, which records the physical numbers of those turns even after an undo. A
text-only history daemon rejects this version. Old unverified sessions and messages without
a manifest cannot retrospectively acquire file recovery. Keep the supporting daemon when
continuing these sessions.

## The next message

Pass `expectedConversationRevision` to `harness_send` or `harness_resume` from the current
view. The first message after an edit requires it and must keep the same engine and login.
A refused attempt leaves redo intact. When a new message is admitted, the removed turns
become ineligible for redo. Their numbers, original journals, usage and admission proofs
remain. For example, undoing 2 then sending a message yields visible turns `[1,3]`.
A retry of an accepted message returns the original admission revision and cannot revive
the message. Use the current session view to discover subsequent edits.

Each edit allocates a fresh native session ID. The next user message carries a quoted recap
of visible user and assistant text once, capped at 12,000 characters in total and 2,000
per message, with omissions marked. It includes a reminder about retained file changes.
The stable system prompt, the new message in the transcript and its raw task row remain
free of this recap. No tool output, sub-agent report or hidden turn is a recap source.
The first request can cost more input tokens. Subsequent requests resume only the new
generation. The engine can still learn about changes from retained files or project rules.

The daemon serializes edits with turn admission. A private temporary record is synced and
renamed over `session.json`. It holds the visible entries, redo stack, native ID and keyed
edit events together. Confirmation waits for directory sync. An old daemon sees only the
visible entries and a fresh ID marked non-resumable. It cannot provide the recap or redo
and may discard the extension on its next save. Finish an edit with a supporting daemon.
After an upgrade, sessions without the recorded policy remain ineligible. An older client
can continue unedited sessions. The first message after an edit needs a client that sends
the new revision. If a crash leaves the native identity uncertain, the host can refuse
further sends on the edited session. Its visible transcript remains readable.

Contract checks live in `rpc/src/conversation_history.rs`. The real daemon tests in
`bash/tests/stdio/history.rs` use the existing scripted Claude adapter to inspect the exact
messages sent, without an account or paid request. Live model checks require a separate
disposable profile and an authorized login.
