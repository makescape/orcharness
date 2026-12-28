# orcharness-rpc

The contract between a client of a harness (orcli, an SSH link, a window) and the harness itself: how a call travels,
which methods exist, and the plain data of their requests and answers. It holds only `serde` types: anything with
behaviour, or that holds a type of the harness, stays in `kernel/host`.

## On the wire

One JSON value per line, in both directions, on the daemon's socket, on `--stdio`, or behind `ssh`:

```text
-> {"id": 7, "method": "harness_status", "params": {}}
<- {"id": 7, "result": {...}}        or  {"id": 7, "error": "a sentence a user can read"}
<- {"event": {...}}                  pushed between answers to a subscribed client
```

- [`src/envelope.rs`](src/envelope.rs): `Request`, `Response`, `Event`.
- [`src/methods.rs`](src/methods.rs): every method, and whether it starts work (refused once a shutdown is reserved).
- The other modules hold the requests and answers by domain: sessions and cards, files and changes, accounts,
  programs, providers, models, usage, MCP, the experimental modules.

Every public item is documented; `#![deny(missing_docs)]` in [`src/lib.rs`](src/lib.rs) keeps it so.

## Versions

`PROTOCOL_VERSION` in [`src/lib.rs`](src/lib.rs) is the version of the wire. A harness announces it in its package
manifest (`harness.json`, `rpcProtocol`) and in `harness_status`; orcli refuses a package or a daemon of another
version and says which side to update.

Raise it only for an incompatible change: a method or a field removed or renamed, a field whose meaning or type
changes, a new required parameter, a change of the envelope or of the event frame. A new method, or a new field an
older peer can ignore, keeps it; the host then announces the feature with its own number in `harness_status`
(`steerProtocol`, `prepareProtocol`...). The history of each raise is written above the constant.

## Stopping an observed turn

Only offer a targeted stop with `harness_status.stopTurnProtocol == 1`. Send
`harness_stop_turn` with `taskId`, the `seq` and `tsMs` of that task's `task.created`
as `expectedCreated` and `expectedCreatedMs`, and the physical turn and `seq` of its
`turn.started` as `expectedTurn` and `expectedStartedSeq`. All four numbers must be
positive. Keep that exact proof on retry. Never retry as `harness_stop` or
`harness_interrupt`, which can affect a newer turn.

`true` means the stop was requested. Check the journal for the outcome. A stale
target, an ended turn or a repeat returns `false` without affecting another turn.
Invalid parameters are an error. Kernel supports persistent, kernel-isolated
sessions working in place, where no worker session can be started. It refuses
ephemeral tasks, separate worktrees and native isolation.

## Code Mode

Require `harness_status.codeModeProtocol == 1` before selecting `codeMode: true` on
`harness_start` or `harness_resume`. Pass the same value to Kernel's `harness_prepare`.
Omission and false keep the ordinary tools. A preparation only matches the same
selection. `harness_send` inherits the open session's choice and rejects a new field.
`subscribe` includes `codeMode: true` for live tasks that opted in. Reopening a closed
session makes a fresh choice. Permission mode and provider settings are independent.

Kernel requires a job-capable sandbox and `kernel.jobs`. Bash uses its existing
command sandbox. An older host can ignore unfamiliar fields, so a client must refuse
an explicit opt-in when the capability is absent.

## A copy of a folder already worked in

