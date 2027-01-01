<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Deleting a session

"Delete…" (right-click a session or project) is permanent, after confirmation. `Harness::delete_task`
(`harness/delete.rs`) removes the worktree, `scratch/`, `root-blobs/` (what it wrote in [additional
folders](session-placement.md#rights-folder-by-folder); the files themselves stay), the kernel's saved variables (`kernel-state/`), the copy of an [imported
conversation](native-import.md) (`native-imports/`; the original stays), the transcript, the checkpoint ref and the journal events: this is the
only exception to append-only. A folder's private history (`repos/folder-<hash>`) is shared by its tasks and goes with the
last one; only its marker in `worked-folders/` remains, keeping that folder out of worktrees, but for the repositories it lists as held by every confined session ([session placement](session-placement.md)). Deleted paths
are calculated from the data folder; from the journal, only the last segment of `gitDir` is used: the user's folder is never
touched, only `sessions/<tâche>` (for a session without a project) goes with it. A project is only the folder of its sessions:
deleting it deletes those sessions and removes it from recent folders. The worktree the harness made beside the user's
repository for a variant ([variants.md](variants.md)) or for a session [asked to work
apart](session-placement.md#a-copy-of-a-folder-already-worked-in) goes too when it holds nothing more; otherwise the answer names it (`keptCopy`). `HarnessHost::delete` reserves the task (`start` and
`resume` are refused until it finishes), blocks queued turns and stops the running turn before stopping workers or
dismissing cards. The model cannot retry the interrupted command (`turn stopped before its end: its session was deleted`).
Deletion waits up to 20 s for the session to stop and removes the journal last so a failure can be retried.
Usage read from the journal loses those turns. The deleted events leave no text in the journal's files:
`secure_delete` zeroes the pages they free, the search index is rewritten without them (`optimize`) and the write-ahead log
is checkpointed and emptied; a reader of another connection can keep old pages in that log until the next checkpoint.

Run `orcharness-kernel task delete <task>` to permanently remove a CLI task. Use the same `--data`
directory as `orcharness-kernel run` if it was overridden. The command reports what was removed and
returns an error for an unknown task or when the journal still has an unfinished turn for it.
Task mutation commands reserve the data folder before opening the harness. For a data
folder already open in a daemon, use its RPC to perform the operation.
An interrupted assembly from the retired automatic plans feature holds the task against
further work. Explicit deletion can still remove that task. An interrupted apply to the
project still requires reconciliation before deletion.

## Release a linked worktree

For a closed task on a Git repository, `harness_worktree_release_preview` accepts its `taskId` and returns `ready` with the checkpoint, `retained` with a reason, or `released` with the checkpoint. `harness_worktree_release` repeats the eligibility checks before removing just that worktree and its Git registration. It preserves the journal and the checkpoint ref. Reopening the session checks out the saved checkpoint in the same slot.

Release is an explicit action. Open sessions, unresolved turns or file operations, unapplied checkpoint changes, Git locks, and worktrees with local or ignored files are retained. The daemon keeps worktrees at startup and when a session merely closes.

### Against a preview (`worktreeReleaseProtocol: 1`)

The two calls above say whether the worktree is clean when they are asked, and nothing ties the second to what the user
read in the first. Since 25/12/2026 a host that announces `worktreeReleaseProtocol: 1` in `harness_status` does: the
preview gives a token, and a release under that token removes the worktree only if it is still exactly what was shown.
Without a token both calls answer as before, so a client that ignores the announcement sees no change; an older host
ignores the token and removes what it finds clean, so a client sends none before it has read the announcement. Code:
`kernel/host/src/worktree_release.rs` (tokens, answers), `kernel/core/src/harness/release.rs` (the release and its journal),
`kernel/git/src/inventory.rs` (what a worktree holds, its removal).

`harness_worktree_release_preview {taskId}` answers, beside `status`:

```json
{"status": "retained", "reason": "the worktree has local or ignored files, or a Git lock", "taskId": "desk-a1", "path": "/data/worktrees/desk-a1", "managed": true,
 "taskClosed": true, "branch": null, "head": "41d0…", "tracked": [], "untracked": [], "ignored": ["node_modules/"],
 "ignoredGroups": [{"path": "node_modules/", "whole": true, "files": 41213, "bytes": 312400112}],
 "ignoredFiles": 41213, "ignoredBytes": 312400112, "ignoredPrivate": [], "submodules": [],
 "links": [], "unrecoverable": [], "recovery": [{"name": "checkpoint 9f2c…", "saved": true}],
 "published": {"branch": "orcharness/feature", "commit": "77aa…"}, "activities": [],
 "sharedWith": [], "kept": ["checkpoint 9f2c… (refs/orcharness/checkpoints/desk-a1)", "the session and its history"],
 "released": null, "previewToken": "5b1e…", "expiresAtMs": 1798215000000,
 "guarantees": {"exclusive": true, "revalidated": true, "keepsOnDrift": true}}
```

Once released: `status: "released"`, empty lists, `released: {receipt, path, checkpoint}`, no token. A worktree that could
not be read answers `status` alone: the absence of the lists never means there is nothing to lose. A list holds 1,000 names
at most, then an entry that counts the others.

`harness_worktree_release {taskId, previewToken, discardIgnored?}` answers one of:

```json
{"outcome": "released", "receipt": "release-412", "path": "/data/worktrees/desk-a1", "checkpoint": "9f2c…"}
{"outcome": "kept", "reason": "changed", "detail": "new, untracked: notes.txt"}
```

| `reason` | The worktree is there, untouched, because |
| --- | --- |
| `changed` | It is not what the preview showed: `detail` names each difference. Or the token is of another session |
| `expired` | The token is over five minutes old, or this host does not know it: it was started again since |
| `not_closed` | The session is open: a turn may run |
| `busy` | A turn, an apply, a restore, a rebase or a git command did not end there, `HEAD` is not in the checkpoint, or another operation holds the session or its project |
| `unrecoverable` | It holds what nothing else does, as the preview said: any file below, ignored files not given up, or a checkpoint neither applied to the project nor on a branch |
| `shared` | Another session works in it |
| `not_managed` | The session works in place, or the folder is no longer the one the harness made |

An error is neither: ask for a preview, which reads the folder and its receipt.

**What is never lost.** Files are compared with the last checkpoint by content, with a private index. Each of these keeps
the worktree: a tracked file changed or deleted, a version staged in git's index and nowhere else, an untracked file, a
link among them, a submodule folder with anything in it or a git dir of its own, a repository in place of `.git`, and every
commit that only the worktree names (`HEAD`, its reflog, `refs/worktree/`), since they go with it. A session in the
user's own folder (`inPlace`) is never released. The checkpoint ref stays: reopening the session makes the worktree again
from it.

**A copy beside the user's repository** (a variant of a session in place, or a session [asked to work
apart](session-placement.md#a-copy-of-a-folder-already-worked-in)) is `inPlace` there and released by the same steps. Its
checkpoints are in a private history that the repository does not have. Its files are compared with the commit checked out
in it, which is what `checkpoint` names and what the reopening makes again: a file changed since keeps it until it is
committed on a branch.

**Ignored files.** `node_modules/` or `target/` are in almost every worktree, and git ignores them because they can be made
again; it also ignores what cannot. So they keep the worktree by default, and go only when the user gives them up:

- the preview reads them one by one (`kernel/git/src/ignored.rs`) and shows them by folder with their size
  (`ignoredGroups`, the 200 largest; `ignoredFiles` and `ignoredBytes` count them all). A folder ignored whole has `whole:
  true`; the loose ones of a folder are grouped under it with `whole: false`. A size is the sum of the lengths, not what
  the disk gets back;
- `discardIgnored: true` gives up what that preview showed, and nothing else: it is refused without `previewToken`
  (`discardIgnored goes with previewToken`), and an ignored file that appeared, changed or went since, at any depth, keeps the
  worktree and is named. The journal keeps how many went (`discardedIgnored`);
- **private files always keep it**, whatever the release says (`ignoredPrivate`, and `unrecoverable`): those the masking of
  secret values knows (`.env`, `*.pem`, `id_rsa`, `.npmrc`…), those of a secret store (`.ssh/`, `.aws/`), and `*.key`. As
  for the masking, what `node_modules`, `target`, `.venv`, `dist`, `build`, `vendor` and the like hold under such a name is
  nobody's secret. A link of that name is not the file: it does not count;
- so does a repository of its own among them (a clone, a Swift package checkout: a folder with `.git`), whose commits may
  be nowhere else, and a folder that cannot be read.

**Work already published.** A checkpoint that was not applied to the project keeps the worktree, unless a branch holds it:
the commit `harness_publish_changes` made for this task, or the one checked out in the worktree (a user who committed there),
has **the very same files** as the checkpoint, exists in the repository, and is reached by a local or a remote-tracking
branch (`published`). A tag or a checkpoint ref does not count, and nothing is asked of the network. It is read again for
the release, and once more after the last look at the files, just before the journal says `task.worktree_released`: a
branch deleted meanwhile keeps the worktree. Another turn since the publication, or an amended commit, makes other files:
the worktree is kept as before. `status`, which older clients read, keeps its own rule and stays `retained`.

**How the removal is exclusive.** The session is held (no send, resume, restore, publish or deletion meanwhile), and its
project locked against every other harness (`apply::project_lock`, `project_file_lock`). Then:

```
read again ── differs ──> kept
    │ same
journal task.worktree_release_started {checkpoint, path, tokenDigest}
    │
rename worktrees/<task> -> worktrees/.releasing-<task>      (refused: kept, busy)
    │
read again there ── differs ──> renamed back, task.worktree_release_cancelled, kept
    │ same
published work asked for again ── no branch holds it any more ──> renamed back, cancelled, kept
    │
journal task.worktree_released
    │
registration removed from the repository; then, the project's lock released, the files
```

The rename is what closes the gap between the last look and the removal: a program that writes by path no longer reaches
the worktree while its files go. **Known limit:** one that keeps a file or its working folder open there still writes in
what is being removed; the harness does not look for the processes of other programs, a client closes its own terminals
first.

**After a stop.** A host that opens looks for `.releasing-*` (`Harness::settle_releases`), as do a preview, a release and a
reopening of that session: journaled as released, the removal is ended; otherwise the folder goes back to its place with
whatever it holds, and the release is cancelled. Nothing is removed on a guess. If another folder took the place
meanwhile, both are kept and the error says so.

**The receipt.** Named after the `task.worktree_release_started` event (`release-<seq>`), it is the same at every reading, by the
same request sent again (`tokenDigest` finds it, on this host or the next) or by a preview, until the session is reopened
and its worktree made again.

Tests: `kernel/host/src/worktree_release.rs` (the contract, whole), `kernel/git/src/inventory.rs` (each kind of work, the
move, the branches), `kernel/git/src/ignored.rs` (sizes, private files, what changed inside an ignored folder).
