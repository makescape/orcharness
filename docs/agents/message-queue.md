<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Message queue

`harness_send` and `harness_resume` accept an optional `idempotencyKey` (1 to 256 UTF-8 bytes); `harness_start` has its
own admission ([start-admissions.md](start-admissions.md)). A client may use it
only after `harness_status` reports `idempotencyProtocol: 1`; an older host may ignore the field. Repeating the same
method and parameters with the same key returns the admitted result without dispatching another turn. Reusing that
key for different parameters is refused. The key and complete request are hashed before the journal receives them.
Admission is atomic across journal connections, and attachments are persisted before acceptance. Keyed admissions
survive restarts even when coordinator mail is off. A turn already marked started is not replayed automatically;
an admitted turn that never started is recovered on reopening. A keyed send with a new key while the task runs a turn is
refused (`the task is already working`), as an unkeyed one is: the client keeps it. A replay of a key already admitted (a
client that lost the answer) gets its earlier success, without a new turn. The host holds no user message of its own:
the turn ends only after a stopped engine's cleanup, up to Claude Code's request timeout (30 s) after a Stop
([task-runtime.md](task-runtime.md#stopping-a-turn)), and every new send meanwhile is refused. The console then sends
it once the turn ends, unless the interrupt a Stop raises paused its queue (`stopped`, below).

With `sendAdmissionProtocol: 1` in `harness_status` (Kernel and Bash), a keyed `harness_send` or `harness_resume` may also
carry `expectedTurn`, the last turn its client read in the transcript, 0 for none. The host compares it under the lock that
admits the message, in the same journal transaction on Kernel. If the thread has another last turn (one ran since, or was
taken back), or if an admitted message still waits for its own, the message is refused with `the session changed since the
expected turn: read it again before sending`: nothing is admitted and the key stays free. A replay of an admitted key gets
its earlier success, wherever the thread is now. `expectedTurn` without a key is refused.

`harness_send_admission {taskId, idempotencyKey}` reads what became of a key and never sends:

| Answer | Meaning |
| --- | --- |
| `{"admitted": false}` | This session took nothing under the key |
| `{"admitted": true, "state": "waiting"}` | Kernel only: kept, not played yet. It runs once the session is ready or reopened |
| `{"admitted": true, "state": "started", "turn": 4}` | Its turn started: the message may have reached the engine, once |
| `{"admitted": true, "state": "failed"}` | Its turn could not start: the message never reached the engine |
| an error | Unknown or deleted session: this proves nothing about an earlier request |

An older host ignores `expectedTurn` and sends anyway: a client checks the announcement first. Inser relies on both for a
message written on another computer, whose reader may be behind.

When concurrent callers stage attachments for the same key, the losing directory is removed only after the journal
confirms a duplicate or a different request already admitted under that key. Other admission failures leave staged
bytes in place because the outcome might be uncertain; those files are not automatically garbage-collected.
Once the turn of an admission is journaled (started, or failed), its staged files and images are deleted
(`queue::release`): recovery never reads them again. Recovery does the same, after the journal commit, for an
admission it finds consumed (a crash during its turn) or declares failed.
New attachment references record the byte length and SHA-256 digest. Recovery rejects an altered or truncated file
and journals the failed admission instead of sending different content to an engine. References from older journals,
which have neither field, remain readable; a reference containing only one integrity field is refused.

During a turn, the composer stays open (request from 06/11/2026, based on Orca and Cursor): Enter puts the message in the session queue, and it is sent on its own, one message per turn, even if the session is not on screen. Everything is on the console side: `queue` and `queueHold` of the conversation (`conversations.ts`, kept in the JSON `draft` in SQLite, `storedConversations`, without changing the schema), and `message-queue.ts`, which decides (`nextStep`, `goesToQueue`) and sends (`deliverMessage`, only path to `sendHarnessTurn` and `resumeHarnessRun` from a thread). The harness receives only a normal turn, with the session's model and mode at the time it starts. The queue stops on interrupt (`stopped`), when a turn or send fails (`failed`), and when the task is closed, for example after a restart: resuming the agent remains a choice ("Reprendre" (Resume)). A refused send returns its message to the front; if sent from the composer, it returns there (`returnSent`), or to the front of the stopped queue if another draft was written in the meantime (DEV-ESC-102). "Envoyer maintenant" (Send now) and `Ctrl Entrée` interrupt the turn, then send this message. Interrupt stops the cell, not the engine turn, which can still respond or resume a cell (`Session::interrupt`): the message therefore waits for that turn to finish. The kernel receives a real SIGINT, because `interrupt_main` wakes neither `time.sleep` nor `subprocess`, and resends it every 10 ms (`_request_interrupt`, `_interrupter` thread) until its `_on_sigint` handler raises `KeyboardInterrupt`: a SIGINT arriving between releasing the GIL and the blocking system call is handled without waking the call (measured on Linux, DEV-ESC-80), and a repeated signal afterward is ignored. A cell that installs its own handler receives only one signal. The signal must not be blocked either: a process inherits the signal mask of the thread that started it, and Rust's `Command` passes it on, so a daemon started by a thread that blocks its signals handed the mask down to the kernel, where every interrupt stayed pending and the cell ran to its 60 s limit (found on 29/11/2026 by a real turn through the 0.2.2 candidate package under the desktop app: after Stop, `time.sleep(90)` ended with "ignored the interrupt: kernel killed"; in that kernel `signal.pthread_sigmask` listed SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGCHLD and others). Two things clear it: `orcharness-kerneld`, `orcharness-kernel-server` and the `orcharness` CLI unblock every signal first in `main` (`orcharness_kernel_platform::start_with_no_signal_blocked`), so that the engines and every other child start clean, and the kernel empties its own mask before it installs its handler, whoever started it. No test with a scripted engine had caught it: they start the daemon from a test thread, whose mask is empty (`harness_stop_ends_a_running_cell_without_its_result_and_interrupt_lets_the_turn_go_on` now also starts one with its signals blocked). An `accept` or network read on Windows still does not wake, and its cell runs until its timeout. There is no injection into a running turn (Orca's "Steer"): it would require `turn/steer` on the Codex side and an equivalent on Claude's side. A resumed message ("Modifier" (Edit)) returns to the composer at its position (`draft.slot`), and holds back those after it until it is resent or cleared.
