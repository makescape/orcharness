<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Harness on Linux

On Linux, the `landlock` backend (DEV-ESC-27, `codeharness-sandbox/src/linux/`) is selected without an environment variable as soon as the kernel has Landlock ABI 4 (Linux 6.7: files and TCP ports) and unprivileged user namespaces work, including `/proc` in the PID namespace; otherwise there is no backend, and the refusal names the situation and what to do (table under "When the sandbox cannot start"). A probe (`--probe` of the launcher) checks this once per process. `CODEHARNESS_SANDBOX=none` always refuses; `host` (`codeharness-server`) and `container` (bench), when explicitly selected, take precedence over Landlock. `codeharness-server` (SSH machine) also uses Landlock when available on the machine, and sets `CODEHARNESS_SANDBOX=host` only as a fallback, with the reason for that refusal (DEV-ESC-86, 08/11/2026, `remote-hosts.md`); the static musl binary compiles and applies Landlock and seccomp as they are (measured on 08/11/2026 in Docker, aarch64).
Measured on Linux 7.2 (OrbStack, aarch64), ABI 10, in a `rust:1` container launched with `--security-opt seccomp=unconfined` (Docker's seccomp profile refuses `unshare`) and `--security-opt systempaths=unconfined` (a masked `/proc` cannot be remounted), never `--privileged`.

Every child goes through a launcher, as on Windows: the executable itself (`--codeharness-sandbox-launch`, `run_launcher_if_asked` at the start of `main`), or the `codeharness-sandbox-launch` binary next to a test binary. No `pre_exec`: the harness has threads, and after a `fork` it could neither allocate nor enter a user namespace (`unshare(CLONE_NEWUSER)` is refused for a process with multiple threads). Three processes: the launcher, held by the caller, enters new user (same uid), mount and PID namespaces, prepares mounts and relays its signals; init, PID 1 in the namespace, mounts its `/proc`, reaps orphans and dies with the launcher (`PDEATHSIG`); the program is confined by Landlock then seccomp just before its `exec`. When init dies, the kernel kills the whole PID namespace: a `setsid` or double `fork` from a cell survives neither its kernel nor the harness. The launcher exits like the program (code or same signal). A cell sees the pids in its namespace, not those of the host.

Confinement does not use cgroup v2: only the `user@<uid>.service` subtree of a systemd session is delegated to the user; an SSH session is not, and Docker mounts `/sys/fs/cgroup` read-only (measured). The PID namespace serves this role without root or delegation. A kernel's memory and CPU caps (DEV-ESC-87) use cgroup v2 when delegated, otherwise monitoring from the host: `docs/agents/kernel-limits.md`.

- **Files**: Landlock only grants access, so access is granted root by root around denied roots (`default_denied_roots`: `/home`, `/root`, `/tmp`, `/var/tmp`, `/dev/shm`, `/run/user`, `/run/media`, `/media`, `/mnt` and `$HOME`), then the task paths. Landlock allows `stat`: in the mount namespace, each denied root is covered with an empty, read-only tmpfs where task paths are remounted in their place (`ns::hide`). A denied path therefore responds as "absent" (`FileNotFoundError`), not "refused": tests normalize this to the macOS case (`hidden_is_refused`). A folder containing a denied path (`/`, `/run`) cannot be listed.
- **Protected paths** (`write_denied`): remounted read-only onto themselves (`ns::protect`): writing returns `EROFS`, deleting or renaming returns `EBUSY` (mount point), a hard link returns `EXDEV`. Accepted differences, as on Windows: a path absent at launch (a `.env` to be created) remains creatable (why, below), and moving a parent folder of a nested protected path carries the mount with it, thus freeing the name. The worktree's `.git` (`git_protected`) is held at each launch by the launcher itself (`ns::protect_git`), by descriptors: `<worktree>/.git` is opened once with `O_PATH | O_NOFOLLOW` and the kind seen on that descriptor decides, so a `.git` that changed kind after the parent planned the launch is held as it is then, never as it was (a read-only bind of a whole `.git` directory would stop commits in place). A regular file (a linked worktree's) is bound read-only over itself; in a directory, each of `config`, `config.worktree`, `commondir` and `hooks` that exists and is not a link is bound read-only, then the directory is bound over itself writable with those mounts inside it, so that it cannot be renamed or removed (a mount point is busy) while objects, refs and the index stay writable. Each bind is made from the descriptor onto the same descriptor with the mount API (`open_tree`, `mount_setattr`, `move_mount`): nothing is looked up by name again. The probe (`--probe`) makes the same read-only bind once, on a folder of a tmpfs it mounts in its own namespace, and checks that a write there fails: an environment that refuses these three calls (a seccomp profile that allows `mount` but returns `ENOSYS` for `open_tree`) is refused at backend selection, worded as below (`mount_api_refusal`), instead of failing every launch in a worktree with a `.git`. The guarantee is narrower than on macOS: entries that exist at launch, while they stay in place. A bind holds the inode found then; when the host replaces the entry (`git config` renames `config.lock` over `.git/config`), Linux detaches the bind and the new file inherits the worktree's write grant until the next launch binds it (measured: `a_git_entry_the_host_replaces_is_held_again_only_at_the_next_launch`). An entry absent at launch (`commondir`, a `.git` in a folder that had none) stays creatable; a link is not held. The worktree root cannot be moved: its folder is not writable (Landlock) and it is a mount point under a hidden root. Measured in the container above (Linux 7.2, git 2.47): commits, branches and tags in place pass; the settings cannot be rewritten, replaced by rename, removed or hard-linked; `.git` cannot be moved or removed; a linked worktree's `.git` file cannot be rewritten, replaced or moved; each refusal passes on a twin without the rule, and removing the bind of `.git` itself let `mv .git moved && mkdir .git` through (`the_worktrees_git_entry_and_settings_stay_read_only_while_commits_work`, `the_launcher_holds_the_git_entry_it_opens_not_the_one_planned`).
- **Network**: the kernel opens no socket (seccomp on `socket(2)`: no TCP, UDP, Unix or netlink), and Landlock refuses all TCP. An engine (`Services::Engine`) can access TCP 443 and 53 (Landlock), listens on no port, and opens only IP and netlink (seccomp), never a Unix socket: no SSH agent, D-Bus, or the secret stores behind them. A `stdio+net:` server (`Services::Network`) can access any TCP port, without listening. Accepted difference: UDP to any host and port remains open to engines and `stdio+net:`, because Landlock does not filter UDP and DNS needs it (like outbound ports on Windows). `socketpair(2)` remains allowed.
- **The rest**: seccomp also refuses the kernel keyring (`keyctl`, `add_key`, `request_key`), io_uring (which opens sockets without `socket(2)`) and injecting keystrokes into a terminal (`TIOCSTI`, `TIOCLINUX`). The program cannot signal or trace anything outside its namespace (PID namespace, `ptrace` rule and Landlock ABI 6 scopes). `SECBIT_NOROOT`: root in the namespace regains no capabilities at `exec`.
- `writable_siblings` is refused, as under AppContainer: Landlock grants a folder, not a family of future names. The Claude CLI Account therefore does not run under `engine.sandbox` (`CLI_UNSANDBOXABLE`), enabled by default since 08/11/2026 (DEV-ESC-85, details in `permission-modes.md`): refused with this message, never launched outside the sandbox. OpenCode (`EngineLoopback`) is refused there as well.

