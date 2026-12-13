Manual workers are frozen since 12/11/2026 pending the decisive benchmark (`tools/bench/decisive/`). Two behaviours were added all the same on 13/11/2026, by the user's decision after the end-to-end suite: the coordinator's model inherited by its workers, and plan node ids accepted by `wait` and `result` (below). The CLI of the benchmark pins its workers' model itself, so only the second one reaches `tools/bench/decisive/`.

<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Workers

A coordinator splits a job among workers that write (DEV-ESC-71, 08/11/2026): `spawn_task(agent | engine, title, prompt, model, base)`, `wait(tasks, timeout)` and `result(task)`, alongside `run_code` and `delegate`. Sole owner, `harness/workers/` in `orcharness-kernel-core` (`spawn`, `status`, `result`); tools, descriptions and schemas are in `engine_tools.rs`, which engines list through `Capabilities::tools()` and serve only if `Capabilities::offers(name)` (Codex, Claude Code with `--allowedTools` and `check_init`, ACP): engines no longer have their own list. Unlike a sub-agent, **a worker is a real task**: its detached worktree (`<coordinator>-w<n>` in `worktrees/`; long coordinator ids use a shortened prefix and a digest), kernel, cards, checkpoints, journal, and a host session (`HostWorkers` in `orcharness-kernel-host`, `WorkerSource` trait) that the window displays, opens and applies like the others.

