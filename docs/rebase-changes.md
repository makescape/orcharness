# Assisted rebase (`changes.rebase`, 13/11/2026)

When the project's commit moved since a task's base, "Appliquer au projet" is refused (`ApplyError::Conflict`) or would
miss what the project changed. The user can replay the task's change on the project's current commit. Experimental
flag `changes.rebase`, off by default. Owner: `crates/termorcharness-core/src/harness/rebase/`; git plumbing in
`crates/termorcharness-git/src/rebase.rs`. Spec: termorcharness `docs/agents/module-roadmap.md`, section 6.

## Contract

- Entry points, human-initiated only (no model tool, no `termorcharness.*` call): `Harness::rebase_checkpoint(&mut Task,
  with_conflicts)` for an open task, `Harness::rebase_task(id, with_conflicts)` for a closed one (reopened, rebased,
  closed), `HarnessHost::rebase_task(id, with_conflicts)` (holds the task like a restore; an open idle session is
  rebased by its own thread, `Command::Rebase`), CLI `termorcharness task rebase <task> [--with-conflicts]`.
  Phase 1: no RPC method, no card, no change to `packages/harness-client`.
- Merge without a working copy: `git merge-tree --write-tree -z --name-only --no-messages --merge-base=<task base>
  --end-of-options <project HEAD> <folder>` (Git 2.38 and 2.39, without `--merge-base`: the same merge from two
  commits on the task base, see "Git 2.38" below), run in the project repository with termorcharness's hardened git (`git_direct`:
  no hooks, unknown filters emptied). `<folder>` is the task folder as it is now, frozen as a commit on no ref
  (`freeze_now`): between-turn edits count. Every merge driver of the configuration is replaced by `false` for the
  call (a driver is a command that would run outside the sandbox on task content): such files become conflicts.
- Clean: a backup checkpoint of the folder (as a restore takes), checked to hold exactly the merged `<folder>` tree,
  then `Worktree::lay_out` writes the merged tree through a private index (`read-tree --reset -u`, ignored files
  stay) and advances the checkpoint ref (compare-and-swap) to a commit of that tree whose parents are the backup and
  the project's commit. The kernel restarts and the engine gets a note before its next message.
- The project's working copy, index, HEAD and branches are never written (only objects are added). `GIT_OPTIONAL_LOCKS=0`
  keeps `git status` from refreshing the index. Uncommitted project files are listed in the result
  (`projectDirty`): apply still refuses on those it touches.

## The base after a rebase

`task.created.base` is never rewritten. `Bases::read` (`rebase/base.rs`) walks the journal: `task.created.base`, moved
by `task.rebased.newBase`, and by `checkpoint.restored.base`, written by a restore only when the restored checkpoint
was made on another base (so a journal without rebase reads byte for byte as before). It also records the base each
checkpoint was made on. Readers moved to it: apply (`from`), `last_applied` (an application before a base move no
longer counts), the host changes view, reopen (`Worktree::reopen*`), fork (the base of the forked checkpoint),
workers' `result` diff, plan `after` notes, recovered `spawn_task`. Workers' diffs also take a `task.rebased` commit as
the latest checkpoint. The checkpoint resolver names a rebase's backup and commit like a restore's.

## Refusals (`HarnessError::Rebase`, French)

Flag off (nothing journaled); a turn running (`TurnRunning`, before any reopen); a task absent from the journal; an
in-place folder or a session without project (reason journaled); base already the project's commit ("rien à faire");
git older than 2.38 (no `merge-tree --write-tree`), with what to install; the folder changed between the freeze and the backup.
Each journaled refusal is `task.rebase_refused { reason, oldBase, newBase, … }`.

## Conflicts

