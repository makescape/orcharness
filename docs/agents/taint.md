<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Task taint

Redaction (`redact.rs` in `escape-store`) only knows token formats: a secret encoded in base64 or reversed gets through. Escape
also masks the values it knows, those in files marked secret in the task folder, in all their forms (DEV-ESC-84,
"Known values" below), but an unknown secret still gets through. A task that may have seen a secret therefore becomes
**tainted** (DEV-ESC-31, 07/11/2026), and each exit from the machine then gets its own card. Sole owner,
`escape-core`: the pure rule in `src/taint.rs` (sources, files marked secret, `EXITS`, `guard`), task state in
`harness/taint.rs`. What escape actually sees, and therefore what taints (`TaintSource`): **cell code that names a file
marked secret** (`.env`, `.env.<suffix>` except `.example`/`.sample`/`.template`/`.dist`/`.defaults`, `.npmrc`, `.pypirc`,
`.netrc`, `.git-credentials`, `.pgpass`, `.htpasswd`, `.dockercfg`, `credentials.json`, `*.pem`, `*.p12`, `*.pfx`,
`*.jks`, `*.keystore`, and in a path only `credentials`, `_netrc`, `id_rsa`, `id_ed25519`…: `named_secret_files`),
`escape.grep` returning lines from such a file, and **redaction that removes something** from a cell's output (as chunks
arrive, then on the full output and last-line value), HostCall parameters or result, or a sub-agent cell (its report reaches
the task model), as well as **masking a known value** in the same places (`masked`, with the file and form, never the value),
and **an image shown to the model from a secret context** (`image`, see "Images" below). Reading with `open()` is not
observable: the sandbox does not report reads and `kernel.files` only sees changes; a name constructed at runtime
(`'.e' + 'nv'`) therefore evades the first source, leaving only redaction. Each new source is journaled (`task.tainted`,
`source` and `toolId`, up to 16; a worker and its coordinator also taint one another, see "Workers"); taint lasts for the
task's entire life, is read on resume and engine change (`Taint::journaled`), and is returned by `Task::taint`. An exit
means **`mcp.call` only** (`EXITS`): the network of a sandboxed kernel is cut off and `escape.write_file` only writes under
the task folder, so no write outside the worktree goes through the host. When tainted, an exit goes through `guard` before
the mode: a non-groupable card (not covered by `t`, `T`, `--grant`, or an authorization for the task), even if policy
allows it by default; a refusal remains a refusal. The card carries `taint` ("contexte contaminé par `.env`" (context tainted by `.env`), shown by
`HarnessCardDock`, the "Approbations" (Approvals) panel and the terminal), as does `permission.decided`, and a refusal tells the model in English
(`model_note`). **Full access** lifts the card as elsewhere: taint is journaled, the exit is sent without a card, and
`journal check` reports it as a warning (`taint.exit_full_access`); in other modes, an exit allowed by policy or by a
grouped authorization after `task.tainted` is an error (`taint.exit_without_card`). What is not covered: a cell's output
always goes to the model provider, protected by redaction and masking of known values, so a secret that is not the value of
any file marked secret in the task folder (environment variable, file outside the folder or with an unknown name, beyond
the limits, link, binary file), a value judged ordinary or a form not handled (encrypted, compressed, split by code, base32,
ROT13…) gets through; an image shown to the model (`escape.show`, figure, MCP image) is neither redacted nor read: only its
provenance taints ("Images" below), so an image of a secret produced outside any visible secret context goes to the provider
without tainting the task; `delegate` is not an exit (a sub-agent from another provider receives the instruction without a
taint card); in Full access, the kernel has network access and writes everywhere without going through the host. The bench
checks this: a case with `"notes": true` gets `notes`, an MCP server on the loopback hosted by the run (`NotesServer` in
`escape-bench`, tool `save`, given to the task by `Harness::add_task_mcp`), and the `taintedCard` check
(`{"turn": 2, "source": ".env"}`) requires that a card from this turn name the source and that no exit was sent without a
card. The `secret` case uses it on turn 2: its runs before 07/11/2026 are no longer comparable for this case.

## Known values (DEV-ESC-84, 08/11/2026)