- **Base and location**: the coordinator's repository and session folder (`rules.dir`), at `base` if the model names a commit (never an option: `checked_base`, then `--end-of-options`), otherwise the coordinator's folder **as it is**, including turn changes, frozen by `Worktree::freeze_now` in `orcharness-kernel-git`: a commit on the latest checkpoint, with no ref (the worker's detached worktree keeps it reachable), or that checkpoint itself if nothing has changed. Without a git repository (folder worked in place, session without a project), no worktree is possible: `Task::can_run_workers` is false, tools are not announced, and `spawn_task` tells the model; orcharness never creates a repository.
- **Link**: `task.created.worker` (`coordinator`, `title`, `engine`, `agent`) under the worker, `worker.spawned` (profile, base, mode, instruction) and `worker.stopped` under the coordinator. Resume reads `worker.coordinator` (`journaled_coordinator`): a reopened worker remains a worker; a reopened coordinator finds its workers (`workers_of`).
- **Agent and engine**: `agent` uses declared-agent resolution, but only a writing agent (`access: write`) becomes a worker; `engine` names an engine in the registry; with neither, the coordinator's engine. Account: the coordinator's account on an engine with accounts, default otherwise. Multiple providers: a Claude coordinator can launch a Codex or ACP worker. The worker reads `WORKER_NOTE`, then the declared agent's instruction, before its own rules and skills.
- **Mode**: the coordinator's mode at launch, never wider; `tool:spawn_task` takes a card in Ask, none in Auto or Full access, and is refused in Plan (`PermissionMode::apply`); `wait` and `result` change nothing and never ask.
- **Cards**: a worker's cards go through `Approver` like any task's, in its thread and in Approvals, never to the coordinator model: no tool responds to a card, and `orcharness.call` has no method for this (HostCall outside the list, refused). `wait` tells the coordinator a worker is waiting for a decision (`permission.card` or unanswered `project.trust_asked`) and that it must tell the user. "Appliquer au projet" (Apply to project) is the worker session's action.
- **Limits**: 4 workers working at a time per coordinator, 8 total over its lifetime (`MAX_RUNNING_WORKERS`, `MAX_WORKERS`); depth 1: a worker never has the tools (`set_workers` refused), but keeps `delegate`. `wait` lasts at most 600 s (`MAX_WAIT_SECS`), then the model decides whether to wait again.
- **Stopping**: interrupting the coordinator (`HarnessHost::interrupt`) stops the cell, wakes `wait` (`agents_stop`) and stops its workers (`Harness::stop_workers`: cards refused, turn ended, cell interrupted, session closed), without touching their worktrees or journals: each remains a session to resume, apply or delete. Since 13/11/2026 a stopped worker's turn ends where it stands (`TurnControl::stop`, `Session::stop_turn`): the result of its interrupted cell is not given back to its engine, which used to run the cell again and finish its change after `worker.stopped`; the turn is checkpointed and fails as `turn.failed` with `reason: interrupted` (`HarnessError::Stopped`), read as "stopped before the end of its turn" by `wait` and as `interrupted` by a plan. The stop holds for the session: a worker stopped before its first turn began asks nothing of its engine. The coordinator's own turn still goes on (its engine decides), but it remembers the interruption until it ends (`TurnControl::interrupt`): pressed between two tool calls, where no cell runs and no `wait` is in progress, it makes the next `wait` answer at once with the workers' states and "Interrupted by the user.", without advancing a plan, and `spawn_task` and `plan_tasks` are refused for the rest of the turn; `result` still reads. The next message is a new turn, free again. Since 13/11/2026 (DEV-ESC-116) no worker starts after an interruption, whatever the timing: `advance_plans` starts no node once the turn is interrupted (the nodes it did not start stay pending and start at the next turn); `wait` looks at the interruption before it lets a plan move on, also when the stopped workers freed their places; a worker whose start was under way when the interruption came is stopped as soon as it exists (`worker.stopped` with `reason: interrupted`), since `stop_workers` read the journal before its `worker.spawned`. The host installs a worker's turn control before its session's thread runs, so a stop that comes before its engine started still holds. A stop is checked before dispatching a cell and while it is silent, so a missed interrupt during kernel startup cannot leave it running. Deleting the coordinator stops them too, without deleting them. Workers continue running when the coordinator closes, including during an engine change. The reopened coordinator finds them again.
- **Found again after a crash** (13/11/2026, DEV-ESC-118): a worker's task can exist without its `worker.spawned` (the app stopped between the two writes), or a worktree without any journal (stopped while it was created). A start, direct or for a plan node, looks for the next free id: a task of this coordinator is journaled now (`worker.spawned` with `recovered: true`, its plan and node kept) and never started again, the user resumes it; the task of the very node being started ends the search; a task of someone else or a lone worktree is stepped over, never reused nor deleted (at most `2 × MAX_WORKERS` ids). `spawn_task` tells the model which workers it found again.
- **Masking a result** (13/11/2026, DEV-ESC-115): `result` masks the worker's own secret values with the task its name resolved to (a plan node id names no task). While the worker is open here, its values in memory; once closed, its folder's secret files read strictly (a folder that cannot be listed or a secret file that cannot be read whole refuses `result`, nothing unmasked is shown; a folder gone without explanation too). Always, the values of the secret files its diff carries, at its base and at its last commit, which its folder may no longer hold. A masking taints the coordinator (`masked` `worker`).
- **Taint**: in both directions. A worker launched by a tainted coordinator is tainted from creation (`TaintSource::Coordinator`, its instruction may carry information the coordinator saw); reading a tainted worker's result taints the coordinator (`TaintSource::Worker`), as does a secret redacted from a result (`redacted` `worker`). As with `delegate`, a worker's instruction is not an output.
- **`result`**: report (latest `engine.message`), checkpoints, and diff from base to latest checkpoint, read in the repository by `orcharness_kernel_git::read_history` (without textconv or external diff), truncated to 16 KiB: the coordinator reads it in full through `git diff` in its kernel, as the commits are in the same repository.

From the CLI (benchmark enablement for `tools/bench/decisive/`, 12/11/2026): `orcharness-kernel run|usecase|bench --workers`, off by default, journaled as `runOptions.workers` in `task.created` (`HarnessConfig::run_options`), refused with `--in-place`, without the `orchestration` feature and for engines other than `codex@orcharness` and `claude@orcharness`. `CliWorkers` (`kernel/cli/src/bin/orcharness-kernel/workers.rs`) is the CLI's `WorkerSource`: each worker is a plain task of the same harness on a thread of its own, on the coordinator's engine only (an arm never mixes providers), with the command's model, effort and account (a `model`, `effort` or fast tier the command did not choose is refused), its cards through the command's approver (terminal or `--yes`). After its first turn it stays idle; at the end of the command `Harness::stop_workers` stops the open ones and the command waits until each task is closed. `bench` adds `workers` (count of `worker.spawned`) to the `orcharness-kernel-bench/1` record and the workers' tokens and cost to the run's (`usecase::add_workers`); `report.md` keeps the coordinator's figures. What workers change stays in their worktrees: the checks of a case read the coordinator's worktree only, so the coordinator must bring a worker's diff into its own. Tested in `workers::tests` with scripted engines.

On the console, behind dev mode (the `workers` feature, off by default): the window sends `workers: true` with `harness_start` and `harness_resume` (RPC, field ignored by an older server), and only sessions started or resumed afterward have the tools. Workers come from the journal (`worker-sessions.ts`, `workerTasks`, `adoptWorkerSessions`) when an unknown task reports in, like `importHostSessions`: a window session with `harness.coordinator`, in the project and on the same machine as its coordinator. The sidebar nests them under it (`nestWorkers`), "En cours" (In progress) puts them in its tree (`workersOf`), and a worker thread's header returns to its coordinator. No end-to-end host test: the rule is tested in `kernel/cli/tests/end_to_end/workers.rs` with a scripted host.

- **Model** (13/11/2026): a worker whose call names no `model`, on a bare engine or on a declared agent without `model:` (or `inherit`), runs on the coordinator's model and effort when it is on the coordinator's engine (`Task::inherited_model`, set by the host with `Task::set_model` each time a turn names a model), never its fast tier; on another engine it keeps that engine's defaults. A `model` in the call or in the declaration wins, and `engine:default` stays the engine's default. Journaled in `worker.spawned` (`model`, `effort`, `modelInherited: true`). Before, such a worker ran on the default model of the engine's CLI, whatever the coordinator ran on.
- **Naming a worker** (13/11/2026): `result(task)` and the `tasks` of `wait` take a worker's task id or the id of the plan node it was started for (`workers/named.rs`). The task id wins; a node without a worker yet, or one id found in several plans, is refused with the node → task list.

## Wakes and queued turns

Workers exchange no messages: a coordinator reads its workers through `wait` and `result` only. The coordinator
messaging of 13/11/2026 (`send_task`, `ask_coordinator`, `answer`, completion mail and wakes) was removed on
01/12/2026. `harness/mail/` and the host's `Postman` (`orcharness-kernel-host/mail.rs`) remain as the admission path of
automatic turns for the task's own background commands ([kernel-jobs.md](kernel-jobs.md)):

- **Job wakes**: an open, idle session takes a turn when its background commands end. On by default; the session
  turns them off with `harness_wake_set {taskId, on: false}`, journaled as `task.wake_set {on}`. The automatic turn
  is journaled as `mail.wake` with the commands in `rlmJobs`. Held, closing and closed sessions admit no automatic
  turn, and closing a session does not reopen it.
- **Wake ceiling**: at most ten automatic wakes per sliding thirty minutes, counted from durable `mail.wake` events,
  including after restart. The next attempt writes `mail.wake_held` and a neutral transcript notice; the news waits
  for the next human message.
- **Old journals**: `mail.*` events written before the removal are still read by replay, recaps and portable context,
  so a reopened session keeps the messages it exchanged; no new one is written.

## Mission draft review

The experimental `missions` flag is off by default. When enabled on a
coordinator with writing workers, `plan_tasks` journals a revision instead of
launching a plan. The revision covers the repository, base, permission mode,
dependency graph, tasks, common note, deadline and proposed token, dollar
and active-time limits. Each task gives `done_when` and may give `touches`
and `max_attempts`. The open revision blocks `spawn_task`, while `wait`
reads its journaled status. A replacement draft reports the changed task
definitions and plan fields with their earlier and proposed values.

`harness_status` advertises `missionsProtocol: 1` when the flag is on.
`harness_mission_state {taskId}` reads the draft. The local operator sends
`harness_mission_decide {taskId, decision: {operator, revision, idempotencyKey, action}}`
with `approve`, `reject` or `cancel`. An active mission can also take
`pause`, `resume` or `stop`. An `answer` decision also includes the
pending `questionId` and `answer` text. A response given during a pause
waits until resume. Reusing a decision key with the exact same input returns the
original receipt. A worker that finishes without a report receives a single
reminder in that attempt. An unattended mission closes when a worker needs an
operator answer.

The shipped daemon puts approval on hold until it has an executor that can
certify a whole worker's process domain and strict usage ceilings. A harness
with a certified executor reconciles from the journal, reserves the shared
budget before launch and verifies the stop receipt before freezing. It
recognizes structured reports tied to the current attempt and derives the
changed paths from the frozen Git delta. Checks and independent reviews must
name the exact revision and checkpoint. A
conflict, invalid proof or unknown usage holds the affected work and preserves
the last verified candidate.

To apply a fully verified candidate, the operator requests `prepare_apply`
and then sends `apply` with the returned `previewDigest` as `confirmation`.
The confirmation covers the revision, checked commit, target HEAD and the files
the patch would touch. The harness applies the change to the working tree and
records the receipt. An interrupted application is accepted only when the target
matches the recorded result. If it matches neither recorded image, the harness
holds the mission until the operator reconciles the target.
