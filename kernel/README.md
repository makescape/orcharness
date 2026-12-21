# orcharness-kernel

The full harness: it drives coding engines (Claude Code, the Codex CLI, ACP agents such as OpenCode, OpenRouter)
through one task loop, runs the model's code in a sandboxed Python kernel, asks the user through permission cards,
and journals every step. orcli runs it through `orcharness-kerneld`. The repository's [README](../README.md) says
how to build, install and check it; this page maps its crates.

## Crates

| Folder | Crate | What it holds |
| --- | --- | --- |
| [`cli/`](cli/) | `orcharness-kernel` | The standalone CLI (`orcharness-kernel run`, `usecase`, `bench`, `journal`...), use cases and the end-to-end tests. |
| [`host/`](host/) | `orcharness-kernel-host` | A machine's harness: provider registry, RPC dispatch, the daemon `orcharness-kerneld` and the SSH server `orcharness-kernel-server`. |
| [`core/`](core/) | `orcharness-kernel-core` | Turn orchestration, the `Engine` trait, permission modes and cards, goals, workers, steering. |
| [`engine-claude/`](engine-claude/) | `orcharness-kernel-engine-claude` | Claude engine through Claude Code (stream-json), directly or through the Agent SDK bridge. |
| [`engine-codex/`](engine-codex/) | `orcharness-kernel-engine-codex` | ChatGPT engine through `codex app-server`. |
| [`engine-acp/`](engine-acp/) | `orcharness-kernel-engine-acp` | Agent Client Protocol engines (OpenCode, `agy`), orcharness being the client. |
| [`python/`](python/) | `orcharness-kernel-python` | The Python kernel: one process per task, its fd 3/4 channel, timeouts, interruption, restart, the managed environment. |
| [`frames/`](frames/) | `orcharness-kernel-frames` | The frames exchanged with the kernel on fd 3/4 (`u32` length + JSON). |
| [`sandbox/`](sandbox/) | `orcharness-kernel-sandbox` | Confinement of children: Seatbelt (macOS), Landlock and seccomp (Linux), AppContainer (Windows); fail-closed. |
| [`git/`](git/) | `orcharness-kernel-git` | One detached worktree per task, a checkpoint per turn, apply and rebase. |
| [`store/`](store/) | `orcharness-kernel-store` | The SQLite journal (WAL, FTS5), written before anything is published, with secret redaction. |
| [`search/`](search/) | `orcharness-kernel-search` | `orcharness.grep`: search a task's worktree by traversal or a trigram index. |
| [`mcp/`](mcp/) | `orcharness-kernel-mcp` | The host-side MCP client (stdio, SSE, streamable HTTP) and OAuth logins. |
| [`api/`](api/) | `orcharness-kernel-api` | A local read-only API over the journal (Unix socket 0600). |
| [`bench/`](bench/) | `orcharness-kernel-bench` | Use cases and the bench: case repositories, probes, checks, reports. |
| [`platform/`](platform/) | `orcharness-kernel-platform` | Differences between Unix and Windows: private files, paths, opening without following links. |
| [`claude-sdk/`](claude-sdk/README.md) | (TypeScript, Bun) | The Claude Agent SDK bridge `orcharness-kernel-claude-sdk`, shipped beside the daemon. |

The host also depends on [`../rpc`](../rpc/README.md), the wire contract shared with orcharness-bash and the clients.

## How they depend on each other

Each layer uses only the layers below it; `core` knows no concrete engine, and only the host uses `reqwest`.

```text
.-------------------------------------------------------------.
|  cli (orcharness-kernel)    host (orcharness-kerneld, -server)  |
'------------------------------+------------------------------'
                               |
                               v
.------------------------------+------------------------------.
|     engine-claude  engine-codex  engine-acp  bench  api     |
'------------------------------+------------------------------'
                               |
                               v
.------------------------------+------------------------------.
|        core: turns, Engine trait, permissions, cards        |
'------------------------------+------------------------------'
                               |
                               v
.------------------------------+------------------------------.
|       python  sandbox  git  store  search  mcp  frames      |
'------------------------------+------------------------------'
                               |
                               v
.------------------------------+------------------------------.
|            platform: Unix and Windows differences           |
'-------------------------------------------------------------'
```

The Cargo feature `orchestration` of `core` (on by default, forwarded by the host and the CLI) gates workers, plans and
the review loop: [docs/agents/architecture.md](../docs/agents/architecture.md).

## Where to read next

- [docs/agents/](../docs/agents/): one guide per topic (sessions, permission modes, kernel, engines, sandbox, journal...).
- [SECURITY.md](../SECURITY.md): what is protected, what is not.
- [docs/agents/release.md](../docs/agents/release.md): how a version is cut, packaged and installed in orcli.
