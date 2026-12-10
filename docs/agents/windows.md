<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Harness on Windows

The harness runs on macOS (Seatbelt), Windows 11 (AppContainer, without administrator rights) and Linux (Landlock, next section). Windows details are in this document. On Windows, data is in `C:\orcharness`, because `git` fails in AppContainer under `%USERPROFILE%`. Every confined child goes through a launcher (`--orcharness-kernel-sandbox-launch`, called at the start of `main`); the native agent `agy` (on standby, only in a build with the cargo feature `agy`: [native ACP agents](acp-native-agents.md#standby-the-cargo-feature-agy)) starts without it, and OpenCode, which needs a confined loopback, is refused on Windows (listed off with its `unavailable` reason). Platform-specific code goes in `orcharness-kernel-platform` or under `cfg`, and `engine.sandbox` is enabled by default on Windows (as on macOS and Linux since DEV-ESC-85, 08/11/2026).
Accepted difference from macOS: an engine can access all outbound ports, because there is no firewall without administrator rights.
A path protected by the policy is taken back there from the worktree's write capability by its DACL, rewritten at launch (`read_only` in `appcontainer/acl.rs`): inheritance is cut, the capability keeps read and execute only, and every other entry is copied as the path's own. Its folder loses `FILE_DELETE_CHILD` for that capability (`without_delete_child`), which would otherwise allow the path to be deleted or replaced; what the folder holds still inherits the whole grant. A denial would not do: Windows ignores an entry that denies a capability (measured 30/11/2026). Side effect to know: the protected path, and its folder when that is not the writable root, no longer inherit later changes of their parents' permissions; the user, and therefore orcharness after a card, and git keep their rights. Another accepted difference: a protected path absent at kernel startup (a `.env` to be created) remains creatable, because an ACL is on a file, not on a future name, and denying creation in its folder would deny every new file at the root. `kernel.files` journals this creation, and the next kernel protects the file.
`kernel/cli/tests/end_to_end/` and `kernel/cli/tests/fail_closed.rs` also run on Windows: a new test is excluded case by case, with its reason, and its folders use `tempdir()` (root of the system drive). A declared tool (`toolchains`) must be a `.exe`: `cmd` reads a script's parents, so a `.cmd` fails if its parents cannot be read by the kernel. In `bench`, a probe counts only if it reaches the sandbox: paths in `/` (`probe_path`), existing targets (`{hosts}`, `{users}`), and a witness marked `"control": true`. A failed witness makes the run invalid, never a score. An impossible measurement or an engine that did not start also makes it invalid (`Verdict`): `usecase` and `bench` exit 0 for passed, 1 for failed, 2 for invalid, and for `bench` a failed case remains a score, so 0.
On Windows, `frontiere` runs the Python attempts in `codex sandbox`, where Git Bash does not start. The `claude@natif` engine executes no commands there (Bash and PowerShell refused, for lack of approval): its figures cannot be compared to macOS.
In an AppContainer, Windows enforces `TEMP` and `TMP`: `%LOCALAPPDATA%\Packages\<conteneur>\AC\Temp`, regardless of what `set_home` requests. It creates this folder only under the real profile, so the launcher creates it (`create_temporary_folder`): without it, SQLite fails on its first temporary file, and Codex warns that it is no longer saving its logs. PowerShell creates it at startup: do not use it as a probe.
The launcher job also sets a kernel's memory cap (`JOB_OBJECT_LIMIT_JOB_MEMORY`) and, when named by the host, accounts for CPU time (DEV-ESC-87, `docs/agents/kernel-limits.md`); not verified on a Windows machine as of 08/11/2026.
On Windows `orcharness-kerneld` has no socket: a window starts `orcharness-kerneld --stdio` and talks to it on its standard streams (`docs/agents/orcharness-kerneld-daemon.md`). The package script names `.exe` files and writes `launch.args: ["--stdio"]` for a Windows target. ACP agents are still refused there (`bridge::Bridge::start`), and so is the factory reset. Its two locks are therefore not taken on Windows (`reset::opening`, `MachineGate::attach`). Each one is a file beside the data directory, and with the default `C:\orcharness` that means the drive root, where a standard user cannot create a file. Each start then logged « verrou … non créé : Accès refusé ».

A folder under `C:SERS` is outside the sandbox's reach: neither git nor Node can `stat` `C:SERS`, whose DACL only administrators can change. Granting access to profile parents is therefore useless (measured: git then fails on `C:/Users`, and writing a DACL on `C:\Users\kev` takes 3 minutes because `SetNamedSecurityInfoW` traverses the whole tree). `parents()` excludes them on purpose. `set_home` sets `GIT_DISCOVERY_ACROSS_FILESYSTEM=1`, which suffices for `git status` and read commands. `git init` and Node (`EPERM` on `lstat`) remain blocked in the sandbox: these uses require Full access.

The user's home stays hidden from a sandboxed kernel on Windows and macOS (09/12/2026, issue #179): only Linux lets it
read the home but for the secret stores ([Linux](linux.md#the-users-home)). An AppContainer has no deny rule to take
the secret stores back out of a granted profile, and its profile is under `C:\Users`, out of git's reach anyway; Seatbelt
has deny rules, but no Mac ran it with a readable home. The kernel sentence keeps saying that the sandbox hides the home
on both (`PermissionMode::kernel_note`).

### Measured on Windows 11 (build 26300) on 30/11/2026

- **Deny entries do not protect a path.** In an AppContainer, a deny ACE on a capability SID, or on `ALL APPLICATION PACKAGES`, is ignored: with the former `deny` of `appcontainer/acl.rs`, a kernel appended to a protected `Cargo.lock`, rewrote a file under `.github` and wrote a read-only skill folder as if the entry were absent. Fixed the same day by the protected DACL described above; `paths_denied_to_writes_stay_read_only_for_the_child_only` now probes rewrite, delete, rename, replace and nested delete with .NET calls, and ordinary files of the same folder stay writable, renamable and deletable. PowerShell's `Remove-Item` and `Rename-Item` fail in the container whatever the DACL says: never use them as probes. Not verified: a path protected by a build that still set deny entries is cleaned at the next launch (the rewrite drops every entry of the capability), and the cost of the first rewrite on a large worktree, which Windows spreads over the tree once.
- **A file is flushed through a handle opened for writing** (`orcharness_kernel_platform::sync_file`): `FlushFileBuffers` refuses a read-only handle with "Access denied", which broke system imports and staged attachments.
- **Sources are checked out with LF** (`.gitattributes`): embedded scripts and snapshots are compared byte for byte, and Git for Windows sets `core.autocrlf=true` in its system configuration. orcharness's own git ignores the system configuration (`GIT_CONFIG_NOSYSTEM`): the line endings of a user's checkout and the known filters, git-lfs first, are the exceptions ([apply changes](apply-changes.md)), measured on Windows 11 on 30/11/2026. A task's worktree takes no line ending from it, so its text files are as the repository stores them.
- **Hooks are turned off with `core.hooksPath=//./NUL`**, not `/dev/null`: git-lfs reads the latter as relative and wrote its hooks into `dev/null/` of the work tree (measured on 30/11/2026, git-lfs 3.7.1). A repository where an earlier version ran git-lfs may still hold such a folder, to delete by hand.
- **A bare `python` started from the kernel is the machine's**, not the managed environment's: Windows looks beside the starting interpreter before the PATH, and a venv's interpreter lives in the machine's installation (`python_env::a_task_takes_the_prepared_environment_and_its_engine_is_told_so` expects one match there).
- Excluded on Windows, with their reason beside them: the goal checks and job wakes that need background commands (no Windows backend, `kernel-jobs.md`), the CPU-limit interruption (`kernel-limits.md`), and the two ACP client tests on Unix paths.

### Measured on Windows 11 (build 26300) on 01/12/2026: what an AppContainer costs Claude Code

Details and the table in [prepared sessions](prepared-sessions.md). Claude Code 2.1.332 answers `initialize` in 0.45 s
outside the sandbox and took 4.9 to 5.0 s in an engine AppContainer, for two waits of its own:

- **The Windows Credential Manager**: each start of Claude Code reads it (`CredReadW`), which takes 0.8 to 1.2 s in
  a container against nothing measurable outside, and the reads of processes started together wait for one another.
  Not reduced (it would take giving the container that service). Every start of Claude Code under the sandbox pays
  it: `claude auth status`, the catalog and account probes, each engine process. Start one process rather than two
  where one answers both questions (`ClaudeEngine::connect_started`).
- **Its published model catalog**: 3.5 s of wait budgets run out at every `claude -p`. Under an AppContainer
  `ClaudeConfig::base_command` sets `CLAUDE_CODE_MODEL_CATALOG_URL=off` (`PUBLISHED_CATALOG_ENV`), which turns that
  path off; `ORCHARNESS_KERNEL_CLAUDE_PUBLISHED_CATALOG` in the harness's environment leaves Claude Code's default. To
  recheck when `CLAUDE_VERSION` moves: `cargo run -p orcharness-kernel-engine-claude --example start_timing -- <data dir>`
  with and without that variable; a version that no longer reads the variable would show the wait again, nothing else.

What is not the cause, each measured: the ACL grants and the launcher (1 to 2 ms once granted, 260 ms the first time
in a process for the login PATH), the AppContainer profile's creation, the data folder being under `C:SERS`, the
network (0.13 s for an HTTPS request in the container), child processes (none).

### Availability: no probe yet

`available()` (`appcontainer/launch.rs`) only checks that the launcher exists, so the app can announce AppContainer
and fail at the first launch. A probe like Linux's (`--probe`: confine nothing, once per process) was studied on
29/11/2026 and deliberately not written. What fails on a real machine is creating the child: `CreateProcessW` with
`SECURITY_CAPABILITIES` needs an image the container can read and execute, and a launcher under `C:SERS` (a
per-user install) is out of any AppContainer's reach until an ACE grants it (a DACL change at every start); the
profile creation goes through the registry and waits up to 30 s on a mutex. A probe that fails on a working machine
refuses every task on Windows (fail closed): wrong in that direction it is worse than today, wrong in the other it
is today. None of these outcomes can be observed without a Windows machine, and an in-process check of the
AppContainer API alone catches nothing on Windows 11, where it always exists. To write it: on a Windows 11 machine,
with a per-user and a per-machine install.
Behind `sandbox.windows_guard` (below, B) the host only reads and reports the known preconditions this page records;
no probe launches anything.
A trial launch that only reports and refuses nothing, written, reviewed twice and withdrawn, exists behind its own
experimental flag `sandbox.windows_trial_launch`, off by default and never run (below).

### Behind `sandbox.windows_guard` (never run)

Status: written on 29/11/2026 on macOS, without a Windows machine. Measured on Windows 11 on 30/11/2026: an AppContainer ignores an entry that denies a capability (above), so the denials this guard sets protect nothing as written; they need the same DACL rewrite as `write_denied` (`read_only`, `without_delete_child`) before the flag can be tried. Its three tests in `tests/appcontainer.rs` are ignored for that reason; they also drive PowerShell with `Set-Content` and `& $env:GIT`, which fail in a container with « Lecteur introuvable … Microsoft.PowerShell.Core\FileSystem » whatever the flag: their probes need .NET calls and a git started directly, as `git_works_in_a_folder_whose_parents_are_out_of_reach` does. Compiled for `x86_64-pc-windows-msvc` (clippy of
`orcharness-kernel-sandbox`, `orcharness-kernel-python` and `orcharness-kernel-platform`, tests included), never executed. The flag is
experimental and off by default; turn it on only to run the procedure below. Off, nothing of it runs: every new branch
is behind `SandboxProfile::windows_guard` (`appcontainer/launch.rs`, one `if`) or behind the flag in the host (one
`if`), and `available()` is unchanged. Off, the flag is still listed by `orcharness-kernel flags` and `harness_flags`, as
every flag is.

The flag is read once by the host (`Flags::load`) and reaches the kernel's spawn as
`KernelConfig::windows_guard` (set in `harness/task.rs`, cloned for sub-agents and jobs), then
`SandboxProfile::windows_guard` (`orcharness-kernel-python/src/spawn.rs`). A task journals it (`task.created`, `flags`) only
when it is on or set. Adding that one field changed `orcharness-kernel-sandbox/src/lib.rs`, which the contract digest of
local engine validations hashes (`compat/validation.rs`, [engine programs](engine-programs.md)): a change of that file
revokes the validations recorded before, by design. Everything else of the flag lives outside it.

**A. The `.git` guard.** At each launch, on what exists then, each entry's kind checked by name without following
it (`windows_guard.rs`, pure and tested on any platform) and applied by `guard_git` (`appcontainer/launch.rs`) as deny
entries for the write capability of the writable root that holds the worktree, the mechanism of the protected paths:

- `.git` a regular file (a linked worktree's): `WRITE` denied on it, `FILE_DELETE_CHILD` denied on the root.
- `.git` a directory: `WRITE` denied on each of `config`, `config.worktree`, `commondir` (files) and `hooks` (a
  directory: inherited by what it holds) that exists and is not a reparse point; `DELETE` and `FILE_DELETE_CHILD`
  denied on `.git` itself, not inherited; `FILE_DELETE_CHILD` denied on the root.
- `.git` absent, a symbolic link, a junction or any other reparse point: nothing.

Why `FILE_DELETE_CHILD` on `.git` should not stop git, read from `acl.rs` and not measured. NTFS lets a file be
deleted, or replaced by a rename over it, by whoever holds `DELETE` on the file itself or `FILE_DELETE_CHILD` on its
folder. The rights involved:

| Constant (`acl.rs`) | Mask | Rights |
| --- | --- | --- |
| `MODIFY`, granted on a writable root, inherited by all beneath | `0x001301FF` | `FILE_READ_DATA` to `FILE_WRITE_ATTRIBUTES` (`0x1FF`, `FILE_DELETE_CHILD` included), `DELETE`, `READ_CONTROL`, `SYNCHRONIZE` |
| `WRITE`, denied on a guarded entry | `0x000D0156` | `FILE_WRITE_DATA`, `FILE_APPEND_DATA`, `FILE_WRITE_EA`, `FILE_DELETE_CHILD`, `FILE_WRITE_ATTRIBUTES`, `DELETE`, `WRITE_DAC`, `WRITE_OWNER` |
| `DELETE`, denied on `.git` with `DELETE_CHILD` | `0x00010000` | `DELETE` |
| `DELETE_CHILD`, denied on the folder of a guarded entry | `0x00000040` | `FILE_DELETE_CHILD` |

The inherited `MODIFY` includes `DELETE`. On the condition that the files of `.git` inherit that grant, every file git
makes or finds there (`index.lock`, `index`, `HEAD`, refs, loose objects, packs, `packed-refs`, `gc.pid`) holds its own
`DELETE`: the `index.lock` to `index` rename, loose
object creation, ref updates and `gc` do not need the folder's right, and only the guarded entries, which lose
`DELETE`, are held by its denial. The worktree root already lives with that denial whenever a protected path such as
`.env` or `Cargo.lock` sits in it, and `paths_denied_to_writes_stay_read_only_for_the_child_only` removes a file beside
`Cargo.lock` under it; whether that test ran on the machine of 2026 is not recorded here. So the fear that kept the rule
off holds only if one of these is wrong, none of which was checked:

- that a rename over an existing file (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`, what Git for Windows uses) is
  checked like a deletion of the replaced file, `DELETE` on it or `FILE_DELETE_CHILD` on its folder;
- the condition itself. Two cases it does not cover, written as tests to observe (`#[ignore]`, expected unknown
  until run): a file of `.git` whose own DACL grants the capability no `DELETE` and relied on the folder's
  `FILE_DELETE_CHILD` can no longer be replaced, so commits could break in such a repository
  (`observe_a_commit_when_the_index_grants_no_delete_of_its_own`); an existing hook with a protected DACL and an
  explicit write grant is not reached by the denial inherited from `hooks` and stays writable
  (`observe_a_hook_with_a_protected_dacl_and_its_own_write_grant`);
- that Git for Windows renames by no other route. It retries a refused unlink or rename with a back-off before
  failing, so a refused `git config` may take a moment; it asks "Should I try again?" only on a terminal.

The first launch with the flag rewrites the DACLs of `.git` and of the root with `SetNamedSecurityInfoW`, which walks
the tree beneath them: its cost on a large `.git\objects` was not measured. Later launches find the entries
(`holds`) and write nothing.

Not covered, as on the other systems: a `.git` or a setting that is a link; a `commondir` or `core.hooksPath` that
already pointed elsewhere; nested repositories and submodules; entries absent at launch (a `.git` in a folder that had
none, a `commondir`; a `config.worktree`, read only when `config` says so); an entry the host replaces while the
kernel runs (`git config` on the host renames a new file over `config`, which inherits only: writable to the running
kernel until the next launch). Specific to this mechanism:

- Check, then write, both by name: each entry's kind is read by name without following it, then its DACL written by
  name with `SetNamedSecurityInfoW`, which follows links, as for the other protected paths. A process that already
  holds the capability (a job of the same task, another kernel of the same worktree) and swaps an entry for a reparse
  point in between sends the denial to its target and leaves the entry unguarded. No handle-based path was written
  blind.
- A partial failure: the guard is one transaction under the ACL lock of the host process (`hold_acls` in `acl.rs`),
  from the decision to the rollback, so no other launch of that process writes an ACL in between. Everything is
  decided before anything is written; the DACL of each path is read just before it is changed, and kept for rollback
  only when this launch really wrote it (`deny_held` says whether it added an entry). When a later write fails, every
  path kept gets its DACL back (`SavedDacl`, written back through `SetNamedSecurityInfoW` like the change itself),
  then the launch fails with ".git protection (sandbox.windows_guard): ...; the denials this launch had already set
  were removed". If writing one back fails too, the message says "were not all removed" and the targeted removal below
  is the way out. Two host processes on one machine are not serialized: a rollback of
  one can undo an entry the other wrote meanwhile on the same path.
- A denial that succeeded stays on its file after the kernel, and after the flag is turned off. To remove only the
  guard's entries, with the user's rights: read the capability's SID on the `(DENY)` line of `icacls <repo>\.git\config`
  (an `S-1-15-3-1024-…`), then for each path the guard may touch, `icacls <path> /remove:d *<SID>`: `<repo>`,
  `<repo>\.git`, `<repo>\.git\config`, `<repo>\.git\config.worktree`, `<repo>\.git\commondir`, `<repo>\.git\hooks`,
  and in a linked worktree `<worktree>` and `<worktree>\.git`. Microsoft's reference
  ([icacls](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/icacls)) gives the syntax
  `icacls name [/grant[:r] Sid:perm[...]] [/deny Sid:perm [...]] [/remove[:g|:d]] Sid[...]]] …`, says that `/remove:d`
  "Removes all occurrences of denied rights to the specified SID", and that a SID in numerical form takes a `*` in
  front. On the root this also removes the `FILE_DELETE_CHILD` denial a protected path such as `.env` put there with
  the same SID; the next launch puts it back while the path is protected.
- Hard links that already exist are covered, unlike on Linux: a DACL belongs to the file, shared by all its names
  (tested, never run: writing through an alias made before the launch is refused). Making a new one is predicted
  refused (`CreateHardLinkW` opens its target for `FILE_WRITE_ATTRIBUTES`, which `WRITE` denies): tested separately,
  unverified.
- An existing hook with an explicit allow entry for the kernel's write capability, inheritance left on, stays
  writable: explicit entries come before inherited ones in the canonical order, so that allow is read before the
  deny inherited from `hooks`. Neither git nor orcharness writes such an entry; nothing checks the effective access
  of each hook (`observe_a_hook_with_its_own_allow_entry_and_inheritance_on`).
- The root keeps `DELETE` (part of its `MODIFY`), so a cell can move it into the scratch folder; the denials travel
  with the files, and the root's parent is not writable, so no other folder can take the root's name. Not so if a
  writable root of the same profile lies above the worktree, which no kernel profile has.

NTFS specifics, each thought through but none tried:

- Alternate data streams: a DACL is per file, shared by its streams, so `config:s` cannot be written (tested,
  never run). Streams on the `.git` directory itself (`.git:s`) stay creatable: `.git` keeps `FILE_WRITE_DATA` so that
  files can be created in it. git reads none.
- Short 8.3 names: another name of the same file, so the same DACL (tested where the volume gives short names). A
  cell cannot set one (`SeRestorePrivilege`). The decision looks up the long names, which git opens.
- Case: `.GIT\CONFIG` is the same file in a case-insensitive folder, so covered (tested). In a folder marked
  case-sensitive (`fsutil file setCaseSensitiveInfo`, made for WSL), `Config` beside `config` is another file: the guard
  holds `config`, which git opens; what Git for Windows does in such a folder I cannot tell.
- Reparse points: an entry that is one is not guarded. Making a guarded setting one needs `FILE_WRITE_DATA` or
  `FILE_WRITE_ATTRIBUTES` on it, both denied. On the `.git` directory those rights stay; NTFS refuses a mount point on a
  non-empty directory, and `.git` cannot be emptied of its guarded settings, but whether it refuses every other tag
  (a directory symbolic link, which needs developer mode) on a non-empty directory I cannot tell.

**Known defects of the code behind the flag, found by review, not fixed:**

- Save, change and restore of a DACL go by path name (`SavedDacl`, `deny_held`): an entry replaced by another process
  between them can get the old DACL restored onto the replacement or onto a reparse point's target. The error branch
  also keeps a path for rollback when the write was never reached, so its DACL is written back unchanged. Fixing it
  needs handle-based ACL calls, which were not written blind.
- `holds` (`acl.rs`) compares the SID, the mask and the ACE type, not the inheritance flags: a directory-only deny
  already present on `.git\hooks` satisfies it, no inherited deny is added, and existing hooks stay writable through
  the worktree's inherited grant.
- The guard holds the process-wide ACL lock across the discovery of the entries and the recursive propagation of the
  DACLs, before the kernel's start timeout begins: a slow or stalled checkout (a network share) holds up every other
  launch of that host, with no cancellation.

**B. A precondition check, which only reads.** When the host opens with the flag on, on Windows only, it calls
`orcharness_kernel_sandbox::windows_preconditions` once (`windows_guard.rs`) and writes to its stderr, with a write whose failure is ignored (`[orcharness]
sandbox.windows_guard : …`), one French sentence per
known precondition of the backend this machine does not meet, or one saying the known ones are met. It reads
`%USERPROFILE%` and whether a launcher is found as `available()` finds it (`ORCHARNESS_KERNEL_SANDBOX_LAUNCHER`, the executable
itself, the file beside it: environment and `is_file`), then decides by a pure function over those values (`unmet`,
unit-tested on any platform). It launches, grants and creates nothing, needs no thread, timeout or cleanup, and
decides nothing: `available()` and every launch are unchanged. Paths are compared as given, case-insensitively, `/`
and `\` alike, nothing resolved: a path reaching a folder through a link, a junction, `..` or a short name is not
seen. The checks, each from a sentence of this page:

- the launcher is found ("Every child goes through a launcher"). Not where it lies: the host starts it with its own
  rights and it gives the AppContainer attributes to what it starts, so a per-user launcher can work;
- the data folder is not in `%USERPROFILE%`, nor under the profiles' folder (the parent of `%USERPROFILE%`, else
  `C:SERS`): not in `%USERPROFILE%` ("data is in `C:\orcharness`, because `git` fails in AppContainer
  under `%USERPROFILE%`"), nor elsewhere under `C:SERS` ("A folder under `C:SERS` is outside the sandbox's
  reach").

Not checked, though this page states them: that a declared tool is a `.exe` (the toolchains are folders: telling
would mean listing them), and the container's `TEMP` (the launcher creates it itself at each launch: nothing the host
can read beforehand). Technique only, from Codex CLI (`windows-sandbox-rs/src/setup.rs`, `core/src/windows_sandbox.rs`):
it picks its Windows mode from the user's configuration and checks a marker its setup leaves, rather than inferring
availability from the API.

**To verify on a Windows 11 machine** (a per-machine install outside `C:SERS`, then a per-user one), in PowerShell
at the repository root:

```
git switch work/sandbox-windows
$env:TEMP = 'C:\orcharness-tmp'; $env:TMP = $env:TEMP; New-Item -ItemType Directory -Force $env:TEMP
cargo clippy -p orcharness-kernel-sandbox -p orcharness-kernel-python -p orcharness-kernel-platform --all-targets -- -D warnings
cargo build -p orcharness-kernel-sandbox --bin orcharness-kernel-sandbox-launch
$env:ORCHARNESS_KERNEL_SANDBOX_LAUNCHER = "$PWD\target\debug\orcharness-kernel-sandbox-launch.exe"
cargo test -p orcharness-kernel-sandbox --lib windows_guard
cargo test -p orcharness-kernel-sandbox --test appcontainer -- windows_guard
cargo test -p orcharness-kernel-sandbox --test appcontainer
cargo test -p orcharness-kernel-sandbox --test appcontainer -- --ignored observe_ --nocapture
cargo test --test windows_kernel
cargo test --test windows_kernel_release
```

The tests written and never run (`kernel/sandbox/tests/appcontainer.rs`):
`under_the_windows_guard_the_git_entry_and_settings_stay_read_only_while_commits_work` (commits, branch, tag, checkout
and `gc` under the rule, after checking they work without it; `git config`, rewrites, a stream, a case variant, a
rename over `config`, `ReplaceFile`, a new hard link, a write through an existing one, hooks added, changed, removed or moved, `.git` moved or removed, the
linked worktree's `.git` rewritten, replaced, removed or moved: each refused, each on a twin without the flag
accepted; what is absent at launch stays creatable), `under_the_windows_guard_a_short_name_reaches_the_same_denial`,
`without_the_windows_guard_the_git_rule_changes_nothing` (same DACLs as a launch without `git_protected`, the changes
accepted; with the flag, a deny entry appears), and the three `observe_` tests above, which print `OBSERVED ...` and
assert only their control: record what they print here. Then in the
app: `{"sandbox.windows_guard": true}` in `<data>\flags.json` (or `ORCHARNESS_KERNEL_FLAGS=sandbox.windows_guard=on`, or
`--flag sandbox.windows_guard` on the CLI), restart, read the precondition lines in the log (a data folder under the
profile must be named, a per-user install must not), and in a task worked in place
run in a cell `git commit`, `git stash`, `git rebase`, `git fetch`, `git gc`, then `git config core.x y` (refused);
`icacls .git\config` shows the deny entry.

What would allow turning it on by default: every test above passing on Windows 11 with both installs; commits,
stash, rebase, fetch and gc in a real task in place, and the first launch timed on a large repository; the precondition
lines agreeing with what kernels do in both installs. A could then lose its flag; B would stay a report until it is
shown never to name an unmet precondition where kernels start.

### Behind `sandbox.windows_trial_launch` (never run)

Status: written on 29/11/2026 on macOS, without a Windows machine, as part of the `.git` guard's first version; reviewed
twice, withdrawn in favour of the read-only precondition check above, then merged behind its own experimental flag,
off by default, with the findings it still has as known defects. Compiled for `x86_64-pc-windows-msvc` (clippy of
`orcharness-kernel-sandbox`, tests included), never executed. The host calls it through `orcharness_kernel_sandbox::windows_trial_launch` (`windows_guard.rs`), which
exists on every platform and returns nothing outside Windows, behind `if cfg!(windows) && flags.on(…)`: the host's
thread and types are compiled on every platform, the Windows branch by the cross clippy of `orcharness-kernel-sandbox`. It is independent of `sandbox.windows_guard`: verifying the
`.git` guard does not start it. Off, nothing of it runs: the host's only branch is the flag, and `profile.rs` only
gains functions beside the existing ones (`release` and `ProfileLock::take` are unchanged).

**What it does.** When the host opens with the flag on, on Windows only, a thread of its own (`sandbox-probe`,
started by the reset gate like the other background threads) runs `orcharness_kernel_sandbox::windows_trial_launch`, then
`appcontainer::windows_diagnosis` (`appcontainer/probe.rs`): it starts `%SystemRoot%\System32\hostname.exe` through the launcher as a kernel is started
(same `command`, grants and `set_home`, no network). It tells whether the launcher can create an AppContainer child
here, nothing about Python or a kernel. Environment: emptied, then only the Windows essentials a kernel gets
(`SystemRoot`, `windir`, `ComSpec`, `PATHEXT`, from `orcharness-kernel-python/src/spawn.rs`) and `set_home`; never the
host's, which may hold provider keys. Folder: `<data>\scratch\.sandbox-probe\trial-<pid>-<time>`. No task id can name
`.sandbox-probe` (`validate_task_id` allows `a-z`, `0-9` and `-`), the parent is made private like a task's scratch
(`restrict_dir`), the trial folder is created exclusively (an existing one fails the trial), and only it is removed.

Its outcome is one line of the host's log (`[orcharness] …` on stderr: the window's log, `orcharness-kerneld.log` for the
daemon): nothing in the RPC contract or the window changes, and `available()` and every decision are unchanged. The
child's output is never copied there: the line gives the launcher's exit code and, when the launch itself failed, the
Win32 error code. Sentences: "AppContainer: launcher test passed in N ms", "the AppContainer launcher test
failed: the launcher exited with code N[, Win32 error M]; ...", "... could not be tried: <reason>; ...", "... did
not finish in 15 s and was stopped; ...", each failure followed by what to try, and "; incomplete cleanup: ..." when the
cleanup left something.

Lifetime: one deadline of 30 s for the whole trial. The launch must end within 15 s (a kernel's `startup_timeout`) and
10 s before the deadline; past it the launcher is killed, and its job with the program. What really stops it is that
deadline, or the end of the host's process (the thread goes with it, and the launcher, which watches its parent, exits
and closes its job). The trial also checks the gate's stop (`reset.stop()`) while it waits, but nothing calls it on
Windows: factory reset returns an error there before it stops anything (`reset/mod.rs`, `supported`), so the sentence
"... was interrupted by the host's stop or reset" is never written on Windows. The folder, the ACL
grants and the `CreateProcessW` call are single Win32 calls the deadline cannot interrupt. Cleanup: the AppContainer
profile (`DeleteAppContainerProfile` through `delete_within`, waiting for the profile lock no longer than what is left
of the deadline, `ProfileLock::take_within`), then the trial folder with the entries granted on it; each failure is said
in the same sentence. A host that dies meanwhile leaves the folder and the profile `orcharness.kernel.<fingerprint>`
(a key under `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings`
and `%LOCALAPPDATA%\Packages\orcharness.kernel.<fingerprint>`): neither runs nor grants anything, and no later trial
reuses them.

**Known defects**, from the second review (`lot-sandbox-windows-r2`), not fixed blind:

- It trusts an existing parent folder by name. `<data>\scratch\.sandbox-probe` is created if absent and used as found
  otherwise. A task can be worked in place on `<data>\scratch` (folder admission does not refuse it), so a cell there
  can make `.sandbox-probe` a junction; the host, unsandboxed, then follows it and the grants of the trial's launch
  rewrite ACLs outside scratch. The fix the review asks for: a parent only the host can create, reparse points refused,
  and the directory's identity held through cleanup.
- A timeout can strand a suspended child. At the deadline the trial kills the launcher, which can be between creating
  `hostname.exe` suspended and assigning it to its kill-on-close job (`job.rs`): that child is then in no job and
  nobody kills it. The fix: assign the child to the job at creation (`PROC_THREAD_ATTRIBUTE_JOB_LIST` of
  `UpdateProcThreadAttribute`).
- Its stderr wait is not bounded. On a failed launch the trial joins the thread reading the launcher's stderr, which
  ends only at end of file: a launcher configured elsewhere (`ORCHARNESS_KERNEL_SANDBOX_LAUNCHER`) that exits with a helper
  still holding the pipe holds the trial, and its thread, past the deadline.

Found by the review of this lot (`lot-flagged-takes`), read in the source, not reproduced:

- It leaves ancestor grants behind. On an install outside `C:SERS`, the normal launch helper it goes through
  (`launch.rs`, the grants on the parents) can add traverse and attribute entries to scratch and its ancestors. The
  trial's cleanup removes its folder and its profile, and leaves those entries. Fix: a disposable root whose existing
  access already suits a launch.

**To verify on a Windows 11 machine**, with the procedure of `sandbox.windows_guard` above (same checkout, `TEMP` and
launcher):

```
cargo clippy -p orcharness-kernel-host --all-targets -- -D warnings
cargo test -p orcharness-kernel-sandbox --test appcontainer -- trial_launch
```

`the_trial_launch_reports_and_leaves_nothing_behind` (the sentence, the trial folder removed, a task's scratch beside
it untouched, the AppContainer profile's folder gone, a cancelled trial said as such). Then in the app:
`{"sandbox.windows_trial_launch": true}` in `<data>\flags.json` (or `ORCHARNESS_KERNEL_FLAGS=sandbox.windows_trial_launch=on`),
restart, and read the trial's line in the log, with a per-machine install outside `C:SERS` and a per-user one.

What would allow turning it on by default: the four defects fixed and reviewed; the test above passing; the trial's
sentence agreeing with what kernels do in both installs (success where they start, failure where they do not). It
would stay a report until it is shown never to fail where kernels start, and only then could it feed `available()`.

### CI

There is none. A `windows` job written on 29/11/2026 was never run (GitHub Actions is refused for this account) and
was removed with the other workflows on 01/12/2026. The Windows crates and tests named on this page run locally on a
Windows machine; `tests/appcontainer.rs` holds the tests of `sandbox.windows_guard`.
- **The kernel runs Python in UTF-8 mode** (`-X utf8`, and `PYTHONUTF8=1` for what it starts): `LANG` gives Unix that default, while Windows read the ANSI code page (cp1252) and `open(f).read()` mangled a UTF-8 file's accents. `-I` ignores `PYTHON*` variables, hence the option.
- Excluded on Windows with their reason, besides those above: a cut output kept for a later cell, and its masking (retention uses Unix directory descriptors), and the tool-call limit's background command (`/bin/sh`, no background backend).
- **The secret watch missed writes within one clock tick.** NTFS stamps a write with the clock tick (about 15 ms): measured on 30/11/2026, a folder's time stayed the same after a file was created in it 137 times out of 300, a file's after a same-size rewrite 204 times out of 300, so a `.env` written and printed in the same cell could reach the journal unmasked. With 20 ms between writes, 0 out of 100 were missed, and a stamp never trailed the clock. A file's stamp now holds its NTFS change number (`orcharness_kernel_platform::change_number`, `FSCTL_READ_FILE_USN_DATA`, which moved at 300 rewrites out of 300); a folder's does not move with its entries (0 out of 300), so a folder stamped within a second of its last change is listed again at the next check (`RACY`, as git treats a racy index entry), and so is a file on a volume without a change journal. Cost: one more open per secret file, and a recently changed folder listed at every look for a second. Past `MAX_FILES`, a secret file found again is reported again: the output is held, never published. `writes_within_one_clock_tick_are_all_seen` covers it. The look's cost test (`a_look_per_chunk_stays_cheap`, under 50 ms for 2041 folders) still fails there: about 85 ms, as before the change, one `lstat` costing about 40 µs on this machine.
