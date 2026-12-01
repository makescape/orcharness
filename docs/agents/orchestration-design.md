# Orchestration design for termorcharness

Status — working design. Fixed-plan advancement and additive revision are
implemented as separate experimental flags, both off by default. The policy
model below is a simulation, and the paired live comparison remains incomplete.

## What termorcharness should orchestrate

Orchestration turns a user's objective into a deliverable they can verify and
apply. It keeps track of which work is authorized, what depends on it, which
attempt produced each result, and what should happen when execution stops.
One coordinator owns the objective and the submitted result.

Start in the coordinator's existing session. Record the target project and
starting revision, authorized scope, checks for completion, and any available
time and resource limits. A small task can finish there. When evidence can be
gathered independently, a read-only delegate can return findings. When a change
has distinct write boundaries and a clear integration step, assign workers
separate worktrees. Compare with solo execution when the value of delegation is
uncertain.

For example, the coordinator is fixing session expiry in a branch with local
edits. One worker updates the API, another updates the client. A third step
checks both changes together from the frozen starting state. If an older
client cannot consume the new response, the coordinator uses that evidence to
propose a compatibility step. The user sees the blockers, checks, and exact
candidate revision before applying the result.

```
User objective and scope
          |
          v
Coordinator session -- proposes --> Plan in the harness journal
                                       |
                                ready and allowed
                                       |
                         +-------------+-------------+
                         v                           v
                    API worker                  Client worker
                    checkpoint                  checkpoint
                         |                           |
                         +-------------+-------------+
                                       v
                          Combine and check candidate
                            |                     |
                         conflict               verified
                            v                     v
                     Explain and hold      User reviews and applies
```

## Decisions and authority

| Decision | Owner | Evidence |
|---|---|---|
| Define the outcome, permission ceiling and publication authority | User | Session policy and recorded decisions |
| Decide whether to delegate, ask a question or propose new work | Coordinator | Task brief, assigned boundaries, observed result and reason for the change |
| Admit, block, stop or accept an attempt | Harness | Dependencies, current authority, budget, attempt identity and journal |
| Execute a step | Worker | Worktree base, checkpoint and relevant test results or reason for failure |
| Select and verify the final candidate | Coordinator using harness checks | Candidate revision, input checkpoints, resolved conflicts and checks run on that revision |
| Apply or publish | User through the existing harness action | Approved candidate and current project state |

Give each plan step a stable identity and each launch its own attempt identity.
Give a writing attempt an isolated worktree. Bind an accepted result to its
step, active attempt and immutable checkpoint. A completion received twice
can be acknowledged twice while changing state once. A result from a superseded
attempt can appear in the journal without updating the step or releasing its
dependents.

Record launch intent before starting work. On reopen, reconcile the intent
against the same attempt's worktree and session. An uncertain attempt blocks
automatic replacement. Retry after confirmed stop or verified isolation that
prevents the older attempt from affecting the replacement's scope, including
external effects. The first implementation can require confirmed stop. Carry
forward the cost and checkpoints of earlier attempts. Treat incomplete usage
as incomplete when admitting additional work against a budget.

```
Ready -> admitted -> running -> accepted checkpoint -> dependents ready
             |          |
             +----+-----+
                  v
             state uncertain -> reconcile the same attempt
                  |
              confirmed stop -> explicit retry -> new attempt
```

Pause holds new admissions and lets active work settle. Stop also requests
interruption. Reject new admissions after a permission or trust revocation and
use the existing revocation path for active work. A worker question can wake
the coordinator under its session policy. Human approvals remain with the
human. Show the reason for a block and its available recovery action.

