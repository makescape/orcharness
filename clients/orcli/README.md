# orcli

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Native targets](https://img.shields.io/badge/native-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey)](docs/native-release-ci.md)

A coding agent in your terminal. orcli drives Claude Code, Codex and other engines through
[Orcharness](https://github.com/makescape/orcharness). Kernel runs the model's code in a sandboxed
Python kernel. Bash runs one shell tool, sandboxed by Bubblewrap on Linux and Seatbelt on macOS.
Both support permission cards and changing engines within the same task.

> [!NOTE]
> orcli, Kernel and Bash share one [Orcharness release](https://github.com/makescape/orcharness/releases)
> and one version. Choose an explicit tag from `v0.1.5` through `v0.1.999`.
> For an existing installation from a different series, set `ORCLI_HOME` to a new
> directory. The installer preserves other series and refuses an unmarked home
> with retained sessions or history, including after a normal uninstall.

## Contents

- [Features](#features)
- [Quick start](#quick-start)
- [Install](#install)
- [Layout on a machine](#layout-on-a-machine)
- [Commands](#commands)
- [Current limits](#current-limits)
- [Install from local checkouts](#install-from-local-checkouts)
- [Development](#development)
- [License](#license)

## Features

- **Interactive sessions** with a sidebar: session, context used, cost, the account's quotas, changed files.
- **Permission cards** before a command or a write: allow once, for the turn, or deny with a note.
- **Modes**: `plan`, `auto` (default), and `full` (`--yolo`, outside the sandbox, at your own risk).
- **One-shot mode** for scripts: `orcli -p "<prompt>"`, with `--json` or `--json-stream` output.
- **Experimental Code Mode** filters command output in persistent Python on Kernel or
  QuickJS on Bash. Use `orcli --code-mode` or `orcli --harness bash --code-mode`.
  The flag also works with `-p`. Before the first message, `/codemode on` and
  `/codemode off` change the selection. Check `/status` for the current choice.
  An open session keeps its tools. Select the option again when reopening a closed
  session. The default is off. A compatible harness must advertise `codeModeProtocol: 1`.
- **Sessions** to resume, in this folder (`-c`) or any (`resume --all`).
- **Engine handoff** with `/engine`, keeping the conversation and working directory within the same task.
- **MCP servers** from your own configuration (`orcli mcp list`, `mcp add`, `mcp auth`).
- English or French interface (`--lang fr`).

## Quick start

To install [v0.1.6](https://github.com/makescape/orcharness/releases/tag/v0.1.6)
on Linux x86_64 or Apple Silicon macOS, download its
[install.sh](https://github.com/makescape/orcharness/releases/download/v0.1.6/install.sh)
and run the following in the download directory.

```sh
bash ./install.sh --version v0.1.6
export PATH="$HOME/.local/bin:$PATH"
orcli --version
orcli doctor
```

On Windows x64, put [install.cmd](https://github.com/makescape/orcharness/releases/download/v0.1.6/install.cmd)
and [install.ps1](https://github.com/makescape/orcharness/releases/download/v0.1.6/install.ps1)
from the same tag in one folder. Run `.\install.cmd -Version v0.1.6` there, then
open a new terminal and run `orcli --version`.

See [installation options](#install) to use another tag or a separate home and
[local builds](#install-from-local-checkouts) to build from source. From a project folder, run `orcli`
to open a session. Requests made with a connected provider may incur costs.

The Linux and macOS packages install both harnesses; Windows has the Kernel only. Use
`orcli --harness bash doctor` to check Bash, its sandbox and its available engines. With Grok signed
in, `orcli --harness bash --engine grok` opens a Bash session. Kernel and Bash store their sessions in
separate data folders. `ORCLI_BASH_HARNESS` names another `orcharness-bash` to run.

orcli talks to `orcharness-kerneld` over JSON-lines RPC. The shared tag identifies
a tested set of binaries. The wire protocol is an independent compatibility
check. The CLI rejects a missing or mismatched `rpcProtocol` in the package or
daemon. Use `orcli status` to check the running host.

Put global harness rules in `$XDG_CONFIG_HOME/orcharness` (defaults to
`~/.config/orcharness`) and project declarations in `.orcharness/`.
Register shell completions with `orcli completions <shell>`.

## Layout on a machine

```
<home>/
  harness/
    current                  text file: the name of the active package folder
    <build id>/              the installed harness package
      harness.json           version, rpcProtocol, launch program, SHA-256 of each file
      bin/orcharness-kerneld
  data/                      journal, tasks, accounts: orcli's own, never shared
  history.jsonl              the messages sent, for the arrows of the composer
  last.json                  the engine last used, and each engine's model and effort: the next session opens on them
```

`<home>` is `%LOCALAPPDATA%\orcli` on Windows, `~/Library/Application Support/orcli` on macOS,
`$XDG_DATA_HOME/orcli` for an absolute XDG path or `~/.local/share/orcli` otherwise on Linux.

What you edit by hand lives apart, in `~/.orcli` on every system (`%USERPROFILE%\.orcli` on
Windows), as Claude Code has `~/.claude`:

```
~/.orcli/
  config.json                your defaults, profiles and keys (optional)
  commands/*.md              your own slash commands
```

`ORCLI_HOME` replaces both folders with one.

## Commands

```
orcli                      Opens an interactive session in the current folder
orcli resume               Picks a past session
orcli -c                   Opens the latest session of this folder
orcli -s <id>              Opens a specific session
orcli -c -p <prompt>        Continues the latest session for one turn
orcli -s <id> -p <prompt>   Continues a specific session for one turn
orcli review --base main --json
orcli review --commit <ref>
orcli review --uncommitted
orcli review "inspect the CLI argument handling"
orcli status [--json]      Starts the harness and prints its version, sandbox and RPC protocol
orcli doctor [--json]      What the harness says of itself and of each engine, and why one cannot run
orcli call <method> [JSON] One raw RPC call, its answer on stdout
orcli sessions list [--all] [--archived] [--json]
orcli sessions export <id> [--json] [-o <file>]
orcli sessions archive <id>
orcli sessions unarchive <id>
orcli sessions delete <id> [--yes]   Under Bash too; a worktree that holds work kept nowhere else stays, its path is said
orcli mcp list [--json]    The MCP servers of your file and of this folder, with their status and source
orcli mcp add <name> --url <url> [--header name=value]...
orcli mcp add <name> [--env name=value]... -- <command>...
                               Adds a remote or a local MCP server to the harness's own mcp.json
orcli mcp auth <name>      Signs in to an MCP server with OAuth: its page in the browser, or the
                               address the browser landed on pasted back; Ctrl+C cancels the sign-in
orcli mcp logout <name>    Removes the OAuth credentials of an MCP server
                               auth, logout: --source claude|codex|opencode|user names the declaration
                               of a name Claude's and Codex's own files declare differently
orcli policy check [<json>]    The rules your organization imposes on this machine, or a draft of them
orcli audit verify [<jsonl>]   Checks the audit log those rules ask for, by itself and against an export
                               (--data <folder>: the engine's data), see docs/agents/org-policy.md
orcli completions <shell>  Prints a completion script (bash, zsh, fish or powershell)
orcli check-package <dir>  Whether this orcli can run the harness package in that folder:
                               its manifest, then its daemon's `--rpc-protocol`, must say its RPC protocol
orcli upgrade harness      Installs the matching harness from a configured mirror (alias: harness update)
orcli upgrade [<version>]  Updates a pair from a configured mirror (alias: update)
orcli update --check       Reports installed versions and whether public updates are disabled
```

Pass a prompt without `-p` to open the interactive composer with an editable draft, for example
`orcli "summarize the changes"`. The same works with `-c` or `-s <id>`. Press Enter to send it.
Use `--` before a draft that starts with a command name, as in `orcli -- status of the tests`.

Use `orcli --cd ../project` to work from another folder. In print mode and when resuming the
latest session with `-c`, that folder plays the same role as the current working directory.

Install the matching harness together with the CLI. An update leaves active daemon
turns running. The CLI asks a daemon using the previous build to stop only when
opening another connection. If the new harness fails to start and the last working package
speaks the same RPC protocol, the CLI restores that package.

Use `orcli sessions list --json` for session IDs, folders, titles, status, archive flags, and
`updatedAtMs` (Unix milliseconds when available). Add `--all` for every folder and
`--archived` to include archived sessions. `sessions export` uses the same transcript as
`/export`. Deleting a session removes its transcript and its worktree after confirmation. A worktree beside the
project that holds work kept nowhere else stays. The CLI reports retained paths on stderr.
Bash requires `deleteProtocol` 2 or later. An older worktree in the Kernel's data folder goes
with its uncommitted changes. Deleting a session without a project removes **all files in its
session folder**. Save anything you need elsewhere first. Pass `--yes` for a script that has
already confirmed deletion.

Print mode's `--continue` and `--session` keep the past session's engine and account. A missing
session reports an error on stderr and exits nonzero. A `-p` run closes its session once the turn
ends, so its kernel stops and a following `-c` or `-s` reopens it. Ctrl+C, SIGTERM and SIGHUP
request cancellation of that turn and exit with code 130. A closed output pipe during the turn
(`orcli -p … | head -1`) requests cancellation and exits with code 141. If the harness cannot
confirm the stop, orcli warns that the turn may still be running, closes a session it started and
leaves one it resumed open. SIGKILL also leaves the turn running. Use `orcli sessions wait <id>` to follow it.

On Kernel, use `orcli -s <id> --fork` or `orcli -c --fork -p "try a continuation"` to continue
from a copy of the session's latest checkpoint. The original does not receive a new turn.
Print mode reports the copy's ID in the text summary and in JSON's `taskId`.

Use `orcli -p --ephemeral "summarize the changes"` for a fresh one-shot run on a local Kernel
harness that advertises `ephemeralSessionProtocol: 1`. The prompt and transcript stay in the
daemon's memory. The session is absent from session lists and cannot be resumed, including after
failure or cancellation. `--continue`, `--session`, and `--workers` are incompatible with this
option. Standard output, `--output`, and workspace writes follow their usual behavior.

Use `orcli -p --archived "summarize the changes"` on Kernel to retain the session in the
archives, even if the turn fails. It remains available by ID with `-s`. Use `--timeout <seconds>`
to change the turn's time limit from its default of 3600 seconds.

With a Kernel supporting turn limits, `--max-cost <dollars>` and `--max-steps <count>`
pass limits to the daemon on new or resumed print turns. Steps count tool calls.
The cost limit applies as usage arrives, so the last request may take the total over it.
Missing or unpriced usage ends the capped turn with an error.

On a new local Kernel session, repeat `--add-dir <folder>` or use `/add-dir <folder>`
before the first message. The daemon validates the requested folders. The sidebar and
`/status` show them. Writes to extra folders are direct and outside the task's checkpoints.
Older daemons report an error if they cannot apply the option.

Attach images to a Kernel print turn with `orcli -p "describe these images" -i one.png -i two.jpg`.
PNG, JPEG, GIF, and WebP files use the same limits as the interactive composer, up to 10 images
and 3.75 MB per image after scaling, with a longest side of 3000 pixels.

Engine and provider retention is separate from the Orcharness session store. Engine history,
provider logs, daemon diagnostics, and orcli RPC debug logs follow their own settings.

With `--placement worktree`, the turn works in a detached worktree of the data folder and nothing
brings its changes back: `-p` names that worktree and its base commit on stderr, and `--json` gives
them as `worktree` (`path`, `base`; null for a turn in the folder).

In print mode, use `--json` for one final object, or `--json-stream` for live JSON lines on
stdout. The stream emits `text` (with `text`), `tool` (with `id`, `name`, `target`,
and `status`), and `question` (with the request in `question` and `status: "skipped"`).
The last line has `type: "result"` and all the fields of `--json`. Besides `result`, `costUsd` (the
session's total) and `contextTokens`, the object gives `model`, the model that wrote most of the turn,
and `usage`, the turn's `inputTokens`, `outputTokens`, `cacheReadTokens` and `cacheWriteTokens`, as
the harness counted them for the cost (null when it has none).

Print mode refuses every permission card, since no one is there to answer it (fewer cards come with
`--mode auto` or `--yolo`; a host command always asks). Each refusal is said on stderr and listed in
`permissionDenials`, the model is told no one could answer, and the run exits with 1.

`--json` and `--json-stream` give their object when the turn could not start too (`isError`, `error`).

Use `-o <file>` or `--output <file>` to also write the last assistant message as plain text to a file. A turn that fails before it answers leaves the file as it was.
A write error goes to stderr and exits nonzero after the turn.

With `git diff | orcli -p "review this"`, the diff follows the prompt in a `<stdin>`
block. With `orcli -p` and no prompt argument, stdin provides the whole prompt.

### Git review

Run `orcli review` from inside a Git worktree with one of these scopes.

- `--base <ref>` reviews the committed diff from the unique merge base with the local ref
  to the current HEAD. orcli resolves both endpoints and the merge base to commit IDs first.
- `--commit <ref>` reviews one resolved commit. For a merge commit the comparison is
  against its first parent.
- `--uncommitted` reviews staged, unstaged and untracked changes. The turn reads the live
  worktree and index, so keep both stable while it runs. A clean worktree needs no model turn.
  Submodules with uncommitted changes of their own are part of the review.
- A quoted instruction sets a custom review scope, such as a directory or behavior to inspect.

A review starts a new read-only Plan session at the root of the current worktree. The
model's findings are text on stdout, or in the `result` field with `--json`. Use the exit
code and `status` to see how the command ended.

| Exit code | JSON `status` | Meaning |
| --- | --- | --- |
| 0 | `completed` | The turn finished. `result` may contain findings. |
| 0 | `no_changes` | The worktree was clean for `--uncommitted`. |
| 1 | `failed` | Daemon startup, review execution or a permission request failed. |
| 2 | `invalid_scope` | The Git scope could not be resolved. |
| 130 | `failed` | The review was interrupted. |

With `--json`, these outcomes include `scope`, `result`, `isError` and `error`.
`scope.kind` is `base` (with `base`, `mergeBase` and `head` commit IDs), `commit` (with
the `commit` ID) or `uncommitted` (with `submodules`, those with changes of their own, when
there are some). An unresolved scope has `scope: null`. Turns that ran
include the usual print-mode metadata. CLI argument or configuration errors, including
conflicting scopes, exit with code 2 and a diagnostic on stderr.

Enable completions with the command for your shell.

```bash
source <(orcli completions bash)         # Bash
autoload -Uz compinit && compinit           # Zsh, if not already initialized
source <(orcli completions zsh)          # Zsh
orcli completions fish | source          # Fish
orcli completions powershell | Out-String | Invoke-Expression  # PowerShell
```

The session is a full-screen interface (ratatui) that reads as a chat: the conversation, a status
line, the composer, and on a wide terminal a sidebar with the session (its values in colour), its
context (tokens, share of the model's context window, cost, tool calls, read from the task's journal
after each turn) and the files it changed. The user's messages are on the left after an accent bar; each turn of
the model starts with a header in the engine's colour (`◆ Codex · model · effort`) and ends with a
footer (`✓ done in 12s · 3 tools · 11.2k tokens · $0.02`, or stopped, or failed). Its reasoning shows
live (`⣾ Thinking… 4s` and its last lines), then folds into one row (`▸ Thought for 6s`); its tool
calls are a timeline of steps, one row each with their state, kind, target and duration, sub-agents
under their delegation. A click on a reasoning or a step opens it, `ctrl+o` opens them all. The
model's text is revealed smoothly as it comes, and a permission card takes the place of the composer
until it is answered. The composer shows the message's images and `$names` as chips, and a toolbar
whose model, effort, speed and mode each open their list on a click.

Press `ctrl+p` to open the command palette or type `/` in an empty composer to see suggestions.
Enter or Tab opens a dialog directly for `/config`, `/model`, `/engine`, `/connect`,
`/resume`, `/theme` and `/status`. Use Space to type a model or engine name instead.
Tab completes a partial value without applying it.
`/rename First draft` lets you edit the title. Enter on `/effort high` or
`/lang fr` applies the value immediately. Actions such as
`/new` and `/quit` wait for confirmation. Esc, the close button and a click outside dismiss
the dialog or go back one level. With the composer active, Esc stops the running turn.

While a turn runs, **Enter** queues your message by default. Each queued message starts its own turn
in order. With the composer empty, **↑** brings the last queued message back for editing.
Press **Enter** on an empty composer to offer the first queued message to the running turn
without stopping it. **Ctrl+Enter** stops the turn and sends your draft first, or the first
queued message if the composer is empty. This shortcut needs a terminal that sends
Ctrl+Enter separately from Enter.

In `/config`, select **Follow-up messages** to switch between **Queue** (the default,
`"queue_during_turn": true`) and **Steer** (`false`). Steer sends new plain text to
the running turn when the engine supports it and the queue is empty. Attachments,
file ranges and messages the engine cannot accept wait in line. The hint above
the composer shows when you can steer the first queued message.

Use `/restart` (also `/redémarrer`) after an update to relaunch the client in the
same terminal. Enter confirms and Esc cancels. The client reopens the current
conversation by ID or returns to the home screen if you have not sent a message.
It leaves the shared daemon and other windows running. Finish any pending turn
or update and send or clear your draft first.

The thread shows the operations inside a Python cell as a tree. Click the
parent or the earlier call count, or use `ctrl+o` to see details. A web fetch shows the
host and HTTP status when available. Open `/status` and switch to **Usage**
for the latest drop in prompt cache reuse. It does not indicate a full context.

Use `/model` to choose a model, or enter its ID directly with `/model grok-4.7`.
When the catalog offers controls, the dialog shows the available reasoning efforts,
context windows and auto-compaction choices for that model. Select **Apply** to use
the draft on the next message. Esc in a list returns to the draft. Esc in the draft
leaves the active model unchanged. Enter or Tab on `/effort`, `/context`,
`/autocompact` or `/lang` shows a quick list above the composer.
Choose a suggestion above the composer or type a supported value such as
`/context 500k`, `/autocompact 80%` or `/autocompact 150k` and press Enter once.

Grok can offer 256k and 500k as local history budgets. At 70% by default, the
next turn keeps excerpts of recent messages and drops completed tool exchanges.
Codex refreshes the account list on `/model` and `/effort`. For all providers,
the picker hides models older than four months when the harness supplies dates. Undated
models stay visible, and older sessions keep their settings. Use `/effort persistent`
when the model offers it. Changing Codex thread limits starts a new thread
with a recap in the same task. The Claude Code SDK accepts a compaction window
from 100k to 1M tokens without changing model capacity. `/autocompact auto`
restores the engine default. `off` is available for Grok and the Claude SDK.
Use `/compact` for a manual request on a supported idle session.

`shift+tab` cycles through Plan, Auto and YOLO. `/plan` switches between Plan and the last build
mode. `$` at the start of a word lists the skills and agents of the folder (`harness_catalog`, or the task's journal on an older
harness) and inserts the one chosen as `$name`; `@` lists its files and folders and inserts
`@path`. The task works in the folder itself, as OpenCode and Codex do, so the project's dev server
and editor see each change at once; with `--placement worktree` it works in an isolated worktree of a
git repository and `/appliquer` brings its changes back. orcli refuses to open outside a terminal.

As soon as the engine and the folder are known, orcli asks the harness to prepare the session
(`harness_prepare`): the task, its worktree, its sandbox and the engine's own program are then ready
when the first message is sent, as Claude Code's CLI is by the time one has typed. A session opens
on the engine last used, with the model and effort last chosen for it and the model's name shown
before the engine lists its models (`last.json`; `--engine`, `--model` and `--effort` win), so that this starts with orcli and not when
the engine is picked again: an engine's own start takes seconds (about seven for Claude Code under
the sandbox on Windows), and a message sent before it is over waits for the rest. Another engine
prepares another task; one never used is removed (on `/new`, on leaving, or by the harness itself
after 15 minutes). A harness without `harness_prepare`, or an engine it does not prepare,
starts with the first message as before.

Options: `--engine`, `--model`, `--mode plan|auto|full`, `--placement worktree|folder`;
`--yolo` (as in Codex, also `--dangerously-bypass-approvals-and-sandbox`) is the `full` mode: the
kernel (the code the model runs) leaves the sandbox and runs with the user's own rights, said in red in
the composer; the usual permission cards are lifted, the harness's own decisions still ask (see
orcharness's `docs/agents/permission-modes.md`); Codex and Claude Code keep their engine sandbox
while `engine.sandbox` is on;
`--harness <path>` (or `ORCLI_HARNESS`) runs a given `orcharness-kerneld` instead of the installed
package; `--data <dir>` uses another data folder, never a Git repository: `--cd` names the project.

For writing workers, start a Kernel session with `orcli --workers`. This selects
a Git worktree for a new session and enables delegation in Auto or Full access.
`/workers` lists the child tasks and lets you open a child's conversation or
return to its coordinator. It also exposes pause, resume, and stop for a
declared plan. An interrupted child can be reopened by its exact ID with
`orcli -s <task-id>`. Bash sessions run solo.

Between turns, select another engine with `/engine` and submit your next message. Kernel keeps
the live Python state and can summarize older turns to fit the target model. Bash has a 20 KiB
allowance for the serialized handoff and incoming message. A refused switch leaves the message
in the composer. The new engine starts its own provider conversation for that same task.

The interface speaks English by default; `--lang fr` (or `ORCLI_LANG=fr`) switches it to French, and
`/lang` opens a choice of the two at runtime. Menus name slash commands the same in both languages (`/new`, `/status`); only their
descriptions are translated, and a French name typed whole (`/nouveau`, `/reprendre`…) still runs its command. What the harness says is shown as it wrote it.
`/connect` lists engines and their sign-in state. Choose one to connect or reconnect,
or use `/connect grok` to go straight to Grok. `/login`, `/connexion` and `/signin` also work.
This checks existing logins first and keeps your current engine. With Kernel,
`/engine grok` selects Grok directly and opens its sign-in if needed. Cancel with Esc
to keep the previous engine. If the current conversation's CLI login has expired,
signing in to the same engine lets you continue on its managed account.
For Codex, choose **This computer**
to open a local browser or **Another device** to display a link and a one-time code
(`ctrl+y` copies the code). The daemon advertises the available choices. Older daemons
use their platform default. Claude Code opens its own sign-in page and accepts a pasted
code. Kernel can use an existing Grok CLI subscription with `orcli --engine grok`.
Choose **Another device** to connect a separate Grok account with a one-time
code. A failed renewal asks you to sign in again. API providers use a masked
key field. OpenCode opens a terminal.

`/logout` (`/deconnexion`) lists managed connections while the session is idle.
Check the selected account or key and press Enter to confirm, or Esc to cancel.
Sign out of a borrowed CLI account in the original CLI. Use `/doctor` to check which
login a new session will use.
`/mcp` and `/mcps` open one MCP servers panel, as Grok Build's: the servers the session's engine
gets (Claude's own file for Claude, Codex's for Codex, OpenCode's, the user's and the project's for
every engine), grouped by origin with their counts, each with its status in brackets and its source.
The arrows, the wheel and a click move the selection; Enter, → and ← fold a group or unfold a
server to its error and its tools (in a session, the tools its journal lists). `/` searches by
name and `f` filters by status. `r` refreshes, `i` signs a server in (its page opens in the
browser, the address the browser landed on can be pasted back, Esc cancels the sign-in), Space
connects or disconnects it in a session, `a` adds a server with `orcli mcp add`'s arguments
and `x` removes one of the harness's own file. Before the session's first message the panel probes
each enabled server in the background and shows what it found; there, Space switches a server of
the harness's own file in that file, and turns another file's server off for the sessions of this
run. `orcli mcp list` keeps every source.

### Session workflow

Use Auto for day-to-day work. A session works in the folder it opens on; on Linux, approve the
specific SSH command when the harness shows its card. Use `orcli --placement worktree` for
changes that should live in an isolated Git worktree. Continue with `orcli -c`. If more than one session matches the project, pick it with
`/resume` in the terminal. Use `--yolo` in a disposable container or VM without host credentials.
The aliases `/clear`, `/exit`, `/sessions` and `/models` run `/new`, `/quit`, `/resume` and `/model`,
respectively.
Use `/delete` to remove the open session, or Ctrl+X on a past session in `/resume`. Both ask for
confirmation before removing the conversation and its isolated worktree.

### Pin a project's orchestration package

Set `orchestration.systems` to `true` in the daemon's `flags.json`. The
data directory shown by `orcli status` contains that file. The daemon reads
the setting when it starts.

Put `.orcli/system.json` at the root of the Git worktree. Outside Git, orcli looks in
the current folder.

```json
{
  "id": "team-workflow",
  "digest": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
}
```

Use the ID and full SHA-256 digest returned by Orcharness when you import the
declarative package, for example with
`orcli call harness_system_import '{"path":"/absolute/path/to/package"}'`.
Approve the revision for the project through Orcharness's project trust flow.
orcli sends the two values to Orcharness for new interactive and non-interactive
sessions, including when launched from a subdirectory. A harness without exact
digest support stops before the first turn. Orcharness checks the installed
revision and project trust and reports any refusal.

To select another revision, update the digest and open a fresh session (in the
terminal, use `/new`). Resuming a saved session uses the revision in its journal.
If the file is absent, session creation uses the regular harness defaults.

### Export a session to HTML

`/export --html [path]` writes a standalone HTML file you can open in a browser. The
default filename is the session ID followed by `.html`. Pass `--force` to replace an
existing file. The export includes the conversation and tool titles, which can contain
private text or paths. The file stays local and orcli provides no hosted sharing.

### Defaults and profiles

The optional `config.json` lives in [`~/.orcli`](#layout-on-a-machine). Without it, a session
opens in mode `auto`. Help and
`orcli doctor` display its path.

```json
{
  "engine": "codex",
  "mode": "auto",
  "profiles": {
    "planning": { "mode": "plan", "effort": "high", "lang": "fr" }
  }
}
```

The file and each profile can set `engine`, `model`, `effort`, `mode` and `lang`.
Select a profile with `--profile <name>` or `ORCLI_PROFILE`. A project can set its
defaults in `.orcli/config.json` at the Git worktree root, or in the current folder
outside Git. Settings follow this priority, from highest to lowest.

1. An explicit command-line option.
2. The selected profile in the user file.
3. The local project file.
4. The user file defaults.
5. The saved engine, model or effort.
6. The built-in default.

Use `orcli doctor` (or `orcli doctor --json`) to see the file that supplied each
effective setting. Invalid settings and unknown profiles report the file and key.
A project can restrict its mode to `plan`. Choosing broader access requires a
user setting or an explicit command-line option. Profiles and automatic updates
are configured by the user. Local project defaults apply to local sessions.
`ORCLI_LANG` sets the fallback language when the options and files supply none.
A resumed session keeps its engine and account.

The sidebar gauge and the bottom edge of the prompt show the remaining model
context. For example, `Context 64k / 256k · 75% left` means the last request used
64,000 tokens of a 256,000-token window. The gauge shrinks as the window fills.
Account limits are separate. On a narrow terminal the prompt label shortens
to `Context 75% left`, then `Ctx 75% left`, and disappears if there is no room.

Open `/config` and press Enter on **Composer context** to hide or show the label.
This saves `"composer_context": false` or `true` (the default) in your user
`config.json`. The sidebar gauge stays visible when the sidebar is open.
Changing models leaves the previous token count under its original model.
The new model gets a percentage after its first measurement.

The other `/config` choices set defaults for the interactive client.
`"remember_model_settings": true` stores choices by engine and model in
`last.json`. Turn it off to make changes only for the current session.
`"prefer_largest_context": true` selects the largest listed window when available
instead of the usual model default. `"auto_compact": "auto"` also accepts
`"off"`, a percentage such as `"80%"` or a token count such as `"150k"`.
Only supported defaults apply. Saved model choices take priority over these
defaults. Provider configuration files are never edited.

Omit `status_line` or set it to `[]` for the default display. A nonempty array
selects the items and their order. For example, `"status_line": ["branch", "context", "clock"]`
adds a separate copy of the context reading above the prompt, between the branch and clock.
Available items are `engine`, `model`, `effort`, `mode`, `context`, `cost`,
`branch`, `folder`, `quota` and `clock`.

### Extensions

`orcli plugin add <source>` shows what an extension holds, then asks before anything of it is kept. The source is a folder or
the address of a Git repository (`https`, `ssh`), with `--ref <branch, tag or commit>` and `--subdir <folder>` when it is not
at the root. It is loaded in the project of the current folder, in those named with `--project <folder>`, or everywhere with
`--all`. The sheet gives each MCP server with its whole command and the variables it receives: servers run with your rights,
outside the sandbox. `--yes` answers the question for a script.

`orcli plugin list` shows the installed extensions, their state and where they are loaded. `orcli plugin update <name>` reads
the source again, shows what changes and asks. `orcli plugin remove <name>` stops its servers and erases its copies, its data
and its sign-ins.

An extension may have hooks: commands it would run by itself, with your rights, outside the sandbox. None runs because it is
installed. `orcli plugin hooks <name>` shows each with its whole command, and `orcli plugin hooks <name> allow <hook>` or
`refuse <hook>` answers for one, named by the first characters of its fingerprint. A new version asks again. `--yes` allows none.

A session of the Bash harness runs them too, started by the Kernel beside it. The app that holds both passes its questions on:
`orcli` alone on a Bash daemon reaches no Kernel, so it runs none, and the thread says so where one was allowed.

The Kernel keeps them, for Bash too, once its flag is on:
`orcli call harness_flag_set '{"name":"extensions","on":true}'`, then restart the harness. See
[extensions.md](../../docs/agents/extensions.md). In a session, skills are in the `$` menu; a command, which the model is not told
of, is called with `/skill:name` at the head of the message, and the menu writes it there.

### Old local plugins

Before extensions, orcli had a format of its own: a `plugin.json` with a `name` and an optional `mcp` map, `commands/<name>.md`
and `skills/<name>/SKILL.md`. While the harness serves no extension, `orcli plugin` keeps handling it: `add` with a local
folder, `list`, `update`, `remove`. Once it does, `orcli plugin list` marks these plugins as to reinstall; they still appear
in `/` as `/team:command` and in `$` as `team:skill` until then. The harness does not read that format: move `plugin.json` to
`.claude-plugin/plugin.json` and the `mcp` map to a `.mcp.json`, then add the folder again. It takes the place of the old one.

Their servers were copied into the harness's `mcp.json` under `<plugin>-<server>` by
`orcli plugin enable-mcp <plugin> <server> --confirm` (`orcli plugin mcp <plugin> <server>` shows the declaration). They stay
there: `orcli mcp remove <plugin>-<server>` removes one.

### Notification commands and session hooks

In the user configuration, `"notify": ["/path/to/notify-json", "--quiet"]` names
a program and optional arguments. orcli starts it directly and writes one JSON
record on standard input. The record carries
`event`, `session`, `folder`, `title` and `message`. Notification events are
`turn_finished`, `turn_failed`, `permission_waiting`, `question_waiting` and
`plan_waiting`. The external command is independent of terminal bells and focus.
The title can include the first line of the prompt.

The user file can also set `"hooks": {"session_start": ["/path/to/program"], "turn_end":
["/path/to/program"]}`. `session_start` observes an opened session. `turn_end`
observes completion, failure or interruption. Hooks receive the same JSON fields
with their own event names. They have no power over turns or permissions. Commands
run from the user configuration directory, with a ten-second limit. orcli discards
their output and reports the first failure for each command in the session.
Project configuration cannot supply executable commands. Tool hooks are managed
by the harness when available.

### Updates

The `0.1.X` series skips public background checks and automatic upgrades, including
when installed from a GitHub prerelease. Run `orcli update --check` to see your
installed versions and the public update policy. `orcli status` and `orcli doctor`
also show local update information.

To change versions, follow [Install](#install) again with the tag you want.
For example, pass `--version v0.1.6` on Linux or macOS and `-Version v0.1.6`
on Windows. The installer checks the candidate CLI and its matching harness
before switching them together. It preserves your previous installation if a check fails.
For a source installation, rebuild both components from the same workspace.

During [mirror testing](docs/release-packages.md), the `stable` channel excludes
prereleases and the `latest` channel includes them. An explicit installer tag opts
into that preview alone. The client always requires its own harness tag and RPC.
The `notify`, `auto` and `disable` update policies apply to configured mirrors.
`ORCLI_DISABLE_AUTOUPDATE=1` disables background checks.

### When an engine cannot be used

`orcli doctor` reads, in one go, the harness (version, sandbox, RPC protocol) and each engine it
announces: whether it is enabled, its account, the sign-in of its own CLI when the harness sees one,
its program, its provider instances and its models. Each engine ends with a verdict: usable, or the
first check that fails and what to do. What the harness says is shown as received; `--json` gives
every raw answer. `/doctor` (`/diagnostic`) gives the same report from inside a session.

One harness holds a data folder. On Linux and macOS every orcli on it (sessions in several
terminals, `-p`, `status`, `call`, `doctor`) shares one daemon, reached on `<data>/orcharness-kerneld.sock`
and started in the background by the first command that finds none. Closing orcli leaves it
running with its agents; a daemon of another harness package than the active one is replaced at the
next start unless it is at work, and `orcli call server_shutdown` stops it. A `-p` run that
started the daemon and then failed (an unknown engine, a model refused) stops it. On Windows each command
starts its own `--stdio` daemon, so one at a time per data folder.

`--debug` (or `ORCLI_DEBUG=1`), on any command, appends every line exchanged with the daemon to
`<orcli folder>/debug.log`, one JSON object per line: its time (`t`, milliseconds), its direction
(`dir`: `out` or `in`), the line itself (`line`) and, for an answer, how long its call took (`ms`).
API keys, sign-in codes and tokens are replaced by `***`; prompts, answers, file contents and account
emails are not, so read the file before sharing it. Past 5 MB it starts again and the previous one is
kept as `debug.log.1`.

The interface follows [DESIGN.md](DESIGN.md); the opening screen shows Bloub ([jeremy-prt/bloub](https://github.com/jeremy-prt/bloub), MIT) from `assets/bloub.bin`, made by `tools/bloub/render.ts`.

## Install

Choose a published [Orcharness prerelease](https://github.com/makescape/orcharness/releases).
Use the scripts attached to that tag and pass the same tag to the installer.
The [quick start](#quick-start) uses `v0.1.6`. A clean machine needs no
configuration or mirror. GitHub's stable release shortcut is unavailable for previews.

To keep a separate installation and leave PATH unchanged, run the following
in the folder containing the downloaded scripts.

```sh
export ORCLI_HOME="$HOME/.orcli-preview"
bash ./install.sh --version v0.1.6 --no-link
"$ORCLI_HOME/bin/orcli" --version
```

On Windows x64, run the equivalent from PowerShell.

```powershell
$env:ORCLI_HOME = Join-Path $env:LOCALAPPDATA 'orcli-preview'
.\install.cmd -Version v0.1.6 -NoPath
& "$env:ORCLI_HOME\bin\orcli.exe" --version
```

Keep `ORCLI_HOME` set when using a separate installation.

Both installers check the orcli archive against `SHA256SUMS`. The client checks
the manifest, target, file hashes and protocol before activating the host.
Verify the selected binary and host with `orcli --version` and `orcli status`.
Use `orcli doctor` to check engine access.

## Current limits

- Packages are checked with SHA-256. A retained harness package can be selected manually in `harness/current`.
- Direct file attachments are limited to images. Use `-i` in print mode or paste an image in a session.
- A data compatibility floor that refuses a harness older than the data.

## Install from local checkouts

Run these commands from `clients/orcli` in the Orcharness workspace.
The source installers read the host and contract at `../..` by default.
They use the executable paths reported by Cargo, including when you set
`CARGO_TARGET_DIR` or configure a target directory in Cargo.
Use a dedicated home for the preview. Both installers keep older packages
for rollback, and check the RPC protocol before activating a new host.
With `-SkipHarness` or `--skip-harness`, an incompatible active host blocks the update.

On Windows, in PowerShell, choose a new directory and leave PATH unchanged.

```powershell
$env:ORCLI_HOME = Join-Path $env:TEMP ("orcli-" + [guid]::NewGuid())
.\scripts\install.cmd -OrcliHome $env:ORCLI_HOME -NoPath
& "$env:ORCLI_HOME\bin\orcli.exe" --version
```

On Linux and macOS, with Rust and Bun installed, build Kernel and the client
from the workspace. The first command builds the optional Claude bridge.

```sh
(cd ../../kernel/claude-sdk && bun install --frozen-lockfile && bun run build)
scripts/install.sh
```

This uses the default `<home>` and links `~/.local/bin/orcli` to the app (the
script says what to add to the shell's profile when that folder is not in PATH). `--harness <dir>`,
`--home <dir>`, `--debug`, `--skip-harness` and `--no-link` match the Windows options, the protocol check and
the refusal of `--skip-harness` across a protocol change included.

The Claude SDK bridge is optional for both source installers. Without a bridge
manifest, Kernel installs and Claude remains unavailable. If a manifest exists
in `kernel/claude-sdk/dist`, the workspace version, native target, executable name
and checksums must match. A mismatch keeps the installed pair intact. Run
`bun run build` in `kernel/claude-sdk` and retry. A CLI-only install skips this check.

On Linux and macOS, `scripts/install.sh --bash` builds a standalone Bash binary. Use the explicit path
printed by the installer to run that build when an official package is installed alongside it.

```
scripts/uninstall.sh [--home <dir>] [--purge]
```

Removes the app, the harness packages and the `~/.local/bin/orcli` link (only when it still points at this
installation). The data (`data/`, `history.jsonl`, `last.json`) stays for a later install; `--purge` deletes the
whole `<home>`. Linux and macOS only: on Windows, delete `%LOCALAPPDATA%\orcli` and its `bin\` from the
user's PATH by hand. The local installation scripts and the Unix uninstaller use English
by default. Set `ORCLI_LANG=fr` to read their messages and help in French.

Pasting into the input: a path or `file://` URL of an image (png, jpg, gif, webp) becomes
`[Image #N]` and the image is sent with the message, in its `images` (at most 10, 3.75 MB each; the harness
checks the rest; Codex, Claude Code and an ACP agent that announces image prompts take them, OpenCode
2.2.6 among them; a message the harness refuses comes back to the input with its images); any other
file reference is written as a plain path. A placeholder is one block: Backspace removes it whole, and a click selects it so that
Backspace or typed text replaces it. As in OpenCode, dragging selects text in the input or the
conversation and copies it to the clipboard; the wheel scrolls the conversation. Hold shift for the
terminal's own selection.

## Development

```
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo clippy --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo clippy --target aarch64-apple-darwin --all-targets -- -D warnings
```

Run these checks locally before merging. Cross-checks compile for other targets.
The [native workflow](../../.github/workflows/native-release.yml) tests packaged
binaries on selected draft pull requests, manual runs and `v0.1.*` tags.
See [native release checks](docs/native-release-ci.md).

`src/tui` holds the interface: `app` (state and what changes it), `view` (the screen), `transcript`,
`editor`, `dialog`. The screen is tested on ratatui's `TestBackend`; nine ignored tests go through a real
daemon (eight in `src/tui/mod.rs` run real turns, one in `src/daemon.rs` shares a daemon between two
commands; see their comments). Run them after a change to how orcli talks to the harness.

The only local Rust dependency is [orcharness-rpc](../../rpc).
The workspace lockfile pins third-party dependencies.

## License

Apache-2.0 (`LICENSE`), as the orcharness-kernel harness.
