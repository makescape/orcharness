The plan implementation is being hardened before the decisive benchmark (`tools/bench/decisive/`). `wait` and `result` take a node id (`workers.md`, "Naming a worker"); a node whose worker was stopped from outside reads `interrupted`, not `failed` (`turn.failed` with `reason: interrupted`, `worker_node_state`). Automatic advancement and additive plan revision use separate experimental flags, both off by default.

<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Orchestration plan

The coordinator declares workers and their dependencies all at once (DEV-ESC-72, 08/11/2026): `plan_tasks(tasks: [{id, title, prompt, after, agent | engine, model}])`, the fourth worker tool (`PLAN_TOOL` in `WORKER_TOOLS`, same `engine_tools` / `Capabilities::tools()` path for Codex, Claude Code and ACP). The plan is state in `termorcharness-core`, not prompt text. Sole owner, `harness/plan/`: `graph.rs` (validation), `replay.rs` (pure replay), `run.rs` (declare, advance).

- **Declare**: the whole plan is validated before anything else: ids (1 to 32 letters, digits, `-`, `_`) unique, known dependencies, no cycles (refusal names the cycle, `a → b → a`), no more nodes than remaining workers (`MAX_WORKERS` less those already launched), and each node's agent or engine resolved as for `spawn_task`. One plan at a time: a new one is refused until the previous one is finished (`PlanView::over`: each node completed, or unable to complete). `spawn_task` permissions: refused in Plan, one card in Ask, none in Auto or Full access; the plan's card covers its nodes, which then start without a card. Each worker's cards remain its own.
- **Advance**: without its own thread, the plan advances when the coordinator model calls `plan_tasks` (nodes without dependencies start) and during `wait`, on every poll: nodes whose dependencies are all complete start like `spawn_task` (`start_worker`, base: coordinator's folder at that moment), while fewer than 4 are working (`MAX_RUNNING_WORKERS`). A dependent node receives, after its instruction, the `git diff <base> <checkpoint>` of each node it follows: their changes are not in its copy, their commits are in the repository. `wait` returns worker states, then plan state, and returns when nothing is working.
- **Journal**, under the coordinator: `plan.declared` (`plan` `p<n>`, `nodes`), `plan.refused` (`toolId`, `reason`), `worker.spawned` with `plan` and `node` (also in the worker's `task.created.worker`), and `plan.node` (`plan`, `node`, `task`, `state`: `working`, `waiting_for_user` with `request`, `done`, `failed` with `error`, `interrupted`) on every observed transition. `replay` rebuilds the plan from only these events; a launched node's state is read from its worker's journal and session state (`worker_node_state`).
- **Admission intent**: replay and admission are serialized per coordinator across threads and hosts sharing the data directory. Before starting a node, `plan.attempt_intent` is claimed atomically in SQLite for the coordinator, plan and node. If the claim already exists, a registered worker can be adopted; without one the attempt is shown as `uncertain` and no replacement is launched. Replay ignores events naming a different worker and completion events omitting its identity. The intent is shared by manual and automatic admission. See “Native advancement” below.
- **Pause and stop**: `harness_status.planControlProtocol: 1` announces support for `harness_plan_control` (`pause`, `resume`, `stop`) and `harness_plan_state` (`paused`). A pause is journaled under the coordinator and serialized with admission, survives reopening, and leaves active workers running. Stop journals the pause first, then requests interruption of the coordinator and its active workers. Existing worktrees and results remain available.
- **Resume without duplicates**: a node has at most one task, fixed by its `worker.spawned`. After restart, a completed node remains completed; a running node is reread from its worker's journal: finished, failed or interrupted (`interrupted`: unfinished turn, `turn.interrupted`, or session reopened with no work done). **Decision**: an interrupted or failed node never restarts on its own; it waits for the user to resume the worker session, the same task, and dependent nodes wait with it (`wait` tells the model, which must tell the user). Blindly rerunning an interrupted turn could repeat what the interrupted cell had already written. A task created just before a stop, without `worker.spawned`, is found through `task.created.worker` (`free_worker_id`, `workers.md` "Found again after a crash") and attached to its node, never recreated. An interruption of the coordinator starts no node for the rest of its turn (DEV-ESC-116); the nodes left start at the next turn. A node that could not start before its task existed is permanently failed, without a retry. The reopened coordinator's summary tells it that the plan continues through `wait`, without declaring it again (`recap_line`).
- **Console**, behind dev feature `workers`: Execution and queue (`screens/Slots.tsx`) reads plans through `harness_journal`: `plan.declared` from the machine, then, with `taskId` and `kinds` (list of kinds, at most 16, all occurrences, `HarnessHost::journal_of_kinds`, Tauri and RPC), `PLAN_KINDS` for the coordinator and `WORKER_KINDS` for each worker. `apps/desktop/src/plans.ts` rebuilds its state (`readPlans`, pure function, `tests/plans.test.ts`), with the only other input being tasks whose host is running the session: an unfinished turn without a session is interrupted. An older `termorcharness-server` ignores `kinds` and returns the task's latest events. The thread displays `plan_tasks` as the "Plan" step.

### Native advancement

`plan.auto-advance` is experimental and defaults to off. It applies to new
plans declared with the flag enabled and worker tools enabled for that session.
The host sends a harness command when a worker settles, a coordinator finishes
a turn, or the user resumes the plan. A reopened coordinator also reconciles
before its first turn when that turn does not change its model or mode. These
commands run between model turns and send no prompt to the coordinator. They
use the same launch path and admission lock as `wait`. A closed coordinator
reconciles on reopen. Events between independent host processes have no live
notification channel. Existing plans without an automatic declaration continue
through `wait`.

The automatic declaration records the coordinator's frozen base and binds its
policy, mode, trusted project declarations, system binding and each worker's
resolved engine, provider identity, model and agent. A change in that authority
holds admission. The plan uses the original base throughout. Git refs owned by
the coordinator keep it and its accepted checkpoints reachable even after pruning.
The first successful worker turn with a matching same-turn checkpoint is the
accepted result for that node and attempt. Missing or mismatched evidence holds
its dependents. Later turns, checkpoints, rebases and late events from a
different worker do not displace acceptance. Dependency diffs and combinations
use the accepted commits. Project changes still go through the human apply
action.

Pause and stop block admission at the shared lock. Pause can still record a
worker's completion while it holds its dependents. An uncertain intent adopts
its uniquely registered worker without starting it again. If no matching
registration can be established, the node remains uncertain. Failed or
interrupted workers still require explicit resumption of their own sessions.
An authority or budget hold is recorded as `plan.held` before claiming the
pending node. For a capped shared budget, automatic admission waits for
confirmed usage and existing work to settle. The existing budget continues to
use reported usage and may stop a turn after a report crosses its cap.

The coordinator's instructions describe the solo, read-only delegation, isolated
worker, advance, revision and hold decisions. `orchestration.decision` records
the observed tool choice or automatic admission, its scope and the evidence to
collect. Its signal describes the action observed by the harness; it does not
prove that a model's proposed writing scopes are independent. Automatic
admissions also record the accepted dependency checkpoints and intent sequence.
`harness_plan_state` exposes current holds and uncertain attempts with a reason
and recovery action. Concurrent pause, resume and stop commands are serialized
per coordinator, including across local host processes.

With automatic plans enabled, reducing the coordinator's permission mode is
serialized with admission and stops its open workers. Revoking project trust closes sessions tied to that
project, including workers on another project, and denies their pending cards.
The host rechecks that an automatic coordinator is still open and uninterrupted
when its worker is admitted, under the same sessions lock used by revocation.

### Additive revisions

`plan.revision` defaults to off and uses the evidence kept by `plan.auto-advance`.
The coordinator can propose one additional node on its latest automatic plan
using `plan_tasks({revision: {plan, evidence, task, reason, scope, expectedEvidence}})`.
Once an accepted result is visible, `result` returns its report at acceptance
and the evidence fields `node`, `checkpoint`, and `intentSeq`. The new task must
depend on that node. The other dependencies may refer to nodes of the same
plan. The original graph and every previously accepted result remain fixed.

`plan.revision_proposed` records the exact project, discovery, expected evidence,
scope, worker instruction and the referenced checkpoint and attempt. An
individual human approval card covers that proposal even in Auto and Full access.
The harness accepts an answer only for the exact proposal recorded in the
card. `plan.revised` records the approved addition under the admission lock.
In the daemon and desktop, the proposal and its card are committed together
before the tool returns. The model can finish its turn while the card is pending.
Subscriptions restore the card after restart. The same card accepts an identical
answer retry once, and an opposite answer is rejected. The coordinator admission
loop processes the durable decision without a new model turn, including on
reopen. A pending or held revision prevents candidate application until it is
resolved. The standalone terminal retains its inline approval prompt.

An addition respects the existing graph and total worker limit. The harness
rechecks the same project, frozen base, accepted evidence, isolated executor,
permissions, trust and budget before admission. The approved scope and expected
evidence accompany the new worker's instruction. Their text is reviewed by
the human. The harness enforces the existing permission and project boundaries;
it does not infer the semantics of a new request or certify proof described in
free text.
