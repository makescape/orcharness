# Context hooks

Claude Code runs the user's `SessionStart` and `UserPromptSubmit` hooks and gives what they print
(`additionalContext`) to its model; a memory tool such as Encephalon feeds project facts that way. Through
termorcharness, Claude Code runs no hook (`disableAllHooks` in `claude-sdk/src/main.ts`), and Codex or OpenCode
have none of these. termorcharness runs such commands itself, for every engine, but only those the user lists for
it (owner decision, 09/12/2026, termorcharness #189): `~/.claude/settings.json` also holds hooks that act on other
applications (Orca's agent status, impeccable), which must not fire for the harness's own engine.

## The file

`$XDG_CONFIG_HOME/termorcharness/hooks.json`, else `~/.config/termorcharness/hooks.json`, beside the user's rules
and skills (`user_hooks` of `HarnessConfig`, set by `termorcharness-host`; the CLI and the bench run none):

```json
{
  "SessionStart": [{ "command": "/path/to/brain-session-hook", "timeout": 5 }],
  "UserPromptSubmit": [{ "command": "/path/to/brain-prompt-hook", "timeout": 5 }]
}
```

Any other key is an error. `timeout` is in seconds: 10 by default, at most 60 (the message waits for its hooks).

## What runs, and when

Sole owner, `harness/hooks.rs` in `termorcharness-core`, called by `run_turn_with_origin` before the message reaches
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
  why (`hook de contexte … sans effet`, `hooks de contexte ignorés`).

## Journal

`task.hook_context`, once per command run, after `turn.started`: `event`, `index`, `ms`, then `bytes` or `error`;
or `file` and `error` when the file does not read. Never the text, which may be private: `turn.started` keeps the
message as the user wrote it.
