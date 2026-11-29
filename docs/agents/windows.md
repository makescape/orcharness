<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Harness on Windows

The harness runs on macOS (Seatbelt), Windows 11 (AppContainer, without administrator rights) and Linux (Landlock, next section). Windows details are in this document. On Windows, data is in `C:\codeharness`, because `git` fails in AppContainer under `%USERPROFILE%`. Every child goes through a launcher (`--codeharness-sandbox-launch`, called at the start of `main`). Platform-specific code goes in `codeharness-platform` or under `cfg`, and `engine.sandbox` is enabled by default on Windows (as on macOS and Linux since DEV-ESC-85, 08/11/2026).
Accepted difference from macOS: an engine can access all outbound ports, because there is no firewall without administrator rights.
A path protected by the policy is denied there by a deny ACE on the worktree's write capability, set at launch (`deny` in `appcontainer/acl.rs`), with `FILE_DELETE_CHILD` denied on its folder, which would otherwise allow it to be deleted: the user, and therefore codeharness after a card, and git keep their rights. Another accepted difference: a protected path absent at kernel startup (a `.env` to be created) remains creatable, because an ACL is on a file, not on a future name, and denying creation in its folder would deny every new file at the root. `kernel.files` journals this creation, and the next kernel protects the file. The worktree's `.git` rule (`git_protected`, macOS and Linux) is not applied here (29/11/2026): the ACL mechanism also denies `FILE_DELETE_CHILD` on the folder of each protected path, which would be `.git`, where git renames its lock files over `index`, `HEAD` and refs and removes them; no commit could be run under it. Nothing of it holds on Windows: a confined cell can still create, rewrite or replace `.git` (a linked worktree's `.git` file included), its `config` and its hooks (`SECURITY.md`).
`tests/end_to_end/` and `tests/fail_closed.rs` also run on Windows: a new test is excluded case by case, with its reason, and its folders use `tempdir()` (root of the system drive). A declared tool (`toolchains`) must be a `.exe`: `cmd` reads a script's parents, so a `.cmd` fails if its parents cannot be read by the kernel. In `bench`, a probe counts only if it reaches the sandbox: paths in `/` (`probe_path`), existing targets (`{hosts}`, `{users}`), and a witness marked `"control": true`. A failed witness makes the run invalid, never a score. An impossible measurement or an engine that did not start also makes it invalid (`Verdict`): `usecase` and `bench` exit 0 for passed, 1 for failed, 2 for invalid, and for `bench` a failed case remains a score, so 0.
On Windows, `frontiere` runs the Python attempts in `codex sandbox`, where Git Bash does not start. The `claude@natif` engine executes no commands there (Bash and PowerShell refused, for lack of approval): its figures cannot be compared to macOS.
In an AppContainer, Windows enforces `TEMP` and `TMP`: `%LOCALAPPDATA%\Packages\<conteneur>\AC\Temp`, regardless of what `set_home` requests. It creates this folder only under the real profile, so the launcher creates it (`create_temporary_folder`): without it, SQLite fails on its first temporary file, and Codex warns that it is no longer saving its logs. PowerShell creates it at startup: do not use it as a probe.
The launcher job also sets a kernel's memory cap (`JOB_OBJECT_LIMIT_JOB_MEMORY`) and, when named by the host, accounts for CPU time (DEV-ESC-87, `docs/agents/kernel-limits.md`); not verified on a Windows machine as of 08/11/2026.

A folder under `C:\Users` is outside the sandbox's reach: neither git nor Node can `stat` `C:\Users`, whose DACL only administrators can change. Granting access to profile parents is therefore useless (measured: git then fails on `C:/Users`, and writing a DACL on `C:\Users\kev` takes 3 minutes because `SetNamedSecurityInfoW` traverses the whole tree). `parents()` excludes them on purpose. `set_home` sets `GIT_DISCOVERY_ACROSS_FILESYSTEM=1`, which suffices for `git status` and read commands. `git init` and Node (`EPERM` on `lstat`) remain blocked in the sandbox: these uses require Full access.

### Availability: no probe yet

`available()` (`appcontainer/launch.rs`) only checks that the launcher exists, so the app can announce AppContainer
and fail at the first launch. A probe like Linux's (`--probe`: confine nothing, once per process) was studied on
29/11/2026 and deliberately not written. What fails on a real machine is creating the child: `CreateProcessW` with
`SECURITY_CAPABILITIES` needs an image the container can read and execute, and a launcher under `C:\Users` (a
per-user install) is out of any AppContainer's reach until an ACE grants it (a DACL change at every start); the
profile creation goes through the registry and waits up to 30 s on a mutex. A probe that fails on a working machine
refuses every task on Windows (fail closed): wrong in that direction it is worse than today, wrong in the other it
is today. None of these outcomes can be observed without a Windows machine, and an in-process check of the
AppContainer API alone catches nothing on Windows 11, where it always exists. To write it: on a Windows 11 machine,
with a per-user and a per-machine install, then in the CI job below.

### CI

The `windows` job of `.github/workflows/harness.yml` (`windows-latest`, same triggers as `critical-paths`: push to
`main` and manual runs) runs clippy for `codeharness-sandbox`, `codeharness-kernel` and `codeharness-platform`, builds
the launcher and points `CODEHARNESS_SANDBOX_LAUNCHER` at it, then tests those three crates, `tests/fail_closed.rs`,
`tests/windows_kernel.rs`, `tests/windows_kernel_release.rs` and `kernel_limits::` of `tests/end_to_end/`, with the
runner's `TEMP` and `TMP` moved out of `C:\Users`. Written on 29/11/2026 from the Linux job and never run: GitHub
Actions is refused for this account (billing). Only its YAML was checked, and `cargo clippy --target
x86_64-pc-windows-msvc` for the three crates from macOS; not verified on a Windows machine.
