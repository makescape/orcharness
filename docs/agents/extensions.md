# Extensions

Packages of skills, commands and MCP servers by somebody else, which the user reads before anything of them is kept. Flag
`extensions`, experimental, **off by default**. The owner is `harness/extensions/` in `orcharness-kernel-core`; the calls are
in `rpc/src/extensions.rs`.

```
 repository or folder ── harness_extension_review ──> extensions/review/{id}   an hour, nothing started
                                                             │
        the user reads the sheet, then harness_extension_install {reviewId, digest}
                                                             v
                         index.json  <── confirmed ──  extensions/copies/{id}/{digest}   read-only
                              │
     before every message: scope, then every byte of the copy against the digest
                              │                                   │
                              v                                   v differs
          Kernel: skills, commands, servers              suspended, said in the thread
          Bash: the same, through the client (gateway op `skills`)
          Kernel: its hooks, each one the user allowed (`harness_extension_hook`)
```

An extension adds to three lists, under names of its own. It changes no card, mode or permission rule, and its author's words
appear in none of them. Its [hooks](#hooks) are commands that run by themselves: none does because it is installed.

## What is read

Two layouts: [Agent Plugins](https://agent-plugins.org/specification) 1.0.0 and 1.1.0 (`plugin.json` with its `$schema`,
`skills/`, `mcp.json`) and Claude Code's (`.claude-plugin/plugin.json`, optional, `skills/`, `commands/*.md`, `.mcp.json`,
`hooks/hooks.json`). A package that has both is Agent Plugins, and its commands and its hooks are those of the second.

- **A repository** over `https` or `ssh`, never another transport, in a bare repository of its own: `git ls-tree`, then
  `git cat-file`. Nothing is checked out, so no filter, hook, attribute or submodule runs. An address with a password is refused.
  120 s and 64 MiB at most: a large catalogue is downloaded whole before its folder is read.
- **A folder** of this machine, without following a link.
- **Bounds**: 512 files, 1 MiB each, 8 MiB in all, 12 levels. A link, a submodule or a Git LFS pointer refuses the package, a
  link that stays inside it included.

What is not loaded is listed with its reason, never dropped: agents, `bin/`, output styles, language servers, a
component the manifest puts elsewhere than in its default place, what asks for `userConfig`, a command that takes `$1`,
`$ARGUMENTS[0]` or runs `` !`command` ``, a server whose path leaves the package.

**Names.** `{extension}-{name}` for skills and commands, `ext_{extension}_{name}` for servers. What the user or a project they
trust already names wins, for a command as for a skill, in a session as in the list. While the flag is on, a project cannot
declare a server whose name starts with `ext_`.

**`$ARGUMENTS`** takes what the user typed after `/skill:name`. The text given to the model ends at 256 KiB, and is not made past
them, however many times it asks for those words.

## The digest

It covers every path, every byte and the right to run. Windows keeps no such right beside a file: there, no file of a commit has
it, so that the copy is the one that was read. It does **not** cover what a server fetches when it starts (`npx`,
`uvx`), a container image, a remote service, nor what it writes in its data folder: the sheet says so for each server
(`unpinned`).

## Servers

They run with the user's rights, **outside the sandbox**, like any MCP server of the user's own. The sheet shows the whole
command; installing accepts it, and no other card is shown when it starts. The model's calls go through the usual rules.

- They start from the copy, never from the project's folder: a `server.js` of a cloned repository cannot take the place of
  the extension's.
- Their environment is emptied, but for `PATH`, `HOME`, `TMPDIR`, the language, and what the declaration names. The sheet names
  those variables, never a value. `PLUGIN_ROOT` and `PLUGIN_DATA`, and their `CLAUDE_` forms, name the copy and
  `<data>/extension-data/{id}`.
- Sign-ins are the extension's own (`credential_scope`), and are erased with it.
  `signedIn` of a server says whether one is kept on this machine; the service is not asked, so a sign-in it has since
  revoked still reads as kept until a call fails.
- The copy is checked once more before a server starts, and the list held until its process is there, not until it answers: once an
  extension is turned off, removed, suspended or kept to other projects, none starts, in a session of the Kernel or of Bash. One
  that runs goes on until the next message.
- A removal ends them for the sessions already open. One that has not ended after 6 s fails it (`extension_failed`), with nothing
  erased, and it goes on when asked again. Installed again, even from the same files, the extension has them back at the
  next message; one the user turned off in a session stays off there.

