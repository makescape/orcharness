# Module integration (13/11/2026)

Seven modules built separately at `319c157c` (spec: termorcharness `docs/agents/module-roadmap.md`) are combined in this
worktree, uncommitted. Patches applied in order fallback, broker, providers, schedules, then (each built on those
four) rebase, combine, publish; then two hardening deltas built on that seven-module state: A (publish, rebase,
combine) and B (fallback, broker, providers, schedules).

On 01/12/2026 three of them were deleted with their flags, RPC methods, code and documentation: `quota.fallback`,
`schedules` and `plan.combine`. This record now describes the four that remain; counts of seven below are those of
13/11/2026.

## Flags (all `Stage::Experimental`, default off)

| Flag | Owner | Detail |
|---|---|---|
| `secrets.broker` | `crates/termorcharness-core/src/harness/secret_broker/` | `docs/secret-broker.md` |
| `providers.declarative` | `host/termorcharness-host/src/providers/declarative*` | `docs/declarative-providers.md` |
| `changes.rebase` | `crates/termorcharness-core/src/harness/rebase/`, `termorcharness-git/src/rebase.rs` | `docs/rebase-changes.md` |
| `changes.publish` | `crates/termorcharness-core/src/harness/publish/`, `termorcharness-git/src/publish.rs` | `docs/publish-changes.md` |

## Wiring outside the owner directories

- Each module: `crates/termorcharness-core/src/flags.rs`: one `Flag` variant, one `FlagSpec`, one line in the snapshot test.
- broker: `termorcharness-core` `harness/mod.rs`, `config.rs` (`secret_store`), `host.rs`, `authorize.rs`, `permissions.rs`,
  `taint.rs` (`EXITS`), `cell.rs` and `secret_watch.rs` (echoed values kept), `engine.rs` (`Capabilities.service`);
  kernel `init` frame `helpers` (`termorcharness-protocol`, `termorcharness-kernel`, `termorcharness_kernel.py`); `termorcharness-mcp/src/tls.rs`;
  `termorcharness-host` `lib.rs` (`VaultStore`), `secret_identities.rs`; CLI `secret set|remove|list` (`secrets.rs`).
- providers: `engines.rs` (`DECLARATIVE`, `parse_on`), `engines/openrouter*.rs`, `engines/isolation.rs`,
  `engines.rs` (`engine_descriptors`), `providers/*`, `workers.rs` (delegate, workers, plans), `activity.rs`, `activity/cost.rs`.
- rebase: `harness/mod.rs`, `config.rs`; every base reader through `task_base`/`Bases` (`apply.rs`,
  `checkpoints/*`, `resume/reopen.rs`, `workers/*`, `plan/run.rs`, host `changes.rs`, `rebase.rs`, `session.rs`,
  `sessions.rs`); the open session's search index follows the base (`follow_base`); CLI `task rebase`.
- publish: `harness/mod.rs`, `config.rs`, `publish/guard.rs`, `permissions.rs` (`Policy::protected_prefix`),
  `secret_values/mod.rs` (`find_bytes`, `longest`), `termorcharness-git/src/publish.rs`, host `sessions.rs`, CLI `task publish`.
- Git 2.38 fallback: `termorcharness-git/src/merge_tree.rs` (synthetic commits on the base, markers renamed; 2.40+ keeps
  `--merge-base`); `TERMORCHARNESS_GIT_MERGE_BASE=synthetic` forces it.
- Root crate: `termorcharness-host` (vault, default feature `orchestration`), `libc` on Unix; dev-dependency `rusqlite`.

## Conflicts resolved

- Seven modules: `flags.rs` (variant, spec, snapshot line, all kept in order); module lists in `harness/mod.rs`,
  `termorcharness-git/src/lib.rs`; CLI `main.rs` help and match arms; `tasks.rs` module doc.
- Hardening: A applied cleanly on the seven-module state; B applied cleanly except this file, rewritten here.
  `Cargo.toml`/`Cargo.lock` (A: `rusqlite` dev; B: `termorcharness-host`, `libc`), `harness/mod.rs`, `task.rs`, CLI
  `main.rs` (A: `task publish|rebase`; B: `secret set|remove|list`) merged without conflict, both sides kept.

## Interactions between modules

- broker × providers: vault refs are disjoint.
- publish × rebase: publish reads its base with `task_base` and refuses an unresolved rebase as apply does
  (`rebase::tests::a_rebased_task_publishes_one_commit_on_its_new_base`, `publish_refuses_an_unresolved_rebase_as_apply_does`).
