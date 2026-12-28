# Keyed starts (`harness_start` with `idempotencyKey`)

A client that must never start the same thing twice (a scheduled run, a start whose answer was lost) gives its start a
key. The host admits a key once, says later what became of it, and never starts anything twice under it. Code:
`kernel/host/src/start_admission.rs`, the admission itself in `kernel/store/src/journal/start_admissions.rs`.

`harness_status` announces it with `startAdmissionProtocol: 1`, on Kernel and on Orcharness Bash, which keeps the same rules
in a file of its own (`bash/src/daemon/starts.rs`, [its README](../../bash/README.md)). An older host ignores
`idempotencyKey` in `harness_start` and starts again at each request: a client checks the announcement before sending
one. It is distinct from `idempotencyProtocol`, which covers `harness_send` and `harness_resume` on a task that exists
([message-queue.md](message-queue.md)). A start without a key is unchanged.

## What a key covers

**The session and its first message**, which `harness_start` brings together in `consigne` (with its attachments, model,
mode and limits). A scheduled run needs no other call to begin, so one key per slot is enough: no second key, no
`harness_send`. `harness_prepare` asks nothing of a model and takes no key; a keyed start claims a prepared session as any
start does.

On Kernel, `startGoalProtocol: 1` alongside `startAdmissionProtocol: 1` allows a
[bounded goal](goal-loop.md) on the first turn. Supply `goal` with `objective`, optional `checks` and
optional `limits` as for `harness_goal_set`. Send an empty `consigne`, an empty `attachments` list
and no images. The host refuses Plan mode and validates the goal before admitting the key.
The same key covers the session, the objective, the checks and the limits. After a lost reply,
repeat that exact start. A separate `harness_goal_set` would ask for a second goal.

With `nativeImportProtocol: 1`, a keyed start can go on in a conversation of the machine's own CLI
([native-import.md](native-import.md)); its refusals leave the key free.

The key is 1 to 256 UTF-8 bytes, of the client's choice, one space for the whole data folder. The host keeps its SHA-256
and that of the rest of the request, never the key nor the message.

## What the host answers

| Request | Answer |
| --- | --- |
| New key | The start, admitted then run, as without a key |
| Same key, same request | The first answer again, word for word: no session, no turn, whatever became of the project or the engine since, across restarts |
| Same key, another request | Refused: `the idempotency key was already used for another request` |
| Same key, start interrupted before its first turn | Refused: `this start was admitted, then stopped before its first turn…` |
| Same key, session deleted since | Refused: `the session started under this idempotency key was deleted since…` |
| A start refused by a check (folder, engine, account, mode, a `taskId` already known) | The usual refusal; nothing was admitted, the key is free |
| `ephemeral: true` with a key | Refused: such a session keeps no journal to check it by |

"Same request" means the same fields with the same values, whatever their order; a field left out is not a field set to
`null`. A client sends again exactly what it sent, `taskId` included. The first answer is what the start answered then (`state: "starting"`, or `running` for a prepared
session); the state now is in `harness_start_admission` and in the session's events.

## Reading a key

`harness_start_admission {idempotencyKey}` answers whether the key was admitted, by which task and where that stands:

```json
{"admitted": false, "knownSinceMs": 1798200000000}
{"admitted": true, "taskId": "desk-night-0230", "admittedAtMs": 1798264200000, "state": "started", "turnStarted": true,
 "knownSinceMs": 1798200000000}
```

| `state` | `turnStarted` | Meaning |
| --- | --- | --- |
| `starting` | `false` | This host is setting the session up. The only state that changes by itself |
| `started` | `true` | Its first turn started: the message may have reached the engine, once, whatever the turn became |
| `failed` | `false` | The session, or its first turn, could not start: the message never reached the engine |
| `interrupted` | `false` | The host stopped, or the session was closed, between the admission and the first turn: the message never reached the engine |
| `deleted` | either | The session was deleted since; `turnStarted` says whether its first turn had started |

`turnStarted` decides for a scheduler: `true`, the slot ran; `false` in any state but `starting`, it never will. A turn
run after the session was reopened (`task.reopened`) is never taken for the one it was started with.

## Durability

The admission is one row, committed with `synchronous=FULL` under the lock of the sessions, **after** every check passed
and **before** anything of the session exists (worktree, `task.created`, engine). `turn.started` is journaled before the
message goes to the engine. So a machine that stops:

```
checks ──> admission committed ──> task.created ──> engine ──> turn.started ──> message sent
   │                  │                  │             │              │
 key free          interrupted       interrupted   interrupted     started
 nothing done      nothing sent      nothing sent  nothing sent    at most once
```

An interrupted start is not run late by the host, nor by a repeat of its key: at most once, and the client is told. Its
session, when it got as far as `task.created`, stays in the list like any task whose host stopped, and reopens with
`harness_resume`.

Beside the events, not among them: the row is written before the task has a journal, and outlives its deletion, which
keeps the digests, the task id, the time and `turnStarted`, and erases the stored answer (it names the project's folder).
The tables are made without raising the journal's schema version: an older orcharness opens it and ignores them. A
factory reset removes them with the rest.

## How long a key is kept

30 days, 10,000 keys at most, the newest ones (`START_KEYS_KEPT_MS`, `START_KEYS_MAX`); the pruning runs when a new key
is admitted. `knownSinceMs` says since when no key was forgotten, starting when this data folder was first opened by a
host that keeps keys: **`admitted: false` proves that a key was never admitted only if it was first sent after
`knownSinceMs`**. For an older one the client must answer "unknown", and never send it again: the host would admit it as
new.

## Tests

`kernel/host/src/start_admission.rs`: repeat, conflict, restart, simultaneous requests, a cut after the admission (before
and after `task.created`), a failed start, a refused start, a deleted session, prepared sessions, the wire.
`kernel/host/tests/start_admission.rs`: a real daemon killed (SIGKILL) before the first turn, then during it.
`kernel/store/src/journal/start_admissions.rs`: atomicity across connections, retention, deletion. All with scripted
engines: no provider is called.