## Hooks

A hook is a command its author wants run at an event, on the host, with the user's rights, **outside the sandbox**. Installing
the extension runs none. The sheet lists each one (`contents.hooks`) with its event, its whole command and its fingerprint, and
the user answers for one at a time (`harness_extension_hook`, `allow` or `refuse`): there is no answer for all of them.

```
 hooks/hooks.json of the accepted copy ──> one line per hook, `undecided`
                                                │ harness_extension_hook {digest, allow | refuse}
                                                v
              index.json, entry `hooks`  ── told to the journal before it is written
                                                │
 at each event: active, in scope, no rule against it, not offline
                copy read whole, fingerprint computed again ── not the one allowed ──> does not run
                                                │
                                                v
              one process, in the copy, stopped at its timeout, with the turn, or with the extension
```

**The fingerprint** covers the event, the matcher, the command, its arguments, its timeout, and the digest of the whole copy.
A script that changes under the same command line is another hook, and so is one that is untouched in a version where another
file changed: what a hook starts may read any of them. Each new version asks again, and says what had been answered for the same
command (`before`). The thread says once that hooks the user had allowed no longer run (`extension.hooks`): `count` to look at
again, the same command or another one that may stand for it, and `gone` for those the version has nothing for. With nothing left
to decide, only the sessions that had them are told. A version has one notice in a session. The same files installed again keep the answers; removed then installed, they
have none.

