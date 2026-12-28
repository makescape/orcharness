<!-- Moved verbatim from AGENTS.md on 2026-11-08; the short English rule lives in AGENTS.md. -->

## Harness on Linux

On Linux, the `landlock` backend (DEV-ESC-27, `orcharness-kernel-sandbox/src/linux/`) is selected without an environment variable as soon as the kernel has Landlock ABI 4 (Linux 6.7: files and TCP ports). With unprivileged user namespaces (including `/proc` in the PID namespace), it confines fully, as described below; where the launcher may not make them but `/usr/bin/bwrap` may, it confines fully the same way through bubblewrap (section "Through bubblewrap"). Where they are refused to both (Ubuntu 23.10 and later with `kernel.apparmor_restrict_unprivileged_userns=1`, a container's seccomp profile), it falls back to Landlock and seccomp alone, a partial confinement that needs Landlock ABI 6 (Linux 6.12) and says what it loses (section "Without user namespaces: partial confinement"). Without Landlock ABI 4, or without namespaces nor ABI 6, there is no backend, and the refusal names the situation and what to do (table under "When the sandbox cannot start"). A probe (`--probe` of the launcher) checks this once per process. `ORCHARNESS_KERNEL_SANDBOX=none` always refuses; `host` (`orcharness-kernel-server`) and `container` (bench), when explicitly selected, take precedence over Landlock. `orcharness-kernel-server` (SSH machine) also uses Landlock when available on the machine, and sets `ORCHARNESS_KERNEL_SANDBOX=host` only as a fallback, with the reason for that refusal (DEV-ESC-86, 08/11/2026, `remote-hosts.md`); the static musl binary compiles and applies Landlock and seccomp as they are (measured on 08/11/2026 in Docker, aarch64).
Measured on Linux 7.2 (OrbStack, aarch64), ABI 10, in a `rust:1` container launched with `--security-opt seccomp=unconfined` (Docker's seccomp profile refuses `unshare`) and `--security-opt systempaths=unconfined` (a masked `/proc` cannot be remounted), never `--privileged`.

Every child goes through a launcher, as on Windows: the executable itself (`--orcharness-kernel-sandbox-launch`, `run_launcher_if_asked` at the start of `main`), or the `orcharness-kernel-sandbox-launch` binary next to a test binary. No `pre_exec`: the harness has threads, and after a `fork` it could neither allocate nor enter a user namespace (`unshare(CLONE_NEWUSER)` is refused for a process with multiple threads). Three processes: the launcher, held by the caller, enters new user (same uid), mount and PID namespaces, prepares mounts and relays its signals; init, PID 1 in the namespace, mounts its `/proc`, reaps orphans and dies with the launcher (`PDEATHSIG`); the program is confined by Landlock then seccomp just before its `exec`. When init dies, the kernel kills the whole PID namespace: a `setsid` or double `fork` from a cell survives neither its kernel nor the harness. The launcher exits like the program (code or same signal). A cell sees the pids in its namespace, not those of the host.

Confinement does not use cgroup v2: only the `user@<uid>.service` subtree of a systemd session is delegated to the user; an SSH session is not, and Docker mounts `/sys/fs/cgroup` read-only (measured). The PID namespace serves this role without root or delegation. A kernel's memory and CPU caps (DEV-ESC-87) use cgroup v2 when delegated, otherwise monitoring from the host: `docs/agents/kernel-limits.md`.

- **Files**: Landlock only grants access, so access is granted root by root around denied roots (`default_denied_roots`: `/home`, `/root`, `/tmp`, `/var/tmp`, `/dev/shm`, `/run/user`, `/run/media`, `/media`, `/mnt` and `$HOME` (a task's kernel reads `$HOME` but for its secret stores since 09/12/2026: [the user's home](#the-users-home)), plus orcharness's data directory wherever it lies, since 02/12/2026: a `ORCHARNESS_KERNEL_DATA=/var/lib/orcharness` holds the accounts' logins under a root granted otherwise; a task folder that holds it is refused, `refuse_enclosing`), then the task paths. Landlock allows `stat`: in the mount namespace, each denied root is covered with an empty, read-only tmpfs where task paths are remounted in their place (`ns::hide`). A denied path therefore responds as "absent" (`FileNotFoundError`), not "refused": tests normalize this to the macOS case (`hidden_is_refused`). A folder containing a denied path (`/`, `/run`) cannot be listed.
- **Protected paths** (`write_denied`): remounted read-only onto themselves (`ns::protect`): writing returns `EROFS`, deleting or renaming returns `EBUSY` (mount point), a hard link returns `EXDEV`. One beneath a writable root that the parent cannot resolve for another reason than its absence (`EACCES` on a folder of its way the user cannot cross) refuses the launch since 02/12/2026, with or without namespaces: `protected path <path> unreadable (<errno>) under a writable folder of the sandbox: make the folder traversable or remove it from the protected paths`; before, it was dropped, its folder writable (`a_protected_path_that_cannot_be_resolved_refuses_the_launch_beneath_a_writable_root`). Outside every writable root it is read-only already and is dropped, never a refusal. Accepted differences, as on Windows: a path absent at launch (a `.env` to be created) remains creatable (why, and the experimental flag that holds it, below), and moving a parent folder of a nested protected path carries the mount with it, thus freeing the name. The worktree's `.git` (`git_protected`) is held at each launch by the launcher itself (`ns::protect_git`), by descriptors: `<worktree>/.git` is opened once with `O_PATH | O_NOFOLLOW` and the kind seen on that descriptor decides, so a `.git` that changed kind after the parent planned the launch is held as it is then, never as it was (a read-only bind of a whole `.git` directory would stop commits in place). A regular file (a linked worktree's) is bound read-only over itself; in a directory, each of `config`, `config.worktree`, `commondir` and `hooks` that exists and is not a link is bound read-only, then the directory is bound over itself writable with those mounts inside it, so that it cannot be renamed or removed (a mount point is busy) while objects, refs and the index stay writable. Each bind is made from the descriptor onto the same descriptor with the mount API (`open_tree`, `mount_setattr`, `move_mount`): nothing is looked up by name again. The probe (`--probe`) makes the same read-only bind once, on a folder of a tmpfs it mounts in its own namespace, and checks that a write there fails: an environment that refuses these three calls (a seccomp profile that allows `mount` but returns `ENOSYS` for `open_tree`) is refused at backend selection, worded as below (`mount_api_refusal`), instead of failing every launch in a worktree with a `.git`. The guarantee is narrower than on macOS: entries that exist at launch, while they stay in place. A bind holds the inode found then; when the host replaces the entry (`git config` renames `config.lock` over `.git/config`), Linux detaches the bind and the new file inherits the worktree's write grant until the next launch binds it (measured: `a_git_entry_the_host_replaces_is_held_again_only_at_the_next_launch`). An entry absent at launch (`commondir`, a `.git` in a folder that had none) stays creatable; a link is not held. The worktree root cannot be moved: its folder is not writable (Landlock) and it is a mount point under a hidden root. Measured in the container above (Linux 7.2, git 2.47): commits, branches and tags in place pass; the settings cannot be rewritten, replaced by rename, removed or hard-linked; `.git` cannot be moved or removed; a linked worktree's `.git` file cannot be rewritten, replaced or moved; each refusal passes on a twin without the rule, and removing the bind of `.git` itself let `mv .git moved && mkdir .git` through (`the_worktrees_git_entry_and_settings_stay_read_only_while_commits_work`, `the_launcher_holds_the_git_entry_it_opens_not_the_one_planned`).
- **Network**: the kernel opens no socket (seccomp on `socket(2)`: no TCP, UDP, Unix or netlink), and Landlock refuses all TCP. The local servers and the proxy a macOS kernel has in Auto ([connections of the kernel](web-access.md#connections-of-the-kernel-macos)) are not given here, on purpose: they would need a network namespace whose program binds any port, a forwarder to the host's proxy that also keeps its registries' rule, and Unix sockets, which seccomp cannot tell apart by path. The profile field that carries them (`SandboxProfile::local`) refuses the launch, and the model is still told that connections are blocked. An engine (`Services::Engine`) can access TCP 443 and 53 (Landlock), listens on no port, and opens only IP and netlink (seccomp), never a Unix socket: no SSH agent, D-Bus, or the secret stores behind them. A profile with `Services::Network` can access any TCP port, without listening; none asks for it since stdio MCP servers run outside the sandbox (owner decision, 08/12/2026, [MCP servers](mcp-servers.md)). Accepted difference: UDP to any host and port remains open to engines and `Services::Network`, because Landlock does not filter UDP and DNS needs it (like outbound ports on Windows). `socketpair(2)` remains allowed for connected pairs only (`SOCK_STREAM`, `SOCK_SEQPACKET`): a datagram Unix pair (`SOCK_DGRAM`, or `SOCK_RAW`, its alias) is refused under every profile, since it may `sendto` any socket named by a path (the journal's, a daemon's), which neither Landlock below ABI 9 nor the network namespace holds (`no_profile_reaches_a_unix_socket_through_a_datagram_pair`).
- **An engine with a server of its own** (`Services::EngineLoopback`, OpenCode's `acp`, which starts `serve --port 0` on 127.0.0.1 and talks HTTP to it; 01/12/2026): Landlock filters TCP by port, never by host, so the launcher adds a network namespace (`CLONE_NEWNET`) whose loopback it brings up itself (`ns::loopback_up`). Inside, the program binds only an ephemeral port (Landlock handles bind with one rule, port 0) and connects to anything of its namespace, which holds nothing but its own loopback. Processes of the launcher give it the rest (`linux/egress.rs`), in two lanes that share nothing (`egress::Lane`): the CONNECT proxy's, and the forwarded ports' when there are any. Each lane has its own egress helper, socket pair, forwarder, queues, workers and limits, so that no amount of CONNECT traffic delays the user's model server (`a_full_connect_lane_never_delays_a_forwarded_port`, `a_full_proxy_never_delays_a_forwarded_port`). That isolation covers the lanes' queues, workers and internal caps, not the kernel's per-user limit on sockets in flight over `SCM_RIGHTS` (`RLIMIT_NOFILE` of the sending process, counted per uid): with a low limit and many CONNECT answers not yet taken, a forwarded port's socket may fail to travel too (`ETOOMANYREFS`), which fails that connection only. Below, "the helper" and "the forwarder" are each lane's. The program starts only once each lane is ready: its helper's first message says its workers started (or why not), and its forwarder says it is confined with its listeners; a helper is ready only once its ready message is read, its end of the pair is not hung up and its process (a pidfd the launcher opens right after the fork) still runs (`a_helper_gone_after_its_ready_is_not_ready`); the init handles the stops it passes on (`SIGHUP`, `SIGINT`, `SIGQUIT`, `SIGTERM`) before it waits for the lanes, and one received before the program runs ends that wait and the launch, the program never started, the launcher then ending as if killed by it (`a_stop_during_the_lanes_wait_ends_it_at_once`); a lane that does not start in 10 s fails the launch with its reason (`sandbox network egress not started: ...`, `sandbox network relay not started: ...`; `a_helper_whose_workers_cannot_start_fails_its_lane`, `a_lane_is_ready_only_once_its_helper_says_so`). The egress helper is forked before the namespaces, stays in the user's network with `PDEATHSIG` in a process group of its own (a ^C to the caller's group reaches the program through the launcher, never the helper; the launcher reaps it on every return after its fork, a setup that fails before the init included, and signals it only while it is known unreaped: the launcher resets an inherited ignored `SIGCHLD` to its default first, so that no child of its own or of the init is reaped behind its back, and gives the program the caller's disposition back right before its `exec`: `a_launch_that_fails_its_setup_reaps_its_egress_helper`, `an_ignored_sigchld_of_the_caller_changes_nothing`), and is confined like an engine (Landlock: TCP out to 443, 53 and the forwarded ports; Engine seccomp); it answers "connect host on 443" and "connect forwarded port P of 127.0.0.1", resolves the name itself, refuses, after resolution, every address of this machine (its interfaces' addresses and broadcasts, read again at each request with `getifaddrs`) and loopback, link-local, unspecified, `0.0.0.0/8`, multicast and broadcast, in IPv4-mapped and IPv4-compatible forms too (other hosts of the local network stay reachable on 443, as under Seatbelt and the engine's Landlock rule), and passes the connected socket back (`SCM_RIGHTS` over a `SOCK_SEQPACKET` pair). The forwarder is forked by the init before the program: it owns a CONNECT proxy on 127.0.0.1 (port 443 only, any other request answered 403 or 400; once connected, the tunnel relays nothing either way until the client's first bytes have the framing of a TLS ClientHello: a whole record header of the handshake type (`0x16`), version `0x03 0x01..0x03`, a length of 1 to 2^14 bytes (a ClientHello split over several records, RFC 8446 5.1, passes; an empty record does not), then the ClientHello message type (`0x01`) as the first handshake byte; anything else, plain HTTP included, closes the tunnel before the server gets a byte, and nothing the server sends first, a banner say, reaches the engine before that ClientHello passed (`plain_http_after_connect_is_closed_before_the_server`, `nothing_of_the_server_reaches_the_engine_before_its_client_hello`). This checks the framing of the first record only, not TLS end to end: the hello is not parsed, and nothing after it is checked) and one listener on 127.0.0.1:P per port of `SandboxProfile::loopback_ports` (a model server of the user, forwarded at the same port: for OpenCode, each provider of its own configuration on `127.0.0.1` or `localhost`, `opencode::local_ports`; one on `[::1]` or another loopback address is not forwarded and stays unreachable), asks the helper for each connection and copies bytes both ways in one `poll(2)` loop (no thread may start after `unshare(CLONE_NEWPID)`); it is confined to no file and no bind or connect of its own. At most 64 of its connections wait to relay at once (the others wait in the kernel's backlog), each for 30 s at most (its request read, the helper's answer); a client that leaves while its request waits for the helper (a reset or a hang-up, or an end of stream through the proxy) is dropped at once and its request cancelled (`a_client_that_leaves_while_its_request_waits_is_cancelled`); out of descriptors, it stops polling its listeners until a connection ends instead of spinning on `accept` (`connections_past_the_limit_wait_in_the_backlog`, `a_connection_that_does_not_set_up_in_time_is_cut`, `out_of_descriptors_the_forwarder_waits_instead_of_spinning`). The program gets `HTTPS_PROXY`/`https_proxy` on that proxy and `NO_PROXY=127.0.0.1,localhost,::1`. A probe (`--probe-loopback`, `loopback_status`) checks once per process that the namespace, its loopback and the port-0 rule work (an ephemeral port bound and reached, port 1 refused). Measured on Linux 7.0 (x86_64, 01/12/2026): `an_engine_with_a_loopback_server_reaches_only_its_own_namespace`, and OpenCode 2.2.6 (`opencode_runs_a_turn_under_the_engine_sandbox`) runs a whole turn with its fake provider forwarded; OpenCode 2.2.6 goes through `HTTPS_PROXY` (its `models.dev` catalog fetched through the proxy, no name resolved in the namespace). Neither side ever blocks on the other: the forwarder queues its requests and sends them as the helper takes them, without waiting, while the tunnels already open keep relaying; the helper resolves and connects on 8 workers (2 for the forwarded ports' lane; a slow name holds one of them), answers in any order (each message carries its link's id) and writes its answers without waiting, reading no more requests past 256 held. Each request carries its link's deadline, an absolute instant on `CLOCK_MONOTONIC` (one clock for both processes, no time namespace), read once and carried as is from the forwarder's link to the helper's worker, never converted on the way (`a_deadline_crosses_the_pair_unchanged`), so that time spent queued counts: the helper drops it once that time passed or once the forwarder, forgetting the link, sent its cancel, checked before the name is resolved and before each address is tried, and each address gets at most 10 s and never more than that time left; a socket connected after its cancel is dropped in the helper, never sent (`a_socket_connected_after_its_cancel_is_not_sent`, `a_stalled_helper_never_holds_back_the_established_tunnels`, `a_slow_answer_holds_back_no_other_request`, `a_cancelled_request_frees_its_worker`, `a_request_ends_with_its_links_time`, `a_forgotten_link_is_cancelled_in_the_helper`, `time_spent_queued_counts_against_a_request`); the forwarder checks a link's deadline before an answer clears it, so an answer handled after it does not open the link (`a_link_answered_after_its_deadline_is_cut`). A name being resolved is not interrupted: its worker is held until the resolver answers. A socket that cannot travel to the forwarder (`ETOOMANYREFS` once too many are in flight, `ENOBUFS`, `EMFILE`) fails its own request and the helper keeps serving; one that does not fit in the forwarder's table arrives without its descriptor (`MSG_CTRUNC`) and fails its link (`a_socket_that_cannot_travel_fails_its_request_only`, which reads no answer before one that is not a socket is queued, and is skipped with `CAP_SYS_RESOURCE` or `CAP_SYS_ADMIN`, exempt from that limit; `a_socket_beyond_the_receivers_table_is_dropped_with_its_message_kept`). Accepted difference: only TCP to port 443 opening with a ClientHello's framing leaves the namespace (no plain HTTP, no UDP); what follows that first record is not checked.
- **The rest**: seccomp also refuses the kernel keyring (`keyctl`, `add_key`, `request_key`), io_uring (which opens sockets without `socket(2)`) and injecting keystrokes into a terminal (`TIOCSTI`, `TIOCLINUX`). The program cannot signal or trace anything outside its namespace (PID namespace, `ptrace` rule and Landlock ABI 6 scopes). `SECBIT_NOROOT`: root in the namespace regains no capabilities at `exec`. The x86_64 filter refuses x32 syscall numbers with `EPERM` before applying its syscall rules.
- `writable_siblings` is refused, as under AppContainer: Landlock grants a folder, not a family of future names. The Claude CLI Account therefore runs under `engine.sandbox` in orcharness's `claude-cli` with the CLI's current access token alone, renewed by the official CLI on the host, never launched outside the sandbox (02/12/2026, `engine-accounts.md`; the former refusal `CLI_UNSANDBOXABLE` is removed). OpenCode, a kernel engine over ACP in the app as in the CLI since 01/12/2026, runs under it, in the network namespace above; its former native driver, which ran outside the engine sandbox, is removed.
- The launcher runs the program in a process group of its own, never the terminal's foreground group: a sandboxed program that changes the terminal's modes (`tcsetattr`) is stopped by `SIGTTOU`, silently. `orcharness-kernel login --engine claude` therefore runs `claude auth login` itself outside the sandbox on Linux too (`CLAUDE_SIGN_IN_NEEDS_THE_HOST`, in the account's isolated folder, no model call): inside it, `claude auth login --claudeai` printed nothing and stayed stopped (measured with 2.1.334 on 02/12/2026), and the engine profile would refuse its localhost callback listener and the browser's D-Bus anyway. Its status reads stay in the sandbox. ChatGPT's sign-in is by device code on Linux (`auth::DEVICE_CODE_ONLY`, a URL and a code to type, measured with Codex 0.171.0 on 02/12/2026) from both entry points: `orcharness-kernel login --engine codex` runs app-server under the engine profile, where it cannot listen on localhost for the browser; `harness_login` (`orcharness-kernel-host`, so `orcharness-kerneld` and the app) runs it without an engine profile, as the host's account reads, and gives the URL and code through `harness_login_device_code` since 02/12/2026, which a client must call (one that reads only `harness_login_url` cannot finish the sign-in). Codex keeps a orcharness account's login in a file of its home on Linux (`cli_auth_credentials_store="file"`), never the keyring: the engine profile reaches no D-Bus session bus. Details in `engine-accounts.md`. Nothing interactive runs in the sandbox on a terminal. The complete list of what leaves the sandbox for accounts is in `engine-accounts.md` ("Outside the sandbox").

### The user's home

Since 09/12/2026 (issue #179, owner decision, as Codex's `workspace-write` sandbox), a task's sandboxed kernel reads
the user's home read-only on Linux, in Auto and Plan and in its sub-agents and background commands, so that a
task opened in one project can read the user's other projects (`find ~/lab -iname '*autos*'`, `git -C <repo> log`).
`build_task` (`orcharness-kernel-core/src/harness/task.rs`) takes `$HOME` out of the denied roots, sets
`KernelConfig::home`, and denies each path of `taint::SECRET_STORES` under it, beside orcharness's data directory
(denied wherever it lies, as before). `/home` and the other homes in it stay denied.

- **Hidden paths**, one list with a reason per entry (`SECRET_STORES`, `orcharness-kernel-core/src/taint.rs`): SSH, cloud,
  cluster, GPG and Docker credentials, the GitHub CLI's token, the GNOME keyring and the macOS keychains, the
  sign-ins of Claude Code (`.claude/.credentials.json`), Codex (`.codex/auth.json`), OpenCode
  (`.local/share/opencode/auth.json`) and Grok (`.grok/auth.json`), the browser profiles (Firefox, Chrome, Chromium,
  Brave), `.netrc`, `.git-credentials`, `.pgpass`, `.config/opentrack` (an MCP token) and `.config/secrets`. Left
  out on purpose: an engine home moved elsewhere (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`), other tools' tokens under
  `.config` (`stripe`, cloud CLIs other than AWS), and the `.env` files of other projects, which follow the taint
  rules as the worktree's do ([taint](taint.md)).
- **Inser's data** (28/12/2026, `app_data_dirs`): the desktop app keeps the key of its linked machines, its database and
  its drafts in `dev.inser.app` (`dev.inser.app.preview` for its local preview) under `$XDG_DATA_HOME` or `~/.local/share`,
  and starts orcharness with its data inside. Both folders are denied whole; the task's own worktree in there stays granted.
- **How**: Landlock cannot take back part of a granted folder, so a readable root that holds denied paths is granted
  around them (`rules::readable_around`, the walk of `system_roots` from the root): each folder on the way to a denied
  path is listable only (`ReadDir`), its other entries readable whole, as listed at launch; a folder reached through a
  link out of the home is never made listable, and a link to another home stays denied. `check_profile` lets the
  user's home alone (as `HOME` names it) hold denied paths, on Linux only; any other readable root around a denied
  one, and any writable one, is still refused. With namespaces, `ns::hide` also
  covers each denied folder inside a shown path with an empty read-only tmpfs, the task's own paths bound back:
  a secret store looks empty (`FileNotFoundError` for its files), a hidden file is refused (`PermissionError`).
  Without namespaces (partial confinement), the names in a hidden folder can be listed, never read.
- **Other names of a hidden file** (from the review of 09/12/2026): a walk by name cannot see a hard link, so
  `HomeAccess::check` (`orcharness-kernel-python/src/home.rs`) walks the hidden paths, links not followed but each
  link of a chain denied at its own path and walked in turn (#182), at task creation and again at each kernel
  launch. Any entry there but a folder (a file, a FIFO, a socket, #184) with more than one name keeps the home
  hidden for that launch, as before issue #179 (`HOME` the scratch directory); found
  at task creation, the kernel sentence says the home is hidden (`kernel_note(_, home)`). A hidden path that cannot
  be walked counts as one. Walked in the data directory: only the folders of logins and secrets (`DATA_SECRETS`,
  `harness/task.rs`); its worktrees, histories and Python environments, where hard links of ordinary files are
  common (local clones, uv), are not, so an alias of one of those stays readable. A denied link is also denied
  where it is named, its folder resolved (`launcher::resolve`): a sign-in that replaces `.codex/auth.json`, a link,
  by a file during the launch does not make the new file readable. Tests:
  `a_hard_link_to_a_hidden_file_keeps_the_home_hidden` (`kernel/cli/tests/end_to_end/kernel.rs`),
  `a_hidden_link_replaced_by_a_file_during_the_launch_stays_unreadable` (`tests/linux.rs`).
- **A data directory that is the home or holds it** (`--data $HOME`) keeps the home hidden: the home's grant
  would lift the data directory's denial (#180, `kernel_home` in `harness/task.rs`).
- **Known limits.** The check runs at each launch, not in between: an alias of a hidden file that a host process
  creates under a readable folder while the kernel runs is readable until the next launch (#183; the kernel
  itself cannot create it, the home being read-only to it). And when a hard link keeps the home hidden, the
  explicit grants stay: a hard link of a key made earlier inside the task's own worktree stays readable there
  (#181); nothing walks the worktree for it.
- **Writes**: the home is not writable (`PermissionError`). The kernel writes the worktree (not in Plan) and its scratch
  directory, `$TMPDIR`. `HOME` is the real home, so `~` resolves; what writes under `HOME` by default is pointed at the
  scratch directory by its own variable: `XDG_CACHE_HOME` (pip, uv, fontconfig), `MPLCONFIGDIR` (matplotlib) and
  `GIT_CONFIG_GLOBAL` (git's global settings stay the scratch directory's, as before: the user's would bring signing
  and credential helpers). A background command's `ORCHARNESS_KERNEL_JOB_SCRATCH` comes from `ORCHARNESS_KERNEL_SCRATCH`.
  Not handled: a tool that writes its own folder of the home with no variable pointed elsewhere (`~/.npm`, a cargo
  lock in `~/.cargo`) fails on that write.
- **macOS and Windows**: unchanged, the home stays hidden; the kernel sentence says so per platform
  (`PermissionMode::kernel_note`). Neither backend was run with a readable home.
- Tests: `a_readable_home_is_read_not_written_and_its_secret_stores_stay_unreadable` (`tests/linux.rs`),
  `a_readable_home_is_granted_around_its_secret_stores` (`tests/linux_fallback.rs`),
  `a_readable_home_is_granted_around_what_it_holds_denied` (`rules.rs`), and end to end; each runs in a child whose `HOME` is a fake home (`testing::run_with_home`):
  `an_auto_kernel_reads_the_home_but_neither_writes_it_nor_reads_its_secrets` (`kernel/cli/tests/end_to_end/kernel.rs`).

### Known limits

- Linux uses `$XDG_DATA_HOME/orcharness` for an absolute XDG path, or
  `~/.local/share/orcharness` otherwise. No directory is moved or selected by
  probing for old data. To use the previous sessions and logins, pass
  `--data "$HOME/Library/Application Support/orcharness"` to the CLI, or
  set `ORCHARNESS_KERNEL_DATA` to that path for the host or daemon.
- Moving it to the XDG location was tried and withdrawn on 29/11/2026: the new location first has to be reconciled with the sandbox's denied roots (a data home reached through a symlink, a store under a folder opened as a task) and with existing installations before it can be the default.

### When the sandbox cannot start

A refusal (`linux/diagnose.rs`, worded only once a check has failed; what is refused does not depend on it) says three
things, in this order:

1. what failed, as the launcher saw it: the Landlock version query and its errno or the ABI found, or the namespace step
   (`unshare`, `/proc/self/setgroups`, `uid_map`, `gid_map`, the private mounts) and its errno;
2. what was read, each fact with its source and never as a conclusion: `osrelease`, the list of
   `/sys/kernel/security/lsm` (or `unreadable`), each user-namespace sysctl present on this kernel and its value, the
   `Seccomp:` mode of `/proc/self/status`, the container marker seen (`/.dockerenv`, `/run/.containerenv`), WSL1 or
   WSL2 as told by `osrelease`;
3. the remedies those readings make relevant, each opened by its reading, sorted by breadth (a rank in the code, so no
   branch can misorder them): scoped to this program, then a machine-wide setting that enables a feature, then a newer
   kernel, last what turns a protection off whole (for this container, then for the whole machine). When no reading
   explains the failed step, it says so.

The readings never hold the refusal: each file is opened without blocking, read only if it is a regular file and for
at most 16 KiB (a FIFO or a device bound over a path is `unreadable`), and the whole reading runs on a thread of its own
with 2 s to answer (a file on a stalled FUSE or network mount, `/proc/self/exe` included); past that the refusal says
what failed and that nothing could be read. Where no thread can be started, the launcher once in its PID namespace
(every namespace refusal), it reads in place: before 02/12/2026 it reported "nothing read" there, which hid
`kernel.apparmor_restrict_unprivileged_userns = 1` from the very refusal it explains
(`a_launcher_that_cannot_start_a_thread_still_reads_the_machine`). Not covered: the thread left behind stays until its read returns (one at
most in the host, whose status is cached), and a thread held in I/O the kernel cannot interrupt delays the launcher's
exit; the launcher's normal path reads and writes `/proc/self` without a bound anyway (`ns::enter`), so a machine
whose `/proc` stalls could not start a sandbox before this change either.

A Landlock refusal, or a namespace refusal where the mode without namespaces fails too, refuses the whole Linux
backend: no kernel, engine or MCP server starts (fail closed; `orcharness-kernel-server` falls back to `host` with this
reason). A namespace refusal alone no longer refuses anything: it becomes the cause of the partial confinement below,
and its remedies are what restores the full one.

| Reading (and the failed step it must match) | Remedy it makes relevant | Breadth |
|---|---|---|
| `kernel.apparmor_restrict_unprivileged_userns = 1` (Ubuntu 23.10 and later), any namespace step | An AppArmor profile granting `userns,` to the launcher only, written and loaded by [`scripts/linux-apparmor-profile.sh`](../../scripts/linux-apparmor-profile.sh) (the message gives the command when the script is found near the executable; in a container, says that the remedy applies to a harness run on the host only) | program |
| `kernel.apparmor_restrict_unprivileged_userns = 1`, any namespace step | Or a profile granting `userns,` to `/usr/bin/bwrap` without confining what it runs (`flags=(unconfined)`): the launcher then runs through it (section "Through bubblewrap") | program |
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

When the restriction alone explains the refusal (sysctl at 1, refused with `EPERM` or `EACCES` while writing
`setgroups`, `uid_map` or `gid_map`, which no seccomp filter does), the refusal ends with the stable marker
`[apparmor-userns]` (`APPARMOR_USERNS_MARKER`): a client such as orcli's `doctor` names the AppArmor remedy only on
that marker, never from the rest of the text. A refused `unshare` gets no marker: a seccomp filter can refuse it too.

The AppArmor remedy is [`scripts/linux-apparmor-profile.sh`](../../scripts/linux-apparmor-profile.sh). It grants
`userns,` only to executables the user cannot replace: a profile on a file the user can write would carry the exception
to any program put in its place. Each profile covers one real path and is named `<prefix>-<16 hex of the SHA-256 of
that path>`; its first line, `# covers: <path>`, says which, in a root-owned file anyone can read. Its modes:

- `--package <dir> --launcher <file> --into <base> [--name <prefix>]`: run as the package's owner, never as root. It
  reads the package with the caller's rights and hands it to the root step as a tar stream; the root step accepts
  regular files and folders only, extracts them into a new folder `<base>/<id>/<package folder>.XXXXXX` (`mktemp`),
  where `<id>` is 16 hex of the SHA-256 of the package's real parent folder (one per installation), then makes folders
  `0755` and files readable by all, writable by root only, without setuid or setgid, whatever the caller's umask. The
  profile covers the copy of `--launcher`, the exact program the caller starts (`orcharness-kerneld` is its own sandbox
  launcher, `--orcharness-kernel-sandbox-launch`). The copy's path is printed on stdout; the caller points to it only once
  this succeeded and the profile is loaded, then runs `--prune`.
- `--prune --into <base> --keep <copy> [--name <prefix>]`: removes the other copies of that installation and unloads and
  deletes the profiles that cover them; a profile the kernel will not unload is kept with its copy, and it exits non-zero.
- `--path <exe>`: an exact executable, refused unless it and every folder above it are root-owned and not writable by
  group or others; the profile covers its real path (symbolic links resolved).
- `--dev <repo-root>`: developer machines only. It covers `target/{debug,release}` of the checkout and of its
  `.claude/worktrees`, folders the user can write, so it weakens the restriction for anything built there, and says so.
- `--remove --name <name>`: unloads the profile, then deletes `/etc/apparmor.d/<name>`; if the kernel refuses to unload
  it, the file is kept and it exits non-zero.

Everything done as root is one step: the script runs itself again through `sudo` (`/bin/sh`, read whole before it runs)
with the same arguments. That step trusts nothing the user can change after the check: it rebuilds the profile from its
arguments, resolves paths with `realpath`, requires the file and every folder above it to be root-owned and not
writable by group or others, attaches the profile to that real path, and works in root-owned folders only (`mktemp` in
`<base>/<id>` and `/etc/apparmor.d`). Paths are written as AppArmor literals (`* ? [ ] { } ^ , " @ \` escaped) and
control characters are refused. The profile is staged as a dot file in `/etc/apparmor.d` (skipped when the folder is
loaded at boot), checked with `apparmor_parser -Q -K -T`, loaded with `-r -K`, confirmed in the loaded list, and only
then renamed to `/etc/apparmor.d/<name>`: a refusal leaves the previous file and profile as they were and exits non-zero.
`PATH` is set to the system folders (`/usr/sbin`, `/usr/bin`, `/sbin`, `/bin`), never the user's. `--print` only prints
the profile. Without the restriction it does nothing; with the restriction but no `/sys/kernel/security/apparmor` (a
container, securityfs hidden) it exits 2: no profile can be loaded there.

The profile limits the exception to one program only where unprivileged processes cannot switch profiles by name. Where
`kernel.apparmor_restrict_unprivileged_unconfined` is 0 or absent while the user namespace restriction is 1, any
unconfined process of any account can enter this profile by its name (`aa-exec -p <name>`) and get user namespaces
without being the harness. The script warns about it and never changes it; to close that path, on a kernel that has
the setting: `sudo sysctl -w kernel.apparmor_restrict_unprivileged_unconfined=1`, kept in `/etc/sysctl.d`.

In a container, AppArmor is the host's, and this remedy applies to a harness run on the host only. Do not start a
container under this profile (`--security-opt apparmor=<profile>`): the profile is `unconfined`, and it would replace
`docker-default` for the whole container. The refusal message names the script by an absolute path, shell-quoted: the
checkout's (`--dev`) when the executable was built in one, the one shipped beside the executable or at its package root
(`--path`), else no command (orcli's installer, or this repository's script).

The sysctl at 0 stays the last resort: it lifts the restriction for every program of the machine.

Cannot start today, from the kernel each ships by default (not run on those systems): Debian 12 (6.1), RHEL 9 and its
rebuilds (5.14), Ubuntu 22.04 GA (5.15), WSL2 on its 6.6 kernel, WSL1, and Ubuntu 24.04 without the AppArmor profile or
sysctl above (its 6.8 kernel has ABI 4). Unit tests of `diagnose.rs` replay those machines (facts shown and ordered
remedies), a filtered container with the AppArmor restriction on, an `lsm` list without `landlock` under a filter, a
systemd filter outside a container, and a launcher failing at `uid_map` with `unprivileged_userns_clone = 0`. Run for
real on 29/11/2026 on Linux 7.2 (OrbStack): under Docker's default seccomp profile (uid 1000), and with
`user.max_user_namespaces = 0` in a nested user namespace. The AppArmor, Debian sysctl, WSL and old-kernel messages
were not seen on a real machine.

### Through bubblewrap

Since 04/12/2026, when the namespace probe (`--probe`) fails, the parent runs the same probe inside `/usr/bin/bwrap`
(`linux/bwrap.rs`) before the mode without namespaces. It is the case of Ubuntu 23.10 and later with
`kernel.apparmor_restrict_unprivileged_userns = 1` and an AppArmor profile that grants `userns,` to `/usr/bin/bwrap`
without confining what it runs (`flags=(unconfined)`), the profile Flatpak, Codex CLI and Claude Code ask for: the
restriction holds for the launcher, not for bwrap and its children. Only that path is used, and only when it and every
folder above it belong to root and nobody else may write them (`bwrap::trusted`). When the probe passes there, every
launch and the loopback probe go through it; nothing else changes: bwrap makes only a user and a mount namespace that
see the whole machine (`--dev-bind / / --die-with-parent`), and the launcher inside makes its own namespaces, nested,
and the whole confinement above. `partial_reason()` stays `None`.

Two launchers. The outer one (`--via-bwrap`, first argument of the plan) is the process the caller holds; it runs
bwrap in a process group of its own (a terminal's ^C reaches the outer launcher only, which passes it on once), with
the inner one (`--status-fd N`, then `--sigchld-ignored` when the caller ignored SIGCHLD, which the outer launcher
reset before bwrap). bwrap passes no signal on and turns a death by a signal into the code 128 + n (measured with
bwrap 0.11), so the inner launcher writes its pid, then its program's wait status, on that pipe: the outer one passes
its signals to the inner one through a pidfd, opened once the pid is read and trusted only while the pipe shows the
inner launcher has not ended, and ends the way the program ended. When the outer launcher dies, even by `SIGKILL`,
bwrap kills the inner one, whose init dies with it (`PDEATHSIG`), and the kernel ends its PID namespace
(`nothing_a_child_detaches_outlives_it` passes through bwrap). A launch that fails inside ends with the inner
launcher's code (125).

Not covered: Ubuntu's own `bwrap-userns-restrict` profile, which stacks `unpriv_bwrap` on what bwrap runs and denies
it every capability, so the nested namespaces fail; the probe through bwrap fails there too, and the backend falls
back to the mode below, its cause naming both refusals. Measured on Linux 7.0 (Ubuntu 26.04, sysctl at 1, bwrap's
profile unconfined, no profile for the launcher, 04/12/2026): `tests/linux.rs` (24 tests) passes through bwrap.

### Without user namespaces: partial confinement

Since 02/12/2026, when the namespace probe (`--probe`) fails, the parent probes the mode without namespaces
(`--probe-landlock-only`: Landlock ABI 6 and the whole confinement applied to the launcher, then a signal to its parent
refused) and, when it passes, runs every child through it (`linux/landlock_only.rs`, `--landlock-only`): kernels,
engines start, with no root step (stdio MCP servers run outside the sandbox). `orcharness_kernel_sandbox::partial_reason()` then gives
`Linux: partial confinement (Landlock and seccomp, without namespaces). Cause: <the namespace refusal, as above,
with its readings and remedies>. Lost against the full confinement: <the list below>`. The backend stays
`landlock`; that text is `sandboxReason` of `harness_status` (`api.rs`), and the daemon's log line
(`(sandbox: landlock, <reason>)`). Measured on Linux 7.0 (Ubuntu, sysctl at 1, 02/12/2026), the cause reads
`/proc/self/setgroups: Permission denied` with `kernel.apparmor_restrict_unprivileged_userns = 1` among the readings.

A namespace probe that fails with a temporary resource or interruption error is retried
when the backend is next checked. A successful probe is kept for the process.

What still holds, as with namespaces: the Landlock file rules around the denied roots and the task's paths; Landlock
TCP (no port for the kernel, 443 and 53 for an engine, any port out for `Services::Network`, never a listening port); the
seccomp socket families (no socket at all for the kernel, never a Unix socket); the keyring, io_uring and `TIOCSTI`
refusals; signals and abstract Unix sockets kept inside by the Landlock scopes of ABI 6 (required, not best effort).
Added because nothing else holds it: every capability dropped (bounding set when it can be), `no_new_privs`,
descriptors above 4 closed before the program, and seccomp's `filter::programs_without_namespaces`: refused with
`EPERM`, `chmod`, `chown`, `utime`, writing extended attributes, `ptrace`, `process_vm_*`, `pidfd_getfd`, `unshare`,
`setns`, `clone` with a namespace flag, and the limits or scheduling of another process (`setsid` and `setpgid` for
the kernel only); `clone3` with `ENOSYS`, whose flags seccomp cannot read, so that the C library falls back to
`clone`; reading or listing extended attributes with `EOPNOTSUPP`, the answer of a file system without them.

What is lost, each item in the status text:

1. The denied roots are unreadable (`PermissionError`), not hidden: the names, sizes, times and modes of their
   entries stay visible to `stat`; neither their content nor their extended attributes (Chromium writes a download's
   URL, tokens included, in `user.xdg.origin.url`) are read.
2. The machine's other processes stay visible (`ps`, `/proc/<pid>/cmdline`); their environment, memory and file
   descriptors do not (Landlock's ptrace rule).
3. Protected paths beneath a writable root (`write_denied`, the worktree's `.git`): no mount can bind them read-only
   and Landlock cannot take a right back. The rule (`rules::writable_around`): a writable root that holds a protected
   path, and each folder on the way to one, is granted read only, and every other entry of such a folder, as listed
   at launch, is granted whole. It works by descriptor from the root down: each entry is opened once with
   `O_PATH | O_NOFOLLOW`, its kind read on that descriptor, a folder listed through it, and the Landlock rule made on
   it, so a link is never granted beyond itself, even when a rename swaps a folder for a link while the launcher lists
   it. The protected paths, and the folders on the way to them, are recognized both by name, compared without case,
   and by the inode they had when the launcher read them: an atomic save that gives a protected file a new inode
   before the walk keeps its name, and another name of it (a hard link, or `.ENV` in a case-insensitive folder,
   `chattr +F`) keeps its inode. A protected path beneath a writable root that cannot be resolved refuses the launch
   in both modes (see "Protected paths" above); the launcher refuses again if one cannot be opened when it reads them.
   So a protected path that exists cannot be written, removed, renamed, replaced or linked elsewhere, and one absent
   cannot be created where its folder is one of those. The price: nothing is created, removed or renamed directly at
   the worktree's root (a new top-level file fails, an atomic save by rename of a top-level file fails, writing one in
   place passes), and the whole `.git` is read-only, so `git add`, `git commit` and `git checkout` fail in the kernel
   (`index.lock` is created in `.git` itself, beside `config`). An entry the host creates at the root during the
   launch is readable, not writable, until the next launch; so is a top-level file the host rewrites by atomic rename
   (an editor's save, `git checkout` run by the user): the new inode has no rule until the next launch. Under
   `sandbox.linux_absent_guard`, the absent protected paths join the rule instead of getting placeholders. Not held,
   as with namespaces: a hard link to a protected file that already exists in a folder writable whole.
4. `chmod`, `chown`, `utime` and extended attributes, read or written, are refused everywhere, the worktree included:
   without a mount namespace a cell could otherwise change the mode of a key in the home or read a download's
   attributes (Landlock checks neither). `chmod +x`, `touch` of an existing file and installers that set modes fail.
5. An engine with a server of its own (`EngineLoopback`, OpenCode) is refused under `engine.sandbox`
   (`LOOPBACK_REFUSED`, `loopback_status`): Landlock filters TCP by port, never by address, and the server's port is
   ephemeral, so the only rule that lets the engine reach it opens every local service and every remote port. Turning
   `engine.sandbox` off runs it, as on any machine whose loopback probe fails.
6. No PID namespace. Three processes: the launcher, which the caller holds and kills; a keeper it forks, unconfined,
   in a process group of its own and a child subreaper; the program, confined, forked by the keeper. The launcher
   passes its signals to the keeper, which passes them to the program. When the program ends, or the launcher dies
   (even by `SIGKILL`: the keeper gets a signal of its own through `PR_SET_PDEATHSIG`, whose handler kills the
   program at once, wherever the keeper is, through a pidfd opened right after the fork, which never reaches another
   process given its pid once it is reaped; a notice that came before that pidfd is read again right after opening
   it), the keeper kills every descendant left (orphans come back to it, `setsid` or not) and reaps them. The keeper
   needs `pidfd_open` and `pidfd_send_signal`: the probe (`--probe-landlock-only`) tries both on a child, so a
   machine that refuses them gets no fallback, with the call named, rather than launches that all fail; a launch
   whose `pidfd_open` still fails kills its program and fails with that reason
   (`without_pidfd_open_the_mode_without_namespaces_is_refused_by_its_probe`,
   `a_keeper_without_pidfd_kills_its_program_and_says_why`). What survives: only what a keeper
   killed itself leaves, by its own pid or group, which nothing of orcharness signals; the kernel cannot even
   leave the keeper's group (`setsid`, `setpgid` refused).

Tests: `kernel/sandbox/tests/linux_fallback.rs` (a kernel cell reads, writes and reaches only what it
may, and makes no namespace; an engine connects to 443 and 53 only; the rule of item 3 with a link entry, another
name and a hard link of a protected file; extended attributes not read; what a program leaves ends with it; what it
started dies with a launcher killed by `SIGKILL`; the status). Each test process refuses user namespaces to itself
and its children with a seccomp filter, as a container's profile does, so they run under a plain `cargo test`
wherever Landlock ABI 6 is there, an AppArmor profile granting namespaces to `target/` included (a launcher copied out
of `target/` would inherit the test binary's profile). `tests/linux.rs` tests the mode with namespaces and is skipped
under the fallback.

The writable-path walk rejects a mount loop when a directory repeats an ancestor's device
and inode. Protection matches names using Unicode lowercase and also checks the inode seen at
launch. Name matching does not implement ext4's full Unicode normalization and case folding.

### Behind `sandbox.linux_absent_guard` (off)

Turned on, it can delete or create an empty file outside the worktree (defects found by review, below).

By default a protected path absent at launch stays creatable, as on Windows. In Auto, one absent when the task opened is
the task's own to write until it is opened again ([permission modes](permission-modes.md)); with this flag on, none is. Holding it anyway was studied
on 29/11/2026, withdrawn for the costs below, then merged behind the experimental flag `sandbox.linux_absent_guard`,
off by default, with those costs as its known defects. Off, nothing of it runs: the parent computes nothing
(`SandboxProfile::linux_absent_guard` is `None`), the launcher gets no new argument and makes nothing.

**What it does.** A mount needs an existing target, and neither Landlock (it grants hierarchies, never a name) nor
seccomp (it cannot read a path) can refuse one name while its folder stays writable. So, as Codex CLI does
(`synthetic_mount_targets` of its bubblewrap launcher, with a registry to clean up), the launcher creates the target:

- The parent (`launcher.rs`, `resolve`) lists each `write_denied` path that does not exist (`ENOENT` or `ENOTDIR`;
  one it cannot look at, `EACCES` on a folder of its way beneath a writable root, refuses the launch as below
  "Protected paths"), whose folder exists beneath
  a writable root (a protected `config/x` whose `config` is absent stays creatable), and passes them with the
  registry's folder (`--protect-absent`, `--absent-record`). The registry is `<data>/scratch/.sandbox-placeholders`,
  beside the tasks' scratch folders under a name no task id can take (`validate_task_id`: `a-z`, `0-9`, `-`): no
  kernel reads or writes it. A task worked in place on `<data>/scratch` itself would reach it.
- The launcher (`absent.rs`), before entering its namespaces, takes the registry's lock (`flock`), sweeps, then creates
  each placeholder (`openat` with `O_CREAT | O_EXCL | O_NOFOLLOW` in its folder, opened once), notes its device and
  inode, and appends it to its own record (`<pid>-<start time>`, one line per placeholder, `fsync`ed) before the next
  one. Then it binds each one read-only over itself with `ns::protect`, after the existing protected paths. A path that
  appeared meanwhile is bound as it is (a link is not bound, as with the flag off); one the sandbox could not create
  either (`EACCES`, `EROFS`, `ENOTDIR`) is skipped; any other failure fails the launch, and what was made is removed.
- Always a file, never a folder. The policy's protected paths are prefixes (`permissions.rs`, `protected_paths`:
  "Worktree prefixes that always require a card"), which say nothing of the kind: `.env` and `.github` look alike. A
  file holds the name for both kinds inside the sandbox (writing gives `EROFS`, `mkdir` `EEXIST`, anything beneath it
  `ENOTDIR`); the consequence is that an absent `.github` shows as a file, and a host tool that creates the folder
  `.github` while the kernel runs fails with `EEXIST`.
- Who creates, and why the launcher: the file must exist on the real file system either way, but only the launcher
  knows when the launch ends without a channel back to the host, and it is the one process whose death the next launch
  can detect by its pid and start time. The host's side has no hook that runs at the kernel's end on Linux other than
  `release()`, in `lib.rs`, hashed by the compatibility digest; creation and cleanup in one process keep the registry
  the only state to recover.
- Cleanup. When the program and its init have ended, the launcher, under the lock, unmounts each placeholder in its own
  namespace (a mount point cannot be unlinked there), and removes it, through the folder's descriptor, only if it is
  still a regular empty file with the same device and inode, and no other live launcher lists it. Then it removes its
  record. Each launch first sweeps the records of launchers that are gone (pid absent, or its start time changed) the
  same way, and removes those records. A second launch on the same worktree (a background job's kernel) finds the
  first's placeholders existing, holds them as protected paths, and lists them in its own record too: the end of one
  never removes what the other holds. A file someone filled, replaced or turned into a folder is never removed, nor
  anything not listed.
- What can remain after a crash: a launcher killed by `SIGKILL` cannot clean up. The kernel's own stop is graceful
  first (`Kernel::shutdown`: the kernel exits, the launcher cleans up), but a kill (`killpg(SIGKILL)` at a timeout, an
  interrupt past its grace, the host's exit or crash) skips it. The user then sees empty `.env`, `Cargo.lock`,
  `bun.lock` and a `.github` file in the worktree (`git status`: `?? .env`), and its record in the registry, until the
  next launch with the flag on anywhere on the machine removes them. Also left: a placeholder made in the moment
  between its creation and its record line (never removed, as nothing tells it from the user's), and every leftover
  once the flag is turned off (the default path never reads the registry, and then holds the empty files as existing
  protected paths).

**Known defects**, each the reason it is off (measured on Linux 7.2, OrbStack, `unshare -Urm` on 29/11/2026, then by the
tests below):

- The placeholders are real files of the user's worktree while the kernel runs, which in a session is most of the time.
  `git status` lists `?? .env`, `?? Cargo.lock`, `?? bun.lock`, `?? .github` in a project that has none. Worse, a
  turn's checkpoint runs `git add -A` (`orcharness-kernel-git`, `checkpoint::add_all`), so each placeholder is recorded as a
  new empty file in the task's change: applying or publishing it writes an empty `.env` or `Cargo.lock` into the project
  (read from the code; `git add -A` staging them is measured).
- A host tool fills a placeholder as if the file were absent: `cargo metadata` wrote a 145-byte `Cargo.lock` into the
  empty one. It is then the user's (never removed) and is held as an existing protected path from then on.
- Removing a placeholder from outside lifts the protection without a word. Since Linux 3.18 an `unlink` or `rename` of a
  path mounted in another namespace succeeds and detaches that mount there: after `rm .env` on the host, `echo x >
  .env` in the running sandbox succeeds and lands in the real file. `git clean`, `git stash -u`, the user, or a launch
  without the flag do that.
- Inside the sandbox the path exists, empty: a cell's `os.path.exists('.env')` is true, and a tool that would have
  created the file (`cargo build` without `Cargo.lock`) fails on the read-only one instead.
- A kill leaves the files until the next launch with the flag, and forever once it is off (above).

Found by review (`lot-flagged-takes`), read in the source, not reproduced; each with the direction of a fix the review
gives:

- The registry can direct a deletion outside the worktree. It lives under `<data>/scratch`, and a task worked in place
  on that folder can write registry records there. The next guarded launcher trusts their paths and can delete an
  empty file of the user's that matches a record's device and inode, outside the task's writable roots. Fix: a
  registry beyond every task-writable root, and every sweep target checked against a trusted descriptor of the
  worktree.
- Cleanup can delete a replacement. A host editor that renames a filled file onto the placeholder between the
  `fstatat` that checks it and the `unlinkat` that removes it loses that file. After a crash, inode reuse can also let a
  new empty file pass the identity check (same device and inode). Fix: keep an entry whenever its deletion cannot be
  tied to the object checked, and a durable identity of the creation for crash recovery.
- Creation can follow a replaced ancestor outside the worktree. For a protected `config/sub/.env`, replacing `config`
  by a symbolic link after the parent planned the launch redirects the launcher's open of the folder: `O_NOFOLLOW`
  covers only the last component. Fix: resolve and bind through descriptors anchored at the worktree, refusing a link
  in every component.
- Two hosts with different data folders, working in place on the same folder, use separate registries. The second
  binds the first's placeholder as an existing file; the first ends and removes it, which detaches the second's mount
  and lifts its protection. Fix: coordinate by the worktree's identity across data folders, or refuse the overlap.
- (minor) An ordinary I/O failure loses track of a placeholder. If the record cannot be opened (`ENOSPC`) once the
  placeholder exists, the launch fails and nothing lists it, so nothing removes it; a failed unlink also discards its
  record. Fix: track a creation before the fallible record write, and keep a record when its removal fails.

**Tests** (`kernel/sandbox/tests/linux.rs`, run in the container above):
`under_the_absent_guard_an_absent_protected_path_cannot_be_created` (`open` for writing `EROFS`, `O_CREAT | O_EXCL`
`EEXIST`, `rename` onto it `EBUSY`, `link` onto it `EEXIST`, `mkdir` `EEXIST`, beneath it `ENOTDIR`, the folder
writable for other names, nothing left after a normal end; each attempt passes on a twin without the flag),
`a_killed_launchers_placeholders_are_removed_by_the_next_launch`, `a_placeholder_filled_meanwhile_is_left_with_its_content`,
`the_end_of_one_launch_keeps_the_placeholders_another_holds`, and two that document defects:
`known_defect_a_placeholder_removed_on_the_host_lifts_the_protection` and
`known_defect_git_sees_the_placeholders_while_the_kernel_runs` (`git status` and `git add -A`). With the flag off,
`paths_denied_to_writes_stay_read_only_beneath_a_writable_root` and the end-to-end
`the_kernel_cannot_write_a_protected_path_itself_but_orcharness_kernel_can_after_its_card` are unchanged.

**What would have to be true to turn it on by default**: the placeholders kept out of every git operation of the
harness (checkpoints, the task's change, apply, publish) and out of what the user's tools see, which the real file
system does not allow; or a kernel mechanism that refuses one name in a writable folder without a target (Landlock
has none in ABI 10). Short of that, a host-side removal must be noticed and the path held again while the kernel runs,
and the cleanup must also run when the kernel is killed. And in any case the defects found by review fixed first: no
deletion or creation outside the worktree (a registry no task can write, every path anchored at a trusted descriptor
of the worktree), no deletion of a replaced or reused file, and one registry per worktree whatever the data folder.

### Bench only: the reviewer's kernel without namespaces

In `container` mode (`tbench` build, feature `container` of `orcharness-kernel-sandbox`) no child is wrapped, except the
read-only kernel of an auxiliary session (reviewer, compaction summary: `KernelConfig::confined_in_container`, set
by `runtime/auxiliary.rs`). It goes through the product's mode without namespaces above (`--landlock-only`,
`linux/landlock_only.rs`): descriptors above 4 closed, every capability dropped, `no_new_privs`, the rules of
`rules.rs` with every right of ABI 6 required (signal and abstract-socket scopes included), then
`filter::programs_without_namespaces`, the program forked by a keeper that kills what it leaves. A probe
(`--probe-landlock-only`) runs the whole confinement once per process; when it fails, the auxiliary session is refused. Works under Docker's default seccomp profile (measured
on Linux 7.2, ABI 10, as root and as uid 1000); limits and tests: `tools/bench/decisive/README.md`, G2.
