# Factory reset of this PC (DEV-ESC-119)

The owner is `kernel/host/src/reset/`. `harness_factory_reset` is a `works`
RPC with `{dataDir}` naming the directory this host opened. Its `ResetReport`
contains the original directory, quarantine destination, completed phases and
named leftovers. A completed reset with leftovers is a partial cleanup, not a
claim that every external credential disappeared. Windows and remote host builds
refuse this operation.

## Admission and shutdown

Hosts of the same canonical directory share reset admission and the session map.
Every RPC takes admission, including reads that can own SQLite statements or
start account helpers. Direct session starts, resumes, sends and worker starts
also take admission. Reset alone reserves it exclusively; new calls fail with a
French error asking the caller to wait and restart. A concurrent reset is refused;
a later RPC resumes its durable manifest.

A sibling operation file lock serializes reset, startup recovery and `finish`.
Opening a host takes that lock shared before creating its data directory. A
per-process sibling host lock records live writers: reset refuses while another
process has this directory open, since it cannot join that process's sessions.
In daemon mode all windows call the owning daemon. Its existing shutdown gate
also reserves the reset; it flushes the successful reply before exiting. It does
not replace the machine sandbox with the remote-host backend.

The manifest is durable before cancellation or persistent cleanup. Installations
and logins are asked to cancel. Existing RPC calls drain, all cards are denied,
all sessions are interrupted and closed, and their actual threads are joined.
The `native-opencode/` folder and `opencode-native.json` that OpenCode's
removed native driver (01/12/2026) left are still owned and cleared. The model
catalog runner, compatibility refresh, local API, Python preparation and engine
updates are tracked and joined too. Shutdown shares a 30-second deadline. A
timeout reports unfinished sessions/jobs, leaves data in place and reopens
admission; retry reset or restart the app. Stopped background runners remain
stopped on an aborted reset. A download of the model catalog ends at once when the
runners stop, and does not count as the day's attempt (`model_catalog/online.rs`):
before 25/12/2026 a silent server held the reset 15 s, and the catalog, written token
by token, several more. A long Python installation or engine update can
therefore cause a safe timeout rather than data being moved under a writer.

After joins, every registered host journal closes SQLite before the rename.
From that boundary onward the gate remains closed, including on cleanup errors.
The same reset RPC resumes an existing manifest, draining live work when needed.
Once `sessions` is durable, it retries cleanup without reopening the journal.
A host refuses to open while a reset manifest exists.

## Manifest and phases

`<data>.reset.json` is beside the canonical original data directory. It is written
as a private temporary file, synced, renamed atomically and its parent synced on
Unix. It records a version, original absolute directory, same-parent quarantine
destination `<data>.reset-<unix-ms>`, vault references and scoped keychain accounts,
managed Claude account ids and absolute homes, known common Git directories and
their exact task IDs, ordered phases done and named leftovers.
Malformed manifests, non-sibling quarantine destinations, invalid references and
borrowed account ids are refused. Sibling `.reset.lock` and
`.reset-host-<pid>.lock` files are coordination sentinels, contain no user data,
and may remain after reset. A host start removes the `.reset-host-<pid>.lock` files
no process holds whose pid names no running process (`remove_stale_host_locks`, 09/12/2026:
one per start had piled up).

Phases are persisted in this order:

| Phase | Work |
| --- | --- |
| `gate` | Reserve machine admission, drain admitted calls; refresh the credential inventory. |
| `sessions` | Deny cards, interrupt/close/join sessions and background runners; close journals. |
| `claude_logout` | Run the existing guarded Claude logout for managed homes only. |
| `keychain` | Remove each known vault reference using the original canonical data path. |
| `git` | Remove orcharness worktree registrations and checkpoint refs in known repositories. |
| `quarantine` | Rename the entire data directory to its recorded sibling destination. |
| `purge` | Make quarantine directories owner-writable and remove the quarantine. |

Vault references come from secret instance environment entries in
`providers.json` (`provider-env-<instance>-<variable in lowercase>` and their
stored references) and `secret-identities.json` (`secret-identity-<name>`).
The existing vault adds `.<first eight SHA-256 bytes of canonical data path in
hex>` to the keychain account. Recovery always uses the **original** absolute
path; quarantine never changes this scope. Tests inject external effects,
including keychain deletion, and never write real keychain entries.
The fully scoped keychain account names are also recorded and validated in the
manifest; reset never re-canonicalizes the original path to derive their scope.
On file-backed vaults, credential files remain inside data until quarantine and
purge; the keychain phase does not delete them ahead of a potentially failed rename.

Claude homes are only `claude-home` and `claude-accounts/<id>`. The existing
`orcharness-kernel-engine-claude::auth::logout` rejects borrowed accounts. Invalid or
symlinked homes are not signed out. Every failed logout names the account in
leftovers; keychain and Git failures are likewise named before their phase is
recorded complete. These best-effort failures do not prevent data cleanup.

Known Git directories come from `task.created.commonDir`; folder/private histories
inside data are quarantined with it. Unconfirmed repositories are reported and
skipped. Orphan worktrees without a journaled repository are reported without
trusting their `.git` pointer. Cleanup uses `orcharness-kernel-git` against the known common directory, never
`git -C <task worktree>`. It removes only registrations pointing directly into
the recorded `worktrees/` root, and only the exact checkpoint refs of the inventoried tasks.
It leaves worktree files in place until quarantine, preserves unrelated
registrations and never runs project hooks or worktree-supplied Git configuration.

