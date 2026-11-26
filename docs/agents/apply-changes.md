<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Bring work back into the project

A task on a repository writes to a detached worktree: nothing reaches the project without a decision (request from
06/11/2026). "Appliquer au projet" (apply to the project; right column, `harness_apply_changes`, in `STARTS_WORK`) writes the
diff to the repository's working copy, without index or commit. The rule is in `harness/apply.rs` of `codeharness-core`, git in
`codeharness-git/src/apply.rs`: `git apply` is all or nothing; if a changed or untracked file in the project is affected, the
whole operation is refused (`ApplyError::Dirty`); a project that has moved is also refused (`Conflict`), and never during a
turn. `task.changes_applied` retains the applied checkpoint: the next time starts from it, not the base. A session working
in a folder is already working there: no button.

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

For a worker admitted by an automatic plan, the requested checkpoint must also be the exact checkpoint accepted by
the coordinator for that attempt. Its most recent `verification.finished` must report `verified` for the same Git
tree, with the tree unchanged during the checks. Verification uses a strict snapshot: an unreadable file, a dirty
submodule or a worktree changing during capture stops the verification. The existing `runtime.verify` configuration
and its independent reviewer determine whether a verification can be marked `verified`. A later checkpoint with a
different tree needs new verification and acceptance before it can be applied.

Attachment paths are excluded from new snapshots by host-owned Git pathspecs, including the Unicode long-s aliases
that case-insensitive APFS resolves to the reserved directory. The exclusions are fixed before Git starts and do not
depend on enumerating the mutable worktree. Applying, combining or publishing an
older change containing `.codeharness-attachments` is refused before its effects, including when its ignore file is absent.
If a legacy base already tracks that directory, creating a new checkpoint is refused with an explicit error; existing
files stay in place, and the project index must be corrected before checkpointing can resume.
