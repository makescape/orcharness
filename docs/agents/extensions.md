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
```

An extension adds to three lists, under names of its own. It changes no card, mode or permission rule, and its author's words
appear in none of them.

## What is read

Two layouts: [Agent Plugins](https://agent-plugins.org/specification) 1.0.0 and 1.1.0 (`plugin.json` with its `$schema`,
`skills/`, `mcp.json`) and Claude Code's (`.claude-plugin/plugin.json`, optional, `skills/`, `commands/*.md`, `.mcp.json`). A
package that has both is Agent Plugins, and its commands are those of the second.

- **A repository** over `https` or `ssh`, never another transport, in a bare repository of its own: `git ls-tree`, then
  `git cat-file`. Nothing is checked out, so no filter, hook, attribute or submodule runs. An address with a password is refused.
  120 s and 64 MiB at most: a large catalogue is downloaded whole before its folder is read.
- **A folder** of this machine, without following a link.
- **Bounds**: 512 files, 1 MiB each, 8 MiB in all, 12 levels. A link, a submodule or a Git LFS pointer refuses the package, a
  link that stays inside it included.

What is not loaded is listed with its reason, never dropped: agents, hooks, `bin/`, output styles, language servers, a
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
- The copy is checked once more before a server starts.
- A removal ends them for the sessions already open. Installed again, even from the same files, the extension has them back at the
  next message; one the user turned off in a session stays off there.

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

A removal marks the entry, ends the servers (a call in progress fails), erases the sign-ins, the copies and the data, then the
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

## Cost

Every copy is read again before each message, for the servers then for the skills. Measured on 30/12/2026, release build, Apple
silicon, extensions of 40 files and 100 KiB, for one of the two readings:

| Extensions | 1 | 8 | 32 (the most) |
|---|---|---|---|
| Time | 3.2 ms | 19.8 ms | 78.5 ms |

`cargo test --release -p orcharness-kernel-core --lib -- --ignored --nocapture extensions` plays it again.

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

Hooks of an extension: each would run a command at every event, without a card. Agents, `bin/`, a catalogue, automatic updates, a
signature of the author. An extension is updated when the user asks: its source is read again, and the sheet shows first what
changes.