**What proves an answer after a restart** is what proves the list ([below](#files-and-what-a-crash-leaves)): it is in the entry of
the extension, so an answer written in `index.json` from outside suspends every extension, and the answers the journal last
confirmed come back with the installation. A changed copy suspends its extension, hooks included, in the middle of a turn too.

**What runs** ([context-hooks.md](context-hooks.md) has the events and the answers of a hook):

| | A hook of the user | A hook of an extension |
|---|---|---|
| Works in | the daemon's folder, or that of `hooks.json` for a tool | the accepted copy, never the project |
| Variables | the daemon's, or few of them for a tool | those of a [server](#servers) |
| What it reads | the message as written | known secrets and token formats masked |
| Shell | `sh` | `sh`, as Claude Code; none with `args` |
| Time | 10 s, 60 s at most | 10 s; 30 s for all of a message, 5 s for all of a tool event |
| Processes it leaves | live on after a message | ended with it (Unix) |

They run after the user's, by the name of their extension, then in their order. Their context is given to the model between two
lines that name the extension. A guard may refuse a call, under the name of its extension; it grants none.

| What happens to a hook | What follows |
|---|---|
| It does not answer | its process group is stopped at its timeout; the message or the call goes on, and the thread says so |
| It fails, or prints more than 64 KiB | the same: a guard that fails refuses nothing, as in Claude Code |
| The turn is stopped | it is stopped with it, and those after it do not start |
| The user refuses it, turns the extension off or removes it | it is stopped before the call answers. One that has not ended after 2 s fails the call (`extension_failed`): the answer is kept, a removal erases nothing yet, and both go on when asked again |
| Its time is over before it starts, the list being held or the copy long to read | it does not start, and the thread says so |
| The harness is killed | what it started goes on until its own end: nothing here can stop it. Killed during a removal, the next opening ends that removal without knowing of the hook, which may write in its folder still. A limit accepted as it is |
| The rules of an organization have `hostCommands: false` | none runs, the thread says so at each message, and none can be allowed (`blocked`) |
| The session is [offline](offline-sessions.md) | none runs, said at its first message: it would be a way out |

macOS reads a program it never saw before it starts it, and each accepted version is a new one: the first start of a script takes
0.3 s as a rule, and took 2.5 s on a busy machine. `sh script.sh` does not pay it. Hence 5 s for a tool event, where a hook of the
user has 2 s.

The list is held from the last look at the answer and at the projects to the start of the process. A refusal is written before it,
and nothing starts, or after it, and it finds what to stop. A hook that has not started when the extension is kept to other
projects does not start. All the hooks of an event share its time: waiting for the list and starting are part of it.

A process that leaves its group (`setsid`) is not found again. On Windows, only the hook itself is stopped, not what it started, and
a hook runs only when it has `args`: a line is written for a shell that is not there.

**What leaves a hook out**, with its reason in the sheet: an event other than `SessionStart`, `UserPromptSubmit`, `PreToolUse` and
`PostToolUse`; a matcher that is a regular expression, or that names neither `Bash` (a command of the host) nor `run_code` (a
cell); a type other than `command`; a field that would change when or how it runs (`if`, `async`, `once`, `onFailure: block`, and `shell`,
`bash` included: `/bin/sh` is another shell on most Linux machines); a folder of the extension named within or after `$(…)`, a
backquote, `${…:-…}`, `<<` or a comment, where the quotes around it are not known and its path may be cut at a space; a path that
leaves the copy; a value only Claude Code gives (`CLAUDE_PROJECT_DIR`). `resume`, `clear` and
`compact` never fire a `SessionStart` here. The `hooks.json` of Agent Plugins is not read: its commands get and answer a form of
their own ([§7.3](https://agent-plugins.org/specification)), and a client must serve `Stop` too.

A path handed to a second shell (`sh -c '${CLAUDE_PLUGIN_ROOT}/run'`) is cut there if it holds a space, as the data folder of macOS
does: the hook fails, and the thread says so.

A hook that looks for files of the project in its working folder finds none: the project's folder is `cwd` in what it reads.

**A session of Bash** runs the same ones, which the Kernel starts for it. See [below](#hooks-in-a-session-of-bash).

The command line's single turns and the bench run none, as they start none of its servers.

## Files, and what a crash leaves

`<data>/extensions/` holds `index.json`, its lock, `copies/` and `review/`. A write journals its intent (`extension.index`,
`intended`), renames the new file in place, then confirms. Killed in between, either file is one the Kernel wrote: the one before
is taken only if the journal had it before that write, since the write that puts right a changed index names the changed one.

The index is read up to 32 MiB. An installation or a choice of projects that would make it longer than 1 MiB is refused
(`extension_refused`) before anything is written; one an older version wrote past that is still read, and may be made shorter.

| Found at the next launch | What happens |
|---|---|
| A copy with no entry, a part of one | erased |
| An entry `removing` | the removal goes on |
| An index the journal does not know | the last confirmed one is read in its place, every extension suspended; stopped before that is written, it is done again |
| A copy that differs from its digest | that extension is suspended; installing it again brings it back |

A removal marks the entry, ends the servers (a call in progress fails) and the hooks, waits until they are gone, erases the sign-ins, the copies and the data, then the
entry. What a server wrote elsewhere on the machine is not known here.

**Going back**: turn the flag off, and nothing is loaded; the copies stay. A Kernel older than this one refuses a factory reset
while `extensions/` or `extension-data/` is there, since it does not know them.

## Bash

It keeps nothing and reads no index. Before each turn it asks the Kernel, through the client (`mcpRequest`, op `skills`), what
the session may have; it copies each file itself once its digest is right, for the turn, then erases it. Servers come by the
relay it already used for the user's ([mcp-servers.md](mcp-servers.md)). Without a Kernel, or with an older one, a session has
the user's own skills. A skill or a command whose file changed since the Kernel answered is not loaded, and the thread says so
(`extension.suspended`). See [PRD 10](../../bash/docs/prd/10-skills-of-others.md).

A Bash session gets a skill's folder alone. A skill that names another file of the extension is therefore the Kernel's only
(`notWithBash` in the sheet).

### Hooks in a session of Bash

**The Kernel starts them**, never Bash: it has the answers of the user, the lock of the list, the accepted copy and the register of
what runs. A second reader of `index.json` in Bash would be a second lock to keep right, and a hook it started would escape a
refusal, a removal or a switch given to the Kernel. Bash says what happens; the Kernel runs what is due and answers.

```
 process of the turn        daemon of Bash              client             Kernel beside it
                                 │
 before the message              ├─ hooks ───────────────>│── gateway ───>│ what is there? starts nothing
                                 ├─ hooksRun (message) ──>│──────────────>│ SessionStart, UserPromptSubmit
                                 │<──────── context, and what the thread is told ────┤
 each `bash` call                │                        │               │
   ├─ socket of the hooks ──────>├─ hooksRun (before) ───>│──────────────>│ PreToolUse ── refused: not run
   │  the command, in its sandbox│                        │               │
   └─ socket of the hooks ──────>├─ hooksRun (after) ────>│──────────────>│ PostToolUse
```

The way is the one of its MCP servers: `mcpRequest` to the client that called `harness_mcp_serve`, `harness_mcp_gateway` at the
Kernel (`kernel/host/src/mcp_gateway.rs`). The client passes it on as it is. The process of the turn asks on a socket of its own,
which no command of the sandbox reaches: a command that could name an event would start the hook with what it likes. Every engine
runs its commands through one function (`Harness::command`), sub-agents and Code Mode included, so there is one place to ask from.

The answer holds what the other harness keeps in its journal, and the line of the thread when there is one, written by the Kernel:
the notices are the same under both. A socket is opened only when a loaded extension has a hook for the commands, allowed or not
yet: an answer the user gives during a turn holds from its next command on. An extension installed, turned on or given to the
project during a turn is heard from the next message, as its skills are; from the next command, when another one had already
opened the socket of that turn.

**Both points, or none.** With the first alone, a guard the user allowed would be silent.

Each `hooksRun` carries a `call` object with the event's `id` and the `policyDigest` of the rules that admitted the turn.
Explicit `null` means the turn had no policy. The receiving Kernel checks the digest and its current policy file before
starting any hook, even after a reconnect or a failed probe. A mismatch starts nothing. A stop names the same call.

| What happens | What follows |
|---|---|
| No client holds the Kernel, it is stopped, restarts or does not answer | the message or the command goes on, and the thread says that the hooks did not run: see below |
| It comes back during the turn | the next command asks it, once a hook was known to be allowed for the session or its project. Otherwise the next message does: each command would wait for a Kernel that may not come back, for hooks nobody heard of |
| An older Kernel | it refuses the first question or, if it only knows string call IDs, refuses the bound call before running any hook |
| An older client | the sheet still says that they do not run with Bash; they do, once allowed |
| An older Bash | one without `extensionHooksProtocol` asks nothing. A string call ID alone can still cancel a hook but cannot start one |
| Two clients | the last one that called `harness_mcp_serve` is asked, alone. Each event has a number the Kernel takes once, and never forgets while its hooks run. Of those that ended, or were stopped before they came, it keeps the latest 512: Bash sends none twice, but one that 512 others overtake after its stop would start. A stop goes to the client that has the event, whoever serves since |
| The client leaves while a hook runs | an answer it gave before it left counts, a refusal first. Otherwise the Kernel stops the hook with the connection. It is not asked again of another one: it may have done its work |
| The turn is stopped | the Kernel is told, stops the hook, and the command does not run, even when its guard answered at that very moment. The thread says that it was interrupted, not refused. Told before the event itself, it starts nothing |
| The turn cannot start: its message or its admission was not written | no hook runs. Sent again, the message would have what they do done twice |
| Time | that of the Kernel: 30 s for all the hooks of a message, 5 s for all those of a command. Reading the list and the copies counts in it. Bash waits 2 s more for the answer, then has it stopped: that is a hook that did not answer, not a turn that was stopped. It waits 5 s to know which there are |
| A client stays there and no longer reads | nobody waits for it: what is said to it is kept, in order, and written by a thread of its own (`bash/src/daemon/outbox.rs`). A hook asked of it has the time above, then its command goes on. Past 64 MiB of events unread, or 500 ms without a byte taken on a socket, the client is left |
| `orcharness-bash run`, the bench | none runs, as in the single turns of the Kernel's command line |
| `hostCommands: false`, an extension off, suspended, removed, altered, kept to other projects, an offline session | the Kernel's own refusals: it is the same code |

**A guard that cannot be asked lets the command go on**, and the thread says so. It is what a guard that fails does under the Kernel,
and in Claude Code. A guard is a rule its user gave, not the wall: the sandbox and the cards are, and they stay. To block would
stop every command of every session while the Kernel restarts, without a word from the guard. It is said at each message and, once
a turn, for its commands; the journal has each one. It is said when the Kernel last answered that a hook was allowed for the session,
or for the latest one of the same project (`extension.hooks_allowed`). When it never answered, a Kernel that is there and fails is
said once for the session: a guard may wait behind it. Without a client that reaches one, nobody was promised anything.

**News** of the hooks that no longer run (`extension.hooks`) are given until Bash kept them: its next question names the
last answer it kept (`heard`). What came too late, or was read under other rules, is given again. A hook allowed during a turn
counts as soon as it ran, under the Kernel too. Bash hears only about hooks that can run there. The Kernel keeps
them past a close, since the session can be resumed, for at most the last 512 sessions queried. The first turn of a new
session with the same task ID starts fresh, and Bash forgets its answer on deletion.

**What they read.** `UserPromptSubmit` gets the message as the thread keeps it, as under the Kernel: with the list of the files
joined to it, without what is added for the model alone nor the text of a skill it calls. `PostToolUse` gets a `status`:
`completed`, `failed`, or `background` for a command that still runs when its tool returns. Nobody tells it later how that one
ended. Under the Kernel it reads how the cell ended: a command the cell left in the background is not told of either.

**A refused command** is told to the model in the words of the Kernel, and to the thread with the status `denied` and the reason.

**Which commands.** Under the Kernel a `PreToolUse` hook reads a cell (`run_code`) and a command of the host (`Bash`). A session of
Bash has no cell: all it does goes through `bash`, whose command the hook reads under the name `Bash`.

| Under Bash | A hook reads it | Under the Kernel |
|---|---|---|
| Reading, searching, writing, Git, tests | yes: they are commands | yes, in the text of the cell |
| `mcp call …`, `put`, `remember` | yes: they are commands | MCP: in the text of the cell |
| A command of a sub-agent, of the engine or of `delegate` | yes: it may write | no: its cells only read |
| A command of a Code Mode program | yes, each | the cell |
| `view_media`, the start of a sub-agent, a web search of the engine | no | no |
| A message sent while a turn works | no | no |
| A hook whose matcher names `run_code` alone | never: said in the sheet (`notWithBash`) | yes |

The user's own `hooks.json` ([context-hooks.md](context-hooks.md)) stays with the Kernel's sessions.

## Cost

Every copy is read again before each message, for the servers then for the skills. Measured on 30/12/2026, release build, Apple
silicon, extensions of 40 files and 100 KiB, for one of the two readings:

| Extensions | 1 | 8 | 32 (the most) |
|---|---|---|---|
| Time | 3.2 ms | 19.8 ms | 78.5 ms |

Each tool event reads the list, then the copies of the extensions with a hook the user allowed, and once more before one starts.
Measured on 31/12/2026 on the same machine, for one guard before one call and an extension of that size: 0.01 ms without an
extension, 0.1 ms with a hook nobody allowed, 21 ms with one that does nothing, its process included.

`cargo test --release -p orcharness-kernel-core --lib -- --ignored --nocapture extensions` plays it again.

In a session of Bash, what each command waits for, from the call of the tool to its answer: real programs of a release package, a
scripted engine, 30 commands `true` a case, three rounds, 31/12/2026, same machine. The time without a hook moves by itself between 31
and 50 ms, so the differences are rounded.

| | Questions a command | Median added | Worst command, all included |
|---|---|---|---|
| No extension, or one without a hook | 0 | 0 | 61 ms |
| A guard nobody allowed yet | 2 | none seen | 66 ms |
| An allowed guard | 2 | 15 to 20 ms | 83 ms |
| An allowed guard and a `PostToolUse` hook | 2 | 30 to 35 ms | 111 ms |

## What public extensions become

Twenty public packages read on 30/12/2026 with this reader, none installed nor run: twelve taken at regular intervals in
Anthropic's catalogue by name, four in the same way in OpenAI's, four of the Agent Plugins layout. "Useful" is a judgement on
the sheet, not a trial.

| | Packages |
|---|---|
| Useful as they are, without npm packages to install, `userConfig` or a hook | 10 |
| Loaded without an important part: values of `userConfig`, npm packages, a server declared in the manifest, a connector | 4 |
| Loaded, of no use: the point is a hook, or a server with `headersHelper` | 2 |
| Refused: nothing to load (3), a link among its test files (1) | 4 |

Six of the ten hold at least one skill for the Kernel only. Three manifests of the twenty declare their servers inline; two of
them also have an `mcp.json`, which is read.

`ORCHARNESS_EXTENSIONS_LIST=list.json cargo test -p orcharness-kernel-core --lib -- --ignored --nocapture the_public_extensions`
reads a list of your own.

## Not here

Agents, `bin/`, a catalogue, automatic updates, a
signature of the author. An extension is updated when the user asks: its source is read again, and the sheet shows first what
changes.
