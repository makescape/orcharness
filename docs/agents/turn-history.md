# Going back to a message: undo and redo of a named turn

`turnHistoryProtocol: 1` in `harness_status`. A client takes back the last turn of a conversation, or puts it back,
by naming the turn it shows. Another turn there refuses the call, so a click never acts on a turn the user did not see.
To go back several messages, a client takes the turns back one by one, from the last.

Owner: `harness/checkpoints/history.rs` in `orcharness-kernel-core`; the host facade is `kernel/host/src/turn_history.rs`,
the wire types `rpc/src/turn_history.rs`. In a worktree the harness made it is a [checkpoint restore](checkpoints.md);
in the user's own folder, `harness/checkpoints/in_place.rs` writes files one by one.

## Calls

`harness_undo_turn` and `harness_redo_turn` with `taskId` alone keep the call, the answer (`{turn, prompt}`) and the
errors of `turnEditProtocol`. With `expectedTurn`, they take:

| Field | Meaning |
|---|---|
| `expectedTurn` | The turn to take back (the last of the conversation) or put back (the last taken back). |
| `files` | `keep`: no file is written or removed. `restore`: the files follow the conversation. Absent: `keep` for a session in place (`inPlace`, the user's own folder), else `restore`. |
| `idempotencyKey` | Optional, 1 to 256 bytes. The same call again gives the first receipt and does nothing. |

```text
-> {"id": 7, "method": "harness_undo_turn",
    "params": {"taskId": "desk-1", "expectedTurn": 3, "files": "keep", "idempotencyKey": "undo-3-a"}}
<- {"id": 7, "result": {"status": "done", "action": "undo", "turn": 3, "prompt": "Third request",
    "turns": [1, 2], "files": "kept", "changedFiles": [], "treeBefore": "9c1…", "treeAfter": "9c1…",
    "backup": "4be…", "conversation": "recap", "seq": 412}}
<- {"id": 7, "result": {"status": "refused", "code": "top_changed",
    "reason": "the last turn of this conversation is turn 4, not turn 3", "top": 4}}
<- {"id": 7, "result": {"status": "refused", "code": "files_changed", "reason": "these files are no longer as this
    turn left them: src/a.rs. Nothing was changed", "top": 3, "paths": ["src/a.rs"]}}
```

A refusal is an answer: this call did nothing, and its key is not used up. An error may come after the effect. A call
sent again while the first one still runs is `busy`: `harness_turn_history` then says `pending`, not `none`.

| `code` | Nothing was done because |
|---|---|
| `turn_running` | a turn runs, or a message already accepted waits for its turn |
| `top_changed` | another turn is there; `top` names it |
| `redo_expired` | nothing was taken back, or a message was sent since |
| `files_changed` | in the user's own folder, `paths` are no longer as the turn left them, or another session was changing them during the turn |
| `files_protected` | in the user's own folder, the turn changed `paths`, which are never written back there |
| `checkpoint_missing` | the files of that point are gone, or were never recorded whole: `keep` still works |
| `engine_not_stopped` | the engine did not confirm that its tools stopped |
| `busy` | another operation holds the task |

`harness_turn_history {taskId, idempotencyKey?}` reads where the history stands: `busy`, `turns`, `undo` and `redo`
(`{turn, prompt}`, the next `expectedTurn` of each), `files` (what may be asked here: `keep` alone when the user's own
folder has no exact state of the turn; `restore` may still be refused for the files as they are then) and, with a key,
`receipt`:
`{"status": "done", …}`, `{"status": "pending"}` (it runs, or the host stopped during it) or `{"status": "none"}`.

With `preview: true` it reads the folder too, so that a client can show what a change does before it asks. Nothing is
written there, and nothing is promised: what is asked then is checked again. Absent while `busy`.

```text
<- {"preview": {"undo": {"files": [{"path": "src/a.rs", "effect": "rewritten"}, {"path": "new.txt", "effect": "removed"}],
      "moreFiles": 0, "refused": null}, "redo": null, "untracked": ["notes.txt"], "moreUntracked": 0, "noVariant": null}}
```

`effect` is `created`, `rewritten` or `removed`, as `files: "restore"` would do it. `refused` is the refusal it would get now
(`code`, `reason`, `top`, `paths`). In a worktree the harness made, the whole folder goes back: what was changed by hand is
named too. `untracked` lists what a [variant](variants.md) can copy, `noVariant` why it has none (`code`, `reason`).

## Original attachments

When `harness_status` announces `turnAttachmentsProtocol: 1`, a client can call
`harness_turn_attachments` with `{taskId, turn}` before undoing a message or starting a variant.
The response is an array of `{name, size, base64}` in submission order, including empty files.
The name is the single safe component, the size is the number of decoded bytes and the data
uses standard padded base64. The request accepts no path. No other request or event carries
the returned bytes.

The host records the path it allocated and the submitted size and SHA-256 digest in the
original `turn.started` event. Only that event can identify the submission. A list pasted
into a prompt supplies no authority. The host reads beneath the recorded task folder without
following links. If any file is missing, changed, exceeds the submission limits or lacks proof
(including an older turn), the whole call fails. The client can still recover the text, but
must tell the user to attach the files again. The call changes no folder or conversation and
never starts a turn. Native images outside the file attachment list are outside this method.

## Rules

- The last turn is the last one that started, however it ended. With `taskId` alone, the former rule stays: the last
  one that finished.
- A turn holds a share of its task's lock while it runs (`scratch/<task>/turn.lock`, `harness/turn/running.rs`), which the
  system releases with the process. A turn without an end in the journal and whose lock is free was cut by a stop of the host:
  it is closed as interrupted, then taken back like any other. Held, by this host or another process: `turn_running`. If
  its message had not reached the engine yet, it goes with the turn (`turnEdit.admissionId`): a reopened session does not
  send it again. Another message that waits behind it still refuses, until the session is reopened or the message settled.
- The change runs on the thread that owns the task, between two turns, with the task held: no message, wake or other
  operation enters meanwhile.
- `treeBefore` and `treeAfter` are Git trees of the folder: a fingerprint of its files, ignored ones aside. A redo after
  an undo gives `treeAfter` equal to the undo's `treeBefore`.
- `harness_restore_checkpoint`, and both methods with `taskId` alone, still return the whole folder to a checkpoint, the
  user's own included.
- The edit is one `checkpoint.restored` event with `turnEdit`, `files: []` when they are kept. The receipt is read from
  it, so it outlives the host. A host stopped between Git and the journal leaves `checkpoint.restore_started`: the same
  call, or a reopening, settles it.
- A turn number is never used twice: after turn 3 is taken back, the next message is turn 4.

## In the user's own folder

`files: "restore"` writes only the files that differ between the checkpoint just before the turn and the one at its end,
in the folder's private history. There is no merge and no partial undo: every rule below refuses the whole change.

```text
files of the turn ── one is a link, private, ignored, filtered ──> files_protected
    │
each is as the turn left it (bytes, executable bit, absence) ── no ──> files_changed
    │ yes
the kernel stops, a checkpoint keeps the folder (`backup`)
    │
checkpoint.restore_started {plan: path, from, to}
    │
file by file: looked at again ── changed meanwhile ──> those already written go back ──> files_changed
    │
checkpoint.restored {turnEdit, plan}
```

- **What was done by hand since the turn is never written over**, nor what another session of the folder did. A file the
  turn did not change is not even opened for writing. What the user edits by hand *while the turn runs* is in its last
  checkpoint and cannot be told from it: it goes back with the turn, and `backup` and the redo keep it.
- Never written: a file whose name says it holds secrets (`.env`, `*.pem`, a file of `.ssh/`: those the masking of secret
  values knows), an ignored one, one under a Git filter (LFS), a symbolic link, a file with a second name (hard link), a
  repository inside the folder, and anything reached through a folder that became a link. The folder is walked with
  `openat` and `O_NOFOLLOW`; the user's index, branches and settings are not used. Ignored files are in no checkpoint: a
  turn that changed one is taken back without it. So are the dependency and build folders
  ([session-placement.md](session-placement.md)).
- **Byte for byte.** The private history stores the bytes of the files as they are (`info/attributes`: no line ending
  conversion), and a checkpoint made so says `exact: true`. The turns of an earlier version do not: `checkpoint_missing`.
  Permission bits come back too. A file is replaced by a rename; on macOS the new one takes the access list and the
  extended attributes of the old one.
- A redo is the plan of the undo the other way, checked the same way against what the undo left.
- **After a stop**, each file is the old one or the new one. The same call, or a reopening, ends the plan: it writes the
  files still as they were, and leaves those changed by hand meanwhile, named in `notRestored` and told to the engine.
- `checkpoint_missing` also answers for a turn without a last checkpoint: cut by a stop of the host, or ended by a crash of
  its engine. What it had changed cannot be told from what came since. A turn the user stopped has one.
- On a volume that ignores case, Git does not see a file renamed by case alone: its content goes back, under the new name.
- Windows has no such walk yet: `restore` answers `checkpoint_missing` there.

Tests: `kernel/core/src/harness/checkpoints/in_place/tests.rs` (each rule), `kernel/host/src/turn_history/tests.rs` (the
contract, the preview), `kernel/host/tests/turn_history.rs` (what each engine then reads, and a killed daemon).

## What the engine reads next

Every engine the kernel isolates (Claude Code, Codex, Grok, OpenRouter, the ACP agents) goes on the same way: its
process and conversation end with the edit, no session from before it is loaded again, and the next message opens a new
conversation from the recap of the journal, without the turns taken back. `turnHistoryEngines` says it per engine:
`conversation: "recap"`. The recap is bounded (12,000 characters, 2,000 per message or answer, no tool output): the
turns that remain are shortened, not replayed word for word. The Python kernel restarts too, since its variables may
hold what the turn read. When the files are kept, the engine is told once that the folder may hold changes the
conversation does not explain, without the text of the turn.

A native agent (`agy`) keeps its own history and tools, so it is left out of the list and nothing is promised for it.

## Starting a fresh Claude Code conversation

`freshContextProtocol: 1` lets a client send one plain message on an eligible Claude Code task
to a new provider conversation. No tool run, user message or admission is created when the user
arms or cancels that choice locally. Only an explicit [guarded send](../../rpc/README.md)
changes what the provider will read. The visible thread, files, usage and billing history remain.
This does not erase data or prevent future tools from reading files.

* Kernel records the boundary on the admission and the corresponding `turn.started` event.
  A closed task reopens without a recap from before the boundary. A subsequent reopen can reuse
  messages after the boundary. When a reply is lost, check the admission before retrying.
* Bash requires the expected conversation revision even for revision zero. The first message
  after the boundary starts a new Claude session. Later messages use the updated revision.
  Reopening a thread must not silently return to the old provider session.
* If the selected engine, account, task creation, visible turn or conversation revision changes,
  review the draft in the current thread. An ordinary send cannot substitute for a failed fresh send.
