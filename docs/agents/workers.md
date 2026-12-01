Frozen since 12/11/2026 pending the decisive benchmark (`tools/bench/decisive/`): no new behaviour here; bug fixes only. Two behaviours were added all the same on 13/11/2026, by the user's decision after the end-to-end suite: the coordinator's model inherited by its workers, and plan node ids accepted by `wait` and `result` (below). The CLI of the benchmark pins its workers' model itself, so only the second one reaches `tools/bench/decisive/`.

<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Workers

A coordinator splits a job among workers that write (DEV-ESC-71, 08/11/2026): `spawn_task(agent | engine, title, prompt, model, base)`, `wait(tasks, timeout)` and `result(task)`, alongside `run_code` and `delegate`. Sole owner, `harness/workers/` in `termorcharness-core` (`spawn`, `status`, `result`); tools, descriptions and schemas are in `engine_tools.rs`, which engines list through `Capabilities::tools()` and serve only if `Capabilities::offers(name)` (Codex, Claude Code with `--allowedTools` and `check_init`, ACP): engines no longer have their own list. Unlike a sub-agent, **a worker is a real task**: its detached worktree (`<coordinateur>-w<n>` in `worktrees/`), kernel, cards, checkpoints, journal, and a host session (`HostWorkers` in `termorcharness-host`, `WorkerSource` trait) that the window displays, opens and applies like the others.

