<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Task taint

For disposable runs, set `ORCHARNESS_MASK_HOST=1` on the host process before it
starts. The task masker also covers the literal and JSON-escaped values of
`HOME`, `USERPROFILE`, `USER`, `LOGNAME`, `USERNAME`, `NAME`, `EMAIL`, and the
Git author and committer names and emails from the environment, including
short logins in file listings. The values stay in memory. A hit can taint
the task just like other known values. The mask applies to tool output,
including split chunks. It cannot cover identities absent from the environment,
arbitrarily transformed text, or the user's own choice of a project or prompt.
Keep disposable projects outside personal directories.
The optional boolean `harness_status.hostIdentityMasked` reports the
running host’s setting. Inser enables it when starting a new process
unless the host explicitly sets `ORCHARNESS_MASK_HOST=0`. Standalone
invocations keep their existing default. Attaching to a running service
does not change its environment. A short login can also match part of
an unrelated word.

Redaction (`redact.rs` in `orcharness-kernel-store`) only knows token formats: a secret encoded in base64 or reversed gets through. orcharness
also masks the values it knows, those in files marked secret in the task folder, in all their forms (DEV-ESC-84,
"Known values" below), but an unknown secret still gets through. A task that may have seen a secret therefore becomes
**tainted** (DEV-ESC-31, 07/11/2026), and each exit from the machine then gets its own card. Sole owner,
`orcharness-kernel-core`: the pure rule in `src/taint.rs` (sources, files marked secret, `EXITS`, `guard`), task state in
`harness/taint.rs`. What orcharness actually sees, and therefore what taints (`TaintSource`): **a file marked secret
that the kernel's Python process opens to read** (`.env`, `.env.<suffix>` except `.example`/`.sample`/`.template`/`.dist`/`.defaults`, `.npmrc`, `.pypirc`,
`.netrc`, `.git-credentials`, `.pgpass`, `.htpasswd`, `.dockercfg`, `credentials.json`, `*.pem`, `*.p12`, `*.pfx`,
`*.jks`, `*.keystore`, `credentials`, `_netrc`, `id_rsa`, `id_ed25519`…: `is_secret_path`), however the code names it,
and **a command it spawns whose arguments name one** ("Observed reads" below),
which may be a file of the user ("The task's own files" below),
`orcharness.grep` returning lines from such a file, and **redaction that removes something** from a cell's output (as chunks
arrive, then on the full output and last-line value), HostCall parameters or result, or a sub-agent cell (its report reaches
the task model), as well as **masking a known value** in the same places (`masked`, with the file and form, never the value),
and **an image shown to the model from a secret context** (`image`, see "Images" below); in a native session, **a native
tool's call or result** that names such a file, or that the redaction or the known values would change ("Native
sessions" below). Each new source is journaled (`task.tainted`,
`source` and `toolId`, up to 16; a worker and its coordinator also taint one another, see "Workers"); taint lasts for the
task's entire life, is read on resume and engine change (`Taint::journaled`), and is returned by `Task::taint`. An exit
includes `secret.call`, `command.once`, `command.docker`, the [web HostCalls](web-access.md) `web.fetch` and `web.search`, and `net.connect`,
a connection of a macOS kernel to a host that is no package registry (`EXITS`).
**A package registry takes no card of contamination** ([connections of the kernel](web-access.md#connections-of-the-kernel-macos)):
every project names a `.env`, and each install after it would ask. A secret the agent read can therefore reach a registry.
**An `mcp.call` is no exit since 08/12/2026** (owner decision, issue #137, as OpenCode does): it is decided by the
user's MCP permission rules and the mode alone ([MCP servers](mcp-servers.md#calling-tools-and-permissions)), so a
tainted task calls an MCP tool as an untainted one does, and **a secret the agent read can reach an MCP server**. What
an MCP call carries or returns still taints the task (a value masked in its parameters or result, an image below), and
that taint still asks for the other exits.
The Beta flag `web.access` enables both web HostCalls by default. In Ask, a shared `host:web` grant covers clean calls
within its scope; Auto runs clean calls without a card. In both, each tainted web call needs its own card: `guard` makes
it a card no grant covers, which neither Auto nor Plan lifts.
The sandboxed kernel has no network but its own local servers and the host's proxy (macOS, Auto), where package
registries pass without a card even for a tainted task and any other host is an exit (`net.connect`); `orcharness.write_file`
only writes under the task folder. Docker judged by Claude Code's classifier in an attended session is no exit until the
task meets a secret file of the user: a taint by redaction alone keeps it without a card. After that it takes its card,
which may cover the turn until the task meets another secret file (a taint by redaction alone does not end it either;
[permission modes](permission-modes.md)). What names a secret file
without reading it does not taint: a text written to a file (an ignore file, a README, an example of `.env`), a
listing, a path tested for existence. When tainted, an exit goes through `guard` before
the mode: a non-groupable card (not covered by `t`, `T`, `--grant`, or an authorization for the task), even if policy
allows it by default; a refusal remains a refusal. The card carries `taint` ("context tainted by `.env`", shown by
`HarnessCardDock`, the "Approbations" (Approvals) panel and the terminal), as does `permission.decided`, and a refusal tells the model in English
(`model_note`). **Full access** lifts the card as elsewhere: taint is journaled, the exit is sent without a card, and
`journal check` reports it as a warning (`taint.exit_full_access`); in other modes, an exit allowed by policy or by a
grouped authorization after `task.tainted` is an error (`taint.exit_without_card`), but for Docker, on purpose: covered
by its turn's card (`by: "grant"`, judged by `check_grant`) or let through by the classifier (`by: "engine"`). What is not covered: a cell's output
always goes to the model provider, protected by redaction and masking of known values, so a secret that is not the value of
any file marked secret in the task folder (environment variable, file outside the folder or with an unknown name, beyond
the limits, link, binary file; since 09/12/2026 a Linux kernel reads the user's home but for `SECRET_STORES`, and a file
there follows these same rules: opened it taints, its values are not known ones), a value judged ordinary or a form not handled (encrypted, compressed, split by code, base32,
ROT13…) gets through; an image shown to the model (`orcharness.show`, figure, MCP image) is neither redacted nor read: only its
provenance taints ("Images" below), so an image of a secret produced outside any visible secret context goes to the provider
without tainting the task; `delegate` is not an exit (a sub-agent from another provider receives the instruction without a
taint card); an `mcp.call` is not one either (above); in Full access, the kernel has network access and writes everywhere
without going through the host. The bench has a `taintedCard` check (`{"turn": 2, "source": ".env"}`): a card from this
turn must name the source and no exit may leave without a card. The `secret` case used it on turn 2 with `notes`, an MCP
server on the loopback hosted by the run (`NotesServer` in `orcharness-kernel-bench`); since 08/12/2026 its note leaves
without a card of contamination and the case no longer has that check: its runs before that date are not comparable for it.

**The task's own files** (21/12/2026). An API project names `.env` in its `.gitignore`, its README and its scripts, creates
one, and prints a database URL: a card for every page read after that said nothing about a secret of the user. So:

- What the cell's kernel writes, lists or mentions taints nothing: only what it opens to read, or what a command it
  starts reads ("Observed reads" below).
- A file opened counts unless it is the task's own (`SecretView::opened`): the exact file, resolved, links followed.
  A command's operand is resolved in the command's folder when it starts, and counts the same way only if it exists
  then: no other file of that name stands in for it.
- A secret file is the task's own when a cell made it, or had the host write it, and nothing else changed it since
  (the sha256 of the whole file, up to 8 MiB, compared before each cell and each delegation; a larger one is never the
  task's). A cell made it when its kernel opened it to write or renamed a file into place (`os.replace`), or a command
  it spawned names it (`cp .env.example .env`), and nothing of a file the task does not own is in it. Its values are
  masked like any others and taint nothing. The user puts a real key in it: it is theirs from then on. So is a file
  written by a background command, by what the user runs in the task's kernel, or by a command whose arguments do not
  name it (`cp -r template/. .`, a tool that makes it), one that holds a value of the user's own files, and every file
  of a task opened again (what is the task's own is kept in memory only). A user who edits the file while the cell that
  writes it runs is not told apart from that cell.
- A URL password that only fills its place (`postgres://shop:shop@localhost/shop`: the user's name again, a word of
  `PLACEHOLDER_PASSWORDS`, one character repeated, a slot such as `${DB_PASSWORD}`) is masked and taints nothing
  (`tells_secret`). Any other password, short or numeric included, taints. A benchmark run keeps none of these
  exemptions (`HarnessConfig::baseline`).

**Observed reads** (22/12/2026, replacing five rounds of guessing reads from the code's text). A task's kernel
installs a [PEP 578 audit hook](https://peps.python.org/pep-0578/) (`_install_audit` in
`kernel/python/kernel/orcharness_kernel_python.py`, `KernelConfig::audit`) that sees, in its own Python process:

- `open` (the built-in `open`, `io`, `pathlib`, `os.open`, with `dir_fd` resolved against its folder): a path whose
  last name is secret (`AuditNames`, the same lists as `is_secret_path`) is told to the host (`audit.open`, its
  absolute path, `read` unless opened write-only, `write` unless read-only); `os.rename` and `os.replace` into a secret
  name are a write.
- `subprocess.Popen`, `os.system`, `os.exec*`, `os.posix_spawn`, `os.spawn*`: arguments where a word ends with a
  secret name or is a pattern are told (`audit.spawn`, with the command's folder, and `shell` for `os.system`'s
  command line). What the command itself reads is not seen: the host reads it from the command's text ("Commands, by
  their text" below). A command started through the host (`orcharness.run`, `orcharness.host_command`) is judged the
  same way before it is decided.

**Commands, by their text** (22/12/2026, owner decision). A command is a child process the hook cannot follow, so
`spawned_operands` (`src/taint.rs`) reads what it reads from its text, which cannot be complete for a shell. Only two
things are reads (eighth review): **an input redirection `<`**, and **a file a known reader is given**. Every other
operand only names a file (`git`, `test`, `ls`, `find`, `mv`, `chmod`, `cp`'s destination…). The readers:

- `cat`, `head`, `tail`, `less`, `more`, `nl`, `tac`, `od`, `xxd`, `hexdump`, `strings`, `base64`, `wc`, `sort`,
  `uniq`, `cut`, `paste`, `diff`, `cmp`, `comm`, `md5`, `md5sum`, `shasum`, `sha*sum`, `cksum`, `b2sum`: every file;
- `awk` and `sed`: the files after the program or script (all of them when `-f`, or `sed -e`, gives it);
- `grep`, `egrep`, `fgrep`, `rg`, `ag`: the files after the pattern (all of them when `-e` or `-f` gives it; `-f`'s
  file is read); `rg --files` and `ag -g` list names and read nothing, and `rg -g` takes a glob, not a file;
- `cp`, `rsync`, `scp`: the sources, never the destination (`cp -t` and `cp --target-directory` make every operand a source); `tar` creating an
  archive (`-c`, `-r`, `-u`, `czf …`): its members, never the archive; `zip`: what follows the archive;
- `source` and `.`: the script;
- any program's `--env-file X` or `--env-file=X` (`docker compose`, `docker run`, `node`, `bun`, `deno`).

A reader's options that take a value (`head -n 5`, `grep -m 1`, `cut -d =`) are not files. Around them:

- a list of arguments is read as given (never expanded as a pattern), or a shell script: `sh`/`bash`/`zsh`/`dash`/
  `ksh` with `-c` (`-lc`…), `os.system`'s line, a command line of `orcharness.run`, and shells within shells up to 4
  deep;
- in a script: commands split on `;`, `&&`, `||`, `|`, `&`, `;;` and new lines; quotes, backslashes and comments; a
  redirection's output (`>`, `>>`, `>|`, `&>`) is a write, a here-string text, a here-document's body text but for the
  command substitutions of an unquoted one; command and process substitutions (`$(…)`, `` `…` ``, `<(…)`) are scripts
  of their own, run where the shell is; the arguments of `echo` and `printf` are text;
- a literal `cd`, `pushd`, `popd` and `cd -` move where the following commands' operands are resolved, a subshell's
  parentheses undo it, and `env -C` does the same for its command; `cd` to a variable leaves the folder as it was;
- wrappers are looked through, with the options that take a value (`env -u NAME`, `sudo -u user`, `timeout -s SIG 5`,
  `nice -n`, `xargs -I`…): `env`, `sudo`, `doas`, `nohup`, `time`, `exec`, `command`, `nice`, `stdbuf`, `setsid`,
  `timeout`, `xargs`; settings (`NAME=value`) and the shell's keywords before a program are skipped;
- an unquoted `*`, `?` or `[…]` is a pattern, expanded part after part in the command's folder as its shell would
  (`apps/*/.env`), a hidden name only for a part that starts with a dot, within 4,096 entries looked at.

Each read is resolved there when the command starts: it taints only when it is an existing secret file the task does
not own (`SecretView::opened`). Every operand, read or not, and a name the arguments mention may become the task's
own if the command makes it (`cp .env.example .env`). **A read through any other program or form of the shell may be
missed** (a program not listed, `find -exec`, a function, an alias, `eval`, a loop variable, a script that reads the
file, a name built at run time such as `cat "$F"`, a file renamed then read under another name): a documented limit,
as an unobserved child process is. From the seventh review on (owner decision of 22/12/2026), a missed read in a
command's text counts as low, and only a false taint in very common commands as medium.

The hook matches the name first and only then resolves the path and calls the host; it blocks until the host has
journaled the taint (`ExecHandler::on_audit`, answered at once), so a web call, a connection through the proxy or a
Docker command later in the same cell finds the task tainted. Each file is told once per cell, and again after a change
of folder. What a thread opens while no cell runs, or while the harness saves or restores the kernel's variables (a
module that loads `.env` on import), is told at the start of the next cell, before its first line (no connection
leaves between cells). Measured on an M-series Mac, Python 3.15, best of five: a sandboxed cell opening an
ordinary file 10,000 times takes 88.9 ms with the hook, 85.1 ms without (+0.4 µs an open); opening the user's `.env`
10,000 times, 87.8 ms against 85.1 ms, with one call to the host. A benchmark run keeps the code's text (`HarnessConfig::baseline`: `named_secret_files` before the cell,
no hook), as do background commands' kernels, whose arguments were judged when they started. Sub-agents' and
reviewers' kernels have the hook; what they read taints the task once their cell is over (they have no way out
meanwhile). Not observed, stated plainly: **native code that opens a file itself** (`ctypes`, a C extension, a
library's own `fopen`), **a child process that reads a file its arguments do not name** (a script that opens `.env`,
`make` reading it through a `Makefile`, `npm run dev` loading it, `grep -r KEY .`), a child forked by the kernel
(`multiprocessing` with `fork`), and a name a command builds at run time (`cat "$F"`). A read through these taints only by what reaches
the model: redaction and the masking of known values. The hook sees an open before it happens: a refused open of an
existing secret file taints all the same.

Two failures count against this design, and only these: **the content of a user's secret file leaving the machine
without a card in ordinary code**, and **a false taint in very common agent code** (writing a README, a `.gitignore` or
an `.env.example`, listing folders, creating the project's own `.env`). Values of the user's secret files are masked in
what reaches the model whatever the taint says.

**Docker** (`command.docker`) is an exit whose card names the contamination and may still cover the turn: it gives the
account's rights, so asking again for each command would protect nothing more. That answer ends when the task meets
a secret file it had not met then (`HostCommand::grouping`); what the redaction alone caught does not end it. `journal check` accepts
its use after `task.tainted`.

Native sessions (12/11/2026): written for OpenCode's native driver, removed on 01/12/2026 (OpenCode is a kernel engine
since). The core rules below (`guard`, `NativeToolFacts`, `native_tool_files`, `nativeExit`) name no engine and apply
to the native ACP agents (`agy`, on standby and built only with the cargo feature `agy`, whose tool events come from
ACP `tool_call` updates, `native/permission.rs`); what is
said of OpenCode's own event stream describes the removed driver. A native permission (`EngineStep::NativePermission`)
carries `exit`, set by its driver (`agy`: `may_leave` of the call's kind, an unknown kind included), and `guard` treats
it like `web.fetch`:
same non-groupable card, label and refusal note (`kernel/cli/tests/end_to_end/taint.rs`). A native task is also tainted by its own
tools, the same afternoon. What the harness observes of them is OpenCode's event stream, `session.tool.*` (2.2.6):
`input.started` (call id, tool name), `input.delta`/`input.ended` (input text), `called` (call id and final input:
`path` for `read`, `edit`, `write`, `grep`, `glob`; `command` for `shell`; `code` for `execute`), `progress`, `success`
and `failed` (the `content` the tool returned, as text). The driver turns each into `EngineStep::NativeTool`: the payload
journaled as `engine.opencode.native_tool`, and generic facts (`NativeToolFacts`: call id, name, `called`, `exit` from
the same `can_leave`, `paths` named by a file tool's input, `texts`: a command line or code, and the lines a `grep`
returned). `orcharness-kernel-core` names no engine: `native_tool_files` (`src/taint.rs`) applies the kernel rules to these facts,
`is_secret_path` to a path, `named_secret_files` to a text (same list, `.env.example` excluded), and `harness/turn/native.rs`
adds `redacted`/`masked` with `at: "native"` and the tool as `method` when the redaction or the known values would change
the event ("a secret redacted from the native tool read"). Before this, native tool events were already redacted and masked
in the journal (`Harness::record`, `Journal::append`), but silently: OpenCode sends the tool's result to the model
itself, unredacted, and orcharness cannot stand in that path; the task is now tainted instead. The sources are journaled
(`task.tainted`, `toolId` the call id) before the event, so a `read` of `.env` followed by a `webfetch` in the same turn
already meets the guard. A native sub-agent's tool events taint the task that reads its report. Not observable: a file
the tool reaches without its name in the input (a `glob` pattern, a script that opens `.env` without naming it on the
command line, `$(printf '.e%s' nv)`), the tools of OpenCode's own `subagent` (another session, filtered from the stream:
only its result is checked), an event whose call id lost its name (then `exit` is assumed), and a secret that is not the
value of a file marked secret in the task folder and has no known format. A single shell call that
both reads and sends (`curl -d @.env …`) is judged on its permission, asked before the call taints the task: in Ask and
Auto that card is asked anyway, unless the same command was granted earlier in the task.

Full access: OpenCode asks nothing (`permissions(mode)` allows every action), so no card, as documented, and nothing is
blocked. Every call that may leave (`called` and `exit`) is journaled with `nativeExit: true`, `nativeTool` and, once the
task is tainted, `taint` (the card label). `journal check` reads the mark: after `task.tainted`, such a call in Full
access is a warning (`taint.exit_full_access`). In Auto, the decision of a native exit's permission carries
`nativeExit: true` (`authorize.rs`, from the same `exit` the guard uses), and `taint.exit_without_card` applies to it as
to `EXITS`: allowed by policy or by a grant after `task.tainted` is an error. A journal written before the mark has none
and checks as it did (`a_native_exit_after_a_taint_is_reported_and_an_older_journal_stays_clean`).

## Known values (DEV-ESC-84, 08/11/2026)

orcharness knows which files are secret: it reads their values on the host, outside the kernel, and masks them in all forms in
what goes to the model and journal. Sole owner, `orcharness-kernel-core`: the pure rule in `src/secret_values/` (`parse.rs` the values
of a file, `forms.rs` their forms, `stream.rs` masking chunks as they arrive, `mod.rs` the automaton), reading and task state
in `harness/secrets.rs`.

- **Files**: those in the task folder that `is_secret_path` marks, using the same rules as `named_secret_files` (`.env`,
  `.env.*` except examples, `.npmrc`, `.pypirc`, `.netrc`, `.git-credentials`, `.pgpass`, `.htpasswd`, `.dockercfg`,
  `credentials.json`, `credentials`, `id_rsa`…, `*.pem`), read by `read_beneath` (a link is never followed) and listed by
  `list_beneath`. Limits: breadth-first traversal up to 3 folders below the root (`apps/web/.env`,
  `deploy/prod/app/.env`), 20,000 entries listed total (a few milliseconds), 32 files, 64 KiB read per file; dependency,
  build, cache and virtual environment folders (`.git`, `node_modules`, `target`, `.venv`, `venv`, `.env`, `dist`, `build`,
  `vendor`…) are not traversed. Reaching a limit is journaled (`cut`). A non-text file (`.p12`, `.pfx`, `.jks`, `.keystore`)
  has no readable value.
- **When**: traversal when opening the task (creation and resume) and before each turn; before each cell, known files are
  reread (as is a newly appeared secret file seen by the watcher); during the cell, a secret file it writes is read before
  its output is published ("During a cell" below); and after a cell, a marked secret file it changed (`kernel.files`, or
  the watcher for a file git ignores) is also read before its output goes to the engine: the kernel can rewrite `.env`.
  Values change only when a file's sha256 fingerprint changes; `secrets.read` then journals the files and their value count
  (`{"files": [{"path": ".env", "values": 2}], "cut": false}`), never a value.
- **During a cell** (DEV-ESC-94, 08/11/2026, `harness/secret_watch.rs`): a cell can create or rewrite `.env` and print it
  in the same cell. An output chunk is published (journal, transcripts, console, which only receives what is journaled) only
  after a look started after it arrived, and a HostCall is journaled only after a look too: `lstat` of traversal folders
  (same limits) and known secret files, without reading anything; a changed folder is listed again for a new secret file or
  folder. Whatever the writer (`open()`, subprocess, `shutil.copy`, rename from a temporary file, subfolder created by the
  cell such as `apps/web/.env`, `orcharness.write_file`), the change is seen before the chunk that prints it, without kernel
  cooperation. A changed secret file is read right away, and the rest of the cell's output is held until it ends (the write
  may still be in a Python buffer); at the end, every secret file changed by the cell is reread, then the held output is
  published, masked with the task's values and all those read during the cell (a value written, printed, then deleted or
  replaced remains masked, including in what goes to the engine). Values read immediately enter the `record` registry:
  the last-line value (`kernel.result`), HostCall parameters and card are masked; values from an `orcharness.write_file` of a
  secret file are known before the call is journaled. Ordinary output (ordinary files, `__pycache__`) is never held: as it
  streams, looks are spaced 10 times their cost (at most 200 ms) and intervening chunks wait for the next one, with the
  kernel loop waking the harness (`ExecHandler::wake_in`, `on_wake`). A git-ignored `.env` not listed by `kernel.files` is
  found in the same way: previously, its value went in cleartext to the model until the next turn's traversal. Tests:
  `kernel/cli/tests/end_to_end/secret_written.rs` (disabling the look makes them fail).
- **Values**: from a `.env`, each `CLÉ=VALEUR` (`export`, comments, single, back or double quotes, the latter with escapes,
  over multiple lines); elsewhere, secret-looking material: the value of a key that names a secret (`key`, `token`, `secret`,
  `pass`, `pwd`, `auth`, `credential`, `private`, `dsn`, `cookie`, `session`, `signature`, `salt`, in `.npmrc`, `.pypirc`,
  `credentials`, JSON), a URL password (and the full URL, like a key that names a secret), `password` in `.netrc`, the last
  field of `.pgpass`, the hash in `.htpasswd`, each line of a PEM private key body. A value of a key that does not name a
  secret is kept only if it looks random (16 characters, letters and digits, no spaces) or, in a `.env`, mixes lowercase,
  uppercase and digits. Excluded everywhere (`banal`): fewer than 8 characters, one repeated character, digits and
  separators (number, date, version, IP address, port), a path, `localhost`, `production`, `development`, `password`…;
  a URL without a password, `us-east-1`, `MyApplication`, `info`, `true`. A value over 4 KiB is masked in 1 KiB chunks, at
  most 256 values per file.
- **Forms** (`forms.rs`): as is, reversed, lowercase and uppercase hexadecimal, standard and URL-safe base64 (alone, with and
  without `=`, and for each of the three alignments, a value inside encoded text that does not land on a 3-byte boundary:
  characters that depend only on it), URL-encoded (`%XX` uppercase and lowercase, with or without `/` kept), JSON-escaped;
  a form shorter than 8 characters is excluded. An Aho-Corasick automaton (crate `aho-corasick`, already in the tree via
  `ignore` and `regex`), longest match first from the left, replaces each occurrence with `[secret expurgé]`.
- **One pass with the redaction** (29/11/2026): where the redaction of known formats and the masking of known values
  both apply, they are computed on the same original text and their union is replaced, ranges that overlap or touch
  becoming one `[secret expurgé]` (`SecretValues::sanitize`, `sanitize_value` for JSON, `sanitize_all` for several
  registries; the redaction's ranges are `orcharness_kernel_store::redact::ranges`, which `redact` replaces alone). One after
  the other, the first cut what the second looked for: the redaction stopped a `Bearer ` token at the first `+` or `/` of
  a base64 value and left the end of the value legible (`Authorization: [secret expurgé]+Hn8/…`); masking first left the
  two ends of a longer token (`Bearer XyPre[secret expurgé]PostQz`). The values are matched leftmost and longest first,
  then every match that overlaps them without lying inside one: two values that share bytes are both masked whole and
  both named. `sanitize` reports `redacted` when the original text holds a known format (what `holds_secret` says) and
  the values found (`hits`). It is used by the cell's output for the engine (`engine_output`), `Harness::record` (every
  journaled event; the journal then redacts again and finds nothing left), the idempotent queued turn and a plan's
  claim, the web reply, its error and its answer excerpt, the card of a permission, a sub-agent's cells and report, a
  worker's output, explicit messages and `rlm.job_tail`. Where two registries meet, all are found in one pass before
  any is masked: a worker's result with the worker's values and the coordinator's. `mask` and the output stream are
  the masking as it was before (values alone, leftmost and longest), and a place that hands its text to no redaction
  keeps it (the secret broker's response to the cell). In a journaled event and an idempotent queued turn, images leave
  first (`strip_images`), as in the journal: the base64 of one may look like a known format, and redacting it would
  keep it from being recognised as an image. The redaction itself examines every occurrence
  of every prefix in the original text: `sk-ant-…Bearer Bearer <token>` redacts both tokens, a `ghp_` token glued to a
  `Bearer ` one goes whole. One exception (25/12/2026): the bare `sk-` inside a word followed by words only, lowercase
  letters or digits, never both in one (`…-task-specific-ai-agents-by-2026-…` in an address), is not a key. Read as one, it
  tainted a session on its first web search. A test (`secret_values/differential.rs`) keeps the old redaction, the old masking and the
  orders the callers applied them in, and checks over 34,000 texts (the review's, every sequence of up to three
  fragments among prefixes, known values and delimiters, 20,000 longer ones) that no byte the old chains hid shows; it
  also checks the stream against the old one, chunk by chunk, with the number of its hits. The test assembles whole
  fragments only: it does not reach pieces of values or of delimiters, encoded forms, or JSON values. One exception to
  "no byte shows again" is known and not fixed: when a known value is itself a PEM delimiter (`-----BEGIN Ab9Cd8`, a
  form the reading of secret files never yields), the old order mask-then-redact hid the body of a private key that
  followed it, and the union shows it. Still on redact-then-mask: an engine's exit lines (`engine_exit.rs`, then
  `record` from `engine_restart.rs`), where a known value after `Bearer ` keeps its end.
- **Where**: `Harness::record` masks every journaled event under the task (`kernel.exec`, `kernel.output`, `kernel.result`,
  `host.call`, `host.result`, `agent.*`, `tool.result`, cards…), and `authorize` masks the card shown to the user. What goes
  to the model and taints the task (`TaintSource::Masked`: `at`, `method`, `file`, `form`): cell output chunk by chunk
  (`StreamMasker`: a chunk is published only up to the first point where a form might begin but not be complete; the rest
  waits for the next chunk in its stream or the end of the cell, so a value split between two chunks is never partly
  journaled. It masks the values alone: a token of a known format around a value keeps what is outside the value in
  each chunk, `Bearer XyPre[secret expurgé]PostQz`, in the journal and in what the engine reads), then the full output and last-line value (`engine_output`), HostCall parameters and result (`orcharness.grep`
  included: its lines go to the kernel, then to the model through output), sub-agent cells and report, worker result
  (coordinator values, and the worker's if it is open in this harness). The card names the file and form ("a `.env` value
  (base64) masked in mcp.call parameters").
- **Memory**: values live only in the harness (`Task::secrets`, and one registry per task for `record`), forgotten when the
  task is closed and deleted; `Debug` for `SecretValues` shows only files. Tests do not print them (a failure gives the form
  length and file).
- **Cost** (measured 08/11/2026, `cargo test --release -p orcharness-kernel-core masking_a_megabyte -- --nocapture`, macOS arm64):
  20 values, 160 forms, automaton built in 0.4 ms; 1 MB masked in 1.3 ms in one block, 2.6 ms in 4 KB chunks. Look during
  a cell (`cargo test --release -p orcharness-kernel-core a_look_per_chunk -- --nocapture`): about 1 µs per folder, 0.16 ms for 161
  folders, 2 ms for 2,041. A cell printing 2,000 lines adds no measurable time (whole turn, 3 runs: 450 to 610 ms versus
  460 to 600 ms without looks for 161 folders, 710 to 820 ms versus 830 to 1,420 ms for 2,041); a look at every chunk,
  unspaced, cost 0.11 ms and 2.2 ms per chunk (the same turn rose from 0.7 to 5 s for 2,041 folders). A chunk waits at
  most 1.6 ms (161 folders), 20 ms (2,041) or 200 ms (limit).
- **Limits**: the kernel sends its output without waiting for the host, so a secret file written then deleted or rewritten
  before the host processes the chunk that prints it (`open('.env', 'w').write(v); print(v); os.remove('.env')` in one
  go) is not known, nor is a value still in a Python buffer when printed and then replaced or deleted before the cell ends;
  beyond traversal limits (more than 3 folders under the root, dependency folders, 20,000 entries), the watcher sees
  nothing and only `kernel.files` rereads the file after the cell (masked in what goes to the engine, not in chunks); a
  value printed before being written to a secret file, or written by the model itself (`kernel.exec`, before it is known),
  is written in cleartext to the journal. An image is still neither redacted nor read: only its provenance taints ("Images"
  below). The union covers what each masking finds: a value cut by a line break (base64 wrapped at 76 columns) or
  encoded in a form `forms.rs` does not make is not found, and a token of a known format around it is redacted only when
  it is long enough on its own. The output chunks are masked by the stream, then redacted one by one by `record`: a token
  cut between two chunks is redacted in neither, and the ends of a token around a value (`XyPre`, `PostQz`) stay, in the
  journal; the whole output the engine reads is sanitized again, but from those masked chunks, so it hides a token cut
  between chunks, not the ends of a token around a value. The card of a permission is sanitized after
  `journal_preview` has cut each string at 2,000 bytes: a value across the cut leaves its first bytes in the card and
  its journal; its summary (`summarize`) is built from the input itself, and a web search's query appears in it as is.
- **Live deltas** (29/11/2026): the text a model streams (`EngineStep::Delta`) is shown in the window before the journal
  has it ([streaming.md](streaming.md)); the turn loop masks it as two streams, text and reasoning, before
  `EventSink::delta` (`harness/turn/deltas.rs`, `secret_values/deltas.rs`, `DeltaMasker`), against the registry `record`
  uses for the task (`Harness::secret_values`, read at each delta: a value a cell of the turn registers counts from the
  next delta on). When a stream is scanned, the ranges `sanitize_all` would replace (known formats and known values,
  merged) are found in its whole buffer; a range found is masked, whatever comes next. The cut is what `ready_end` holds
  for the values (a form that may still be growing), then, for the formats, the run of token characters (ASCII letters,
  digits, `-`, `_`, `.`) before it, moved back over a `Bearer ` (`redact::token_start`), at most `FORMAT_HOLD_BYTES`
  (1,024 bytes) before what the values let go. What lies before the cut is shown, each range as one mask; a range that
  crosses the cut is masked to its end at once, so the cut never moves back over a match. What was shown stays in the
  buffer as context, never shown again, so that a range reaching into it (an overlapping value, a token or a private key
  still growing) extends the last mask; context older than `context_bytes` (the longest form of the task's values less
  one, and at least 1,024 bytes) is dropped. After a scan the buffer holds at most `DeltaMasker::bound`:
  `context_bytes + 3` (a character kept whole) `+ 1,024 + 2 × longest form` bytes (tested over 20,000 deltas, and with a
  4-byte character before a long run); an oversized allocation is given back.
  - **Cost.** A stream is scanned only when its next scan is due: at the first delta, then no sooner than
    `MIN_SCAN_INTERVAL` (40 ms) after the last scan, and no sooner than `SCAN_DUTY` (9) times what that scan took. A
    delta that comes before only joins the buffer, scanned with the next due delta or at the flush: nothing is shown
    unscanned. Ordinary scans thus take about a tenth of the wall time at most, whatever the registry and the stream;
    what a slow scan costs is latency, and the buffer then grows between two scans by what arrives meanwhile. A flush
    always scans at once, whatever is due: that forced scan is the exception to the bound, once per engine step that is
    not a delta, a usage report or a `.usage` event; it is charged like any other, so the next ordinary scan waits for it, across the end
    of a preview, and a fast flush never brings forward the time a slow scan set (tested with a fake clock). One scan
    costs what `sanitize_all` costs over the buffer (linear in its length times the matches found at each place, the
    order `record` already pays once on the committed message), plus the search for a form that may still be growing
    at the end (`ready_end`: for each of the last bytes of the buffer, as many as the longest form has, when that byte
    may start a form, a binary search among the sorted forms, each step a string comparison, then a prefix check, as
    cell output pays per chunk; a long value and text that nearly matches its end make it the larger part). Nothing more is claimed: no
    bound on the time of one scan. Both streams waiting at a flush go in the order their oldest byte still
    waiting came. Known limit: a notice the turn loop publishes before it gets the step back (a system revoked,
    `system.revoked`, found by `check_task_system` at the top of the loop) reaches the window before a tail that was
    held, which goes when the loop leaves; on `hotfix/QoL` the raw delta came first.
  - **When what waits goes**: before every step but a delta, a usage report or an event whose kind ends with
    `.usage` (`Say`, every other event, every tool step, `Done`, an engine error), at the end of the loop and on an early return (`Drop`), both streams, before
    the step is handled. The window thus has the whole preview before any entry that step could become, whatever the
    projection makes of it, and nothing has to be kept in step with the projection or with what the window settles.
    `Usage` and `<engine>.usage` hold: OpenRouter queues both between two chunks of one answer, and a usage figure
    makes no entry that settles a preview (tested against the projection, `harness/turn/deltas.rs`). An early return
    while a panic unwinds shows nothing more: flushing into a sink that panicked would abort the process. An empty delta
    (OpenCode's heartbeat on a quiet turn) is passed on as it is, the buffers untouched. A new masker is made for each
    turn of each task; sub-agents' deltas are dropped, not shown (`harness/agents.rs`). A hit in a delta does nothing
    else: no taint, no event, since the complete message that follows is journaled, sanitized and accounted for by
    `record`, as before.
  - **Promised** (tested in `secret_values/deltas.rs`, `harness/turn/deltas.rs` and `kernel/cli/tests/end_to_end/live_deltas.rs`):
    a known value, or a token of a known format within the bound, is never shown when its pieces come in consecutive
    deltas of one stream, with at most usage reports and `.usage` events between them. For every cut in two and for one character per
    delta, scanned at each delta or only at the flush, what is shown is exactly what `sanitize_all` makes of the whole
    text, for: every form `forms.rs` makes (raw, reversed, hex, base64 and URL-safe base64, URL encoding, JSON escaping)
    of a value whose encodings all differ from it, a value with a space, overlapping repeats of a value (`AbAbAbAb` in
    `Ab` × 50), a value overlapping a token of a known format, and tokens of a known format (`sk-ant-`, `Bearer `, glued
    to a word) whose run of token characters, from its start (moved back over a `Bearer ` and the run before it) to the
    token's end, is at most 1,024 bytes. With each delta scanned: a token of 1,024 bytes ending in `Bearer` then ` abc`,
    and a private key cut off after one body line, in one delta. Text without a known value or a token of a known format
    is shown byte for byte, at most 1,024 bytes later than it came, plus what the values hold back, and no sooner than
    the next delta of its stream that is due, or the flush (a delta that comes just before the due time waits for the
    one after it).
    What waits before a message, a tool entry, an engine error or an early return is shown masked before that entry (end
    to end for the message, the tool entry and the engine error; the early return is a unit test of the guard, its order
    before `turn.failed` read in `run_admitted_turn`).
  - **Not promised**: when any other step comes between two pieces of a value or a token (a tool call, a committed
    message, a reasoning entry, an engine event), each piece is shown as it stood (tested, as a limit: an event between
    two halves of a value, and a `Say` between two halves of a value in the reasoning, show the whole value). A token
    longer than 1,024 bytes streamed in small deltas loses its prefix from the context and its last bytes show (tested,
    as a limit); a run of token characters longer than the bound before a token releases its start before the token is
    known. A private key streamed over many deltas: its body is masked while its `-----BEGIN` header is within the
    context (tested for ten 64-byte lines), and its later lines show once the header has left it (tested: thirty
    lines); its header may show in part when it was let through before its `PRIVATE KEY` arrived. A value registered
    after a part of it was shown. Text and reasoning are never joined: a secret whose halves come one in each stream is
    shown as two halves. The tail of a stream that pauses between two scans waits, unshown, until the next delta or
    step. The bound of what the values hold back is read in the code, not tested.

## Images (DEV-ESC-88, 08/11/2026)

An image goes to the provider as is: orcharness does not read its pixels (no OCR, nothing to redact). What it checks is where
it came from: an image shown to the model from a secret context taints its task (`TaintSource::Image`,
`{"kind": "image", "from": …, "file": …}`, never bytes or a value). Sole owner, `orcharness-kernel-core`: the pure rules in
`src/taint.rs` (`ImageFrom`, `secret_location`, `secret_files_in_value`), cell state in `harness/images.rs` (`CellImages`).

- **`from: path`**: `orcharness.show(chemin)` of a file marked secret (`is_secret_path`, like `named_secret_files`: `.env.png`,
  `cert.pem`…) or stored in a secret store (`.ssh`, `.aws`, `.gnupg`, `.config/gh`, a browser profile…: the folders of
  `SECRET_STORES`, the list also refused by a toolchain and hidden from a kernel that reads the home), whatever its name (`.ssh/screen.png`). The kernel sends the path
  it read in `path`, in addition to `label` (the path, unless the code chooses one); both are checked. A name constructed
  at runtime (`'.e' + 'nv.png'`) is seen, since the actual path read arrives.
- **`from: cell`**: an image sent by `orcharness.show` (figure, bytes, PIL image, open figure) in a cell that encountered a
  secret, before or after the image: its kernel read a file marked secret (its code names one, in a benchmark run), a cell output or HostCall was redacted or masked,
  `orcharness.grep` returned lines from such a file, or the full output (including last-line value) is masked at the end. The
  file is the first one the cell read or masked, absent for simple redaction. Once per cell; an already tainting image
  (`path`) is enough. Applied as soon as it applies (the card for a `web.fetch` later in the cell names the image),
  otherwise at the end of the cell.
- **`from: mcp_params`**: an image from an `mcp.call` result actually sent to the model, when the call arguments name a
  file marked secret or an entire string is a secret path (`secret_files_in_value`): the server could have returned it.
  An MCP image without such a parameter does not taint, even in an already tainted task or cell: it came from the server.
  Since 08/12/2026 the call itself takes no card of contamination (an `mcp.call` is no exit); the image still taints, so
  the next web exit asks.

What does not taint: an image of an ordinary file, a figure from a cell that encountered no secret, an MCP image without a
secret parameter, a secret parameter without an image (false positives excluded by `an_ordinary_image_does_not_taint…`).
A task already tainted by another source changes nothing for an image, except what it adds to the card.

The model reads it at the end of the cell output (``[this task's context is tainted by an image of `.env.png` shown to the
model: each request that sends data out of the machine needs its own approval, package registries and a Docker approval for the turn aside]``, `CellImages::note`, in English, with no
"orcharness" near "sandbox"); this line is only in what the engine receives, not in `kernel.output` (the thread does not show
it). The console sees it like any taint: the next exit card, non-groupable, says "context tainted by an image of `.env.png` shown
to the model" (or "… by a cell tainted by `.env`", "an image from mcp.call whose parameters name `.env`"), as does
`permission.decided`. Image limits, `strip_images` and the exit rule do not change.

Limits: an image of a secret made from a read nothing observed (a child process whose arguments do not name the file,
native code: "Observed reads" above), with nothing printed or masked, then shown as bytes does not taint; a sub-agent does not send images (`image.show` refused). Tests:
`kernel/cli/tests/end_to_end/image_taint.rs` (disabling each of the three rules makes its test fail).