Combine only accepted inputs. Preserve the source worktrees on a conflict and
show the conflicting paths. Check the exact candidate offered to the user.
Before apply, recheck the project state and require review or revalidation if
the candidate or target has changed. For an automatic plan, the coordinator's
own apply and publish actions also require every plan node to have an accepted checkpoint
and the latest native verification to match the exact candidate tree. This
requirement survives disabling the flag after the plan was declared. Use the existing journal, Git integration,
sandbox, permission cards and task budget as the implementation boundaries.
If the binary is built without the `orchestration` feature, it cannot replay
automatic-plan acceptance; applying or publishing such a historical coordinator or worker
candidate is therefore held until a build with that feature is available.
For an accepted automatic worker, `result` reads only through the accepted turn,
including when plan revision is disabled. If that turn or its checkpoint evidence
is missing, it refuses instead of substituting a newer worker result.
Before acceptance, `result` holds the worker's patch and directs the coordinator
to wait or inspect the worker session; a finished but unaccepted attempt is not
presented as an input to the plan.
Replay validates the complete automatic graph before admitting work or checking
a candidate. Missing or malformed declarations, duplicate plan identifiers,
unknown dependencies and cycles stop the operation instead of being skipped.
`prepare_plan_assembly` prepares the latest completed automatic plan and every
earlier automatic plan in declaration order in Git's object store. Its manifest
records each plan's declaration, base and ordered accepted inputs, and the
resulting commit is pinned. An earlier non-automatic plan holds the assembly
because it has no accepted-checkpoint evidence.
It leaves every worktree untouched and records conflict paths when assembly
fails. This preparation alone neither materializes an integration worktree nor
attests a tested final candidate. Apply and publish require a materialization
receipt matching the accepted inputs, a final checkpoint descended from that
assembly, and a later successful turn that verified that exact checkpoint tree.
Verification of a tree alone is insufficient; restore or rebase requires a new
assembly before delivery.
`propose_plan_assembly` freezes the coordinator's current tree strictly, merges
its changes onto the prepared assembly, pins both images, and records the
candidate and its changed paths. Conflicts leave the worktree untouched. It
propagates worker taint before exposing the candidate and requires the caller
to hold the task. A changed or missing plan or accepted input invalidates the
whole manifest; a proposal alone does not authorize a write.
Before implementing materialization, protect files omitted from Git snapshots:
on Git 2.54 both `read-tree --reset -u` and `read-tree -m -u` overwrote an ignored
file that became tracked in a disposable reproduction. A safe implementation
must detect such collisions, including parent directories, links and case aliases,
or use a fresh staging worktree without replacing the existing one. It must also
persist preimages and an intent before mutation, reconcile interruption, and
propagate the accepted workers' taint before exposing their content.
The Git layer provides `apply_assembly_delta`: it checks strict pre/postimages
using private indexes and uses `git apply --check` before the write. The core
materialization API requires the caller to hold the task, checks path permissions,
pins the images and journals an intent before writing. A failed or interrupted
write must be reconciled before another attempt.
The recovery classifier compares both pinned images against the complete strict
worktree snapshot and the affected paths, including ignored files. It checks the
postimage first and reports a partial or otherwise changed tree as uncertain.
An unresolved journaled assembly intent holds new turns, plan admissions,
restore, rebase, deletion, application and publication. Core reconciliation
records a clean preimage as not started, completes a matching postimage and
holds a partial image. `harness_plan_assembly` exposes `propose`, `materialize`
and `reconcile` through the session's owning thread, under a task-scoped hold;
closed tasks are reopened between turns. A proposal response includes a bounded
diff for review and the exact opaque proposal to submit for materialization.
The changes view exposes an optional
`assemblyRecovery` when the journal has an unresolved or inconsistent intent.
The desktop sources expose proposal and materialization controls in the mission
view and an assembly-recovery action in the changes view. Those controls require
a desktop build using this harness contract; the pinned published dependency
does not yet include the uncommitted changes in this working tree.
The host holds the publishing task until the push completes or fails, preventing
a new turn or another task mutation from racing the checked checkpoint; unrelated
tasks do not wait for the Git operation.

## Decision matrix

Use the simplest mode that can produce the required evidence. Choose the mode
again when a result changes the diagnosis, the permission boundary or the
expected integration work.

| Situation | Observable signal | Mode to choose | Evidence before proceeding |
|---|---|---|---|
| Local fix or tightly coupled edits | One short path to the change, or several edits that depend on the same in-progress files | Coordinator works solo | Focused checks pass on the candidate |
| Independent investigation or review | A specific question can be answered while the coordinator advances | Read-only delegate | Finding names a file, reproduction, test or other checkable evidence |
| Separate changes that need to come together | Each change has a bounded write area, a usable starting state and an integration check | Workers in separate worktrees with a join | Each checkpoint is accepted, then the combined candidate passes its checks |
| Known dependencies and an idle coordinator | The next step is already specified, authorized and ready as soon as its inputs arrive | Fixed plan with harness-driven admission | The right checkpoints release the next step once, including after reopen |
| New evidence changes the plan | A result identifies missing work or invalidates a pending step | Coordinator proposes an additive revision | Record the evidence, plan change and affected steps. Recheck scope and budget before admission |
| Conflict, uncertain attempt or permission boundary | Git reports a conflict, worker state cannot be confirmed, or the action needs human authority | Hold the affected step | Resolve the conflict, reconcile the old attempt or obtain the required approval before proceeding |

For a worker launch, write down what can progress independently, the files or
scope it owns, and what its result must prove. Keep the task with the
coordinator if those answers remain unclear. A permission or trust decision
still follows the existing harness policy.

## Simulated variants

