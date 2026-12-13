<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Bring work back into the project

A task on a repository writes to a detached worktree: nothing reaches the project without a decision (request from
06/11/2026). "Appliquer au projet" (apply to the project; right column, `harness_apply_changes`, in `STARTS_WORK`) writes the
diff to the repository's working copy, without index or commit. The rule is in `harness/apply.rs` of `orcharness-kernel-core`, git in
`orcharness-kernel-git/src/apply.rs`: `git apply` is all or nothing; if a changed or untracked file in the project is affected, the
whole operation is refused (`ApplyError::Dirty`); a project that has moved is also refused (`Conflict`), and never during a
turn. `task.changes_applied` retains the applied checkpoint: the next time starts from it, not the base. A session working
in a folder is already working there: no button.

The project's working copy is read and written with the line endings of the user's git (defect found on 30/11/2026).
orcharness's git ignores the system configuration (`GIT_CONFIG_NOSYSTEM`), where Git for Windows sets
`core.autocrlf=true`: a CRLF checkout, clean for the user, was refused as already changed, and the patch did not match
it. The commands that touch that copy (the dirty check of apply and of rebase, `git apply`, the comparison with the
recorded images) repeat `core.autocrlf` and `core.eol` as the whole configuration resolves them (`command_checkout`).
Beside the known filters (below), no other key of the system configuration reaches them: its hooks, its programs,
`core.symlinks` and `core.longpaths` stay out. They also set `core.safecrlf=false`, since git's
warning about a line ending would read as a failed command. Applying leaves the files as the user's `git apply` would:
a patched file takes the checkout's line endings, and one the task wrote in CRLF stays in CRLF. A task's worktree,
checkpoints and folders worked in place are unchanged, written and read without the system
configuration: a file a task wrote in CRLF is stored so in its checkpoint, and published so, unless an attribute or the
user's global configuration normalizes it.

Git LFS declared in the system configuration only, as Git for Windows does, applies to the user's repository and to a
task's worktree (defect found on 30/11/2026: a clean LFS file read as modified, the patch did not match it, and a file
a task created was stored whole). The filters the system declares or completes are repeated when their commands are
known (`system_filters`: `git-lfs`, `git-crypt`); a filter the user's own configuration already declares in full is
read as the user wrote it. Folders worked in place take no filter from the system. Not done: publication sends no LFS
content (`--no-verify` skips the hook that uploads it), so a published change to an LFS file needs `git lfs push` for
its branch.

What git-lfs may do under orcharness's git is bounded wherever it is declared, `git lfs install` included (escape
found on 30/11/2026: a setting of a repository's configuration, which a task working in place around it writes, ran a
program outside the sandbox at the next checkpoint or worktree). It never downloads (`lfs.url` names nothing,
`lfs.skipdownloaderrors`, as git itself fetches no missing object): a content the repository does not hold stays its
pointer, in a task's worktree as in the project, until the user's own git fetches it (`git lfs pull`). It is not run at
all, and its files are stored as they are on disk, when `lfs_runs_more` finds: an `lfs.extension.*` in any file (a
program on every file, the user's own included); an `lfs.customtransfer.*` outside the system and global files (a
program run to fetch, whatever address it is given); or a `url.*.insteadOf` in any file that rewrites the dead address
(git-lfs would then reach a server, through `core.sshCommand` or a credential helper). Measured with git-lfs 3.7.1,
which reads these keys with their case; no older one was tried. Such a project's LFS files can then read as modified,
and « Appliquer » refuses them. The programs a repository's configuration names for git's own network commands are
refused at publication ([publish changes](../publish-changes.md)).

Before applying, the harness journals `task.apply_intent` with the source and target checkpoints and the Git trees
expected before and after the patch, restricted to its touched paths. A private index computes the postimage without
changing the user's index. New receipts and cancellations name the exact intention's journal sequence. A repeated
known outcome cannot settle a later intention or change the last applied checkpoint; an unmatched or contradictory
outcome holds the application and is shown as an inconsistent journal. Older unkeyed outcomes remain readable by
their source and target; an ambiguous duplicate leaves the intention pending for image reconciliation.
On another application request after interruption, the host compares those paths to both
trees. A matching postimage records the missing receipt, a matching preimage records the interrupted attempt and lets
the user's request proceed, and a divergent state refuses the operation with a recovery message. Per-task Git refs
keep both trees and the exact source and target commits reachable through garbage collection and are removed with the
task. Recovery first validates the recorded paths and postimage against those commits. The task is held while applying,
and cannot be deleted, restored or rebased while an application is unresolved or its journal is inconsistent. Restore
and rebase take the same project lock as apply before re-reading the journal. A receipt recovered after a base change
already present in an older journal cannot reinstate the old base's last-applied checkpoint.
A project lock also prevents overlapping applications from separate host processes.
The changes view exposes an optional `applyRecovery` while an intent has no receipt. It compares the current project
files to both stored trees and reports `before`, `after` or `uncertain`, the checkpoint and the available action.
This read does not apply the patch or write a receipt; the next apply request reconciles under the project lock.

Automatic plans were removed on 01/12/2026. Applying the changes of a coordinator or worker whose journal declared
one is refused: their acceptance evidence is no longer checked, so they are never applied. A receipt is still completed
for changes already applied before a stop, even for such a plan, while any new apply stays refused.

Attachment paths are excluded from new snapshots by host-owned Git pathspecs, including the Unicode long-s aliases
that case-insensitive APFS resolves to the reserved directory. The exclusions are fixed before Git starts and do not
depend on enumerating the mutable worktree. Applying or publishing an
older change containing `.orcharness-attachments` is refused before its effects, including when its ignore file is absent.
If a legacy base already tracks that directory, creating a new checkpoint is refused with an explicit error; existing
files stay in place, and the project index must be corrected before checkpointing can resume.
### Size limits

A worker snapshot is checked before Git hashes its files. The limits are 20,000 files, 2 GiB total, and 64 MiB per file. Applying a change checks the changed Git objects on both sides before generating a binary patch. That check uses the same file count and per-object limits, with a 256 MiB total and a 64 MiB encoded patch limit. A refusal from the size check names the largest files. A worker result reads at most 16 KiB each of its diff and file summary.
