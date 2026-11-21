<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Message queue

`harness_send` and `harness_resume` accept an optional `idempotencyKey` (1 to 256 UTF-8 bytes). A client may use it
only after `harness_status` reports `idempotencyProtocol: 1`; an older host may ignore the field. Repeating the same
method and parameters with the same key returns the admitted result without dispatching another turn. Reusing that
key for different parameters is refused. The key and complete request are hashed before the journal receives them.
Admission is atomic across journal connections, and attachments are persisted before acceptance. Keyed admissions
survive restarts even when coordinator mail is off. A turn already marked started is not replayed automatically;
an admitted turn that never started is recovered on reopening.
When concurrent callers stage attachments for the same key, the losing directory is removed only after the journal
confirms a duplicate or a different request already admitted under that key. Other admission failures leave staged
bytes in place because the outcome might be uncertain; those files are not automatically garbage-collected.
New attachment references record the byte length and SHA-256 digest. Recovery rejects an altered or truncated file
and journals the failed admission instead of sending different content to an engine. References from older journals,
which have neither field, remain readable; a reference containing only one integrity field is refused.

During a turn, the composer stays open (request from 06/11/2026, based on Orca and Cursor): Enter puts the message in the session queue, and it is sent on its own, one message per turn, even if the session is not on screen. Everything is on the console side: `queue` and `queueHold` of the conversation (`conversations.ts`, kept in the JSON `draft` in SQLite, `storedConversations`, without changing the schema), and `apps/desktop/src/message-queue.ts`, which decides (`nextStep`, `goesToQueue`) and sends (`deliverMessage`, only path to `sendHarnessTurn` and `resumeHarnessRun` from a thread). The harness receives only a normal turn, with the session's model and mode at the time it starts. The queue stops on interrupt (`stopped`), when a turn or send fails (`failed`), and when the task is closed, for example after a restart: resuming the agent remains a choice ("Reprendre" (Resume)). A refused send returns its message to the front; if sent from the composer, it returns there (`returnSent`), or to the front of the stopped queue if another draft was written in the meantime (DEV-ESC-102). "Envoyer maintenant" (Send now) and `Ctrl Entrée` interrupt the turn, then send this message. Interrupt stops the cell, not the engine turn, which can still respond or resume a cell (`Session::interrupt`): the message therefore waits for that turn to finish. The kernel receives a real SIGINT, because `interrupt_main` wakes neither `time.sleep` nor `subprocess`, and resends it every 10 ms (`_request_interrupt`, `_interrupter` thread) until its `_on_sigint` handler raises `KeyboardInterrupt`: a SIGINT arriving between releasing the GIL and the blocking system call is handled without waking the call (measured on Linux, DEV-ESC-80), and a repeated signal afterward is ignored. A cell that installs its own handler receives only one signal. An `accept` or network read on Windows still does not wake, and its cell runs until its timeout. There is no injection into a running turn (Orca's "Steer"): it would require `turn/steer` on the Codex side and an equivalent on Claude's side. A resumed message ("Modifier" (Edit)) returns to the composer at its position (`draft.slot`), and holds back those after it until it is resent or cleared.
