# Going on from a message in a new session: variants

`variantForkProtocol: 1` in `harness_status`. A client starts a new session from a chosen message of another one: the
turns before that message, and either a copy of the current files or the files of that moment. The source is only read.

Owner: `harness/checkpoints/variant.rs` in `orcharness-kernel-core`, over the [fork](checkpoints.md); the files are frozen
by `kernel/git/src/variant.rs`, or, for a source in the user's own folder, copied by `harness/checkpoints/copy.rs` and
`kernel/git/src/copies.rs`; the host facade is `kernel/host/src/variant_fork.rs`, the wire types
`rpc/src/variant_fork.rs`. To go back inside the same session, see [turn-history.md](turn-history.md).

## Calls

`harness_fork_task` without `variantId` keeps its call (`taskId`, `checkpoint`, `forkId`), its answer and its errors.

| Field | Meaning |
|---|---|
| `taskId` | The source. |
| `forkId` | The id of the new session. |
| `variantId` | 1 to 256 bytes. The same call again gives the same variant, or finishes one that was cut. |
| `anchorTurn` | The last turn kept: the one before the chosen message, `0` before the first. |
| `files` | `keep`: a copy of the current files. `fromPoint`: those just before the chosen message. |
| `untracked` | With `keep`, the files Git does not track to copy too. |

```text
-> {"id": 9, "method": "harness_fork_task", "params": {"taskId": "desk-1", "forkId": "desk-2",
    "variantId": "variant-7f", "anchorTurn": 1, "files": "keep", "untracked": ["notes.txt"]}}
<- {"id": 9, "result": {"status": "done", "taskId": "desk-2", "source": "desk-1", "anchorTurn": 1,
    "prefix": [{"turn": 1, "prompt": "First request"}], "prefixDigest": "5d0…", "files": "keep",
    "treeDigest": "9c1…", "checkpoint": "4be…", "copied": ["notes.txt"], "leftOut": ["draft.txt"],
    "repo": "/project", "worktree": true, "conversation": "recap"}}
<- {"id": 9, "result": {"status": "refused", "code": "anchor_unknown", "reason": "the conversation has no turn 9"}}
```

The new session is closed: its first message goes through `harness_resume` with `taskId: "desk-2"`. `prefixDigest` is the
SHA-256 of `[[turn, prompt], …]` as compact JSON; `treeDigest` is a Git tree. For a source in the user's own folder,
`folder` is where the variant works, and `repo` the checkout it was made from.

Refusals make nothing: `turn_running`, `anchor_unknown`, `no_repository`, `no_commit`, `checkpoint_missing`, `source_missing`,
`untracked_changed`, `task_exists`, `variant_deleted`, `busy` (for a call sent again, the first one may still
run). An error may come after the effect: `harness_fork_receipt {taskId, variantId}` answers `done` with the receipt,
`pending`, `deleted` or `none`.

## Rules

- "Untracked" is what Git says in the source's worktree (`git ls-files --others --exclude-standard`), the files the agent
  created included. Those not named stay in the source and are listed in `leftOut`. Ignored files are never copied. A
  session without a project has no Git of its own: `keep` copies every file, and `untracked` stays empty.
- `task.fork_started` on the source names the variant before anything is made, `task.forked` once it is whole. A host
  stopped in between leaves the first alone; the same call removes what the attempt left (no task owns it, and the id was
  free when it began), or adopts the session if it was journaled, then finishes.
- The transcripts name both ends: `forked from desk-1 at turn 1, before turn 3` in the variant, `forked to desk-2 at …` in the
  source. The first turn is the last one kept, the second that of the chosen message; numbers may skip. A variant that keeps
  everything, and a fork without `variantId`, name the first alone. The messages kept are not copied into the variant's
  transcript: a client reads them in the source's.
- The variant takes the source's mode and account. With `fromPoint`, it is tainted by what tainted the source up to the
  point; with `keep`, by all of it, since any turn may have written the files copied.
- The engine reads a bounded recap of the turns kept (`conversation: "recap"`), as after an undo: nothing of the turns
  left out, but not the verbatim conversation either.

## A source in the user's own folder

A session in place (`inPlace`) gives its variant a linked worktree beside the repository, as Orcharness Bash gives its
sub-agents (`bash/src/copies.rs`), rather than a second session in the same files.

```text
<parent>/
  project/                            the user's checkout: only read
  project.worktrees/
    kernel-<forkId>/                  the variant, on no branch, `inPlace` there
```

- A source that already works in a worktree of a `*.worktrees/` folder has its variants beside it. One that works in a
  folder of the repository works in the same folder of the copy.
- The worktree starts at a commit on top of `HEAD`, on no branch, by the harness and never signed. `keep`: the last commit,
  what changed since in the tracked files, staged or not, and the untracked files named. `fromPoint`: the files of that
  checkpoint over those of now; what no checkpoint holds (a tracked `dist/`) stays as it is now. 512 MiB of files that no
  commit holds at most.
- Private files (`.env`, `*.pem`…) that no commit holds stay in the source, named or not, and one changed since the last
  commit is copied as that commit has it: both are in `leftOut`. So are repositories inside the folder.
- **The source stays as it is**: its files, its index (a private copy is used), its branches and its settings. Its
  repository gains objects and the entry of the worktree. No hook runs, nor any filter but `git-lfs` and `git-crypt`.
- The variant's kernel reads Git there without a card and cannot write the repository, as in any
  [linked worktree](permission-modes.md).
- **The settings of a repository a session may have made are never used** (`harness/task/repository.rs`). Whether `.git` was
  there before the first session of the folder is noted once in the data folder (`worked-folders/<folder>.git`), before a
  kernel starts there. For a folder worked in by an earlier version, `.git` must be older than its first known session. One that
  appeared since, or was made again, answers `no_repository`, even when the user made it: nothing tells. So does a folder
  in no repository, or whose repository keeps its files elsewhere; one without a commit answers `no_commit`.
- **Deletion.** `harness_delete` removes the worktree with its session if it holds nothing more than it started with, and
  answers `null` as before. Otherwise it stays, and the answer says so:
  `{"keptCopy": {"path": "/project.worktrees/kernel-desk-2", "code": "files", "files": ["notes.txt"], "reason": "it holds
  files that only it has: notes.txt"}}`. `code` is `files`, `commits`, `locked`, `operation`, `shared`, `detached`,
  `repository_gone` or `unknown`. What counts: a file changed, added or removed, an ignored one (dependency and build folders aside), a commit on no
  branch, a Git operation under way, a lock, another session in the folder. The project, its branches and its other
  worktrees are never touched.
- **Release.** `harness_worktree_release` gives its room back while the session stays, and the next message makes it again
  ([deletion.md](deletion.md)).
- A stop while the worktree is made leaves it locked by Git: the same call removes it and makes it again. A folder someone
  worked in is never removed: the call fails and names it.

Tests: `kernel/git/src/copies.rs` (files, index, removal), `kernel/core/src/harness/checkpoints/copy/tests.rs` (the rules,
Git without a card), `kernel/host/src/variant_fork/tests.rs` (the contract).
