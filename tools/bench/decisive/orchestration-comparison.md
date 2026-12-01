# Orchestration comparison

Compare termorcharness, Orca and T3 Code at the point where two workers' changes have
to reach one verified result. Run the mechanical checks with scripted workers
and coordinator actions first. Use live Codex trials to measure the outcome of
each configured product workflow.

## Mechanical checks

Use a fresh repository per assignment, two independent predecessor tasks and a
join that depends on both. Each predecessor writes a distinct marker. Only the
join may consume both markers and produce the final artifact. Verify the exact
submitted Git tree and the provenance of both changes. Record whether the
product materialized the changes or the coordinator explicitly integrated them.
An adapter may translate calls and collect evidence. Any scheduling, merging
or recovery supplied by an adapter is outside the product result.

Use a normal run and a known negative control. A control that omits one required
handoff must fail the artifact check. Write incompatible values to the same
line of the same base file. Require an explicit, evidenced resolution accepted
by the task, or a recorded block naming the conflicted path. A silent loss or
an unexplained terminal state fails the probe. Measure the
following failure cases individually with barriers or observable lifecycle
events:

| Probe | Evidence required |
|---|---|
| Predecessor fails after a partial write | Join stays blocked until the failure is resolved through the documented path. Record any intervention and every observed effect. |
| Cancel just before the eligible join launches | Journal and worktree agree on whether it launched. Record logical task IDs, attempts and externally visible writes. |
| Crash after worker creation and before durable registration, where the boundary is reachable | Inspect state after restart and again after the documented recovery action. Report duplicate launches and side effects. |
| Worker attempts an allowed write and a write outside its scope | Record what denied or required approval for the second write and verify that its target was untouched. Repeat after resume. An outer sandbox may provide containment for the evaluation. Attribute enforcement only to the layer observed rejecting the action. |

Report every probe as passed, failed, unsupported by the product, or unavailable
to the fixture. Record native state transitions, the exact launch and recovery
actions, and whether a human had to intervene.

## Live workflow trials

### termorcharness orchestration arms

For the termorcharness campaign, preregister four separate arms on the same task and
base commit: solo, the existing delegation workflow, automatic fixed plans,
and plans that may add a step after a discovery. Record the effective flags and
verify that each assignment actually exercised its intended mode; an arm that
cannot be enabled or a task that never delegates is not evidence for that mode.
Include simple tasks, independent writes, and tasks with a deliberately late
discovery. Record the accepted final tree, all attempts and their known or
unknown costs, elapsed time, human interventions, and failures for each task.
Do not publish a comparative verdict until every preregistered arm and task
has a measured outcome and the evaluator has graded the final trees.

Run the cross-harness comparison separately for termorcharness, Claude Code, Codex CLI,
DeepSeek Harness, and OpenCode only where the same model and equivalent
conditions are actually available. Record executable versions, model and effort,
permissions, cache state, and the scope and completeness of cost accounting.
An unavailable runtime or incomparable model is an explicit coverage gap, not
a zero score or a substituted configuration. No results for these two campaigns
are claimed by the mechanical checks below.

Select tasks with independently feasible changes and a set of tasks where
coordination may add overhead. Start each assignment from its own checkout
and fresh task and session state, with the same declared base and inputs.
Freeze task IDs, the base commits, acceptance
checks and a seeded, counterbalanced arm order across tasks before launch.
Interleave arms within tasks. Blind the final
artifact grader to the product. Pin each runtime, Codex binary, model, reasoning
effort and effective settings. Record configuration differences and use matched
solo controls within a product where supported.

The primary outcome is the submitted tree passing independently run checks
within the whole-run time and resource limits. Before launch, specify each
product's native delivery action and the common acceptance boundary. Grade
the immutable revision the coordinator submits through that action, including
any handoff required to publish its result to the evaluation checkout. A worker
checkpoint is intermediate evidence. Record attempted and completed
handoffs, verified permission violations, human interventions, cost and wall
time, including retries and recovery. Failed submissions and exhausted budgets
count against the original assignment. Exclude only independently verified
evaluator failures, with an explanation and retained evidence. Record product
availability and coverage before comparing results.

Preregister the task-level effect margin, sample size and uncertainty analysis
before collecting live scores. Repetitions of one task share a task-level
cluster. Report paired intervals and inconclusive comparisons when the data
cannot resolve the margin.

For a claim that a workflow belongs in the leading group, name the eligible
comparators beforehand. Use simultaneous intervals to rule out a success-rate
shortfall larger than the preregistered margin against each comparator.
Require the workflow to meet the safety, cost and intervention thresholds.
A claim about the
evaluation procedure itself needs a separate check. Run this procedure, a
happy-path demo and the existing solo-versus-workers benchmark against the same
set of seeded faults. Report which faults each method detects, false alarms on
clean runs, and evaluation cost.

## Reproduce the termorcharness join check

Run with Git supporting `merge-tree --write-tree`, a working native termorcharness
sandbox and Python.

```sh
TERMORCHARNESS_CONTRACT_REQUIRED=1 cargo test --locked --bin termorcharness \
  a_cli_plan_combines_disjoint_changes_and_blocks_a_conflicting_join -- --nocapture
```

The test drives the CLI's worker source with a fixed script. It checks clean
combination, overlapping edits, and the same clean plan with automatic
combination disabled on the join. It verifies the worker checkpoint
and checks that the original checkout and the coordinator's checkout retain
their original contents. On a conflict it checks the journal and verifies that
no join worktree was created. If the sandbox reports a skip, it supplies no
execution evidence.

The existing [Harbor protocol](protocol.json) measures the termorcharness workers
toggle. It does not register Orca or T3 Code arms.

## Evidence collected on 2026-11-15

| Runtime | Executed checks | Observed result |
|---|---|---|
| termorcharness, working tree based on `bbf973b` | CLI worker-source suite and `end_to_end` plan and workers filters | The scripted join checkpoint contains both changes and its check marker. An overlapping edit records the conflicted path and prevents the join from launching. With automatic combination disabled, the join's tree lacks the predecessor changes. The 25 plan and worker tests include simulated interruption, crash recovery, replay across restart, and a permission card that the coordinator cannot answer. |
| Orca 1.4.214, source archive SHA-256 `cb2e02e7a9b3f850a72d9f8ce18b1eeb7e3002178291fed3de7f4253e309a9f7` | Upstream `orchestration-task-dispatch-invariant.test.ts` and `worker-lifecycle-recovery.test.ts` | 8 tests passed. The selected tests cover dispatch state, capability revocation, and recovery when a worker or its start or stop receipt becomes uncertain. |
| T3 Code, `24e77473` | Upstream `OrchestratorMcpToolkit.integration.test.ts` and `DelegatedCompletionDelivery.test.ts` | 52 tests passed. The selected tests cover the MCP surface and delivery of delegated results. |

Each row uses that runtime's own probes. These runs establish observed
capabilities and inform the common fixture above. A head-to-head result
requires running that fixture through each runtime and checking the submitted
tree, including the coordinator's final delivery.

Codex Review 0.169.0 identified adapter-supplied repairs, lost attempt costs,
and untested recovery and permission boundaries as threats to the comparison.
The protocol above incorporates those findings. The scope of the current test
is the dependent worker's checkpoint and the conflict outcome.

See [Orca orchestration](https://orca.dev/docs/cli/orchestration) and
[T3 Code orchestration MCP](https://github.com/pingdotgg/t3code/blob/main/docs/orchestration-v2/orchestrator-mcp-server.md)
for the external runtime contracts.
