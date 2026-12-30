# Security model

Orcharness runs code that a model writes. This page says what it protects, what it does not, and where each guarantee
is described in detail. When a detail page and this page disagree, the detail page and the code win.

## Trust boundaries

| Party | Trusted? | What holds it |
| --- | --- | --- |
| The user, the machine host and its data directory | Yes | The host runs outside the sandbox with the user's rights. |
| Code the model writes and runs in the kernel | No | The kernel sandbox and the host's permission policy on every HostCall ([permission modes](docs/agents/permission-modes.md)). |
| The engine (Codex, Claude Code, OpenCode) | No | Its own sandbox profile, on by default ([engine sandbox](docs/agents/permission-modes.md#engine-sandbox-enginesandbox)). OpenCode's local server gets a loopback of its own: a network namespace on Linux, the machine's loopback on macOS; it is refused on Windows. Not covered: `agy` (native ACP agent, on trial) runs outside any sandbox, with the user's rights; it is on standby, absent from the default build and compiled only with the cargo feature `agy` ([native ACP agents](docs/agents/acp-native-agents.md#standby-the-cargo-feature-agy)). |
| Repository content: rules, skills, MCP servers, agents | Rules (`AGENTS.md`) are read regardless; the rest only after the user trusts the project | Declarations are fingerprinted; a changed one is dropped until trusted again ([project trust](docs/agents/project-trust.md)). |
| MCP servers | No | Not covered once started: since the owner's decision of 08/12/2026 (as OpenCode does), a stdio server runs outside any sandbox, as a plain process with the user's rights, whatever declared it (the user's `mcp.json`, OpenCode's, Claude Code's or Codex's own file, a trusted project, an orchestration package, `--mcp`): it reads and writes whatever the user can (home, worktree, orcharness's data and the accounts' logins included), has the network, and inherits the daemon's whole environment. Since 28/12/2026 one that can run the project's code starts only once the user allowed that start, but in Full access ([MCP servers](docs/agents/mcp-servers.md#the-start-of-a-server-that-can-run-the-projects-code)): the agent writes that code. What holds then is the call path: the model reaches a server only through `mcp.call` (the kernel's `tools`, or a native tool of a server with `codemode: false`), decided as OpenCode decides it since 08/12/2026 (issue #137): the user's permission rules, then the mode, a card by default in Ask only, none by default in Plan, Auto and Full access ([permission modes](docs/agents/permission-modes.md#mcp-tools)); its results are masked whole (the server's secrets, then the task's secrets and the journal's redaction) before the kernel and the journal get them, bounded by the kernel's frame, and taint the task as before; that masking covers the task's known values in the encodings `secret_values::forms` lists (base64 included; every base64 field, an image or audio part's `data` and a resource's `blob`, read raw and decoded as common decoders read it) and token formats in text, not in the standard base64 of binary content; a server that transforms a secret otherwise (another encoding, split across parts) is not covered, and taint tracking is what still marks the task ([MCP servers](docs/agents/mcp-servers.md#calling-tools-and-permissions)). **A secret the agent read can now reach an MCP server**: an `mcp.call` is no taint exit any more, so a tainted task calls MCP tools as an untainted one does ([MCP servers](docs/agents/mcp-servers.md#calling-tools-and-permissions), [taint](docs/agents/taint.md)). |
| MCP servers a client holds (Inser's browser) | The client that started the daemon | They run in that client, which decides what they reach. No card: the user turned them on there. The user's MCP rules still apply, Plan calls only the tools the client marks read-only, a mission worker has none, and a result taints and is masked as any MCP result ([MCP servers](docs/agents/mcp-servers.md)). Not covered: a client that marks an acting tool read-only. |
| Web content | No | `orcharness.fetch` connects only to addresses it has checked as public; search results are only checked to be HTTP(S) URLs with a host and may name any address, private ones included. Returned text and URLs are untrusted ([web access](docs/agents/web-access.md), `kernel/core/src/harness/web.rs`). |

## What the kernel sandbox prevents

The sandbox confines the kernel and everything it starts. Per permission mode ([permission
modes](docs/agents/permission-modes.md)):

- **Plan**: read-only kernel. `fs.write` and web HostCalls are refused.
- **Auto** (the default; the former Ask mode is retired): sandboxed kernel with direct network connections blocked (on macOS,
  but for its own local servers and the host's proxy, below), the user's home and chosen
  temporary roots denied except the task paths (see the platform list below), the worktree writable. Policy-protected
  paths (`.env`, `.github`, `Cargo.lock`, `bun.lock`) are read-only in the kernel profile, with the platform
  differences below; `orcharness.write_file` writes them through the host, after its card. Auto waives the
  routine `run_code` card, the card of a clean web HostCall, and the lockfiles' protection: `Cargo.lock` and
  `bun.lock` are writable by its kernel and by `orcharness.write_file` without a card. `.env` and `.github`
  keep their card when the project had them as the task opened; ones the task creates are its own. A secret file
  among them (`.env`) is protected again once something else than a cell naming it changes it, the task's
  background commands stopped; a `.github` the task made stays writable by it. A tainted web HostCall keeps its
  card; an `mcp.call` follows the user's MCP rules, with no card by default in Plan, Auto and Full access; the start
  of a server that can run the project's code (`mcp.start`) has its card in Plan and Auto.
- **Host commands** (`orcharness.host_command`, macOS and Linux): in an interactive Auto task, the operator
  approves an executable and argument vector to run outside the kernel sandbox, in a folder of the task. The process
  has the host account's rights, including access to its files and network. Any program but Docker takes a card per
  invocation, which approving a Python cell or a previous command does not cover. Docker (`command.docker`, the
  `docker` resolved on the login PATH outside the task's folders) takes one card that may cover the turn, and in an
  attended Auto session where Claude Code's own classifier judged the cell (`claude.auto_classifier`, on by default in
  the app), none: **the agent can then use Docker, hence the account's rights, without being asked**, unless the task
  read a secret file of the user, an `Ask` rule asks for it, or a refusal of the turn holds. See
  [permission modes](docs/agents/permission-modes.md).
- **Kernel network on macOS** (Auto): its own local servers and Unix sockets beneath its folders; package
  registries through the host's proxy without a card, even for a tainted task; any other public HTTPS host after
  its card (once or for the turn, never the task), or without one when Claude Code's own classifier judged the cell in
  an attended session: **the agent can then send what it read to any public host without being asked**, unless the
  task read a secret file of the user, an `Ask` rule asks for it, or a refusal of the turn holds. The Bash harness
  follows the same classifier but does not track the secret files a command read. Linux and Windows kernels have no
  network.
- **Full access**: the kernel runs outside the sandbox (see below).

A sub-agent (`delegate`) gets a read-only kernel in every mode, and is refused where that cannot hold (`host`). Its kernel
has no network. Since 23/12/2026 (owner decision) it reads the web where its task's own call would pass without a card: through
the harness (`web.fetch`, `web.search`), and with its provider's search, on Codex and Claude Code. Where the task's call would
raise a card (a contaminated task, or what that sub-agent read itself) the harness refuses, since nobody could answer, and the
sub-agent starts without its provider's search. One that meets a secret later loses that search before its model sees the
secret: another session without it takes over ([web access](docs/agents/web-access.md#permissions-and-scope)). So **in Plan and
Auto, a sub-agent can send what it read of the project, apart from a secret the harness noticed, in a URL or a query**, as the
task's own cells can. `web.access` off removes it, and so does a session started
[offline](docs/agents/offline-sessions.md), for itself alone. A mode lifts a card of the host policy, never one of its refusals.

Per platform, for the kernel:

- **Every platform**: orcharness's data directory, where the accounts keep their logins (`codex-home/auth.json`,
  Claude Code's folders), is denied to kernels, engines and their web searches (which also keep what their engine
  denied) wherever it lies (`ORCHARNESS_KERNEL_DATA` outside the home included), except the paths each
  profile grants beneath it (the task's scratch, the engine's own account folder, the worktrees). A task's folder and
  the `.git` git runs in are checked against it (`check_grants`), links resolved and a place to come judged where it
  will be: beneath the data, only the task's own places (its worktree or session folder, the histories in `repos`,
  and as a Git dir only, of exactly the shape `runs/<run>/repo/.git`, the case repository `usecase` and `bench`
  prepare: never `runs` itself, a run folder or another `.git` under it, and never a task folder there, so the run's
  canary and report and the other runs stay denied), never an account's folder, confined or not; when any part of the task runs confined (its kernel in the mode the
  orchestration ceiling leaves, its engine under `engine.sandbox`), nothing that is or holds the data or a system
  denied root (the homes, `/tmp`…, the user's profile on Windows). Checked before anything of a task is written
  (creation, fork, reopening, a container's `--in-place` scratch and snapshot), whenever a kernel becomes confined
  (`set_mode` from `Full`), and before a sub-agent's or a reviewer's kernel inherits the task's folder.
- **Every confined launch** (`check_profile` in `sandbox::command`): each granted root, links resolved, that is a
  denied root or holds one is refused, whatever built the profile (kernel, sub-agent, reviewer, engine, web search),
  a denied root not made yet included (judged where it will be; Landlock's plan keeps it too), and an
  access error on the way fails closed. Paths compare in one form (Windows' `\\?\` prefix taken off). A Python
  prefix or a skills folder around the data directory, or a task folder that is the home itself, fails closed with a
  French message instead of handing the child what it holds. A native Codex is granted its whole package when it is one
  (its root holds `codex-package.json`: orcharness's copy in `runtime/codex/<version>`, the standalone
  installer's releases, a `vendor/<target>` inside `node_modules`), else the one regular file its path resolves to,
  never the folder above nor a file beside it: a lone binary gets no companion file (`codex-code-mode-host`), and a
  package install is the supported way to have them. Linux keeps the system
  denied roots not made yet (`/run/user`, `/run/media`), so that `/run` is never granted whole; a relative denied
  root is judged from the current folder. On Windows the user's profile, as the system gives it for the
  process token (`GetUserProfileDirectoryW`) and as `USERPROFILE` says, and every user's (`%SystemDrive%\Users`) are
  denied roots; a launch is refused when the system cannot tell the profile, and a grant that is the profile or holds
  it is refused whatever the caller denied: an AppContainer reads nothing that is not granted to it, but a grant is
  inherited by all it holds.

- **macOS** (Seatbelt): file reads are allowed in general and chosen roots are denied: `/Users`,
  `/private/var/folders`, `/private/tmp`, `/Volumes` and `$HOME`, except the task paths and the profile's own
  exceptions. Data elsewhere that the user can read (for example under `/opt/homebrew` or `/usr/local`) stays
  readable (`kernel/sandbox/src/seatbelt.rs`, `default_denied_roots` in `kernel/sandbox/src/lib.rs`). A folder a child
  writes cannot be moved nor replaced by a link. Plan, sub-agents and reviewers have no network. In Auto the kernel
  and its commands have two things:
  - *local servers*: TCP ports of this machine but those other programs were listening on when the task's first kernel
    started, and Unix sockets beneath the folders they write ([kernel
    Python](docs/agents/kernel-python.md#what-the-macos-profile-allows-besides-files)). Not covered: a program that
    starts to listen later is reachable; what the agent serves on every interface, the local network reaches too.
  - *the host's HTTPS proxy*, the one way off the machine, to public addresses only: package registries without a card,
    a tainted task's included, any other host behind one that names it, or without one when Claude Code's classifier
    judged the cell in an attended session ([connections of the
    kernel](docs/agents/web-access.md#connections-of-the-kernel-macos)). Not covered: a registry is an exit (names and
    paths asked of it can carry project data, and code with a token of its own could publish), and nothing looks at
    what a tunnel carries.

  Through libproc and the process sysctls, processes outside the kernel's
  sandbox can be neither listed nor inspected (command line, process record, path); the sysctls are a deny-list, which
  covers only what it names, `getpgid` and `getsid` still tell that a pid exists and its group and session ids, and
  the engine profile does not have this rule. `multiprocessing` primitives built on POSIX named semaphores (`Lock`, `Pool`,
  `ProcessPoolExecutor`, joblib) do not work in a cell: semaphores stay closed, because one outlives the kernel against
  a machine-wide quota and a shared name is a channel between sandboxes; threads and `subprocess` work. Two `fcntl`
  commands that change a file through a descriptor opened read-only are refused to every profile, engines included:
  `F_MAKECOMPRESSED`, which emptied such a file here, and `F_TRANSFEREXTENTS`, refused with it though its effect was
  not reproduced ([kernel Python](docs/agents/kernel-python.md#what-the-macos-profile-allows-besides-files)).
- **Linux** (Landlock and seccomp, in user, mount and PID namespaces): denied roots (`/home`, `/root`, `/tmp`,
  `/dev/shm`, `/run/user`, `/media`, `/mnt`, `$HOME`…) appear absent, and the rest of the file system the user can
  read stays readable; no `socket(2)` (no TCP, UDP, Unix or netlink); `socketpair` allows only connected Unix pairs
  (`SOCK_STREAM`, `SOCK_SEQPACKET`), a datagram or raw pair (`SOCK_DGRAM`, `SOCK_RAW`) is refused under every profile;
  no kernel keyring, io_uring or terminal injection; nothing outside the namespace can be signalled or traced. Without Landlock ABI 4
  there is no backend and nothing starts ([Linux](docs/agents/linux.md)).
- **Linux where only `/usr/bin/bwrap` may make user namespaces** (Ubuntu 23.10 and later with
  `kernel.apparmor_restrict_unprivileged_userns=1` and an AppArmor profile for bwrap): the launcher runs inside a
  root-owned `/usr/bin/bwrap` and confines fully, as above ([Linux](docs/agents/linux.md#through-bubblewrap)).
- **Linux without unprivileged user namespaces, bwrap's included** (the restriction above without a profile for bwrap
  or the launcher, a container's seccomp profile): partial confinement, Landlock and
  seccomp alone, which needs Landlock ABI 6 (Linux 6.12); without it nothing starts. The harness reports it in
  `harness_status` (`sandboxReason`: "partial confinement", the cause, what is lost). Still held: the file and TCP rules
  above, no socket for the kernel, no Unix socket for anything, signals and abstract sockets kept inside (Landlock
  scopes), no new namespace, no capability, `no_new_privs`. Lost: denied roots are unreadable but not hidden (the
  names, sizes, times and modes of their entries visible to `stat`; never their content nor their extended
  attributes); other processes of the machine are visible (`ps`, command lines); `chmod`, `chown`, `utime` and
  extended attributes, read or written, are refused everywhere; an engine with a local server (OpenCode) is refused
  under `engine.sandbox`; no PID namespace: a keeper process kills every descendant when the program ends or its
  launcher dies, `setsid` included, so only a keeper killed itself (nothing of orcharness signals it) leaves them.
  Protected paths and `.git`: below.
- **Windows** (AppContainer, no administrator rights): reads what ACLs grant to the container (system locations open
  to every AppContainer included), not the user's profile under `C:\Users`; no network capability; protected paths are
  denied by ACL ([Windows](docs/agents/windows.md)).

A protected path is one the project had: in Auto, a cell creates and rewrites a `.env` or a `.github` absent when the
task opened, on every platform, until something else changes that `.env` ([permission
modes](docs/agents/permission-modes.md)). Known platform differences: on Linux and Windows a protected path absent when
the kernel starts can be created in an extra folder too (on Linux without user namespaces, only beneath a folder writable whole), and on Linux moving a parent folder of a nested protected path frees its name. On Linux, a protected path beneath a writable root that cannot be resolved (`EACCES` on a folder of its way) refuses the kernel's launch, with or without user namespaces, and says to make the folder traversable or to remove the path from the protected ones. On Linux the
experimental flag `sandbox.linux_absent_guard`, off by default, holds such a path with an empty placeholder file in
the worktree, at known costs that keep it off ([Linux](docs/agents/linux.md)).

An additional folder granted with rights folder by folder (`rootAttributionProtocol`) is read-only to every process of
the task, `.git` and protected paths included. The host writes there, one regular file per approval that names the
folder back, and only if the file is still the one shown. A folder replaced since the start loses its rights. Host
commands, Docker included, are off in such a session. This holds for the Kernel and for Orcharness Bash. MCP servers
keep their own rights: what moves in such a folder during a call is told, neither prevented nor attributed with
certainty ([session placement](docs/agents/session-placement.md#rights-folder-by-folder)).

The worktree's `.git` (`git_protected` of `SandboxProfile`, when `.git` is in the policy's `denied_paths`, the
default) is guarded against a confined cell so that git, run later by the user's IDE or shell prompt, is not handed code
by it. The rule is made of fixed names under the worktree root: nothing is read from the checkout, and no link is
followed. The rest of a `.git` directory stays writable, so a cell commits in place as before. Commands that write `.git/config` are refused by design: `git config <key> <value>`, `git remote add`, `git branch -u`, `git push -u`, and `git switch` to a branch that exists only on a remote (it creates the branch, prints "could not write config file .git/config" and exits 0 without the upstream); commits, branches, tags, stash, rebase, gc and fetch work. What holds, per platform:

- **macOS**: whatever exists, at any time while the kernel runs. The entry `<worktree>/.git` cannot be created,
  rewritten, renamed, removed or replaced, as a file, a directory or a link (in any case of its name); `config`,
  `config.worktree`, `commondir` and `hooks` beneath it cannot be written, created, renamed, removed or hard-linked
  elsewhere. The worktree root and each writable folder above it are pinned: they cannot be renamed, removed, replaced
  by a rename over them or swapped, so `.git` cannot leave its rule with them; inside the root, files and folders are
  created, renamed and removed as before. Creating a repository at the worktree root (`git init`) is therefore
  refused in a confined cell; one in a sub-folder still works.
- **Linux**: what exists when the kernel starts, while it stays in place. At each launch the launcher opens
  `<worktree>/.git` once without following links and decides on that descriptor: a regular file (a linked worktree's)
  is bound read-only over itself; a directory gets those of the four settings that exist and are not links bound
  read-only, and is itself bound over itself writable, so that it cannot be renamed or removed. The worktree root
  cannot be moved: its folder is not writable (Landlock), and under a hidden root (`/tmp`, `/home`…) it is also a
  mount point. A bind holds the entry found at launch: when
  the host replaces it meanwhile (`git config` renames a lock file over `.git/config`), the new file is writable to
  the running kernel until the next launch, which binds it in turn. An entry absent at launch (a `commondir`, or a
  `.git` in a folder that had none) can be created. A protected path or worktree beneath a writable root that cannot
  be resolved (`EACCES`) refuses the launch rather than being dropped.
- **Linux without user namespaces** (partial confinement above): no mount can hold a path read-only, and Landlock
  cannot take a right back. The worktree root, and each folder on the way to a protected path, is granted read only;
  each of its other entries, as listed at launch, is granted whole, by descriptor opened without following links (a
  link is never granted beyond itself, whatever is renamed meanwhile). Protected paths are recognized by name
  (without case) and by inode, so an atomic save of one during the launch, or another name of one in those folders
  (a hard link, `.ENV` in a case-insensitive folder), is held too; one that exists but cannot be resolved (`EACCES` on a folder of its way) refuses the launch. The protected
  paths that exist, and the whole `.git`, therefore cannot be written, removed, renamed, replaced or linked elsewhere,
  and nothing can be created at the root. The price, said in the status: no new file, removal or rename directly at
  the worktree root, and no commit from the kernel (`git add`, `git commit` and `git checkout` need
  `.git/index.lock`). An entry the host adds at the root while the kernel runs, or a top-level file it rewrites by
  atomic rename (an editor's save), is not writable to the kernel until the next launch. Not held: a hard link to a
  protected file that already exists in a folder writable whole.
- **Windows**: nothing. An AppContainer's rule on a protected path also denies deleting the children of its folder,
  here `.git`, where git renames and removes its lock files, so no commit could run under it. An unverified version, written
  without a Windows machine and never run, exists behind the experimental flag `sandbox.windows_guard`, off by default
  ([Windows](docs/agents/windows.md)).

A linked worktree worked in place (macOS and Linux) also gives its kernel the git directory of its repository, outside
the folder, to read and never to write: neither `config`, `hooks`, `refs` nor `objects`. Only if that repository names
the worktree back, whatever the worktree's `.git` says, and never from orcharness's data or a secret store
([permission modes](docs/agents/permission-modes.md)).

Not covered anywhere: a `.git`, or a setting, that is a link (git reads what it leads to, which keeps its own rules);
a `commondir` or `core.hooksPath` that already pointed into a writable place before the cell ran; nested repositories
and submodules (a `.git` in a sub-folder, `.git/modules/…`); hard links to a protected file that already exist (a cell
cannot make new ones); on Linux, entries absent at launch or replaced by the host while the kernel runs. The host still
passes the git directory explicitly on every command ([session placement](docs/agents/session-placement.md), [kernel
Python](docs/agents/kernel-python.md#what-the-macos-profile-allows-besides-files), [Linux](docs/agents/linux.md)).

What a cell can write there reaches the user's own git, not orcharness's, which runs outside the sandbox: it never
enters a repository beneath the folder. To say whether a submodule changed, git starts another git in it, which runs the
filters its settings name; until 25/12/2026 the snapshot that follows each cell (`git add -A`) did so, in place, in a
worktree and in a copy, for a repository the cell had made itself. A submodule is now compared by its commit, and where
its files matter they are read with settings of orcharness's own (`submodules.rs` of `orcharness-kernel-git`); one that
cannot be read counts as changed. In the folder's own repository, filters orcharness does not know, hooks (those a
configuration declares since git 2.54, `hook.<name>.command`, included), fsmonitor, external diffs and text conversions
do not run either, and nothing is downloaded for a missing object.

These are turned off by their name, from settings read just before. A process a cell left in the background could write
others in between: on Linux, in place, where a `.git/commondir` absent at launch can be created, it won 27 times of 200
(25/12/2026; never in a worktree, nor in place on macOS, where a cell writes no setting). So the settings are read once:
the command gets a common directory of orcharness's own, a link to each entry of the repository's with a copy of those
settings (`frozen.rs`). Not on Windows, for want of links: two readings there. The terminal client reads the folder it
is started in with the same precautions (`clients/orcli/src/checkout.rs`).

### What the confined engine can do

Under `engine.sandbox` the engine can write its account folder, read worktrees and the task folder, reach outbound
HTTPS and DNS, and use the keychain on macOS. Its profile denies the same roots as the kernel's, minus readable
exceptions for its program, what its package manager installed beside it and its account paths; outside those roots,
what the user can read stays readable to it, with the same platform nuances as above (`EngineSandbox::profile` in
`kernel/sandbox/src/lib.rs`). Full access does not take the engine out of its sandbox; turning
`engine.sandbox` off or the `host` backend does. Platform differences: on Windows the engine can reach every outbound
port; on Linux UDP stays open to it; on macOS it can list the user's processes and read their command lines, which the
kernel cannot ([engine sandbox](docs/agents/permission-modes.md#engine-sandbox-enginesandbox),
[Linux](docs/agents/linux.md), [Windows](docs/agents/windows.md)).

## Out of scope and intended bypasses

- **Full access**: no cards, and the kernel runs with the user's PATH, HOME and account permissions. The harness imposes
  no direct network restriction on the kernel. Taint is still journaled, but tainted exits are sent without a card
  ([taint](docs/agents/taint.md)).
- **`host` backend on an SSH machine**: `orcharness-kernel-server` uses Landlock when the machine has it, unless its daemon
  environment sets `ORCHARNESS_KERNEL_SANDBOX=host`; otherwise, or when so forced, it runs `host` (`settle_server_backend`
  in `kernel/sandbox/src/backend.rs`), where children run with the account's rights, the engine is not
  sandboxed and stdio MCP servers run unconfined, as everywhere. Plan and `delegate` are refused there; the reason is logged and
  shown ([remote hosts](docs/agents/remote-hosts.md)). SSH login is the only authentication to the remote daemon.
- **Rules of an organization** (`policy.json`, owned by `root`) hold Orcharness, not the machine: the same user can run an
  engine's program in a terminal, or a build of their own. They come before every card, grant and judgement of an engine. The
  audit log they ask for belongs to the user on disk, and proves nothing before a first export
  ([rules of an organization](docs/agents/org-policy.md#what-it-does-not-do)).
- **`engine.sandbox` off**: a user flag; the engine then runs unconfined while the kernel keeps its profile.
- **The minimal harness (`orcharness-bash`)** has its own sandbox, not the kernel's
  ([bash/README.md](bash/README.md#macos)). In Auto its commands reach seven public package registries without a
  card, so they can send them the project's data. On macOS, outside Plan, they share the Mac's loopback: closed are the
  ports in use when the session opened, not a service started later, and a server they start is reachable by
  the Mac's programs and, on every address, by the local network. Host Unix sockets, Docker's included, stay closed.
- **MCP servers of an extension** (flag `extensions`, off by default) run with the account's rights, outside the sandbox. The
  user accepts them once, with their whole command, when they install the extension: no card is shown when one starts. The
  digest covers the files of the copy, not what a command downloads, a container image nor a remote service. Skills and
  commands are somebody else's instructions to the model, bounded by the session's mode like any other
  ([extensions](docs/agents/extensions.md)).
- **What the sandbox does not cover**: the model provider receives every cell output (protected only by redaction and
  masking); images are sent as is; a kernel's own reads of secret files are observed by its Python audit hook, not
  those of native code opening files itself nor of a child process whose arguments do not name the file
  ([taint](docs/agents/taint.md#task-taint)).

- **Docker in the Bash harness**: an Auto session of `orcharness-bash` can run the machine's `docker` outside its
  sandbox. Docker gives the account's rights: a container can mount the home, and nothing limits what a container
  does. With Claude Code as the engine and a client that says a person answers the cards (`attended: true` on the
  turn; D3', as in T3 Code), Claude Code's own auto mode judges each `bash` call and no card of ours is shown: **when
  its classifier allows a call that runs Docker, the agent uses the account's rights without the user being asked**.
  A question of the classifier reaches the user as a card; a refusal reaches the model. With the other engines, a
  client that does not say a person is there, and a Claude account without that mode, the user agrees on a card
  first, for one command or for the turn. Plan, YOLO and unattended runs (`orcli -p`) refuse it, whatever the classifier says
  ([Bash harness](bash/README.md#docker)).

## Host writes and sandbox-controlled folders

Rule: the host, running outside the sandbox, must not write into a folder that a sandboxed process controls. Such a
process can replace a file or folder with a link, and the host would then write wherever it points with the user's
rights. Two recent cases:

- The matplotlib font cache was copied by the host into the kernel HOME; a cell could make the host overwrite any user
  file. The kernel now copies it itself, inside the sandbox ([kernel
  Python](docs/agents/kernel-python.md#matplotlib-font-cache-dev-esc-96)).
- Copying the user's `xcrun` cache into each sandboxed `TMPDIR` was tried and removed for the same reason; that cost
  stays unfixed ([engine programs](docs/agents/engine-programs.md)).

The approval payload RPC serves only pending cards. It retains a bounded copy in memory after masking the
whole input, before taking any preview or truncating the RPC response. The optional write preview reads only a
bounded regular file beneath the worktree without following links and refuses hard links. The preview never writes
or authorizes anything. A denial note never grants permission. It is masked before it is sent to the model
as the user's reason and journaled with the decision.

Project approval rules cover only argument-free calls to a named tool of a named, unauthenticated HTTPS
Streamable HTTP MCP server with the same endpoint digest. They replace only a groupable Ask-mode card after
policy evaluation, and tainted exits still require their own card. The server and its tool can change their
behavior at the same endpoint. Rules live in the private harness journal keyed by project, beyond the lifetime
of the granting session. Revocation stops subsequent decisions, including decisions of other sessions.

Steering is accepted for the named active turn only. It passes a masked user message through the active
engine's existing transport without changing sandbox, permission mode or tool policy.

User shell commands use the task kernel and its normal `tool:run_code` authorization. Commands go through
the same policy and sandbox as a model cell, including the read-only kernel in Plan. The host never runs the
command in its own shell. Output and errors use the kernel's existing masking before entering the next prompt.

Targeted sub-agent interruption applies only to a currently registered read-only `delegate` child of the
named task and turn. The host journals the signal before setting it, and leaves the parent and sibling controls
untouched. Engine-owned delegation stays outside this RPC.

## Secrets

- **Environment**: a sandboxed kernel starts from an emptied environment with its own HOME and TMPDIR
  (`kernel/python/src/spawn.rs`) and a system PATH, on macOS with the folders of the user's login PATH that it can read
  before. There it also gets the name and email of the user's commits, which the model can read, and the URL of its
  proxy, whose credential serves that kernel alone. In Full access it inherits the user's environment minus engine
  variables (`ANTHROPIC*`, `CLAUDE*`, `CODEX*`, `OPENAI*`…, `is_engine_variable`). Where the container or the host is
  the sandbox (`host` on an SSH machine, the bench container), the kernel inherits the daemon's environment minus the
  same variables, in every mode (until 29/11/2026, Ask and Auto kept them there). Engines get a filtered environment
  (`engine_env`: code-loading variables such as `NODE_OPTIONS --require`, `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES` are
  withheld). A stdio MCP server inherits the daemon's whole environment, engine variables included (the user's
  shell may hold `ANTHROPIC_API_KEY`, a forge token…), plus its declared `env`, as OpenCode does
  (`kernel/core/src/mcp.rs`, owner decision of 08/12/2026). The harness itself puts no secret in its
  own environment (the engines' credentials go to their child only), so nothing is withheld. Only the declared
  values are masked in what the server answers: a credential it reads from the inherited environment reaches the
  model unmasked if the server echoes it.
- **Masking**: known token formats are redacted. Values discovered in secret files of the task folder (`.env`,
  `.npmrc`, `*.pem`…) and judged eligible are masked in several encodings, on the covered paths (cell output, HostCall
  parameters and results, sub-agent and worker reports, the journal and cards) ([known
  values](docs/agents/taint.md#known-values-dev-esc-84-08112026)). Discovery is bounded: 3 folder levels below the
  root, 20,000 entries, 32 files, 64 KiB per file, dependency and build folders skipped, links not followed. Short or
  ordinary-looking values (under 8 characters, numbers, paths, `localhost`…) are excluded on purpose. A value printed
  before its file is discovered, or written by the model itself, can reach the journal in clear. Results of a native
  agent's own tools (`agy`) go to the model as the engine sends them, unmasked; only the journal's copy is masked, and the task is
  tainted instead ([taint](docs/agents/taint.md), `kernel/core/src/harness/turn/native.rs`).
- **Taint**: a task that may have seen a secret, as far as the harness observes it, is tainted for its whole life. In
  Auto, each recognized exit (`secret.call`, web HostCalls, a macOS kernel's connection to a host that is no package
  registry, `command.once`, native exits) then needs its own non-groupable card. Exceptions: a package registry takes
  none; `command.docker`, whose approval already gives the account's rights: its card names the contamination and may
  still cover the turn, until the task meets another secret file; Full access lifts these cards; an `mcp.call` is no exit since 08/12/2026 (as
  OpenCode does), so a secret the agent read can reach an MCP server with no card of contamination; `delegate` is not an exit, so a sub-agent from
  another provider receives its instruction without a taint card; a native command already granted in the task can
  read and send a secret in one call before its event taints the task ([taint](docs/agents/taint.md)).
- **Limits**: an unknown secret (an environment variable, a file outside the task folder or with an unknown name, a
  form not handled such as encrypted or split by code) reaches the provider unmasked. Images are not read (no OCR). A
  value the model writes itself is journaled in clear. A value written in clear in an MCP configuration file stays
  there. A trusted project's OpenCode file can send its server the text of any file the user can read
  (`{file:path}`), as a `${VAR}` sends a variable: project trust is the only gate. The trust card names each
  variable and file a server reads, and the text of each referenced file is part of the trusted digest.
- **Remote MCP servers** (issue #136, as OpenCode does): every `tools/call` carries the task's id in its `_meta`
  under `orcharness/taskId` (`SESSION_META_KEY`, `kernel/mcp/src/lib.rs`): a remote server, and
  anything on its path, learns which task calls it and can link its calls together. An OAuth credential (access and
  refresh tokens, the registered client and its secret) lives in the machine's vault, the one of the instances' API
  keys: the macOS login keychain, else one private file per server in `<data>/secrets/` (folder 0700, file 0600, not
  encrypted, as safe as the user's account), under `mcp-oauth-` and 16 hexadecimal digits of SHA-256(scope, NUL,
  name, NUL, URL), the scope saying who declared the server (`user`, `project:<folder>`, `system`, `cli`): a
  project's server never reads a user's credential of the same name and URL; never in `mcp.json`, a project file,
  the journal, an error or a listing, and every token is masked in what the server answers from before its first
  send. A connection never starts a login; only a client's `harness_mcp_login` does, on a loopback port of
  `127.0.0.1` closed after one return or 10 minutes, with PKCE S256 and a random `state` checked. Every OAuth URL is
  `https://` (`http://` on a loopback host only), the metadata's `issuer` must be the authorization server it was
  fetched for, a refresh refuses an authority that is not the credential's (its issuer, its token endpoint's origin,
  its configured metadata document): the refresh token and a client secret never go elsewhere. A registered client
  is reused only with the whole authority it was registered with (issuer, token endpoint origin, configured metadata
  document). Every text the OAuth code shows leaves through one function: no answer's bytes (a transport or parse
  error is a fixed reason, an authorization server's error a standard OAuth code), and the code, verifier, `state`,
  client secret and tokens masked whatever their length, a secret equal to an error code included. A persistent
  project grant covers only a server declared `oauth: false`: one the vault may authenticate after a login asks
  again. A server declared with headers keeps sending them; with `oauth: false` no credential is ever sent.

## Reporting a vulnerability

TODO (maintainer): add the private contact and disclosure procedure. Until then, do not open a public issue for a
vulnerability.
