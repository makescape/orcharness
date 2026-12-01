# Combining a plan's workers (`plan.combine`)

Flag `plan.combine` (experimental, off by default). Owner: `crates/termorcharness-core/src/harness/plan/combine/`;
Git plumbing: `crates/termorcharness-git/src/combine.rs` (`Worktree::combine`).

## Contract

- A `plan_tasks` node may set `combine: true`. Its worker starts from the coordinator's folder (frozen as for any
  worker, `F`) with the change of every node it comes `after` already applied, in the plan's declaration order.
  One worker then integrates, runs the tests and leaves one change for the human to apply.
- The whole plan is validated before anything starts: `combine` on a node with an empty `after` is a refusal naming
  the node (`plan.refused`).
- Flag off, the field does not exist: the `plan_tasks` schema and description sent to the engines are byte-identical
  to the previous ones (snapshot `plan/combine/tools_off.json`), and a plan whose nodes carry `combine` at all (even
  `false`) is refused whole, naming the flag. A node declared while the flag was on that becomes ready once it is off
  fails without a task, saying so; it is never started without its combination.

## The base and the diff

- The starting tree `C` is built without touching any working copy, index or ref: for each part, `git merge-tree
  --write-tree --merge-base=<from> <current> <to>` then `commit-tree --no-gpg-sign -p <current>`, run in the
  coordinator's repository through the hardened helpers (`--git-dir`, `--end-of-options`, only full object ids,
  unknown filters emptied). Every merge driver of the configuration is overridden with `false`: its files become
  conflicts and no driver command runs. Git 2.38 or newer is required; 2.38 and 2.39, without `--merge-base`, merge
  from two commits on the base (`docs/rebase-changes.md`, "Git 2.38"); older is refused with that.
- The worker's worktree checks out `C` (`Worktree::create_at`), but its journaled base (`task.created.base`) stays
  `F`. Decision: `result`, the changes view and "Appliquer au projet" all read `base..last checkpoint`, so the one
  change the human applies holds the pieces and the integration work together. The first checkpoint's parent is `F`.
  Restoring the worker to `base` returns to `F`, without the pieces. Until its first turn ends, the worker shows no
  change, exactly like any worker.
- A dependency's change is what its own `result` shows: from its base to its latest `checkpoint.created`. No
  checkpoint, or none past its base, is a no-op part (journaled, `applied: false`), not an error.
- Nested combine is supported. A dependency that combined itself is taken apart: its own dependencies first
  (recursively, each node once whoever needs it), then only its own work (`<its C>..<its last checkpoint>`). In a
  diamond (`d` combines `b` and `c`, which both combine `a`), `a` is merged once, then `b`'s and `c`'s own work.
  Dependencies are read at their latest checkpoint, not as they were when the nested node started.

## Refusals and failures

- A conflict never starts a worker on a partial tree: the node ends `failed` without a task. Its `plan.node` carries
  `error` (English, for the model) and `conflict: {node, task, paths, more}` (at most 20 paths). The plan's existing
  rule follows: a failed node never restarts on its own, and the nodes after it do not start.
- A missing commit (a dependency's session deleted, objects gone), a missing journal entry or a Git failure fails the
  node the same way, with its reason.

## Journal (additive fields only)

- `plan.declared.nodes[].combine`: present only when `true`; older readers and the console ignore it.
- `task.created.worker.combine` and `worker.spawned.combine`: `{base, commit, merged: [{node, task, from, to, part:
  "whole" | "own", applied}]}`. A recovered start copies it from `task.created`.
- `plan.node` (`failed`): `conflict` beside `error`.

## Taint

A combining worker is tainted from creation (`task.tainted`, source `{"kind": "worker", "task": <dependency
worker>}`, the existing `TaintSource::Worker`) for every combined dependency, direct or nested, whose journal has a
`task.tainted`.

## Resume and limits

The parts are read from the journals when the node becomes ready and used only if its task is created then: after a
restart, a combining node not yet started is combined from the journaled state; one already created (its
`worker.spawned` journaled, or recovered from `task.created.worker`) is never combined or started again. Limits are
unchanged: 4 workers working, 8 per coordinator's life, depth 1.

The crash window between the combining worker's `task.created` and its `worker.spawned` is tested end to end
(`plan_combine::a_crash_between_the_combining_task_and_its_start_resumes_on_that_task`): the journal is cut at
that `worker.spawned` (everything from it on lost, as in a crash); resumed, the node keeps its one task
(`worker.spawned.recovered`, `combine` copied from `task.created`), its folder holds both parts, the worker is not
started again, and the repository holds no second set of combination commits.