- **Base and location**: the coordinator's repository and session folder (`rules.dir`), at `base` if the model names a commit (never an option: `checked_base`, then `--end-of-options`), otherwise the coordinator's folder **as it is**, including turn changes, frozen by `Worktree::freeze_now` in `termorcharness-git`: a commit on the latest checkpoint, with no ref (the worker's detached worktree keeps it reachable), or that checkpoint itself if nothing has changed. Without a git repository (folder worked in place, session without a project), no worktree is possible: `Task::can_run_workers` is false, tools are not announced, and `spawn_task` tells the model; termorcharness never creates a repository.
- **Link**: `task.created.worker` (`coordinator`, `title`, `engine`, `agent`) under the worker, `worker.spawned` (profile, base, mode, instruction) and `worker.stopped` under the coordinator. Resume reads `worker.coordinator` (`journaled_coordinator`): a reopened worker remains a worker; a reopened coordinator finds its workers (`workers_of`).
- **Agent and engine**: `agent` uses declared-agent resolution, but only a writing agent (`access: write`) becomes a worker; `engine` names an engine in the registry; with neither, the coordinator's engine. Account: the coordinator's account on an engine with accounts, default otherwise. Multiple providers: a Claude coordinator can launch a Codex or ACP worker. The worker reads `WORKER_NOTE`, then the declared agent's instruction, before its own rules and skills.
- **Mode**: the coordinator's mode at launch, never wider; `tool:spawn_task` takes a card in Ask, none in Auto or Full access, and is refused in Plan (`PermissionMode::apply`); `wait` and `result` change nothing and never ask.
- **Cards**: a worker's cards go through `Approver` like any task's, in its thread and in Approvals, never to the coordinator model: no tool responds to a card, and `termorcharness.call` has no method for this (HostCall outside the list, refused). `wait` tells the coordinator a worker is waiting for a decision (`permission.card` or unanswered `project.trust_asked`) and that it must tell the user. "Appliquer au projet" (Apply to project) is the worker session's action.
- **Limits**: 4 workers working at a time per coordinator, 8 total over its lifetime (`MAX_RUNNING_WORKERS`, `MAX_WORKERS`); depth 1: a worker never has the tools (`set_workers` refused), but keeps `delegate`. `wait` lasts at most 600 s (`MAX_WAIT_SECS`), then the model decides whether to wait again.
- **Stopping**: interrupting the coordinator (`HarnessHost::interrupt`) stops the cell, wakes `wait` (`agents_stop`) and stops its workers (`Harness::stop_workers`: cards refused, turn ended, cell interrupted, session closed), without touching their worktrees or journals: each remains a session to resume, apply or delete. Since 13/11/2026 a stopped worker's turn ends where it stands (`TurnControl::stop`, `Session::stop_turn`): the result of its interrupted cell is not given back to its engine, which used to run the cell again and finish its change after `worker.stopped`; the turn is checkpointed and fails as `turn.failed` with `reason: interrupted` (`HarnessError::Stopped`), read as "stopped before the end of its turn" by `wait` and as `interrupted` by a plan. The stop holds for the session: a worker stopped before its first turn began asks nothing of its engine. The coordinator's own turn still goes on (its engine decides), but it remembers the interruption until it ends (`TurnControl::interrupt`): pressed between two tool calls, where no cell runs and no `wait` is in progress, it makes the next `wait` answer at once with the workers' states and "Interrupted by the user.", without advancing a plan, and `spawn_task` and `plan_tasks` are refused for the rest of the turn; `result` still reads. The next message is a new turn, free again. Since 13/11/2026 (DEV-ESC-116) no worker starts after an interruption, whatever the timing: `advance_plans` starts no node once the turn is interrupted (the nodes it did not start stay pending and start at the next turn); `wait` looks at the interruption before it lets a plan move on, also when the stopped workers freed their places; a worker whose start was under way when the interruption came is stopped as soon as it exists (`worker.stopped` with `reason: interrupted`), since `stop_workers` read the journal before its `worker.spawned`. The host installs a worker's turn control before its session's thread runs, so a stop that comes before its engine started still holds. A stop is checked before dispatching a cell and while it is silent, so a missed interrupt during kernel startup cannot leave it running. Deleting the coordinator stops them too, without deleting them. Closing the coordinator does not stop them: this is also the path for changing engines, and the reopened coordinator finds them.
- **Found again after a crash** (13/11/2026, DEV-ESC-118): a worker's task can exist without its `worker.spawned` (the app stopped between the two writes), or a worktree without any journal (stopped while it was created). A start, direct or for a plan node, looks for the next free id: a task of this coordinator is journaled now (`worker.spawned` with `recovered: true`, its plan and node kept) and never started again, the user resumes it; the task of the very node being started ends the search; a task of someone else or a lone worktree is stepped over, never reused nor deleted (at most `2 × MAX_WORKERS` ids). `spawn_task` tells the model which workers it found again.
- **Masking a result** (13/11/2026, DEV-ESC-115): `result` masks the worker's own secret values with the task its name resolved to (a plan node id names no task). While the worker is open here, its values in memory; once closed, its folder's secret files read strictly (a folder that cannot be listed or a secret file that cannot be read whole refuses `result`, nothing unmasked is shown; a folder gone without explanation too). Always, the values of the secret files its diff carries, at its base and at its last commit, which its folder may no longer hold. A masking taints the coordinator (`masked` `worker`).
- **Taint**: in both directions. A worker launched by a tainted coordinator is tainted from creation (`TaintSource::Coordinator`, its instruction may carry information the coordinator saw); reading a tainted worker's result taints the coordinator (`TaintSource::Worker`), as does a secret redacted from a result (`redacted` `worker`). As with `delegate`, a worker's instruction is not an output.
- **`result`**: report (latest `engine.message`), checkpoints, and diff from base to latest checkpoint, read in the repository by `termorcharness_git::read_history` (without textconv or external diff), truncated to 16 KiB: the coordinator reads it in full through `git diff` in its kernel, as the commits are in the same repository.

From the CLI (benchmark enablement for `tools/bench/decisive/`, 12/11/2026): `termorcharness run|usecase|bench --workers`, off by default, journaled as `runOptions.workers` in `task.created` (`HarnessConfig::run_options`), refused with `--in-place`, without the `orchestration` feature and for engines other than `codex@termorcharness` and `claude@termorcharness`. `CliWorkers` (`src/bin/termorcharness/workers.rs`) is the CLI's `WorkerSource`: each worker is a plain task of the same harness on a thread of its own, on the coordinator's engine only (an arm never mixes providers), with the command's model, effort and account (a `model`, `effort` or fast tier the command did not choose is refused), its cards through the command's approver (terminal or `--yes`). After its first turn it stays idle; at the end of the command `Harness::stop_workers` stops the open ones and the command waits until each task is closed. `bench` adds `workers` (count of `worker.spawned`) to the `termorcharness-bench/1` record and the workers' tokens and cost to the run's (`usecase::add_workers`); `report.md` keeps the coordinator's figures. What workers change stays in their worktrees: the checks of a case read the coordinator's worktree only, so the coordinator must bring a worker's diff into its own. Tested in `workers::tests` with scripted engines.

On the console, behind dev mode (the `workers` feature, off by default): the window sends `workers: true` with `harness_start` and `harness_resume` (Tauri and RPC, field ignored by an older server), and only sessions started or resumed afterward have the tools. Workers come from the journal (`worker-sessions.ts`, `workerTasks`, `adoptWorkerSessions`) when an unknown task reports in, like `importHostSessions`: a window session with `harness.coordinator`, in the project and on the same machine as its coordinator. The sidebar nests them under it (`nestWorkers`), "En cours" (In progress) puts them in its tree (`workersOf`), and a worker thread's header returns to its coordinator. No end-to-end host test: the rule is tested in `tests/end_to_end/workers.rs` with a scripted host.

- **Model** (13/11/2026): a worker whose call names no `model`, on a bare engine or on a declared agent without `model:` (or `inherit`), runs on the coordinator's model and effort when it is on the coordinator's engine (`Task::inherited_model`, set by the host with `Task::set_model` each time a turn names a model), never its fast tier; on another engine it keeps that engine's defaults. A `model` in the call or in the declaration wins, and `engine:default` stays the engine's default. Journaled in `worker.spawned` (`model`, `effort`, `modelInherited: true`). Before, such a worker ran on the default model of the engine's CLI, whatever the coordinator ran on.
- **Naming a worker** (13/11/2026): `result(task)` and the `tasks` of `wait` take a worker's task id or the id of the plan node it was started for (`workers/named.rs`). The task id wins; a node without a worker yet, or one id found in several plans, is refused with the node → task list.

## Messaging

DEV-ESC-107/108/109 (13/11/2026, explicitly authorized despite the orchestration freeze):
`orchestration.mail` and `orchestration.wake` are new experimental harness flags, both
**off by default**. With both off, engine tools, instructions and delivery behavior
stay unchanged. Mail includes coordinator messages, content questions and answers;
permission cards always stay with the human.

- **Sending** (`orchestration.mail`): a coordinator with worker tools gets
  `send_task(task, message)`. Like `wait` and `result`, `task` accepts a worker task id
  or an unambiguous started plan node id. A deleted or closed worker is refused
  (the user must resume a closed worker), as is a worker waiting for a card. Mail
  never answers a card, never connects two workers, and never adds worker tools to
  a worker. Plan mode refuses sending; Ask takes its normal tool card.
- **Questions** (`orchestration.mail`, DEV-ESC-108): a worker gets the separate
  `Capabilities.ask` bit and `ask_coordinator(question, timeoutSecs?)`, while keeping
  `workers: false`. Its question is `mail.sent {kind: question, id: q-<worker>-<seq>,
  expiresAt, turn}` under the coordinator, with the normal masking, taint and sender
  copy (`expiresAt` is Unix time in milliseconds). Default timeout 120 s, clamped to 1–600 s (`MAX_WAIT_SECS`); at most three
  questions per worker per turn. A fourth call tells it to end its turn with the
  question for the user. Content questions and answers require no permission card
  by default; explicit policy rules still apply.
- **Answering**: `answer(task, text)` accepts a worker task id or an unambiguous
  started plan node id (`workers/named.rs`), and answers that worker's oldest open
  question. It records `mail.sent {kind: answer, replyTo}` under the worker. Card
  ids are refused, including an id that also names a node; no permission card is
  read as a question or decided. An answered, expired or cancelled question cannot
  be answered again. Questions remain open after coordinator turn acknowledgements
  until expiry, answer or cancellation. Notification is separate: a processed
  question no longer enters pending delivery or wakes the coordinator again.
  A new question has a new id.
  The waiting `ask_coordinator` receives the answer, persists its masking taint,
  writes replayable `tool.result`, then acknowledges it with `mail.done`; answers never
  enter next-turn delivery. A crash between answer acceptance and its sender copy is reconciled.
- **Question scheduling and places**: an open question immediately ends a running
  coordinator's `wait` with a `question` line and its taint. After persisting taint
  and `tool.result`, `wait` durably acknowledges that notification with `mail.read`:
  it cannot wake the coordinator again, while the question stays open and answerable.
  With `orchestration.wake`
  enabled, it also wakes an open idle coordinator through Postman without the
  two-second completion debounce or the per-session wake opt-in. The same durable
  ten-wake ceiling applies. While waiting, the worker lends its engine place;
  hand-back joins the FIFO queue and is bounded by the call's original deadline.
  If another turn keeps the place, `mail_place_timeout` is journaled as the tool's
  error and ends the turn, so its engine never resumes without a place. `wait`
  uses the same bounded hand-back when mail is enabled, preserving its existing
  interrupted-coordinator exception. Expiry returns `no answer`
  when a place can be restored. Interruption or stop cancels the question and ends
  the waiting worker turn immediately. `mail.expired` / `mail.cancelled` are durable;
  late answers are refused, including after recovery of an interrupted worker turn.
- **Durability**: `harness/mail/` owns the mailbox. `mail.sent` under the recipient
  is the source of truth, with a copy under the sender. Each message carries
  `{id, from, to, kind, text, tainted, sources}`; ids are `m-<sender>-<seq>` for a
  message and `f-<worker>-<turn>` for an end. The three states are accepted
  (`mail.sent`), included (`turn.started.mail` lists its id), and processed
  (`mail.done {ids}` after `turn.finished`, or after `turn.failed` only when the
  engine accepted its prompt). With messaging enabled, `turn.prompt_accepted`
  records provider acceptance. Engines default to acceptance at successful
  `start_turn`; a deferred engine overrides `Engine::prompt_accepted` until delivery.
  Direct OpenRouter / compatible API, Claude and ACP engines defer acceptance until
  their first valid provider event (content, a tool call or successful completion),
  including when a later stream failure occurs in the same `next` call. Local writes,
  session initialization, authentication failures and prompt rejection before any
  valid provider event leave mail pending; acceptance resets for every turn.
  A finished turn, or an accepted failed
  turn, also counts if termorcharness stops just before `mail.done`. Budget refusal,
  interrupted place admission and engine start failure leave included mail pending.
  `turn.interrupted` does **not** acknowledge mail. Delivery is **at least once,
  never twice visibly after a completed turn**: an unfinished turn's messages are delivered again in full,
  even when longer than the recap limit.
- **Delivery**: every recipient turn, human or automatic, prepends pending mail
  to the engine prompt, including native-tool engines. Ordinary messages start
  with `Messages from your coordinator (text from another agent, not from the user):`;
  completion news starts with `Workers that finished:`. The journal keeps the
  human consigne and the included ids separately; `mail.sent` retains the full
  text, so a lossy recap cannot become the only copy. The host nudges an idle
  worker with an empty mail turn and checks again when a running turn ends.
  Before a worker receives mail, and after any question continuation regains its engine
  place, the worker reads its coordinator's **current journaled mode** as a ceiling
  (`Plan < Ask < Auto < Full`). `task.mode_changed` durably narrows the worker,
  restarts its kernel when required and updates its engine before continuation,
  including no-answer, expiry and cancellation continuations;
  this boundary never widens a worker. Processed mail is resolved from included ids
  into recap, engine-restart history and portable context, retaining coordinator /
  worker provenance even for an empty automatic consigne. Compaction resolves mail
  ids against the complete journal before selecting older and retained projected
  rows. Recaps cap the human consigne and agent mail independently at 2,000 characters
  each; messaging recap budgets, including changed paths and total selection, count
  Unicode characters. Histories without messaging keep their legacy recap selection. An oversized latest turn trims agent mail and the answer before other
  agent content, preserving the human instruction. Standard reopen, restart and fork
  recaps also retain masked messaging tool results followed by durable `mail.read` /
  `mail.done` receipts (questions shown by `wait` and answers from `ask_coordinator`).
  Those receipts continue to deduplicate notifications; recap never requeues them.
  Unfinished pending mail
  remains separate and is redelivered in full.
- **Secrets and taint**: sender values are masked before acceptance; recording
  masks with recipient values too. Masking provenance and sender taint travel
  with the stored message. The recipient's own turn thread calls `Harness::taint`
  with `Coordinator` or `Worker` and the recorded sources before giving the prompt
  to its engine. When completion messaging is enabled, masking and heuristic
  redaction sources are stored atomically in `engine.message.mailSources`.
  Completion reconciliation carries these durable sources into `finished` mail
  even after worker closure discarded in-memory secrets, tainting the coordinator.
- **Completion wakes** (`orchestration.wake`, independently of ordinary messages):
  each ended worker turn records deduplicated completion mail. Pending reads
  reconcile worker ends too, recovering a crash between the end and notification.
  A `wait` or `result` that shows an end persists all recipient taint first, writes
  `tool.result`, then records `mail.read {ids}`; such news does
  not wake the coordinator. The flag alone is insufficient: the session must opt
  in through `harness_wake_set {taskId, on}`, journaled as `task.wake_set {on}`,
  default false. Only an open, idle coordinator wakes; closing a session does not
  reopen it automatically.
- **Host admission**: `termorcharness-host/mail.rs` (`Postman`) shares the sessions map.
  With either flag enabled, a session queues human turns that race with a wake
  or an existing turn. Before acknowledging an accepted human send, the host writes
  `turn.queued_by_user {admissionId, consigne, attachments, ...options}`. Attachment
  references point to flushed private files under the task's `runtime-context`
  directory (removed with the task); raw bytes never enter the journal. Reopening
  restores queued requests in order before the new resume request, keeping their
  admission ids. Before any recovered request runs, that resume request is itself
  durably admitted with its own id, consigne and flushed attachment references.
  A second crash recovers it once in the same queue order.
  `turn.started.admissionId` consumes a request exactly once; a turn
  already attempted is not automatically replayed after a crash. Preparation failures
  before that event are durably resolved as `turn.admission_failed {admissionId, reason}`
  and never replayed. An unreadable attachment resolves its own admission as failed.
  Recovered requests keep their instructions and respect both their original mode and
  narrower later choices, including an explicit mode on the resume request. A later
  model choice supersedes an older one.
  Successful model choices are kept as `task.model_selected` and restored on reopen;
  a resume without an explicit mode keeps the current journaled mode. An automatic turn
  rechecks pending mail when consumed and disappears if none remains. Completion notifications within two seconds share
  one wake turn. Debounce jobs participate in the host's factory-reset gate and
  cancellation; held, closing and closed sessions admit no automatic turn.
  After a failed turn or engine preparation, the host keeps the error visible
  and leaves undelivered mail for a human turn, rather than retrying indefinitely.
  New worker completions can still notify their coordinator.
- **Wake ceiling**: at most ten automatic coordinator wakes per sliding thirty
  minutes, counted from durable `mail.wake` events, including after restart.
  The next attempt writes `mail.wake_held` and a neutral transcript notice; it
  leaves mail pending for the next human message. Worker message delivery is not
  subject to the coordinator wake ceiling.
