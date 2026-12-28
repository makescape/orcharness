# Machines reached over SSH

A session can run on another machine: **the harness runs there, the client keeps only the interface**
(decision of 06/11/2026, as T3 Code and Orca do). `orcharness-kernel-server` is that harness. This repository holds
the server, its package and one client, `orcli --ssh`. Installing the package on a machine and choosing the machine in
an interface belong to the application that does it.

```
 client's machine                          machine reached over SSH (Linux)
+------------------+   ssh <host> ...    +-----------------------------------------------+
| orcli, Inser     |   server attach     | attach  <-->  ~/.orcharness/server.sock       |
| JSON lines on    | <=================> |                    |                          |
| stdin and stdout |   (no open port)    | daemon: journal, engines, kernels, accounts   |
+------------------+                     | ~/.orcharness/data, server.log, server.lock   |
                                         +-----------------------------------------------+
```

## The server

`kernel/host/src/bin/orcharness-kernel-server.rs`, a binary of `orcharness-kernel-host` behind its Cargo feature
`server`. Its commands:

| Command | What it does |
| --- | --- |
| `attach` | Connects stdin and stdout to the daemon's socket, and first starts the daemon when none answers (10 s at most). The one command a client runs through `ssh`. |
| `daemon` | The daemon itself. `attach` starts it in a process group of its own, its output appended to `~/.orcharness/server.log`. |
| `--version` | `orcharness-kernel-server <build id>`, such as `orcharness-kernel-server 0.1.6+abc1234`. |
| `version` | The build id alone. |
| `--rpc-protocol` | The RPC protocol, in any position, as `orcharness-kerneld` answers it. |

- The last three read and write nothing: a client can run them on a file it has just copied.
- The build id is compiled in (`ORCHARNESS_KERNEL_BUILD_ID`, `daemon::local::build_id`) and equals the `version` of the
  package's manifest. A binary built without it says its version, size and date. Until 0.1.5 the server named its build
  after the folder it was in, so it answered `bin` from a package: a daemon that answers a build id the client does not
  know is another build, whatever it says.
- One daemon per account: `server.lock` in `~/.orcharness` (mode 0700), socket mode 0600.
- **A disconnect does not stop the agents.** `attach` ends with its connection, the daemon goes on, and the next
  `attach` finds it. The daemon's journal is authoritative: a client that comes back reads `subscribe`, then
  `harness_transcript`.
- Each client has its own queue and writer thread. A client that falls too far behind is disconnected rather than
  slowing the turns.
- The RPC is the local one, as JSON lines (`rpc/`, `orcharness_kernel_host::rpc`). A method that starts work is declared
  as such in `rpc/src/methods.rs` (`STARTS_WORK`), so that a stop in progress refuses it.
- `harness_browse` lists the folders of the machine, for a client that lets the user choose a project there.
- A factory reset is refused.

## The package