- One merge-tree helper (`merge_tree.rs`) for rebase: Git minimum, version parsing, driver overrides.
- publish × broker (secret values): one registry. `add_known_secrets` (`secrets.rs`) is the only writer of a task's
  provided values; the broker's echoed credentials go through it at the cell's end (`cell.rs`), and the publish
  guard reads the same registry (`secret_values(task_id)`). A credential echoed in a form the broker cannot mask,
  rebuilt by a cell and written into a plain file, is refused at publication, `allow_tainted` or not:
  `secret_broker::tests::a_broker_value_a_cell_wrote_into_the_change_is_never_published` (fails if the guard ignores
  the registry).
- `Capabilities`: every full literal carries `service` (claude `control.rs` `NONE`); the others use
  `..Capabilities::from_flags`. Both snapshot suites pass byte for byte with every flag off (their snapshots follow the base instructions when
  those change on purpose, last on 28/11/2026 with the sentence on grouping steps): the flag-off golden test of
  `harness/plan/golden/` (`tools_off.json`, `instructions_off.txt`) and
  `secret_broker::tests::flag_off_the_engines_read_what_they_always_read` (`capabilities_off.json`).
- Workers × declarative driver: a plan node is started through `spawn_of`, `start_worker` and `launch`, then
  `WorkerSource::{engines, account, instance, start}`; `HostWorkers` resolves every engine name with
  `EngineChoice::parse_on`.
- CLI: `task publish|rebase` and `secret set|remove|list` are in the help text and dispatched (checked on the built
  binary).

## Checks (CARGO_BUILD_JOBS=8, macOS, Git 2.54)

- `cargo fmt --all --check`: exit 0. `cargo clippy --workspace --all-targets -- -D warnings`: exit 0.
- `cargo test --workspace`: exit 0; 63 test binaries, 1117 passed, 0 failed, 11 ignored (1086 + 16 from A + 14 from
  B + 1 interaction test). The flaky `opencode_native::tests::real_opencode_native_catalog_and_stream_without_a_paid_provider`
  passed in this run.
- Follow-up 16/11/2026: the same OpenCode test source passed once through `cargo test` and 10 consecutive direct
  repetitions on macOS with OpenCode 2.2.6 and its local fake provider. These runs used the isolated updater prototype;
  they did not reproduce or explain the earlier intermittent failure and do not establish that it is fixed.
- Later on 16/11, after integrating the updater gate, `cargo fmt --all --check` and
  `cargo clippy --workspace --all-targets -- -D warnings` passed on macOS. `cargo test --workspace` stopped at
  `termorcharness-search`: `a_write_is_found_by_the_very_next_search`,
  `changes_from_before_during_and_after_the_baseline_are_all_seen`, and
  `the_index_gives_the_scan_reply_through_every_kind_of_change` failed, including on a serial rerun. The failures
  concern watcher startup or reliance on its Git fallback; the test assertions observed did not show incorrect
  search results. A separate temporary Git worktree probe did start and prime the watcher, so the cause remains
  unconfirmed. `cargo test -p termorcharness-store` passed independently after the workspace stopped. The test expecting
  Matplotlib, Linux-container-only tests, and several Codex contracts skipped their checks in this environment.
  The latter contracts passed separately for the installed Codex 0.169.0, not the pinned 0.164.0. The Claude SDK
  signed-out contract passed separately with `TERMORCHARNESS_CLAUDE_SDK` set to the locally built bridge.
- After the target directory was cleaned and the development profiles changed, a fresh serial
  `cargo test -p termorcharness-search --test search -- --test-threads=1` passed all seven tests. A fresh
  `cargo test --workspace` also exited successfully on macOS, including those seven tests. The earlier failures
  and the different behavior of the copied test executable remain unexplained; neither run proves their root cause.
- A locked `cargo check --target x86_64-pc-windows-msvc --tests` passed for `termorcharness-sandbox`, `termorcharness-platform`,
  `termorcharness-git`, `termorcharness-search`, and `termorcharness-rpc` from macOS. The full workspace cross-check stopped in the
  C toolchain because the Windows SDK headers were unavailable (`ring` reported `assert.h` missing).
  The AppContainer tests still need execution on Windows. The latest published run for `bbf973b` covered macOS only.
- With `TERMORCHARNESS_GIT_MERGE_BASE=synthetic`: `cargo test -p termorcharness-git` (43 passed); `cargo test -p termorcharness-core --lib --
  harness::rebase:: harness::plan:: harness::publish::` (47); `cargo test --test end_to_end --
  publish_rebase::`; `cargo test -p termorcharness-host -- rebase` (2).