`harness_folder_kind { folder }` says where a new session would work: `kind: "worktree"`, or `"folder"` with its `reason`.
A folder where a session worked in place stays a folder (`reason: "in-place"`): that is the default for the next ones too.
`worktreeOnRequest: true` beside it says that `harness_start` with `placement: "worktree"` is accepted there, in a copy of the
repository at its last commit, beside it (`<repository>.worktrees/kernel-<taskId>`); what is not committed stays in the
folder, as for any worktree. `worktreeRefused` says why it is refused instead: `no-repository` (none, or one that a session
may have made) or `no-commit`. An older host sends neither field and refuses the start. The answer's `repo` is the folder of
the copy; `idempotencyKey`, `harness_worktree_release` and `harness_delete` hold for it. Writing workers need an ordinary
worktree. The rules are in [session-placement.md](../docs/agents/session-placement.md#a-copy-of-a-folder-already-worked-in).

## Several folders, each with its rights

`rootAttributionProtocol: 1` adds `rootAttribution: 1` to `extraDirectories` at `harness_start`. The task reads these
folders and writes there one file per approval: `Card.root` names the folder, and `harness_answer` must repeat it
(`rootId`) to allow. The answer of the start and `harness_session_roots` give the folders kept; `harness_changes.roots`
what the task did in each, and what moved there while an MCP server ran a call (`observed`); `harness_root_restore`
takes one of them back, once per `idempotencyKey`. Kernel and Bash both serve it. A client that finds
`extraDirectoriesProtocol` alone must not send folders it promised to guard: they would open for writing without a card.
The rules are in [session-placement.md](../docs/agents/session-placement.md#rights-folder-by-folder).

## Going back to a message

`turnHistoryProtocol: 1` lets `harness_undo_turn` and `harness_redo_turn` name the turn the user saw (`expectedTurn`),
keep the files (`files: "keep"`) and be sent again under one `idempotencyKey`; `harness_turn_history` reads the
receipt back. `variantForkProtocol: 1` lets `harness_fork_task` start a new session from a message under one
`variantId`; `harness_fork_receipt` reads it back. Without these fields, the three methods answer as before. For a session
in place, files are written only with `files: "restore"`, and a variant works in a worktree beside the repository, which
`harness_delete` names (`keptCopy`) when it leaves it there. A refusal
is an answer (`status: "refused"`, with a `code`): nothing was done. An error may come after the effect: read the
receipt, or send the same call again. The rules are in [turn-history.md](../docs/agents/turn-history.md) and
[variants.md](../docs/agents/variants.md).

## Starting a fresh provider conversation

With `freshContextProtocol: 1`, `harness_send_fresh` admits a single explicit text message on the current
Claude Code thread. It starts a new provider conversation, keeping the files and visible thread. A client
must never fall back to `harness_send` or `harness_resume` if this call is unavailable or fails.

Use the send fields with the current engine and account, an `idempotencyKey` and the three fields of
[`FreshContextGuard`](src/session.rs) at the same level. `expectedTurn` is the last visible, completed
physical turn. `expectedCreated` and `expectedCreatedMs` are the sequence and timestamp of `task.created`.
Bash also requires `expectedConversationRevision`, including zero. The reply is null on Kernel and
contains the task ID and updated conversation revision on Bash. If the reply is lost, check the thread
and reuse the exact same request and key for a retry. The command itself is never sent as a prompt.

## Starting once, releasing what was seen

`startAdmissionProtocol: 1` lets `harness_start` carry an `idempotencyKey` for the session and its first message together:
sent again, even to a host started since, it gets the first answer and starts nothing. `harness_start_admission` says
whether a key was admitted, by which task and whether its first turn started
([start-admissions.md](../docs/agents/start-admissions.md)).

`sendAdmissionProtocol: 1` binds a message to what its client read: a keyed `harness_send` or `harness_resume` with
`expectedTurn` is refused if the thread has another last turn, and `harness_send_admission` says afterwards whether the
session took a key ([message-queue.md](../docs/agents/message-queue.md)).

`worktreeReleaseProtocol: 1` ties `harness_worktree_release` to a preview by its `previewToken`: the host reads the worktree
again under an exclusive lock and keeps it if anything differs. `outcome: "kept"` names what was found; the receipt of a
release is read again by the same request or by a preview. Ignored files (`node_modules/`) keep the worktree unless the
release says `discardIgnored`; private ones always do. Without a token, both methods answer as before
([deletion.md](../docs/agents/deletion.md#against-a-preview-worktreereleaseprotocol-1)).

An older host ignores the key and the token: a client reads the announcement first.

## What a deleted session leaves

`harness_delete` answers `null`, or what it left on the disk. The Kernel, which makes a copy for a variant only, answers
`{keptCopy}` ([`DeletedSession`](src/variant_fork.rs)). Orcharness Bash also makes one for each sub-agent that writes apart, and
one for the session itself: a deletion may leave several, of two owners. Under `keptCopiesProtocol: 1`
([`src/kept_copies.rs`](src/kept_copies.rs)) its answer is the Kernel's, with the first of them in `keptCopy`, and all of them in
`keptCopies`. Each has the fields of `keptCopy` (`path`, `code`, `reason`, `files`) and a `kind`: `agent` or `session`.

- `discardCopies: true` gives up the sub-agents' copies, `discardWorktree: true` the session's worktree. Two words, since the
  worktree holds what the user did there. The same call on a session already deleted removes them later.
- `harness_kept_copies {}` lists what earlier deletions left. It is a constant of [`src/methods.rs`](src/methods.rs) and not in
  `METHODS`, which is exactly what the Kernel serves; TypeScript has it as `BashMethod`.

An older Bash, and the Kernel, ignore both options: a client reads the announcement before it offers them.

## Writing workers

`harness_status.workersProtocol: 1` advertises the worker session contract.
Zero or an absent field means writing workers are unavailable. Kernel accepts
`workers: true` on an eligible coordinator's `harness_start` or `harness_prepare`.
Use an isolated Git worktree and a supported Kernel engine. On `harness_resume`,
omitting `workers` reuses the saved setting. Bash rejects an explicit request
for workers before starting a turn.

`harness_workers { taskId }` reads the coordinator's saved opt-in, child task
IDs, last known states and available worktree or checkpoint references. A
completed child turn reports progress. Check the combined coordinator change
before applying it. Use the existing transcript, resume and stop requests
on the child ID and `harness_plan_control` on the coordinator ID.

## TypeScript

[`packages/harness-client/src/contract.ts`](../packages/harness-client/src/contract.ts) is generated from these types
(`ts-rs`), their documentation included. The test `typescript::the_typescript_contract_is_current` fails when it is out
of date:

```sh
cargo test -p orcharness-rpc
ORCHARNESS_KERNEL_WRITE_CONTRACT=1 cargo test -p orcharness-rpc typescript   # regenerate it
```