`orcharness-server-<target>.tar.gz`, built on Linux by `bun scripts-package.ts --server --archive` and released for
`x86_64-unknown-linux-gnu` with the other assets ([release](release.md#the-server-package)). It holds `harness.json`
(manifest id `orcharness-server`), `bin/orcharness-kernel-server`, `bin/orcharness-bash`, the Claude bridge
`bin/orcharness-kernel-claude-sdk` with its `bin/bridge.json`, and the licences. The server finds the bridge beside
itself: keep the folder whole.

What a client does before it starts the server on a machine:

1. Check that the machine is Linux x86_64 (`uname -sm`). The binaries need glibc 2.35 (Ubuntu 22.04, Debian 12): on an
   older one, or on musl (Alpine), the loader refuses them and `--version` fails.
2. Check the archive against `SHA256SUMS`, or against the digest it pins, before copying it.
3. Extract it into a new folder, one per build, for example `~/.orcharness/runtime/<build id>/`, then check each file
   against `harness.json`: SHA-256, and the executable bit where the manifest says so. Never replace the files of a
   build in place: the running daemon starts its kernels through its own executable.
4. Run `bin/orcharness-kernel-server --version` and `--rpc-protocol` there: the build id must be the manifest's
   `version`, the protocol the client's.
5. Run `launch.program` with `launch.args` (`attach`) through `ssh`, by its absolute path, and call `harness_status`,
   then `server_version`, before anything else. **The daemon that answers may be an older one**, started from another
   folder: `attach` never replaces it.

`harness_status` gives `rpcProtocol`, `available` with `reason`, `sandbox` with `sandboxReason`, `engineSandbox`,
`python` (`null` when the machine has no Python 3, which the kernels need) and `dataDir`. Its `version` is the
workspace version; only `server_version` gives the build id.

**Updating.** When `server_version` is not the build just installed, call `server_shutdown_for_update`. It is refused
while a session works on the machine, and the older daemon then goes on: keep using it if it speaks the client's
protocol, and ask again later. Once it accepts, the daemon answers, removes its socket and exits, and the next `attach`
from the new folder starts the new build. Do not replace a newer build by an older one.

`orcharness-bash` in the package is the minimal harness, a program of its own: the server does not start it. A client
reaches it as it does the Kernel, with `bin/orcharness-bash attach --data <its own folder>` through `ssh`
(`~/.orcharness/bash`, never the Kernel's `data`): one private daemon that outlives the connection, the same
`server_version` and `server_shutdown_for_update`, and `idempotencyKey` on `harness_send`
([details](../../bash/README.md#reach-a-machine-over-ssh)). On Linux it needs `bubblewrap`: without it,
`harness_status` says `available: false` with `sandboxReason`, and nothing runs.

## Authentication

SSH is the only way in, and the SSH login the only credential: no port is opened, and the socket belongs to the
account. The client uses the user's own OpenSSH, with their configuration, keys and known hosts. The destination comes
from the user: pass it after `--`, or refuse one that starts with `-`, so that it is never read as an option.

`orcli --ssh <host>` is the reference client (`connect_ssh` in `clients/orcli/src/daemon.rs`). It runs
`ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=10 -o ServerAliveInterval=15
-o ServerAliveCountMax=3 -- <host> orcharness-kernel-server attach`, and refuses a server of another RPC protocol before
any other call. It never asks for a password nor accepts a new host key, installs nothing, and expects
`orcharness-kernel-server` on the `PATH` of a non-interactive login.

## The machine's sandbox

The daemon chooses its backend once, when it starts (`orcharness_kernel_sandbox::settle_server_backend`):

| The machine | `sandbox` | `sandboxReason` | What holds |
| --- | --- | --- | --- |
| Landlock and user namespaces | `landlock` | none | The full confinement of [Linux](linux.md) |
| Landlock ABI 6 without user namespaces | `landlock` | what is lost, and why | The [partial confinement](linux.md#without-user-namespaces-partial-confinement) |
| Neither | `host` | why Landlock was refused | Nothing: the kernels run with the rights of the account |

The server is its own sandbox launcher, so nothing else is installed. `ORCHARNESS_KERNEL_SANDBOX=host` in the daemon's
environment forces the fallback, and `none` refuses every launch. The choice is in `server.log`, in `harness_status`
and in the `task.created` event of each task. The `host` backend exists only in a build with the feature `server`: the
desktop daemon and the CLI fail closed instead, and `orcharness-kerneld` refuses to start in a build that has it. This
is why the two are never built in one Cargo call, where features are unified.

Under `host`:

- Plan mode is refused with the reason, and `delegate` is not offered: both promise a read-only kernel, which nothing
  enforces there. Extra directories are not offered either.
- The engines run without a sandbox. Under `landlock` they follow the `engine.sandbox` flag, on by default, as on any
  Linux machine; the machine's own `~/.orcharness/data/flags.json` turns it off.
- A kernel inherits the daemon's environment without its engine variables (provider keys, `ORCHARNESS*`).

A client says which of the three cases a machine is in before the user starts a session there.

## Engines and accounts

Engines, accounts and MCP servers are those of the machine: nothing of an account passes through the client's machine,
neither token nor file.

- **Programs.** They are looked up along the `PATH` of the account's login shell ([engine programs](engine-programs.md)).
  Claude Code is the user's own installation. Codex and OpenCode can also be installed by the harness
  (`harness_install_codex`, `harness_engine_install`).
- **Claude.** `harness_login` holds the sign-in on the machine, `harness_login_url` gives the page the client opens, and
  `harness_login_code` sends back the code the user pastes.
- **ChatGPT and Grok.** `harness_login` needs `loginMethod: "device"`: a browser sign-in would answer on the machine's
  own `localhost`. `harness_login_device_code` gives the page and the code to type. An existing Codex login on the
  machine is used as it is.
- **ACP agents.** `harness_engine_login_terminal` returns a script to run once in a terminal of the machine
  (`ssh -t`).
- **Several accounts.** `harness_engine_account_*` manages those of the machine ([engine accounts](engine-accounts.md)).

## Tests

`kernel/host/tests/orcharness_kernel_server.rs` drives the binary from the outside, with a scripted agent and no model:
the version flags, `attach` and the daemon that outlives it, the sandbox or its fallback, Plan, and the terminal
sign-in. It runs on Linux only, in the `SSH server tests` job of the
[native workflow](../../.github/workflows/native-release.yml), which also attaches to the packaged server before it is
released. From a Mac, build as root, then run as another user:

```sh
docker run --rm -v "$PWD":/w:ro -v orcharness-cargo:/usr/local/cargo/registry -v orcharness-target:/target \
  -e CARGO_TARGET_DIR=/target -w /w rust:1 \
  cargo test --locked -p orcharness-kernel-host --features server --test orcharness_kernel_server --no-run
# The path of the executable that the command above prints. Without the two --security-opt, Docker refuses the
# namespaces: the tests then check the partial confinement, or `host` on a kernel without Landlock ABI 6.
docker run --rm --user 1000:1000 -e HOME=/tmp -e ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1 \
  --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
  -v "$PWD":/w:ro -v orcharness-target:/target:ro -w /w rust:1 \
  /target/debug/deps/orcharness_kernel_server-<hash> --test-threads=1
```

## Not covered

- Machines that are not Linux x86_64 have no released package. `scripts-package.ts --server` builds one on another
  Linux architecture. macOS and Windows machines are not supported.
- Not measured: a session of Claude Code or Codex under the engine sandbox on a real SSH machine.
- OpenCode as the harness installs it needs glibc.

## History

- Until December 2026 this page described the connections of a previous desktop app, which left the repository with its
  screens. Its server was a static musl binary in `~/.orcharness/runtime/<sha256>/`.
- 08/11/2026 (DEV-ESC-86): the server keeps the machine's Landlock instead of always running on `host`. Tried with a
  scripted agent on Linux 7.2 (aarch64, container): a canary in the home was hidden in Auto and Plan, and with Docker's
  own seccomp profile the server fell back to `host` and refused Plan. That machine now gets the partial confinement.
