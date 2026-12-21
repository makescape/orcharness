<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Archiving a session

"Archiver" (Archive) puts a session away without deleting anything: not the task, worktree, or journal. It is the `archivedAt`
field of the local session (`local-sessions.ts`), saved with it as JSON in SQLite, without going through the harness. Always
read the state with `isArchived` (`session-catalog.ts`): a thread that is working or waiting for a decision is never
considered archived and returns to its place on its own. Renaming is also saved on the session (`renameLocalSession`): do
not put local state back in `SessionList`; it is unmounted when Réglages opens.
