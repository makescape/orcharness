# orcharness-rpc

The contract between a client of a harness (orcli, an SSH link, a window) and the harness itself: how a call travels,
which methods exist, and the plain data of their requests and answers. It holds only `serde` types: anything with
behaviour, or that holds a type of the harness, stays in `kernel/host`.

## On the wire

One JSON value per line, in both directions, on the daemon's socket, on `--stdio`, or behind `ssh`:

```text
-> {"id": 7, "method": "harness_status", "params": {}}
<- {"id": 7, "result": {...}}        or  {"id": 7, "error": "a sentence a user can read"}
<- {"event": {...}}                  pushed between answers to a subscribed client
```

- [`src/envelope.rs`](src/envelope.rs): `Request`, `Response`, `Event`.
- [`src/methods.rs`](src/methods.rs): every method, and whether it starts work (refused once a shutdown is reserved).
- The other modules hold the requests and answers by domain: sessions and cards, files and changes, accounts,
  programs, providers, models, usage, MCP, the experimental modules.

Every public item is documented; `#![deny(missing_docs)]` in [`src/lib.rs`](src/lib.rs) keeps it so.

## Versions

`PROTOCOL_VERSION` in [`src/lib.rs`](src/lib.rs) is the version of the wire. A harness announces it in its package
manifest (`harness.json`, `rpcProtocol`) and in `harness_status`; orcli refuses a package or a daemon of another
version and says which side to update.

Raise it only for an incompatible change: a method or a field removed or renamed, a field whose meaning or type
changes, a new required parameter, a change of the envelope or of the event frame. A new method, or a new field an
older peer can ignore, keeps it; the host then announces the feature with its own number in `harness_status`
(`steerProtocol`, `prepareProtocol`...). The history of each raise is written above the constant.

## Code Mode

Require `harness_status.codeModeProtocol == 1` before selecting `codeMode: true` on
`harness_start` or `harness_resume`. Pass the same value to Kernel's `harness_prepare`.
Omission and false keep the ordinary tools. A preparation only matches the same
selection. `harness_send` inherits the open session's choice and rejects a new field.
`subscribe` includes `codeMode: true` for live tasks that opted in. Reopening a closed
session makes a fresh choice. Permission mode and provider settings are independent.

Kernel requires a job-capable sandbox and `kernel.jobs`. Bash uses its existing
command sandbox. An older host can ignore unfamiliar fields, so a client must refuse
an explicit opt-in when the capability is absent.

## Writing workers

`harness_status.workersProtocol: 1` advertises the worker session contract.
Zero or an absent field means writing workers are unavailable. Kernel accepts
`workers: true` on an eligible coordinator's `harness_start` or `harness_prepare`.
Use an isolated Git worktree and a supported Kernel engine. On `harness_resume`,
omitting `workers` reuses the saved setting. Bash rejects an explicit request
for workers before starting a turn.

`harness_workers { taskId }` reads the coordinator's saved opt-in, child task
IDs, last known states and available worktree or checkpoint references. A
completed child turn reports progress. Check the combined coordinator change
before applying it. Use the existing transcript, resume and stop requests
on the child ID and `harness_plan_control` on the coordinator ID.

## TypeScript

[`packages/harness-client/src/contract.ts`](../packages/harness-client/src/contract.ts) is generated from these types
(`ts-rs`), their documentation included. The test `typescript::the_typescript_contract_is_current` fails when it is out
of date:

```sh
cargo test -p orcharness-rpc
ORCHARNESS_KERNEL_WRITE_CONTRACT=1 cargo test -p orcharness-rpc typescript   # regenerate it
```
