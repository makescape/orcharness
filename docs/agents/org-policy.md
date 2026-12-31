# Rules of an organization and audit log

An administrator can put one file on a machine to say what Orcharness may do there, and ask for a log of what it did. Without
the file nothing changes: no rule, no log, no other behaviour.

| System | File |
|---|---|
| macOS | `/Library/Application Support/Inser/policy.json` |
| Linux | `/etc/inser/policy.json` |
| Windows | not read yet |

The file and every folder above it must belong to `root`, be no link, and be writable by nobody else; 64 KiB at most. No
variable, flag, option or request moves that path. Inser reads the same file (`rpc/policy/cases.json` is the shared table of
cases, checked by both engines).

```json
{
  "schema": 1,
  "organization": "Example",
  "engines": ["claude", "codex"],
  "maxMode": "auto",
  "network": "registries",
  "hostCommands": false,
  "mcp": {
    "issues": { "command": ["/opt/example/issues-mcp", "--read-only"], "environment": { "HOME": "/var/empty" } }
  },
  "remote": "off",
  "updates": "off",
  "audit": { "retentionDays": 365 }
}
```

A key left out is free. A key that is there is a lock: nobody widens it from a window, a card or a command line.

| Key | What it says |
|---|---|
| `schema`, `organization` | Required: `1`, and the name the refusals carry |
| `engines` | Among `claude`, `codex`, `grok`, `opencode` (their own login), `claude:api`, `claude:openrouter`. Every other engine, connection or ACP agent is refused, one that does not say how it is paid included |
| `maxMode` | `plan`, `auto` or `full`. Under `plan` and `auto`, nothing runs without the sandbox: `sandbox=none`, `host`, `docker`, `container` and `engine.sandbox=off` are refused |
| `network` | `cards` (as usual), `registries` (the public package registries on port 443, nothing else, no card), `none` |
| `hostCommands` | `false`: no command outside the sandbox, no Docker, no hook of the user nor of an extension |
| `mcp` | The only servers allowed, each as described here |
| `remote`, `updates` | `off`. Applied by Inser alone |
| `audit` | A log kept `retentionDays` days, 30 to 1095, 365 when left out |

A file that contradicts itself is refused whole: `hostCommands: false` or a narrower `network` needs `maxMode` at `plan` or
`auto`; a narrower `network` also needs `hostCommands: false`, `mcp`, and `engines` without `grok` nor `opencode`, which have a
network of their own. An unknown key is refused too: a rule this version would silently not apply.

`orcli policy check` reads the file of the machine, `orcli policy check draft.json` a draft of it. Both name the key at fault.

## When it is checked

The rules are read once, when the engine starts. The file is read again at each start of a turn: changed since, gone or
appeared, the turn is refused with `policy:changed` until the engine restarts. A turn that runs ends under the rules it began
with.

- **Before a message is kept.** The host (`kernel/host/src/org.rs`) and the Bash daemon (`Daemon::admit`) check first. A refusal
  writes no turn and leaves the `idempotencyKey` free.
- **Before an engine is asked about itself.** `harness_account` and `harness_models` start the program of an engine to read them.
  They refuse first for one the rules leave out, on every connection it has, and for all of them while the rules have changed
  since the opening or cannot be used: no process starts.
- **On what really runs.** The Kernel checks again at the head of `run_turn_inner`, on its connected engine
  (`Engine::connection`), whoever started the turn: client, command line, goal, wake. The process of a Bash turn checks its own
  command line (`Org::check_run`), so `orcharness-bash run` by hand is held too, and refuses to run under other rules than its
  daemon's.
- **On every other request to a model**: sub-agents (before their program starts, then once connected), reviews, compactions,
  side questions, rewritten texts, titles, and searches on a borrowed login.
- **On every way out**: the proxy, `web.fetch`, `web.search`, `secret.call`, `command.once`, `command.docker`, hooks. The rule comes
  before a card, before a grant and before the judgement of Claude Code's auto mode.

Every refusal is a text that starts with `policy:{key}: `. Besides the keys above, `{key}` is `invalid` (the file cannot be used:
no turn starts, threads stay readable), `changed` or `audit`.

