# Offline sessions

`harness_start` takes `offline: true` where `harness_status` says `offlineSessionProtocol: 1`, on the Kernel and on Bash.
The session then has no way out but its model, for its whole life. It exists to read what a stranger wrote: the content of a
pull request can hide instructions, and what it makes an agent say must not leave with the project's code.

Plan alone does not promise that. It keeps the web without a card since 23/12/2026 ([web access](web-access.md)), the MCP tools
marked read-only, and sub-agents that search with their provider's own tool.

## What a client sends

- `permissionMode: "plan"`, `placement: "folder"`, engine Codex or Claude Code. Anything else is refused before the session
  exists: another engine has tools of its own that nobody proved to be off.
- No `workers`, `system`, `systemDigest`, `goal`, `nativeImport` or `worktreeReader`: refused, on Bash too, which ignores some of
  them in an ordinary start. `extraDirectories` with `rootAttribution: 1` work as usual, read only.
- The answer repeats `offline: true`. **A client that does not find it there must stop the session**: an older host ignores the
  field, and starts an ordinary one. Under an `idempotencyKey` ([start-admissions.md](start-admissions.md)), the Kernel keeps
  that word with the key and gives it again with each repeat, after a restart too. A key admitted without it, by an older host,
  is answered without it.
- Only `harness_start` takes it. `harness_prepare`, `harness_send`, `harness_resume` and `harness_fork_task` refuse the field.

## What is cut

| | Kernel | Bash |
|---|---|---|
| Pages and search | helper absent, `web.fetch` and `web.search` refused | `--web-search` absent |
| Network of commands | none, this machine's own servers included | none, as in Plan |
| Sub-agents, workers | `delegate` absent | `--subagents` and `--delegate` absent |
| MCP servers, declared or held by the client | none connected, every `mcp.*` refused | no socket, so no request by hand either |
| Commands of the host, Docker, credentials | refused | refused, as in Plan |
| Skills, MCP servers and agents of the project | not loaded, no trust card | skills not loaded |
| [Extensions](extensions.md) | their servers are not loaded and their hooks do not run, their skills are | their servers are not loaded, their skills are |

The Kernel decides from a closed list (`ALLOWED` in `kernel/core/src/harness/task/offline.rs`): a host method added later is
refused until someone names it there.

The project's rules (`AGENTS.md`, `CLAUDE.md`) are read as in any session. To review a stranger's change, open the project on
content that is trusted (the common base) and give the change as an additional folder: its rules are then only text.

The user's own skills and hooks stay, since a hook that guards a call must keep guarding it. A hook runs outside the sandbox.

## For its whole life

`task.created.offline` (Kernel) and `offline` in `session.json` (Bash) keep it. A session reopened, by another process too, is
still offline. Another mode or another engine is refused with each message, and a copy of the session is refused: it would have
a way out. A machine that cannot cut a command's network (no sandbox, a partial one, a container) does not announce the
protocol, and refuses to reopen such a session.

A build older than this one does not know the field. Reopening the session with it opens an ordinary Plan session.

Tests: `kernel/cli/tests/end_to_end/offline.rs`, `bash/tests/offline.rs`, and in the host
`rpc::tests::an_offline_session_is_asked_for_at_its_start_in_plan_or_refused` and `kernel/host/tests/start_admission.rs`.
