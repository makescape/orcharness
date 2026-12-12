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
  "PreToolUse": [
    { "matcher": "Read|Grep|Bash|run_code", "command": "\"$HOME\"/.claude/hooks/deny-dotenv.sh", "timeout": 10 }
  ]
}
```

Any other key is an error. `timeout` is in seconds: 10 by default, at most 60 (the message waits for its hooks).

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

## Guards: `PreToolUse`

The user's Claude Code guards (a script that refuses to read a real `.env`, for instance) refuse the same calls through
orcharness (owner decision, 09/12/2026, orcharness #214). `guard_tool` in `harness/hooks.rs` runs them before
the permissions decide a call, for two calls only:

- a cell the model asks for (`run_code`, `turn/tools.rs`): `tool_name: "run_code"`, `tool_input: { "code": … }`, and
  `tool_use_id`;
- a host command (`orcharness.host_command`, `host.rs`): `tool_name: "Bash"`, `tool_input: { "command": …,
  "description": … }`, its argv joined as one shell line (a word other than letters, digits and `_-./=:@%+,` is
  single-quoted), so that a Bash guard reads it as it reads Claude Code's. A host command that holds a secret is
  refused before, and never reaches a guard.

Other calls (writes, web, MCP, the user's own `!` commands) run no guard. `matcher` reads as Claude Code's: empty or
`*` for every tool, else exact names separated by `|` or `,`; a regular expression, which Claude Code also takes, is
not read here (the guard does not run, and the journal says why). The input also holds `hook_event_name`,
`session_id` and `cwd`, as for context hooks. Matching guards run in turn, and the first refusal stands:

- exit code 2 refuses the call, and the model reads `PreToolUse:<tool> hook error: <its standard error>`, as in
  Claude Code;
- exit code 0 with JSON `hookSpecificOutput.permissionDecision: "deny"` refuses it with its
  `permissionDecisionReason`;
- anything else lets the call go on to the usual permissions: `allow`, `ask` or `defer` decide nothing (a hook never
  grants what the mode or the policy refuses), and a guard that fails, outlives its `timeout` or leaves its output
  open refuses nothing, as in Claude Code.

A refused call raises no card: it is journaled as `permission.decided` with `by: "hook"`, `hook` (the entry's index)
and the decision with its reason, and the model gets the reason as the tool's refusal.

## Journal

`task.hook_context`, once per command run, after `turn.started`: `event`, `index`, `ms`, then `bytes` or `error`;
or `file` and `error` when the file does not read. Never the text, which may be private: `turn.started` keeps the
message as the user wrote it. A guard's run adds `tool`, and `decision: "deny"` when it refused.