### Known limits

- The default data folder is still `~/Library/Application Support/codeharness` on Linux, a macOS-style path; `CODEHARNESS_DATA` (host, `codeharnessd`) or `--data` (CLI) chooses another.
- Moving it to the XDG location was tried and withdrawn on 29/11/2026: the new location first has to be reconciled with the sandbox's denied roots (a data home reached through a symlink, a store under a folder opened as a task) and with existing installations before it can be the default.

### When the sandbox cannot start

A refusal (`linux/diagnose.rs`, worded only once a check has failed; what is refused does not depend on it) says three
things, in this order:

1. what failed, as the launcher saw it: the Landlock version query and its errno or the ABI found, or the namespace step
   (`unshare`, `/proc/self/setgroups`, `uid_map`, `gid_map`, the private mounts) and its errno;
2. what was read, each fact with its source and never as a conclusion: `osrelease`, the list of
   `/sys/kernel/security/lsm` (or `illisible`), each user-namespace sysctl present on this kernel and its value, the
   `Seccomp:` mode of `/proc/self/status`, the container marker seen (`/.dockerenv`, `/run/.containerenv`), WSL1 or
   WSL2 as told by `osrelease`;
3. the remedies those readings make relevant, each opened by its reading, sorted by breadth (a rank in the code, so no
   branch can misorder them): scoped to this program, then a machine-wide setting that enables a feature, then a newer
   kernel, last what turns a protection off whole (for this container, then for the whole machine). When no reading
   explains the failed step, it says so.