A session left in a mode above the rule stays readable; its turns are refused until another mode is chosen.

## MCP servers

`mcp` is a list of what is allowed, not of what is installed. A server starts when it is declared as usual (the user's
`mcp.json`, a project, an extension, `--mcp`, a client) **and** the rules describe its name. What then starts is the rules'
description, whatever was declared: their command or address, their variables and no other. Its environment is empty beside
them, `PATH` and `HOME` included, which some servers need: write them in `environment`. The program must belong to `root` as the
file does. Every other server is left out, with its reason in `mcp.servers`; a server a client holds (Inser's browser) and one of
an [extension](extensions.md) (`ext_…`) included.

In Bash, the servers come from the Kernel beside it, which adds `policyDigest` to what it lists. Bash takes none from a Kernel
under other rules than its own.

Notes ([memory](memory.md)) ask no model and leave the machine by no other way than a turn: no rule is about them. The skills of
an extension are text the user read and installed; its servers fall under `mcp`.

Claude Code has a managed file of its own, `managed-mcp.json`. On a machine that has it, Claude Code quits as soon as it is given
`--strict-mcp-config`, which every session here gives it. The turn then fails with a message that names the file. Orcharness
never writes it. Use `mcp` here instead.

## The audit log

With `audit`, each engine writes `{data}/audit/YYYY-MM-DD.jsonl` (UTC), readable by the user alone:

```json
{"seq":12,"tsMs":1798624800000,"machine":"…","user":"…","actor":"user","event":"exit","session":"desk-1","turn":3,
 "project":"site","detail":{"kind":"net.connect","host":"registry.npmjs.org","decision":"allow","by":"registry"},
 "policy":"<sha256 of the rules>","prev":"<hash of the line before>","hash":"<sha256 of this line without its hash>"}
```

`machine` is a number drawn at random with the first line, `user` the name of the system account. `actor` is `user`, `device`, `mcp` or `schedule`, as the client said it.
What a session goes through for a message, before its turn (created, opened again, another mode or engine), has the actor of that
message.

| Event | `detail` |
|---|---|
| `rules` | `state`, once at each opening |
| `session.created`, `session.reopened`, `session.closed`, `session.deleted` | |
| `turn.requested`, `turn.refused`, `turn.started` | `engine`, `connection` (`account`, `api`, `openrouter`, `other`), `mode`; `key` of a refusal |
| `turn.finished` | `outcome`; `reason` of one that failed |
| `mode.changed`, `engine.changed` | `from`, `to`; `engine` |
| `card.decided` | `kind`, then `host`, `server`, `tool` or `program`; `decision`, `by`, `scope` |
| `exit` | The same, for a way out as it is taken or refused. `by` is who decided: a person (`human`), the judgement of the engine (`engine`), these rules (`organization`), what is always open (`registry`), what was set or answered before (`policy`, `grant`, `permission`…), or no one in time (`nobody`, `timeout`, `client`, `harness`) |
| `agent.started`, `request` | `engine`; `kind` of a request that is no turn (title, side question, rewrite, review, compaction, search) |
| `update.checked`, `update.installed`, `access.opened`, `access.closed`, `access.invited`, `access.revoked`, `link.shared`, `log.exported` | `version`, `lines`. What a client did by itself, as it said it |
| `recovery`, `purge` | `reason`; `files`, `until`, `hash` |

**A card and the way out it opens are two facts.** `card.decided` is the answer of a person, `exit` what left or was refused. Each
connection has its own `exit`, after its card when it had one: one answer may serve several connections, or come once the command
that asked has ended. So it is of everything a Bash session does. In the Kernel, a page, a command or an MCP call that a card
decided has `card.decided` alone, unless the answer came too late: then `card.decided` has what the person said, and `exit` the
refusal, by the `harness`. Such an answer opens nothing, then or later.

`connection` of a Bash turn is the login its engine is started on. Under `engines`, the process of the turn then checks the one the
engine says it uses, and refuses another.

A line takes names, numbers and yes or no, by its type (`shared/audit.rs`): no message, title, argument, output, whole path,
address or token has a way in, and a name with other characters than one is written `other`. `project` is the last folder's name.

- **An authorization is written before its effect.** When the line cannot be written, the action does not happen, the turn ends
  with `policy:audit`, and no other starts until it can. Refusals and ends are written as well as they can be.
- The log closes at 1 GiB, and `harness_policy` says `nearlyFull` from 80 %.
- A day past `retentionDays` is purged whole. The purge keeps the hash of the last line it took, so the chain still holds.
- An engine that opens looks for the turns the log tells the start of and not the end, in its last 4 MiB, whatever the days they
  cover. Each one no process runs gets a `recovery` with the reason `turn_interrupted`.
- A factory reset is refused while the rules ask for the log, or cannot be read.
- `orcharness-bash run` by hand has no data folder: it needs `--audit <dir>`, and is refused without it.

Each line carries the hash of the one before. A line changed or taken out shows. **A chain computed again from its start does
not, unless an export was kept elsewhere**: nothing is promised before the first export. An export is the lines, then one more
that counts them and repeats the last hash (`AuditExportEnd`). `orcli audit verify export.jsonl --data <engine data>` checks the
log by itself, then byte for byte against the export, without an engine, and names the file at fault.

## On the wire

- `harness_status`: `policyProtocol`, `policyState` (`none`, `applied`, `invalid`, `changed`), `policyDigest`, `auditProtocol`.
  `available` stays true under rules that cannot be used.
- `harness_policy`: the state, the organization, the rules, the problem and the state of the log. A server's variables are told
  by name alone.
- `harness_audit` `{beforeSeq?, limit?}`: at most 500 lines, as text, from the oldest. A page reads its own lines and little more,
  however long the log is.
- `harness_audit_note` `{event, detail?: {version?, lines?}, actor?}`: what a client is about to do by itself, before it does.
  `event` is one of `updateChecked`, `updateInstalled`, `accessOpened`, `accessClosed`, `accessInvited`, `accessRevoked`,
  `linkShared`, `logExported`; any other name or field is refused. A version keeps its number alone, without what follows a `+`;
  a text that is none is written `other`. It answers `null`, and writes nothing where the rules ask for no log. On
  `policy:audit` (the log takes no line), `policy:invalid` or `policy:changed`, the client gives the action up. Closing an access
  or taking one back is the exception: it narrows, so it goes on. The method is refused while a shutdown is reserved: an
  installation is noted before the engine is asked to stop.
- `actor` on `harness_start`, `harness_resume`, `harness_send`, `harness_send_fresh` and `harness_answer`.

## What it does not do

- It holds Orcharness, not the machine. The same user can run `claude`, `codex` or any program in a terminal, or a build of their
  own. An administrator who needs more restricts the programs themselves.
- `engines` names the login an engine says it is on. A subscription and an account of the same provider that belongs to someone
  else look the same.
- The user can read, copy and delete their own log: it is theirs on disk. A deletion shows against an export.
- Under `network: "registries"`, a registry is still a way out: a package can be published.
- What an engine's own service does with a request (search by the provider included) is outside. `network` turns off the search
  tools of Claude Code and Codex.
- `registries` on Linux closes everything in the Kernel, as `none`: its sandbox there has no proxy.
- A search the engine of a Bash session makes through its provider has no line of its own in the log.
- `actor` is what the client said, and only its last word for a session: of two messages that wait in the Kernel's queue, the
  first is told as asked by whoever sent the second.
- `codex:api` and `codex:openrouter` cannot be named: those connections are refused as soon as `engines` is there.
- Windows reads no file: no rule applies there.

## Tests

The path is a constant. A test gives another one by a hidden value of the configuration (`HarnessConfig::org_policy`,
`HarnessHost::open_under`). The tests that start a built program need the cargo feature `policy-fixture`, which reads
`ORCHARNESS_POLICY_FIXTURE` and is in no package:

```sh
cargo test -p orcharness-kernel --test end_to_end org_policy
cargo test -p orcharness-kernel-host --features policy-fixture --test org_policy
cargo test -p orcharness-bash --features api,policy-fixture --test stdio org_policy
cargo test -p orcli --test policy
# Linux
cargo test -p orcharness-kernel-host --features server,policy-fixture --test orcharness_kernel_server
```
