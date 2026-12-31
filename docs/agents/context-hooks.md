# Context hooks

Claude Code runs the user's `SessionStart` and `UserPromptSubmit` hooks and gives what they print
(`additionalContext`) to its model; a memory tool such as Encephalon feeds project facts that way. Through
orcharness, Claude Code runs no hook (`disableAllHooks` in `kernel/claude-sdk/src/main.ts`), and Codex or OpenCode
have none of these. orcharness runs such commands itself, for every engine, but only those the user lists for
it (owner decision, 09/12/2026, orcharness #189): `~/.claude/settings.json` also holds hooks that act on other
applications (Orca's agent status, impeccable), which must not fire for the harness's own engine.

## The file

`$XDG_CONFIG_HOME/orcharness/hooks.json`, else `~/.config/orcharness/hooks.json`, beside the user's rules
and skills (`user_hooks` of `HarnessConfig`, set by `orcharness-kernel-host`; the CLI and the bench run none):

```json
{
  "SessionStart": [{ "command": "/path/to/brain-session-hook", "timeout": 5 }],
  "UserPromptSubmit": [{ "command": "/path/to/brain-prompt-hook", "timeout": 5 }],
  "before_tool": [
    { "matcher": "Bash|run_code", "command": "\"$HOME\"/.claude/hooks/deny-dotenv.sh", "timeout": 1 }
  ],
  "after_tool": [
    { "matcher": "run_code", "command": "/path/to/observe-cell" }
  ]
}
```

The harness treats this user configuration as authorization to run its commands on the host. It ignores
project configuration and refuses symlinked hook files and configuration inside the project, worktree or
scratch directory. The configuration must be a regular file of at most 64 KiB. Any other key is an error.
For the context events, `timeout` is in seconds, 10 by default and at most 60.

## What runs, and when

Sole owner, `harness/hooks.rs` in `orcharness-kernel-core`, called by `run_turn_with_origin` before the message reaches
the engine:

- `SessionStart` commands before the first message of a task, `UserPromptSubmit` commands before each message the
  user sends; an automatic turn (a wake, a goal continuation) runs none.
- Each command runs in `sh -c` (`cmd /C` on Windows) on the host, outside the sandbox, with the user's rights, as
  Claude Code runs its hooks. Its standard input is Claude Code's hook input: `hook_event_name`, `session_id` (the
  task's id), `cwd` (the session's folder, the worktree for a worktree session), then `source: "startup"` or the
  user's `prompt` as written.
- Its context is `hookSpecificOutput.additionalContext` when it prints JSON (other JSON, such as `{}`, gives none),
  else its text, trimmed and cut at 16 KiB (`CONTEXT_LIMIT`). Each context goes before the message, after the
  results of the user's shell commands, under a line that says it comes from the user's hook and is not part of
  their message.
- A command that exits with an error, outlives its timeout (it is killed) or leaves its output open gives no
  context; an unreadable or invalid file gives none at all. The message goes all the same, and the thread says
  why (`context hook … had no effect`, `context hooks skipped`).
- Stop interrupts the current context hook and ends the turn before later hooks or the engine run. On Unix,
  a hook has its own process group. A timeout or Stop sends SIGTERM to the group, then SIGKILL after 50 ms.

## Tool hooks

`before_tool` configures `PreToolUse` and `after_tool` configures `PostToolUse`. Either spelling is
accepted for each event. The hook input uses the Claude Code event name. Hooks apply to a model's
`run_code` and to host commands (`Bash`). Writes, web, MCP and interactive user shell calls
keep their existing paths.

### Before a tool call

Guards run before the usual permission checks. Their input contains:

- a cell the model asks for (`run_code`, `turn/tools.rs`): `tool_name: "run_code"`, `tool_input: { "code": … }`, and
  `tool_use_id`;
- a host command (`orcharness.host_command`, `host.rs`): `tool_name: "Bash"`, `tool_input: { "command": …,
  "description": … }`, its argv joined as one shell line (a word other than letters, digits and `_-./=:@%+,` is
  single-quoted), so that a Bash guard reads it as it reads Claude Code's, `cwd` the folder it runs in. A host command that holds a secret is
  refused before, and never reaches a guard; a Docker one reaches it masked.

Both phases accept an empty `matcher` or `*` for every supported tool, or exact names separated by `|`
or `,`. A regular expression produces a diagnostic. In addition to `tool_name`, the hook receives
`hook_event_name`, `session_id`, `cwd` and the parent `tool_use_id` when available. Generic secret formats
and registered task values are masked before the hook receives its JSON. Matching guards run in order,
and the first refusal stands:

- exit code 2 refuses the call, and the model reads `PreToolUse:<tool> hook error: <its standard error>`, as in
  Claude Code;
- exit code 0 with JSON `hookSpecificOutput.permissionDecision: "deny"` refuses it with its
  `permissionDecisionReason`;
- anything else lets the call go on to the usual permissions: `allow`, `ask` or `defer` decide nothing (a hook never
  grants what the mode or the policy refuses), and a guard that fails, outlives its `timeout` or leaves its output
  open refuses nothing, as in Claude Code.

A guard refusal raises no card. The model and the `permission.decided` event receive a masked, single-line
reason of up to 1 KiB. The event also includes `by: "hook"` and the hook entry's index.

### After a tool call

Observers run after a dispatched tool returns. The input adds `status` with `completed` or `failed`. For
`Bash`, exit code zero counts as completed. For `run_code`, successful execution counts as completed.
A hook of an extension may also read `background`, in a session of Bash ([extensions.md](extensions.md#hooks-in-a-session-of-bash)).
The observer receives no code, arguments, or tool result. Its output and exit status have no effect on
the result or any later permission decision.

Both tool events accept up to 16 entries, with a shared two-second execution budget per event. Each
hook's `timeout` may reduce its share of that budget. Hook input and each output stream are capped at
64 KiB. Hooks run from the user configuration directory using the system shell, with a fixed system
`PATH` and only home, locale and Windows system-root settings from the parent environment. On Unix,
the harness cleans up the tool hook's process group before resuming the turn.

## Hooks of an extension

An [extension](extensions.md#hooks) the user installed may have hooks for the same four events. Each runs only once the user
allowed that very command, after those of this file, under limits of its own.

## Journal

`task.hook_context`, once per command run, after `turn.started`: `event`, `index`, `ms`, then `bytes` or `error`;
or `file` and `error` when the file does not read. Never the text, which may be private: `turn.started` keeps the
message as the user wrote it. Tool hooks add `tool`, and guards that refused add `decision: "deny"`. One of an extension
adds `extension`, its id, and `hook`, the fingerprint the user allowed; `extension` and `error` alone tell that none of them
ran, and why. `permission.decided` names the `extension` whose guard refused.
