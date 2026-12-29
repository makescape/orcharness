<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Where a session works

The default for a Git repository with a commit is a detached worktree. An explicit `placement: "folder"` works in the existing checkout and keeps checkpoints in the harness's private history. Clients can show the source branch as context before opening the session. Starting a task never creates a named branch.

For a new detached task at the repository HEAD, `task.created.branch` records
the source branch if known. It is absent for a detached source, a fork, a
worker, a different base or an in-place task. Resume uses that original
observation even if the repository has since switched branches.

Work with or without a project. **A worktree is reserved for git repositories that have a commit**; never create a git repository to work around this rule. A plain folder is worked in place, and so is a repository when the client asks for `folder` (as Codex and OpenCode work: the dev server and the editor see each change; `confirmed` accepts it, and the kernel's profile guards the `.git` entry and its settings, `git_protected`, while a commit in place stays possible, except in a linked worktree, whose repository its kernel only reads: [permission modes](permission-modes.md)); a session without a project gets its `sessions/<task>` folder in data. In these two cases, no `.git` is written: private history is in `repos/folder-<hash>` (`create_task_in_folder`), shared by tasks in a folder, for checkpoints, diff and resume. `harness/placement.rs` in `orcharness-kernel-core` decides based on the folder's actual state; the interface shows branch and commits only for a worktree (`workspace` of the session).
This worktree is detached (`--detach`): the task has no branch. orcharness never lets git find its repository from there: the kernel could rewrite the `.git` file (since 29/11/2026 the kernel profile keeps a confined cell from replacing it on macOS, and on Linux while the file found at launch stays in place, `permission-modes.md`; nothing holds it on Windows, nor in Full access), so `orcharness-kernel-git` reads the git dir in the repository (`linked_git_dir`) and passes it as `--git-dir` on every command. Every new git call on a worktree goes through `orcharness-kernel-git`, never a direct `git -C <worktree>`. For the same reason, a task worktree (`worktrees/` in data) is never accepted as the project for another session (`placement`, `HarnessError::TaskWorktree`), and a folder where a task worked in place stays a folder permanently (decision of 06/11/2026), including subfolders: a `.git` that appeared since is not trusted, even after its sessions have been deleted, because there is no way to know who created it (since 06/12/2026, except a repository whose git places every confined session there held, below). The marker is in `worked-folders/` in data, next to the private history. This rule has a single owner, `written_by_a_task` in `orcharness-kernel-core`: `placement` and `create_task` follow it, on a path resolved once. Git runs no filters except `git-lfs` and `git-crypt` written as their installers (`known_filter`): the others are emptied on every command, and their files are stored as is. Do not expand this list to a path or a command with quotes. No command enters a submodule, or a repository a task made beneath the folder (since 25/12/2026): git would start another git there, on settings the task can write. A new command that compares files passes `SHALLOW` (`--ignore-submodules=dirty`; a setting is not enough, `.gitmodules` wins over it), `add_all` records their commits apart (`submodules::record`), and `submodules::changed` says whether their files are those of that commit. The settings of a repository are read once (`frozen.rs`, since 25/12/2026): the command follows a copy of them, in a common directory of its own (`GIT_COMMON_DIR`) kept in `scratch/.git-settings/` of the data. So a git call that prints the path of the common directory, or changes the settings, is one of `starts_nothing`, which run on the repository as it is. `harness_folder_kind` also returns the repository's current branch, saved in the local session's `base` (`HEAD` if unknown) and shown by `sessionPlace`; never show `branch` (the task id) as a branch.
A non-git folder may hold the repository of a worktree task (the user opens a session in their home): since 06/12/2026 it is accepted, and protected instead of refused (`HoldsTaskRepository` is gone). At each start and resume of a session in place, `Harness::held_git_dirs` reads from the journal every worktree task not deleted (one whose session failed to start included: it can still be reopened) and holds, when they lie in the folder, its common git dir, its checkout's `.git` entry, and the files its configuration includes (`include.path`, `includeIf.*.path`, whatever the condition, followed through, `orcharness_kernel_git::config_includes`). `build_task` adds them to the kernel's `write_denied` (why that is enough: the doc comment of `held_git_dirs`), `set_mode` keeps them, and `orcharness.write_file` refuses them in every mode, when the write is authorized and again when it runs (`TurnHandler::held_write`, compared as the policy compares protected paths). Includes are listed by the name git opens them by (`config_includes` resolves a relative one from the folder of the file as it was named, never through a link), then judged where they lead, their folders resolved as far as they exist (an alias of the folder included); one beneath a held git dir needs nothing more (an optional `.git/config.local`). Some cannot be held from a confined kernel: an included file absent from the folder (a path to come stays creatable on Linux and Windows), one reached through a link that lies in the folder (the link could be replaced by a file), or, for a repository the folder holds, a configuration file git cannot read or an include not resolved (`~user/`): `config_includes` returns what it resolved beside what failed, so a failure elsewhere refuses nothing here while every resolved include is still judged; such a kernel is refused (`HarnessError::UnholdableInclude`, at a start, a resume, and a change of mode into the sandbox), never one in full access, which is outside the sandbox, holds nothing, and opens the folder all the same, the user's choice. What a folder holds is read once per start or resume (`Held`), under `PLACEMENT` until the kernel is built and the folder's mark narrowed: no worktree task passes the mark in between. `harness_folder_kind` checks none of it. The folder's mark in `worked-folders/` now lists, as JSON, the places every kernel confined there held since its first session (`narrow_trust`: narrowed at each start and resume, emptied when a kernel of the folder runs unconfined, in full access or under `host`, and when its mode becomes so, before the mode changes: a mark that cannot be written leaves the mode as it was); `written_by_a_task` does not count the mark against a repository whose git dir or `.git` entry is listed, so such a repository keeps its worktree tasks. A mark made before this list, empty, trusts nothing, and a `.git` that appeared since is never listed. Tests (`resume/reopen.rs`): `a_folder_holding_the_repository_of_a_worktree_task_opens_with_its_git_dir_held`, `a_confined_cell_in_the_folder_cannot_write_the_held_git_dir` (real sandbox), `a_host_write_into_the_held_git_dir_is_refused`, `a_folder_holding_a_task_repository_opens_in_full_access`, `a_task_whose_session_failed_to_start_keeps_its_git_dir_held`, `a_file_the_held_configuration_includes_is_held_too`, `an_absent_file_the_held_configuration_includes_refuses_the_start`, `an_include_through_a_link_in_the_folder_refuses_a_confined_start`, `an_absent_include_through_an_alias_of_the_folder_refuses_a_confined_start`, `an_absent_include_beneath_the_held_git_dir_needs_nothing_more`, `an_unholdable_include_does_not_refuse_full_access`, `a_session_reopened_without_the_held_task_ends_the_trust_in_its_repository`, `a_broken_configuration_elsewhere_refuses_nothing_here`, `a_resolved_include_is_held_beside_one_that_failed`, `a_mark_that_cannot_be_written_leaves_the_mode_as_it_was`, `a_repository_held_by_every_session_around_it_keeps_its_worktrees`, `a_repository_around_which_a_session_ran_in_full_access_loses_its_worktrees`, `a_folder_holds_the_git_dir_or_the_git_entry_of_a_linked_checkout`; `a_folder_holding_a_worktree_task_s_repository_is_a_folder` (`rpc.rs`). Not covered: a held git dir absent at launch (its repository deleted) stays creatable on Linux and Windows, and a task reopened after its repository came back runs git on it; and `%(prefix)/` is not resolved. `includes_are_listed_by_the_name_git_opens_them_by` (`orcharness-kernel-git`).
A non-git folder is refused above 20,000 files or 2 GB (`check_size`). Only what a snapshot includes counts: what the folder's `.gitignore` files and the user's global one ignore, and, since 21/12/2026, the dependency and build folders at any depth even when no `.gitignore` names them (`GENERATED_FOLDERS` in `orcharness-kernel-git`: `node_modules`, `.pnpm-store`, `.venv`, `venv`, `target`, `dist`, `build`, `.next`, `.turbo`, `__pycache__`, `.cache`; a file of that name still counts, and so does such a folder when the user opens it as the session's folder). The refusal says which limit was passed, the entry of the folder that holds most of the files, and what to do (`git init` with a `.gitignore`, or a subfolder); it reaches the client readable, since `public_error` lets a request's error repeat the folder that request named as the session's (`session_folder` in `rpc.rs`), and only that. Traversal uses the `ignore` crate, not `git ls-files`, which lists the whole folder before its first line: 73 s on a personal folder, versus stopping at the limit.

The private history leaves the same folders out (`exclude_generated`: its own `info/exclude`, never a file in the folder, and the index of a history made before, at each opening). What it then does not protect: a change, a deletion or a new file inside `node_modules`, `dist`, `.venv` or the others is not in any checkpoint, so it does not appear in the session's changes, a restore or rewind does not bring those folders back to an earlier state, and the history keeps no copy of what the agent deletes there. What it still protects: every other file of the folder, as before, including a `dist.txt` or a `build.rs` beside them. Reinstalling or rebuilding is the way back for those folders, as in a Git repository that ignores them. Measured on the owner's `~/Documents/tmp` (21/12/2026, not a repository, about 101,700 files in 113 `node_modules`, read only, debug build): `check_size` 5 to 10 ms, the first opening (its snapshot of 518 files) 1.3 s, the next 0.2 s; it was refused before.
Without a repository, there is nothing to compare: the task's base is its starting state, so a diff is empty at first. The agent receives `NO_GIT_NOTE` (`orcharness-kernel-core/src/engine.rs`, through `engine_notes` in `session.rs`): a review reads the files without asking for a diff or running `git init`. The user sees this in the status line of Nouvelle session and in "Pas de dépôt git" (No git repository) on the thread rail.

## A copy of a folder already worked in

Every session of an app may work in place: its projects would then never give a separate copy again, to a scheduled task for
one. The rule above keeps its reason (a task may have written `.git`, so git is not run there all along for another one), and
gives way in one case: the new session asks for `placement: "worktree"`, and the repository is the user's, there before the
first session of the folder (`harness/task/repository.rs`, the rule of [variants](variants.md)). Code:
`harness/checkpoints/start.rs`.

- `harness_folder_kind` still answers `kind: "folder"` with `reason: "in-place"`: the default place does not change.
  `worktreeOnRequest: true` beside it says that a start asking for a worktree is accepted. `worktreeRefused` says why it is
  not: `no-repository` (none, or one that a session may have made, a `.git` that appeared since included) or `no-commit`.
- For `kind: "worktree"`, `workerWorktree: true` confirms that the repository can host a coordinator for writing workers.
  A linked checkout can share its common Git directory with a project previously used in place. In this case the field
  is false even though the checkout itself has never been used. A client cannot infer permission from the branch name,
  `worktreeOnRequest` or an absent field. The host checks placement again at admission, along with the mode and engine.
  See `start_admission::tests::a_keyed_start_gets_a_copy_of_a_folder_already_worked_in_place` in the host.
- The session works in place in a linked worktree beside the repository, `<repository>.worktrees/kernel-<taskId>`, on no
  branch, made without hooks. It starts from the last commit, as an ordinary worktree: what is not committed stays in the
  user's folder. `task.created.copy` names it.
- Its checkpoints are in a private history. Nothing of it is held from the sessions of the user's folder, which commit there
  as before. What an ordinary worktree does through the project (apply, publish, rebase, writing workers) is not offered.
- Its project is the user's folder: the trust given to its declarations there holds in the copy, as they were read.
- `harness_worktree_release` and `harness_delete` work on it ([deletion.md](deletion.md)). Variants have the same release.
- A stop while it is made leaves a note in the scratch folder of the task, and the next opening clears the copy
  (`Harness::clear_cut_starts`). One where somebody worked meanwhile stays.
- A folder that is a linked worktree of a repository worked in place answers `kind: "worktree"`, where an ordinary worktree
  is refused at its start. It gets a copy by the same rule.

Tests: `harness/checkpoints/start/tests.rs`, and on the wire `kernel/host/src/start_admission.rs`
(`a_keyed_start_gets_a_copy_of_a_folder_already_worked_in_place`,
`a_start_apart_is_refused_before_its_admission_without_a_repository_of_the_users`).

## Extra working directories

On a confined Unix host, `harness_status.extraDirectoriesProtocol: 1` allows up to
16 absolute folder paths in `harness_start.extraDirectories`. This is a new,
non-native Auto or Plan session without workers or an orchestration system.
Use `orcli --add-dir <folder>` repeatedly or `/add-dir <folder>` before the first
message. The daemon resolves aliases, rejects overlap with the project, another
grant, account stores, system locations and private data, and records the
accepted paths in `task.created.extraDirectories`. Reopening checks the original
device and inode. Recreating the directory at the same path requires a new session.

The kernel can use absolute paths there. Read-only kernels, including Plan, cannot
write. Git metadata stays protected. Host write helpers and search still use the
primary folder. Direct edits in other folders are **outside checkpoints, undo,
restore and apply**, even when the primary task uses a detached worktree.
Forking a task gives the fork no additional grants. Full and native modes cannot
be selected for a session with grants. Windows does not advertise this protocol.

### Rights folder by folder

With `harness_status.rootAttributionProtocol: 1`, `harness_start.rootAttribution: 1`
beside `extraDirectories` keeps rights folder by folder (`harness/roots.rs`). The
project (`primary`) is written as in any session. An additional folder is mounted
read-only for every process of the task, and written by the host alone, one file per
approval:

- `orcharness.write_file("<absolute path>", text)` raises a card whose `root` names the
  folder, whatever the mode and the rules allow. `harness_answer` with `allow` must
  repeat it (`rootId`), checked under the lock that consumes the card. An answer for the
  turn or the task covers that folder, never another one.
- The file is replaced by a rename, only if it is still the one the card showed. A link,
  a second name of a file, anything of a Git directory and a file that may hold a secret
  are refused without a card. Files there are not deleted or renamed.
- The answer of `harness_start` has `roots`, the folders kept with their ids.
  `harness_session_roots` reads them with their state. `harness_changes.roots` has what
  the task did in each, from what the host wrote; its other fields are the project's.
- `harness_root_restore` takes back everything the task did in one folder, between two
  turns, once per key. One file changed since by someone else keeps the whole folder as
  it is. The next message tells the model. Taking a turn back (`harness_undo_turn`)
  never touches an additional folder.
- `harness_publish_changes` takes `rootId: "primary"`. An additional folder is committed
  from its own checkout.
- A folder removed or replaced refuses its writes, a card already open included. The
  others go on, and the session reopens.

The journal holds an intent before each write (`root.write_intent`) and its end
(`root.wrote`, `root.write_failed`), with digests. Both versions of a file are private
copies in `root-blobs/<task>`, removed with the session. After a stop, the file itself
says whether a write took place; nothing is written again.

Host commands, Docker included, are unavailable in such a session: they write anywhere,
unseen. The grant is journaled with `asked: true`, so a version that does not know it
refuses to open the session.

An MCP server runs outside the sandbox with its user's rights: no host stops what it
writes, and none can prove whose a change is. The host looks at each additional folder
before and after a call (names, sizes and times, at most 20,000 entries, dependency
folders left out) and says what moved meanwhile: `root.observed` in the journal,
`observed` of `harness_changes.roots`, with the server, the tool and the files. The user
or another program may have made some of it, so nothing takes it back, and a file of the
task that moved this way counts as changed since (`shared/folder_watch.rs`).

**Orcharness Bash** keeps the same contract (`bash/src/daemon/roots.rs`), with these
differences:

- `extraDirectories` without `rootAttribution: 1` is refused: it has no other rights to
  give there.
- `<command> | put <path>` in the sandbox takes the place of `orcharness.write_file`. The
  tool the model sees stays `bash`; the system prompt names the folders and `put` only in
  a session that has some.
- An answer holds for one card (`once`), never for the turn or the session.
- The record is `roots/record.jsonl` in the session's folder, beside the kept versions.
  A session needs a project, and runs in Plan (`put` is refused) or Auto.

## A side chat reading a detached worktree

A local confined Unix Kernel outside container mode can advertise
`harness_status.worktreeReaderProtocol: 1`. A client opening a separate Plan
chat sends `harness_start.worktreeReader` with `taskId`, `created`,
`generation` and `identity` from the owner's `harness_worktree_proof`.
The owner keeps its checkout. The new session uses its private directory for
its journaled placement and checkpoints. Only the confined reader resolves the
owner's folder as the working directory. File search scans this same folder.

The host checks the checkout and its Git administrative binding before and
after acquiring a shared directory lock. A running reader prevents concurrent
release or deletion. A reader between turns holds no lock. Every new turn and
reopen must match the original proof in `task.created.worktreeReader`. A
checkout recreated at the same path has a different generation and requires a
new chat. Clients must keep the draft on failure.

Reader sessions stay in Plan. They cannot start workers, delegate, use
background jobs, switch to a writable mode or attach extra directories. This
capability is separate from a tool-free side question on a running turn.

## Side questions

`harness_side_question` accepts `taskId` and `question`, then returns `answer`. `harness_status.sideQuestionProtocol` announces support. The host reads a journal snapshot even during a turn. Codex and Claude answer on the same recorded account and model in a new, non-persistent conversation with an empty isolated working directory, no project access or tools, and a 60-second model request deadline. The question and answer stay out of the task journal, transcript and engine request trace.

The call takes one available engine place and never waits ahead of queued turns. The host refuses engines without a tool-free request path, tasks with a budget or turn limit, and sessions with secret taint or an orchestration system. The snapshot includes the latest recorded context. Output emitted after the snapshot becomes available to the next question.

## Rewritten texts

`harness_rewrite_text` rewrites one short text of the user, such as a dictation to clean up, away from any session. It takes `engine` (`claude` or `codex`), `instructions` (16 KiB at most) and `text` (32 KiB at most), and returns `text`. `model` and `effort` are optional: Claude Haiku 5.5 or Codex's own default, at `low` effort. The account is named as `harness_start` names it: `account` and `instance` for the Kernel, `account` and `accountHome` for Bash. `harness_status.rewriteTextProtocol` announces support in both.

The model gets no tool, project, session or project instruction, and works in an empty temporary folder. The text is given to it as data. Neither the text nor the answer is journaled. One request runs at a time on a host, for 30 seconds at most, without taking an engine place. The Kernel refuses it when the host has a budget, which could not count it.
