<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Deleting a session

"Delete…" (right-click a session or project) is permanent, after confirmation. `Harness::delete_task`
(`harness/delete.rs`) removes the worktree, `scratch/`, the kernel's saved variables (`kernel-state/`), the transcript, the checkpoint ref and the journal events: this is the
only exception to append-only. A folder's private history (`repos/folder-<hash>`) is shared by its tasks and goes with the
last one; only its marker in `worked-folders/` remains, keeping that folder out of worktrees, but for the repositories it lists as held by every confined session ([session placement](session-placement.md)). Deleted paths
are calculated from the data folder; from the journal, only the last segment of `gitDir` is used: the user's folder is never
touched, only `sessions/<tâche>` (for a session without a project) goes with it. A project is only the folder of its sessions:
deleting it deletes those sessions and removes it from recent folders. `HarnessHost::delete` reserves the task (`start` and
`resume` are refused until it finishes), stops it first (at most 20 s), and removes the journal last so a failure can be
retried. Usage read from the journal loses those turns. The deleted events leave no text in the journal's files:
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