- Built binary, empty data dir, flags off: `task publish` and `task rebase` exit 1 naming their flag; so do
  `secret list|set|remove` since 13/11/2026 (before: `list` and `set` exit 1 for want of an identity, `remove` 0).

## Flags off: what still differs from 319c157

Removed by the hardening: OpenRouter bodies are byte-identical (golden test); the kernel has no `termorcharness.service`
and its init frame is byte-identical; a raw `secret.call` is refused exactly as an unknown method; engine
instructions and tools are the pinned ones. What remains:

- `activity::kinds()` reads one more event kind; `summarize` adds a row only when the journal holds declarative
  work. Nobody notices with the flag never turned on.
- `HarnessConfig::secret_store` is set by the host, never read. Not noticeable.
- The root CLI links `termorcharness-host` (with `orchestration`) and `libc` on Unix: a larger binary, nothing visible.
- New CLI subcommands: in the pinned binary `task publish|rebase` and `secret ...` print the usage and exit 2. Now
  `task publish|rebase` exit 1 naming the flag and create the data dir's `journal.sqlite3` if missing; `secret
  set|remove|list` exit 1 naming `secrets.broker` and read neither the identities file nor the vault (13/11/2026).
  A user typing these commands notices; a model does not.
- The kernel script defines `ServiceResponse` and `_service` at module level without attaching them to `termorcharness`:
  only a cell introspecting the kernel's `__main__` module could see them.
- Public Rust API: `Capabilities` (`service`), `KernelConfig.helpers`, `ToKernel::Init.helpers` are new
  fields; a full struct literal elsewhere must add them. No user or model sees it.

## Limits that still stand

- Nothing ran on Windows; `cargo check` for the Windows target stops in C dependencies on this Mac (`aws-lc-sys`,
  `ring`, `libsqlite3-sys`); only `termorcharness-git` checks for it.
- publish: the timeout kills `git`, not an `ssh` it started; ancestors of the base missing from `origin` are pushed
  without scanning; a secret value is known only if the bounded walk finds its file or an open task already masks
  it (a broker value: only while the task that got it is open, after a reopen only from its next call); a
  modified file that already held a secret value in the base passes only when that base is on `origin`
  (13/11/2026); `gh`, hook and host session tests are Unix-only.
- Git 2.38 path exercised only with the installed Git (2.54) forced to it, never on an old Git.
- broker: the CLI `run` has no vault, so `termorcharness.service` is refused there; `secret set` writes to the vault of
  `--data`; no missing-secret card.
- None of the modules had an RPC method or a screen before phase 2.
- End-to-end tests use the scripted engine with a real kernel, never a real engine session.

## In the main checkout (13/11/2026)

`integration.patch` is applied on the main checkout over its four uncommitted files, nothing committed. Only
`harness/agents.rs` needed a hand: `kernel_config` keeps both `home_segment` (the `delegate` fix) and
`helpers.clear()` (broker); `control.rs` took both sides as they were. Then, decided with the user or found by the
desktop's end-to-end suite:

- `secret set|remove|list` behind `secrets.broker` (`docs/secret-broker.md`).
- publish: a value a modified file already held at a base `origin` has is no longer a refusal
  (`docs/publish-changes.md`, (b)).
- workers and sub-agents on the session's engine inherit its model and effort (`docs/agents/workers.md`,
  `docs/agents/sub-agents.md`); `wait` and `result` take a plan node id.
- prices (`budget/prices.rs`, read 13/11/2026 on the platform's pricing page): `claude-fable-5-2` added (8 / 0.20 /
  10 / 16 / 40); Sonnet 5.5's cache read corrected from 0.20 to 0.10.
- interruption: a stopped worker's turn ends where it stands and never runs its cell again; an interruption between
  two tool calls of a coordinator holds until its turn ends (`TurnControl`, `docs/agents/workers.md`, "Stopping").

## Phase 2, harness side (13/11/2026)

- Contract: `termorcharness-rpc/src/modules.rs` (DTOs, generated into `packages/harness-client/src/contract.ts`),
  methods in `METHODS`, routed by `rpc::dispatch` to `termorcharness-host/src/modules.rs`, which holds the arms, the check
  of the flag and the one way a settings file is replaced (`write_whole`, `replace`). Each module keeps its rule:
  `secret_identities` (`HarnessHost` methods), `providers::manage::add_provider_endpoint`.
- `harness_flags` lists every flag as applied and as the next start will apply it; `harness_flag_set` keeps one in
  `flags.json`, for the module flags only (`SETTABLE`): `engine.sandbox` and the others are refused.
- `Card.secretRequest` (above, `docs/secret-broker.md`). Additions only: no `PROTOCOL_VERSION` bump.