The readings never hold the refusal: each file is opened without blocking, read only if it is a regular file and for
at most 16 KiB (a FIFO or a device bound over a path is `illisible`), and the whole reading runs on a thread of its own
with 2 s to answer (a file on a stalled FUSE or network mount, `/proc/self/exe` included); past that the refusal says
what failed and that nothing could be read. Not covered: the thread left behind stays until its read returns (one at
most in the host, whose status is cached), and a thread held in I/O the kernel cannot interrupt delays the launcher's
exit; the launcher's normal path reads and writes `/proc/self` without a bound anyway (`ns::enter`), so a machine
whose `/proc` stalls could not start a sandbox before this change either.

In every case the whole Linux backend is refused: no kernel, engine or MCP server starts (fail closed;
`codeharness-server` falls back to `host` with this reason).

| Reading (and the failed step it must match) | Remedy it makes relevant | Breadth |
|---|---|---|
| `kernel.apparmor_restrict_unprivileged_userns = 1` (Ubuntu 23.10 and later), any namespace step | An AppArmor profile granting `userns,` to the launcher (path in the message), loaded with `apparmor_parser -r` | program |
| `Seccomp: 2`, Landlock query failed | Allow `landlock_create_ruleset`, `landlock_add_rule`, `landlock_restrict_self`: in a container, a profile derived from its own; outside, the systemd unit's `SystemCallFilter=` | program |
| `Seccomp: 2`, `unshare` or private-mount step | Allow `unshare` (`CLONE_NEWUSER`, `CLONE_NEWNS`, `CLONE_NEWPID`) and `mount` (the launcher uses no `clone` with namespace flags, no `pivot_root`): container profile, or the unit's `RestrictNamespaces=` and `SystemCallFilter=` | program |
| `lsm` list read without `landlock`, Landlock query failed | Enable it (`lsm=` on the kernel command line; under WSL2 `kernelCommandLine` in `.wslconfig`) if built in (`CONFIG_SECURITY_LANDLOCK`, `/boot/config-<version>`), otherwise a kernel that has it | machine setting |
| `lsm` list unreadable (securityfs not mounted, often in a container), Landlock query failed | Look for `landlock` there (on the host for a container), then as above | machine setting |
| `kernel.unprivileged_userns_clone = 0` (Debian's patch), `unshare` step only | `sysctl -w kernel.unprivileged_userns_clone=1`, kept in `/etc/sysctl.d` | machine setting |
| `user.max_user_namespaces = 0`, `unshare` step only | A positive value | machine setting |
| Landlock query failed, and ABI below 4 or `osrelease` before 6.7 (not listed for a namespace refusal) | A 6.7 or newer kernel (under WSL2: a WSL release shipping one, or `kernel=` in `.wslconfig`) | kernel |
| WSL1 (`osrelease` ending in `-Microsoft`) | Convert the distribution to WSL2 (`wsl --set-version <distribution> 2`) | kernel |
| `Seccomp: 2` and a container marker, with the program-scoped remedy above | Last resort only: `--security-opt seccomp=unconfined` (our test recipe), never `--privileged` | protection off, this container |
| `kernel.apparmor_restrict_unprivileged_userns = 1`, any namespace step, after the profile above | Last resort: that sysctl at 0, which lifts the restriction for the whole machine | protection off, whole machine |
| `/proc` of the namespace refused (separate message, `ns::PROC_HELP`) | `--security-opt systempaths=unconfined` | protection off |

A profile for the AppArmor remedy (path to adapt), in `/etc/apparmor.d/codeharness`:

```
abi <abi/4.0>,
include <tunables/global>
profile codeharness /opt/codeharness/codeharness flags=(unconfined) {
  userns,
}
```

Cannot start today, from the kernel each ships by default (not run on those systems): Debian 12 (6.1), RHEL 9 and its
rebuilds (5.14), Ubuntu 22.04 GA (5.15), WSL2 on its 6.6 kernel, WSL1, and Ubuntu 24.04 without the AppArmor profile or
sysctl above (its 6.8 kernel has ABI 4). Unit tests of `diagnose.rs` replay those machines (facts shown and ordered
remedies), a filtered container with the AppArmor restriction on, an `lsm` list without `landlock` under a filter, a
systemd filter outside a container, and a launcher failing at `uid_map` with `unprivileged_userns_clone = 0`. Run for
real on 29/11/2026 on Linux 7.2 (OrbStack): under Docker's default seccomp profile (uid 1000), and with
`user.max_user_namespaces = 0` in a nested user namespace. The AppArmor, Debian sysctl, WSL and old-kernel messages
were not seen on a real machine.

### Why a protected path absent at launch stays creatable

Studied on 29/11/2026 and deliberately not done. Codex CLI covers the case by mounting an empty file or a read-only tmpfs
on the missing name; we could do the same in our mount namespace, but no design leaves nothing on the real file system:

- A mount needs an existing target. The mount namespace isolates the mount table, not the files: a placeholder created
  for the mount is a real, empty `.env`, `Cargo.lock` or `bun.lock` in the user's worktree. Landlock grants hierarchies,
  never a name, and seccomp cannot read a path: neither can refuse one name while its folder stays writable. Covering
  the parent folder (read-only tmpfs, overlay) would take its writes away from the real folder.
- Removing the placeholder from outside lifts the protection without a word. Since Linux 3.18, `unlink` or `rename` of a
  path mounted in another namespace succeeds and detaches that mount there. Measured on Linux 7.2 (OrbStack, `unshare
  -Urm`, a placeholder bound read-only onto itself): inside, writing, `rename` onto it, `link` onto it and `mkdir` in it
  are refused (`EROFS`, `EBUSY`, `EEXIST`), the folder stays writable; then `rm .env` on the host succeeds, and the next
  `echo x > .env` inside succeeds and lands in the real file. `git clean`, `git stash -u`, the user, or the end of another
  launch on the same worktree (kernel, engine, MCP server: each launch would make and remove its own) all do that.
- What the user sees during a run: `git status` lists `?? .env`, `?? Cargo.lock`, `?? bun.lock` in a project that has
  none (an empty `.github` does not show). A host tool fills a placeholder as if it were absent: `cargo metadata` wrote a
  145-byte `Cargo.lock` into the empty one. After `kill -9` of the launcher the placeholders stay, and the next start
  cannot tell its own empty file from one the user made or a tool filled; telling them apart takes a registry with locks
  and owner pids, as Codex keeps, for a protection that any `rm` removes.

The promise would hold only as long as nobody touches the worktree from outside, and would cost visible files in every
project. Absent protected paths therefore stay creatable, as on Windows; the broker still asks a card for each `fs.write`
to them, and a path created during a task is protected from the next launch on.

### Bench only: the reviewer's kernel without namespaces

In `container` mode (`tbench` build, feature `container` of `codeharness-sandbox`) no child is wrapped, except the
read-only kernel of an auxiliary session (reviewer, compaction summary: `KernelConfig::confined_in_container`, set
by `runtime/auxiliary.rs`). It goes through the same launcher in a mode without namespaces (`--landlock-only`,
`linux/landlock_only.rs`, unknown to the default build): descriptors above 4 closed, every capability dropped,
`no_new_privs`, the rules of `rules.rs` with every right of ABI 6 required (signal and abstract-socket scopes
included), then `filter::program_without_namespaces` (the kernel's filter plus `chmod`/`chown`/xattr/`utime`,
`ptrace`, `process_vm_*`, `pidfd_getfd`, `setsid`, `setpgid`, `unshare`, `setns`, and limits or scheduling of
another process), and `exec` in place. A probe (`--probe-landlock-only`) runs the whole confinement once per
process; when it fails, the auxiliary session is refused. Works under Docker's default seccomp profile (measured
on Linux 7.2, ABI 10, as root and as uid 1000); limits and tests: `tools/bench/decisive/README.md`, G2.
