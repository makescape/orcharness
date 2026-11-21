# Workers in another project (DEV-ESC-113)

## Discovery and admission

A human explicitly allows a local Git project and chooses the maximum
permission mode for its workers. The host keeps a catalog of these grants.
Recently opened folders, inferred repository locations and remote hosts
are outside this catalog. A coordinator can discover a grant's stable ID
and display name. A worker cannot discover or use the catalog.

With the cross-project capability enabled, `spawn_task(project: id)` can
refer to one of those grants. The host resolves it to the same canonical
repository and common Git directory recorded by the grant. The human sees
the target, instruction and effective mode in a permission card on each
request. The mode is the narrowest of the coordinator mode, the grant and
the bound system ceiling. The launch rechecks the grant and repository
identity after the decision. A bound system also needs the target project's
own trust for the pinned digest before its declarations or engine are loaded.

```
spawn_task(project) --> Resolve active grant --> Human decision
                             |                       |
                             |                       +--> Allow --> Recheck --> Target worktree
                             +--> Refuse             +--> Deny / expire --> Stop
```

`worker.project_requested` records the target ID, coordinator turn, mode
and request ID on the coordinator. The worker's `task.created.worker`
records the target and decision reference. A retry with the same request
resolves the recorded worker once its creation is journaled. Interruption
closes admission through the existing worker launch gate. A missing or
replaced target, expired grant or withdrawn permission fails closed.

## Results and application

The worker has its own target worktree, journal, taint and secret masking.
The coordinator can read the masked result through the existing worker
interface. Applying changes is an explicit human action from the worker's
thread, targeting the worker's original project. The existing apply checks
validate the target and revisions again. Plan combination remains confined
to workers of the plan's repository.

With `orchestration.cross-project` on the host and development feature
`orchestrator` in the desktop, the human manages grants in Settings →
Orchestration. The RPCs are `harness_worker_projects`,
`harness_worker_project_allow {path, mode}` and
`harness_worker_project_revoke {id}`.