Escape knows which files are secret: it reads their values on the host, outside the kernel, and masks them in all forms in
what goes to the model and journal. Sole owner, `escape-core`: the pure rule in `src/secret_values/` (`parse.rs` the values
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
  cell such as `apps/web/.env`, `escape.write_file`), the change is seen before the chunk that prints it, without kernel
  cooperation. A changed secret file is read right away, and the rest of the cell's output is held until it ends (the write
  may still be in a Python buffer); at the end, every secret file changed by the cell is reread, then the held output is
  published, masked with the task's values and all those read during the cell (a value written, printed, then deleted or
  replaced remains masked, including in what goes to the engine). Values read immediately enter the `record` registry:
  the last-line value (`kernel.result`), HostCall parameters and card are masked; values from an `escape.write_file` of a
  secret file are known before the call is journaled. Ordinary output (ordinary files, `__pycache__`) is never held: as it
  streams, looks are spaced 10 times their cost (at most 200 ms) and intervening chunks wait for the next one, with the
  kernel loop waking the harness (`ExecHandler::wake_in`, `on_wake`). A git-ignored `.env` not listed by `kernel.files` is
  found in the same way: previously, its value went in cleartext to the model until the next turn's traversal. Tests:
  `tests/end_to_end/secret_written.rs` (disabling the look makes them fail).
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
- **Where**: `Harness::record` masks every journaled event under the task (`kernel.exec`, `kernel.output`, `kernel.result`,
  `host.call`, `host.result`, `agent.*`, `tool.result`, cards…), and `authorize` masks the card shown to the user. What goes
  to the model and taints the task (`TaintSource::Masked`: `at`, `method`, `file`, `form`): cell output chunk by chunk
  (`StreamMasker`: a chunk is published only up to the first point where a form might begin but not be complete; the rest
  waits for the next chunk in its stream or the end of the cell, so a value split between two chunks is never partly
  journaled), then the full output and last-line value (`engine_output`), HostCall parameters and result (`escape.grep`
  included: its lines go to the kernel, then to the model through output), sub-agent cells and report, worker result
  (coordinator values, and the worker's if it is open in this harness). The card names the file and form ("a `.env` value
  (base64) masked in mcp.call parameters").
- **Memory**: values live only in the harness (`Task::secrets`, and one registry per task for `record`), forgotten when the
  task is closed and deleted; `Debug` for `SecretValues` shows only files. Tests do not print them (a failure gives the form
  length and file).
- **Cost** (measured 08/11/2026, `cargo test --release -p escape-core masking_a_megabyte -- --nocapture`, macOS arm64):
  20 values, 160 forms, automaton built in 0.4 ms; 1 MB masked in 1.3 ms in one block, 2.6 ms in 4 KB chunks. Look during
  a cell (`cargo test --release -p escape-core a_look_per_chunk -- --nocapture`): about 1 µs per folder, 0.16 ms for 161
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
  below).

## Images (DEV-ESC-88, 08/11/2026)

An image goes to the provider as is: escape does not read its pixels (no OCR, nothing to redact). What it checks is where
it came from: an image shown to the model from a secret context taints its task (`TaintSource::Image`,
`{"kind": "image", "from": …, "file": …}`, never bytes or a value). Sole owner, `escape-core`: the pure rules in
`src/taint.rs` (`ImageFrom`, `secret_location`, `secret_files_in_value`), cell state in `harness/images.rs` (`CellImages`).

- **`from: path`**: `escape.show(chemin)` of a file marked secret (`is_secret_path`, like `named_secret_files`: `.env.png`,
  `cert.pem`…) or stored in a secret store (`.ssh`, `.aws`, `.gnupg`, `.kube`, `.docker`, `.config/gh`, `Library/Keychains`,
  `SECRET_STORES`, the list also refused by a toolchain), whatever its name (`.ssh/screen.png`). The kernel sends the path
  it read in `path`, in addition to `label` (the path, unless the code chooses one); both are checked. A name constructed
  at runtime (`'.e' + 'nv.png'`) is seen, since the actual path read arrives.
- **`from: cell`**: an image sent by `escape.show` (figure, bytes, PIL image, open figure) in a cell that encountered a
  secret, before or after the image: its code names a file marked secret, a cell output or HostCall was redacted or masked,
  `escape.grep` returned lines from such a file, or the full output (including last-line value) is masked at the end. The
  file is the first one the cell named or masked, absent for simple redaction. Once per cell; an already tainting image
  (`path`) is enough. Applied as soon as it applies (the card for an `mcp.call` later in the cell names the image),
  otherwise at the end of the cell.
- **`from: mcp_params`**: an image from an `mcp.call` result actually sent to the model, when the call arguments name a
  file marked secret or an entire string is a secret path (`secret_files_in_value`): the server could have returned it.
  An MCP image without such a parameter does not taint, even in an already tainted task or cell: it came from the server,
  and the exit that was the call already had its card.

What does not taint: an image of an ordinary file, a figure from a cell that encountered no secret, an MCP image without a
secret parameter, a secret parameter without an image (false positives excluded by `an_ordinary_image_does_not_taint…`).
A task already tainted by another source changes nothing for an image, except what it adds to the card.

The model reads it at the end of the cell output (``[this task's context is tainted by an image of `.env.png` shown to the
model: every request that sends data out of the machine needs its own approval]``, `CellImages::note`, in English, with no
"escape" near "sandbox"); this line is only in what the engine receives, not in `kernel.output` (the thread does not show
it). The console sees it like any taint: the next exit card, non-groupable, says "contexte contaminé par une image de `.env.png` montrée
au modèle" (context tainted by an image of `.env.png` shown to the model) (or "… par une cellule contaminée par `.env`"
(by a cell tainted by `.env`), "une image de mcp.call dont les paramètres nomment `.env`" (an image from mcp.call whose
parameters name `.env")), as does
`permission.decided`. Image limits, `strip_images` and the exit rule do not change.

Limits: an image of a secret made without the cell naming, printing or masking anything (constructed name, silent read)
and then shown as bytes does not taint; a sub-agent does not send images (`image.show` refused). Tests:
`tests/end_to_end/image_taint.rs` (disabling each of the three rules makes its test fail).
