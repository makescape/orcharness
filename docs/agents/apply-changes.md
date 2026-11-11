<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Bring work back into the project

A task on a repository writes to a detached worktree: nothing reaches the project without a decision (request from
06/11/2026). "Appliquer au projet" (apply to the project; right column, `harness_apply_changes`, in `STARTS_WORK`) writes the
diff to the repository's working copy, without index or commit. The rule is in `harness/apply.rs` of `escape-core`, git in
`escape-git/src/apply.rs`: `git apply` is all or nothing; if a changed or untracked file in the project is affected, the
whole operation is refused (`ApplyError::Dirty`); a project that has moved is also refused (`Conflict`), and never during a
turn. `task.changes_applied` retains the applied checkpoint: the next time starts from it, not the base. A session working
in a folder is already working there: no button.
