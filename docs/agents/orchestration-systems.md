# Importable orchestration systems

## DEV-ESC-105 — Package and catalog

The experimental machine flag `orchestration.systems` defaults to off. The
desktop also gates package controls behind its `systems` development feature.

A schema version 1 directory has `system.json`, `orchestrator.md`, and may
contain `agents/<name>.md`, `skills/<name>/SKILL.md` and its resources,
`rules.md` and `mcp.json`; a `schedules.json` in an older package is accepted and ignored. The manifest lists agents and
skills by name. A delegation allowlist names agents listed in the manifest.
`maxMode` accepts `plan` or `auto`. `requires` names flags checked
when binding a session.

Import reads one bounded snapshot of the selected directory without following
links. It validates the captured bytes and hashes the sorted list of relative
paths and SHA-256 file hashes. The bound is 256 files, 256 KiB per file and
4 MiB total. Directory depth and entry count are bounded too. Directory
enumeration and file reads can race a source edit. The digest describes the
bytes published, and import never reads those files a second time from the
source. An invalid snapshot fails before publication.

The catalog uses `<data>/systems/<id>/<digest>/` for immutable snapshots and
`<data>/systems/index.json` for the current revision per ID and its revocation
state. The snapshot is staged and renamed before the atomic index update.
A crash before the index update can leave an unreferenced snapshot. Reimport
of identical bytes can reuse that snapshot after verification. Import of new
bytes selects a new revision for future sessions. Older admitted sessions
stay pinned to their own digest. Revocation applies to all revisions of the
ID. Reimport cannot silently restore a revoked binding.

The host exposes `harness_system_import { path }`, `harness_systems {}`,
`harness_system_inspect { id }` and `harness_system_revoke { id }`. Import
publishes an available package. The human grants trust separately through
the existing project trust decision. Its system declaration includes
`kind: "system"`, the ID, and the snapshot digest. An accepted digest in one
project carries no trust in another project. The package lifecycle requires
no task journal events.

## DEV-ESC-106 — Session binding

Start accepts `system: <id>` and resolves it to `{ id, version, digest }`
before any package content can reach the engine. Without a digest, the current
revision is selected. The binding is recorded in
`task.created.system`. A worker inherits the digest and ceilings in
`task.created.worker.system`. Reopen restores the binding before engine
connection. The existing trust card authorizes the declaration for the
canonical project. Declining, an unavailable snapshot or a missing
required flag stops system execution.

After trust is accepted, instructions precede project rules. System catalog
entries take priority over project, user and built-in entries. MCP
attachment goes through the existing task MCP permissions. Workers and
sub-agents use the intersection of inherited limits and local limits, with
`Plan < Ask < Auto < Full`. A plan, direct spawn, delegated agent, mode
change and engine restart all enforce the same ceilings.

Revocation keeps the recorded restrictions, rejects execution for bound
tasks, and detaches system MCP. After persisting the revocation, the host asks
bound sessions to stop using their live bindings, even if the journal is
unavailable. `system.revoked { id, version, digest }` records the condition in
each affected task. A new session without the
system is an explicit way to continue. A revoked session never silently
starts with provider defaults.

The client can send `systemDigest` beside the selected ID to bind that exact
installed revision. The revision is verified and needs its own project trust
decision. An unavailable or revoked revision is refused. The host advertises
`systemsProtocol: 1` and `systemDigestProtocol: 1` when orchestration systems
are enabled. Clients check `systemDigestProtocol` before sending an exact
revision. Older hosts may still accept the current revision by ID.

A system can disable the wake a finished background command brings (`kernel.jobs`).
Coordination mail is removed: no question reaches a coordinator by mailbox. The host rejects native engines and machines
without isolation for bound sessions. Package MCP uses the existing call policy.
Package server declarations cannot reference machine variables in URLs, headers,
commands, arguments, or environment values. Configure authenticated servers in
the user's MCP settings, where the destination and credential binding are under
the user's control. An existing server name keeps its configuration.

Before each turn, a bound worker also reads the coordinator’s
current journaled mode. A narrower coordinator mode applies even when the
worker was reopened independently.