All three policies below share the proposed attempt and approval checks. The
coordinator variant models the current dependency on `wait` for advancement
and gives the coordinator a way to propose more work. Its simulated attempt
semantics are a control shared with the other variants.

| Variant | Who moves an approved plan | How it handles a discovery |
|---|---|---|
| Coordinator advances | A coordinator call admits ready steps | The coordinator proposes and advances additional work |
| Fixed plan | The harness admits ready steps on recorded events and on reopen | Start a separate plan when the requirements change |
| Revisable plan | The same event-driven admission | The coordinator proposes a recorded revision in the same run |

For the revisable variant, start with adding a new step after accepted evidence.
Keep accepted and running steps immutable. Replacing work is a separate
operation with explicit supersession. Verify every proposal against the
original scope, permissions and budget before admitting it. Ask the user
when the change needs wider authority or changes the intended outcome.

The model distinguishes timing and plan flexibility. It does not measure
reasoning quality, elapsed time, Git behavior, or process-level delivery.
It round-trips events through JSON and uses simulated checkpoints.

| Scenario | Coordinator advances | Fixed plan | Revisable plan |
|---|---|---|---|
| Two predecessors finish while the coordinator is idle | Join waits for a call | Join admitted | Join admitted |
| Last predecessor result is recorded just before restart | Join admitted on the next call | Reopen admits once | Reopen admits once |
| Inspection discovers a compatibility step | Coordinator adds it and advances | Requires a separate plan | Coordinator adds it and the harness admits it |
| An old attempt reports after an explicit retry | Stale report rejected | Stale report rejected | Stale report rejected |
| Pause across restart and approval of a different candidate | Admission stays paused and wrong candidate is refused | Same | Same |

## Remaining measurement

Native advancement, additive revisions and recovery have scripted tests; their
live effectiveness remains unmeasured. An additive revision currently always
requires an exact human approval card because the harness cannot infer whether
free-text scope or objective changes remain within the original authority.
Replacement or removal of running work is not implemented. Compare solo
execution, current worker delegation and the two experimental policies on
paired tasks with the same model and whole-run budgets. Include simple tasks
and tasks with independent writes or a late discovery. Score the exact final
tree, retry spend, interventions and elapsed time. Extend the work only when
the observed gain survives those comparisons. See the [comparison
protocol](../../tools/bench/decisive/orchestration-comparison.md).

## Reproduce the first iteration

```sh
python3 -I -B tools/bench/decisive/test_orchestration_variants.py
TERMORCHARNESS_CONTRACT_REQUIRED=1 cargo test --locked --test end_to_end plan
TERMORCHARNESS_CONTRACT_REQUIRED=1 cargo test --locked --test end_to_end 'workers::'
TERMORCHARNESS_CONTRACT_REQUIRED=1 cargo test --locked --bin termorcharness a_cli_plan_combines_disjoint_changes_and_blocks_a_conflicting_join
```

The policy model passed five scenarios across three variants. On 16 November
2026, native Linux ARM64 tests in an offline Docker container passed 36 plan
scenarios, the broker's protected-path test and the `termorcharness-sandbox` suite.
The container required Docker's `seccomp=unconfined` and
`systempaths=unconfined` options so termorcharness could establish its own Linux
sandbox; the repository was mounted read-only. The same day the workspace
suite passed on macOS, with network, real-account and platform-specific tests
ignored or skipped. These scripted results are not the paired live comparison.
An x86_64 Linux container under emulation could compile the same tests but
could not run their sandbox: the Landlock syscall returned `ENOSYS`. This does
not establish the behavior of a native x86_64 Linux machine. The separate
`termorcharness-git` suite passed 59 tests in that container with Git 2.43 after fixing
its marker search for Git versions without `grep --end-of-options`.
Windows critical-path tests had not been executed for this
working tree. On 16 November 2026, `cargo check --locked -p termorcharness-platform -p
termorcharness-git --tests --target x86_64-pc-windows-msvc` and the same check for
`termorcharness-sandbox` passed on macOS against the working tree. These checks compile
test targets; they do not execute Windows tests. Cross-checking `termorcharness-core`
and `termorcharness-host` on the isolated prototype stopped in `aws-lc-sys` because
the Mac lacks Windows SDK C headers (`stdlib.h`); `termorcharness-store` similarly
stopped while building bundled SQLite. Neither establishes a Rust compilation
failure in those crates, nor a Windows runtime guarantee.

Design references include the distinction between predefined workflows and
agent decisions in [Anthropic's engineering notes](https://www.anthropic.com/research/building-effective-agents),
and the distinction between tasks and attempts in [Orca's orchestration
contract](https://orca.dev/docs/cli/orchestration). The policy model has no
dependency on those runtimes.
