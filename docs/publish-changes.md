# Publish a task's change as a pull request (`changes.publish`, 13/11/2026)

Experimental, off by default. Owner: `kernel/core/src/harness/publish/` (decision, journal, platform), Git
plumbing in `kernel/git/src/publish.rs`. Spec: orcharness `docs/agents/module-roadmap.md`, section 5.

## Contract

A human publishes a task's change, beside "Appliquer au projet": ONE commit on a new branch `orcharness/<slug>` pushed
to the project's `origin`, then a draft pull request or the address to open one. The platform's review is the gate.

- Entry points: `Harness::publish_changes(task, &PublishRequest)` (and `publish_changes_with` for an injected `gh`
  and timeout), `HarnessHost::publish_changes`, CLI `orcharness-kernel task publish <task> [--branch n] [--message m]
  [--allow-tainted]`.
  Phase 1: no RPC method, no card, no change to `packages/harness-client`. No model tool, no `orcharness.*` call.
- `PublishRequest { branch, message, title, allow_tainted }`: the slug is `branch`, else the task id lowercased (`slug_for_task`).
  A given name is validated, never rewritten: `[A-Za-z0-9._-]`, at most 64, no `..`, no leading `.`/`-`, no
  trailing `.`/`.lock`. The message is `message`, else the first line of `title` (72 characters at most), else
  `Changes of orcharness-kernel task <task>`.
- The commit: `git commit-tree -p <base> -m <message> <tree of the latest checkpoint>`. Author and committer come
  from the user's Git configuration (system file included, for identity and credential helpers). It is not signed:
  `commit-tree` signs only with `-S` and ignores `commit.gpgSign` (measured with git 2.55 on 30/11/2026).
- Branch: `update-ref <ref> <commit> ""`, which only creates. Push: `git push --porcelain --no-verify
  --no-follow-tags --no-signed --recurse-submodules=no origin <ref>:<ref>`, never forced, no tags.