Without `--with-conflicts`: nothing changes (no checkpoint, no folder write, no base change). The refusal names up
to 10 paths ("et N autres"); `task.rebase_refused` keeps up to 200 in `conflicts` and `conflictCount`. With it: the
same backup, then the conflicted tree (standard markers `<<<<<<< <project commit>` / `>>>>>>> <folder commit>`; a
binary or delete/modify conflict keeps one side, the project's for binaries) is laid out and becomes the checkpoint,
on the new base. `task.rebased` says `conflicted: true` with the paths.

Apply refuses (`unresolved_rebase`, for publish too) while the latest conflicted rebase is not undone and either the
checkpoint ref still is the conflicted commit, or its tree still holds this rebase's markers in one of the conflicting
paths (`git grep -F` on the commit). So the next checkpoint without them, from an ordinary turn, clears the state; a
binary conflict clears with any later checkpoint, since it has no marker to look for. Restoring the backup undoes the
rebase and its state; restoring the conflicted checkpoint brings the state back.

## Git 2.38 and 2.39 (`termorcharness-git/src/merge_tree.rs`, 13/11/2026)

Apple's Git 2.39 has `merge-tree --write-tree` but not `--merge-base`. There, each side's tree becomes a commit
(`commit-tree --no-gpg-sign -p <base>`, termorcharness's identity, on no ref: unreachable objects that `git gc` prunes)
and `merge-tree --write-tree` runs on those two commits, so the only merge base Git can compute is the chosen
base. Their conflict markers name the synthetic commits (and, in `diff3`/`zdiff3`, the base by its short id):
the lines `<<<<<<< <id>`, `||||||| <short base>`, `>>>>>>> <id>` (any marker size, `:path` suffix kept) of the
conflicting text files are renamed to what `--merge-base` writes, through a private index in the temporary
folder, so `unresolved_rebase` finds the markers it looks for. Decision: 2.40 and newer keep `--merge-base` (one
command, nothing renamed). Test `merge_tree::tests::both_paths_write_the_same_tree` runs both paths on the
installed Git and requires the same tree id (so the same bytes), the same conflict list and exit, and no new ref
or reflog entry, for a clean merge, content and modify/delete conflicts in the three marker styles, a marker size
from `.gitattributes`, and a base older than the sides' own common commit. `TERMORCHARNESS_GIT_MERGE_BASE=synthetic`
forces that path on any Git: the termorcharness-git, rebase, combine and publish suites pass with it (13/11/2026).

## Journal

- `task.rebased { oldBase, newBase, backup, commit, theirs, files, changes, conflicted, conflicts, conflictCount,
  projectDirty, projectDirtyCount, kernelRestarted, note }`
- `task.rebase_refused { reason, oldBase?, newBase?, conflicts?, conflictCount?, backup? }`
- `task.rebase_failed { oldBase, newBase, backup, error }` when writing the folder failed: the backup restores it.
- `checkpoint.restored.base` when a restore moves the base.

## Limits

- The project's "current commit" is its HEAD, whatever branch it is on now.
- A failure while git writes files leaves the folder partly written; the backup checkpoint restores it.
- The worktree's own git HEAD stays where it was created (as for a fork); termorcharness never reads it.
- The open task's `termorcharness.grep` index and overlay start again from the new base after a rebase, and from the old
  one after a restore across it (`follow_base`; test `the_search_index_of_an_open_task_follows_its_base`).
- The open-session path (`HarnessHost::rebase_task` → `Command::Rebase`) is tested: refused during a turn with
  nothing journaled or written, then rebased by the session's thread, which stays idle and runs its next turn
  (`termorcharness-host` `rebase::tests::an_open_session_is_rebased_between_turns_only`, Unix). End to end with a real
  kernel: `tests/end_to_end/publish_rebase.rs` (apply refused, rebase, apply; publish after rebase).
- Git 2.38/2.39: the short id of the base in `diff3` markers is assumed to be what `rev-parse --short` prints there;
  checked only with Git 2.54 (no older Git on this machine).
- `transcript` projection and the console show nothing of these events yet (phase 2).

## Phase 2: RPC (13/11/2026)

`harness_rebase_task` (works) takes `{taskId, withConflicts}` and returns `Rebased`, served by
`HarnessHost::rebase_task`. A window's button, never a tool.