Quarantine never merges with an existing destination. A failed rename deletes no
data-directory content and returns an actionable error; prior logout/keychain/Git
cleanup may already have happened. Purge accepts only the manifest's validated
quarantine root. On Unix, descriptor-relative `openat`/`fstatat`/`unlinkat` with
`O_NOFOLLOW` prevent symlinks from redirecting traversal. Read-only directories
become owner-writable before removal, and files are unlinked without changing
the mode of any hard link outside quarantine. A partial
purge can be retried; a renamed directory whose phase mark was interrupted is
recognized without deleting another original directory.

## Desktop integration

At startup, reconnect to a live owning daemon first. If the desktop has a pending
app reset marker, send `harness_factory_reset` there to finish recovery. Only once
no other process owns the data directory, call `orcharness_kernel_host::reset::resume(data_dir)`
before opening a new harness. It returns an empty phase list when there is no
pending reset. Otherwise it validates the manifest and completes every
unfinished phase, including logout and keychain cleanup. Gate and session phases
at startup require no live sessions. External cleanup is idempotent: a crash
after an effect but before its phase mark can repeat that effect. Completed
phases are not replayed. Recovery never infers success when both source and
quarantine are unexpectedly missing before the quarantine mark.

The desktop must independently freeze and drain its persistence queue, close
SQLite (including WAL/SHM), clear its own persisted storage and the WebView's
local/session storage, and explicitly call `orcharness_kernel_host::reset::finish(data_dir)`.
Only `finish` removes the manifest, and it refuses an incomplete purge. Then
restart the app. Host success or recovery never acknowledges desktop storage
implicitly. This repository does not implement those consumer-app changes.

## Never touched

Reset does not sign out or traverse borrowed `cli`/`codex-cli` homes, `~/.claude`,
`~/.codex`, or the user's rules, skills and agents in `~/.config/orcharness`. Links
inside quarantine are unlinked, their targets stay intact. User project files,
branches and indexes remain intact; only the documented orcharness Git metadata is
removed. Data on remote machines is never reset by this PC's operation.
Data roots overlapping these personal directories (including the active XDG
orcharness configuration directory) are refused, even if a host opened that path.

## Ownership and recovery safeguards

Opening a host does not grant ownership of arbitrary data. Before creating any
host files, opening checks an exact allowlist of top-level orcharness entries. New
(empty) directories receive `.orcharness-data-owner`, containing the versioned orcharness
ownership signature. Legacy directories receive it only when `journal.sqlite3`
already exists and every top-level entry is recognized. A preseeded configuration
without a journal receives its marker after the host successfully creates its
journal and rechecks the full inventory, before background writers start.
Filesystem roots, the home directory, personal configuration roots, Git repositories and project roots are refused; unknown entry names are listed.
The authoritative allowlist lives in `reset/ownership.rs`. Refusal leaves the
contents intact; move unrelated files out explicitly before retrying.

Reset requires the marker and repeats the full top-level check before inventory,
quarantine and recursive purge, including during recovery. A marker never permits
unknown files. Purge removes the ownership marker last so an interrupted traversal
can be verified again. An empty quarantine left after its final marker unlink may
be removed with non-recursive `remove_dir`; an unmarked nonempty quarantine is
refused. Recovery does not create a missing marker to legitimize deletion.

Desktop channel operations `host.login()` and `host.install_engine()` hold machine
admission through the entire operation, cancellation, child termination and final
credential writes. Reset drains these calls before refreshing inventory or moving
data. A child that cannot finish in the deadline aborts reset with data in place.

Every accepted daemon connection registers a lifetime with the machine, retained
by its outstanding calls after disconnect. The initiating connection is explicitly
identified; reset refuses and reports the count of other connected clients or
embedded hosts. New connections are refused during an active reset RPC. After an
interrupted RPC, recovery connections are accepted while ordinary machine work remains
closed; their reset RPC alone can continue cleanup.
An additional external owner process remains a refusal as well. Clients must keep
their connection alive for their entire profile lifetime; disconnected desktop
SQLite/WebView coordination remains the consumer's responsibility.

An existing valid manifest is resumed by `harness_factory_reset` on its live owning
host, including manifests written before the gate or session phase finished.
After sessions closed, retries use the existing closed gate and never reopen the
journal, including a failure after journal closure but before the sessions mark.
A desktop recovering its app marker must reconnect to the live owner and call this
RPC; offline `resume()` continues to refuse a live owner and must be used
only after that owner exits. No consumer application is changed here.

Each repository's exact task IDs are durably inventoried as `repositoryTasks` in
the manifest and merged during final inventory refresh. Git cleanup deletes only
`refs/orcharness/checkpoints/<recorded-task-id>`; another profile's refs survive even
when it uses the same common repository. Older manifests without that inventory
are read conservatively with no checkpoint refs authorized for deletion.

[Extensions](extensions.md) are data of the profile: `extensions/` and `extension-data/` leave with the quarantine. The OAuth
sign-ins of remote MCP servers, theirs and the user's own, are not in the inventory of vault references: on macOS their
`mcp-oauth-…` entries stay in the keychain after a reset. Removing an extension erases its own.

The [audit log](org-policy.md#the-audit-log) of an organization (`audit/`) is in the inventory, but no reset starts while the rules
of the machine ask for it, or cannot be read: `policy:audit` or `policy:invalid`.