- Pull request, only after a successful push. GitHub with `gh` on the login PATH and `gh auth status --hostname
  github.com` succeeding: `gh pr create --draft --repo=github.com/<o>/<r> --head=<branch> --title=… --body=…`
  (no `--base`: the repository's default branch), from the temporary folder, no shell. Otherwise the compare page:
  `https://github.com/<o>/<r>/compare/<branch>?expand=1` or GitLab's `/-/merge_requests/new?…source_branch…`.
  The URL is read from `origin` after `insteadOf`, then as written. Any other host: no address, not an error.
  A `gh` failure after the push still returns the address, with `pullRequestError`.

## Refusals (`HarnessError::Publish`, journaled unless said)

- Flag off (not journaled: nothing of the module runs). Task absent from the journal (not journaled).
- A turn not finished per the journal: `TurnRunning` (not journaled, nothing written into a running turn). The
  host also refuses a session `Running`/`Starting` or held (restore, deletion), as for apply.
- `inPlace` task (a folder worked in place, or a session without project).
- No checkpoint, or a checkpoint whose tree equals the base's: nothing to publish.
- Invalid branch name; `orcharness/<slug>` already a local branch, or present on `origin` (`ls-remote`).
- No `origin`; `origin` unreachable; commit, branch or push failure. A failed push removes the local branch it
  just created (only if it still points at the new commit) and the refusal says so: a retry starts clean.
- The repository's own configuration (`.git/config`, `config.worktree`, and the files they include) names a program
  git would start on the network (`names_a_program` in `publish.rs` of `orcharness-kernel-git`: `core.sshCommand`, `core.gitProxy`,
  `core.askPass` (added on 25/12/2026: it runs without a terminal too), `core.alternateRefsCommand`, a `credential.*helper`, `remote.*.receivepack`, `uploadpack` or `vcs`, a
  `protocol.*allow`). Checked before anything is written, then again before `ls-remote` and `push`, which follow the
  settings that were checked and not the file again (`frozen.rs`; not on Windows). A task working
  in place on a folder around the project can write that file, and the program would run outside the sandbox
  (escape found on 30/11/2026: each of these ran a program of the test's choice, `insteadOf` included to reach ssh).
  The system and global files are the user's and keep their say. A user who set one of these for this repository
  moves it to the global file, or publishes with their own git.

## What never leaves the machine (`publish/guard.rs`, 13/11/2026)

Checked after the empty-change check and before any commit, branch or network command. The change is what
`diff-tree -r --no-renames --diff-filter=AMT <base> <checkpoint>` lists: paths added, modified or changing type
(a rename counts as an addition). Deletions publish nothing and never block.

- (a) A secret path, **no override**: a path `taint::secret_location` names (the files taint and masking know, by
  name or under a secret store: `.env`, `.env.local`, `.npmrc`, `id_rsa`, `*.pem`, `.ssh/…`), or a path under a
  protected path (`Policy::protected_prefix`) that is itself secret (`.env/prod.txt`). No second list. The refusal
  names up to 10 paths; `task.publish_refused` keeps up to 50 (`secretPaths`, `secretPathCount`).
- (b) A known secret value, **no override**: every published blob (submodule entries aside, links included) is read
  with one `git cat-file --batch` (no filter: the bytes the push sends) and searched with the masking registry's
  matcher (`SecretValues::find_bytes`, every form: as is, reversed, hex, base64 at three alignments, URL, JSON),
  in 1 MiB chunks overlapping by the longest form, so a value across two chunks is found; binary content is
  searched as bytes. Values come from the secret files of the task folder **and** of the project folder (bounded
  walk and read of `harness/secrets.rs`: depth 3, 32 files, 64 KiB each), plus, for an open task, the values its
  harness masks (an instance's API key included). The refusal names the paths, the secret file and the form of
  the first match, never a value (`secretValues: [{path, file, form}]`, `secretValuePathCount`, `secretScan`).
  One case passes (13/11/2026, `guard::held_at_base`): a file the task **modified** whose blob at the base already
  held every known value found in the published blob, each in the same form (both blobs read to their end, the
  published patterns a subset of the base's), when the base commit is on `origin` as far as the repository knows
  (`orcharness_kernel_git::publish::on_origin`: a remote-tracking branch of `origin` contains it; nothing is asked of the
  network). The remote shows those bytes already, so nothing new is readable there. Journaled and returned as
  `secretScan.alreadyPublished` / `alreadyPublishedCount`. An added file, a value new to the file or written in a
  new form, a blob read in part, or a base `origin` is not known to have stays refused; in that last case the
  refusal says so (`heldAtBase`, `baseOnOrigin: false`) and that pushing the base or `git fetch` lifts it.
- (c) A tainted task (any `task.tainted`) is refused unless the caller passes `allow_tainted` (CLI
  `--allow-tainted`). The override never lifts (a) or (b). `task.changes_published.allowedTainted` (and
  `task.publish_refused.allowedTainted` when a later step failed) records it.

Bounds: 32 MiB read per blob, 256 MiB per publication, 30 s. What was not read to its end is never silent:
`secretScan { secretFiles, walkCut, scannedFiles, scannedBytes, unscanned (≤ 50), unscannedCount }` is in the
result and the journal, and the CLI prints it. Order: (a), then (b), then (c), so the human hears a refusal
without override first.

## What is touched, and what is not

- Written: one new ref `refs/heads/orcharness/<slug>` (and its reflog) in the project, objects of one commit, the
  same ref on `origin`. Read: the task's journal, its checkpoint ref, `origin`'s configuration.
- Never touched: the working copy, the index, HEAD, the current branch, existing branches and tags. Checkpoint
  commits (`refs/orcharness/checkpoints/<task>`) are never pushed. Hooks never run (`core.hooksPath` names no
  folder: `/dev/null`, `//./NUL` on Windows; those a configuration declares, `hook.<name>.command` since git 2.54,
  are turned off by their name).
- An `origin` on this machine (a path or `file://`, after `insteadOf`) is reached with orcharness's own
  `--receive-pack` and `--upload-pack` (`hardened_remote`): git runs them in that repository, which a task can make
  and name `origin`. Its hooks, fsmonitor, automatic gc and alternates command do not run, and a push to the branch
  it has checked out is refused rather than written through its working copy and filters. One whose own configuration
  declares hooks, or includes another file, takes no push: `core.hooksPath` leaves those hooks, and their names are
  only known there (`hardened_receive`).
- Git runs in the project (never from a worktree), with the filter overrides of `orcharness-kernel-git` and
  `--end-of-options` before user-influenced refs; object ids are checked hexadecimal before use.

## Credentials and prompts

orcharness never reads, stores, logs or passes a token: Git uses the user's credential helpers and SSH agent, `gh` its
own login. Network commands are non-interactive: `GIT_TERMINAL_PROMPT=0`, `GIT_ASKPASS=""`, no `SSH_ASKPASS`,
`SSH_ASKPASS_REQUIRE=never`, `GCM_INTERACTIVE=never`, `GH_PROMPT_DISABLED=1`, stdin closed, and on Unix a new
session without a controlling terminal (ssh cannot prompt). Each command has a deadline (120 s by default); past
it the command and its session are killed. Git's messages are passed on with the userinfo of every URL replaced by
`***`; the journal keeps `origin` without userinfo (`display_url`, `git@` included).

## Journal

- `task.changes_published`: `branch`, `commit`, `base`, `checkpoint`, `remote`, `files`, `pullRequest`
  (`{kind: "draft"|"compare", url}` or null), `pullRequestError`, `tainted`, `allowedTainted`, `secretScan`.
- `task.publish_refused`: `reason`, `branch` (null before it is known), `tainted`, and as relevant
  `allowedTainted`, `secretPaths`/`secretPathCount`, `secretValues`/`secretValuePathCount`, `secretScan`.

## Limits

- No RPC/UI yet (phase 2). The host function reads the flag as loaded when the host started.
- `gh` only for github.com; GitHub Enterprise and self-hosted GitLab get no address.
- The repository's configuration is read before each network command, not held: a writer between that read and
  git's own leaves a window of milliseconds. A server reached over the network runs what its owner chose, as for
  the user's own `git push`.
- On Windows the deadline kills `git` only, not an `ssh` it started (a reader thread may then wait on its pipe
  until it ends). Hook and `gh` tests are Unix-only.
- A value is known only from a secret file the bounded walk finds (or the open task's registry): a secret in a file
  of no secret name, deeper than 3 folders, or behind a link is not looked for. Values the parser finds too banal
  (`secret_values::parse`) are not either.
- A file the task modified that already held a known value in the base passes only when that base is on `origin`
  (above); a remote-tracking branch can be stale, which errs towards "was published once", never towards a value
  `origin` never had.
- The push sends the base's ancestors that `origin` lacks: the project's own commits, not scanned.

## Phase 2: RPC (13/11/2026)

`harness_publish_changes` (works) takes `{taskId, branch?, message?, title?, allowTainted}` and returns `Published`,
served by `HarnessHost::publish_changes` on the machine of the session: the push uses that machine's git and its
credentials. Still human-initiated only: a window's button, never a tool.
