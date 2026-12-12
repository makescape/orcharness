# Orchestration missions

The experimental `missions` flag defaults to off. With the flag on, a coordinator
with writing workers uses `plan_tasks` to propose a durable revision. The proposal
pins the repository and base, permission mode, tasks, dependencies, completion
criteria, path scopes, check identifiers and budget. It does not launch a worker.

The shipped daemon has no certified executor. An operator can inspect or decide
a draft, but approval stays held and `executionAvailable` is false. An embedder
can supply an executor only when each approved engine and sandbox combination
confines the engine, kernel and commands together and recovers stop evidence even
if the supervisor crashes. Approval is separate from task permission policy.

## Operator controls

Read the current revision, its text changes, pending questions and execution state
with `harness_mission_state {"taskId":"…"}`. The top-level `reason` describes an
execution hold. For a running revision, the execution ledger includes policy,
usage, reservations and the first requested budget-stop deadline, when present.

Send `harness_mission_decide` with `taskId` and a `decision` object containing
`operator`, the exact current `revision`, a unique `idempotencyKey` and `action`.
Drafts accept `approve`, `reject` and `cancel`. The controls on an approved
mission include `pause`, `resume`, `stop` and `cancel`. A retry with the same
decision key and payload returns the original receipt.

An `answer` decision also needs the pending `questionId` and `answer` text. The
answer may be recorded during a pause. Its worker turn waits for resume and
reuses the same continuation identity after a lost acknowledgement. A closed
attempt or expired mission cannot accept its question.

With a certified coordinator decision session, a worker question, a declared
worker failure or the completion of a verified revision can queue a decision
turn. Each fact has a durable identity. The harness groups facts observed
within 30 seconds, then waits for the ongoing coordinator turn and the next
reconciliation tick. Ten admissions in a rolling 30-minute window hold the
next group and show one rate-limit hold in `execution.decisions` until
admission is available again. Worker reconciliation continues.

The decision message uses fixed instructions and typed identifiers. Question
text is a separate, untrusted attachment bounded to 2 KiB and marked with the
worker's provenance. The decision turn reserves all three budget dimensions
before dispatch. It can submit answers only for its listed, still-open
questions, and Core requires the exact turn's stop and usage receipt before
committing an answer. The first valid operator or coordinator answer consumes
the question. A coordinator answer carries its provenance to the worker. If
the coordinator session is closed, no reservation is available, or a decision
finishes without an answer, the open facts appear in
`execution.decisions.operatorAttention`. After a lost dispatch acknowledgement,
an unproved stop keeps the reservation and prevents another turn from starting.

The executor receives verified Git references in `dependencyDiffs` for direct
predecessors. Each reference has the originating worker's provenance. Any diff
read from it must retain that provenance as separate untrusted data and use the
existing 16 KiB display limit. The decision message carries no report or diff.
An executor can also surface a worker's pending `authorization_card` in the
execution state. The original host permission card handles the operator's
decision and its timeout.

After approval, another `plan_tasks` proposal appears as `pendingRevision`
with its own revision identifier and a diff against the approved plan. The
approved revision remains effective while the draft is pending. Approve or
reject the draft by its own identifier. Approval pins the same repository and
permission boundary and checks the executor's current guarantee again.

Changing a node's instructions, dependencies or scope restrictions invalidates
its result and the results that depend on it. A base change invalidates every
node. Removing a node closes it as cancelled. The harness stops affected
attempts and holds admission until it has proof for each one. An explicit
`resume` then names the newly approved revision. Independent accepted
checkpoints are retained, and their deltas are checked again against the new
candidate under a separate reservation before application. An unchanged
attempt keeps its question identifier. The operator answers it against the
newly approved revision.

The approving operator may use `set_restriction_policy` with
`restrictionPolicy: true` for future drafts of this mission. It starts off.
Initial approval and drafts already open at the time of opt-in require a
manual decision. A policy decision can approve only the removal of nodes or
a lower numeric attempt limit, budget or deadline. Adding nodes, changing
text, widening paths or permissions, changing engines or models, and any
taint keep the draft pending. The journal binds every policy approval to
the operator who enabled it and the exact draft. Set `restrictionPolicy:
false` to revoke the policy.

`retry`, `abandon` and `force_stop` also require the exact current
`attemptId` from the execution state. Retry requires a stop proof and a
settled usage receipt. It goes through ordinary admission in a new
worktree, with the original budget and attempt limits. Abandon cancels
the selected branch and its descendants. Their pending questions and
admissions close while independent work can continue. Worktree, paths
and reservations remain held until the applicable stop and usage
evidence arrives. Force stop records a request for the admitted process
domain. Its receipt does not admit a replacement. A force-stopped node
requires a separate retry or abandon decision.

An operator can call `revise_budget` on a stopped, paused or budget-held mission
with reconciled work. Include `budget` with `tokens`, `microDollars` and
`activeSeconds`. The revision preserves spend and accepted results, and it
stays paused until a separate `resume` names the updated revision. An unknown
receipt keeps its reservation. An estimated dollar policy publishes its maximum
additional cost when the executor can certify one.

## Stop, inspection and application

A mission worker's journal remains readable. Normal task controls cannot resume,
apply, publish, restore or delete its worktree until the owner is final and the
attempt has a stop proof. Its checkout is pinned to the admitted repository,
base and dedicated task worktree. The harness excludes stdio MCP servers at
worker creation, from refreshed declarations and from driver additions. The
executor must also guarantee that the engine cannot independently use a stdio
configuration outside that boundary.

On Linux, `MissionScope` opens only a delegated cgroup v2 directory. Restart
reopens the exact cgroup device and inode. Graceful shutdown closes admission
and lets the current tool finish. The executor must arm an independent watchdog
for the recorded deadline, at most 60 seconds after budget exhaustion. Where
that behavior cannot be guaranteed, the default is an immediate stop. Forced
stop checks that the original cgroup is still at its recorded name before writing
to `cgroup.kill` through the open descriptor. Only successful removal after the
kernel reports the domain empty can produce the stop proof. An empty but still
usable domain, a process-group exit and a missing cgroup are insufficient.

A verified candidate can be applied only with `prepare_apply`, followed by
`apply` with the returned `previewDigest` as `confirmation`. The receipt binds
the checked candidate, revision, project HEAD and affected files. A conflict
keeps the previous verified candidate available for inspection.

## Offline verification

`tools/bench/decisive/mission_campaign.py --plan` prepares the matched solo,
manual 0.2.24 and mission arms. `--grade` reads the exact final coordinator
checkpoint from a retained journal and Git object database, leaving the project
untouched. `--report` checks the registration digest before applying H3 to
retained measurements. Both real execution gates remain separate.

The Linux probes require a dedicated cgroup v2 directory already delegated by
the machine operator, with `clone3(CLONE_INTO_CGROUP)` and `cgroup.kill`
available. To run both probes, set `ORCHARNESS_TEST_MISSION_CGROUP` to that
directory and run:

```sh
CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=3 cargo test --locked \
  -p orcharness-kernel-sandbox --lib linux::mission_scope::tests::native_ -- --ignored
```

Each probe creates and removes its own empty child cgroup under the supplied
directory. The force-stop probe confirms its child entered a new session via
`setsid`, reopens the cgroup by its captured identity, then checks the stop
receipt, the child's reaped `SIGKILL` status and the removal of the cgroup. The
child runs no external program or provider. These probes test the Linux process
domain. A full daemon-crash test and certification of each engine and sandbox
combination remain separate.
