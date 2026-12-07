# harness v2 runner

Plays the external "harness v2" task (sibling `ext-benchmarks` checkout, commit b5f47dcd, no license: read by path,
never copied into our repositories, never written) on our harnesses, then grades each result with the task's two
graders. Python standard library only; run it with `python3 -I -B`.

Run the examples from this directory. The runner uses bubblewrap and expects a local sibling
`leanharness` checkout for its accounting helpers. Set `HV2_CLONE` and `HV2_LEAN_REPO` if
the checkouts are elsewhere. Runs and logs go to the sibling `ext-benchmarks-run` directory
or to `HV2_ARTIFACTS`.

```sh
python3 -I -B hv2.py play --dry-run                       # fake engines, no model: whole pipeline, all arms
python3 -I -B hv2.py regrade                              # the nine published runs, graded on this machine
python3 -I -B hv2.py play --arms lean --run 1             # one real run (paid), same for each arm below
python3 -I -B hv2.py grade <folder> <name>                # any submission folder
```

Arms: `lean` (leanharness `run`, bwrap), `tc-claude` (`termorcharness bench`, `claude@termorcharness`,
`claude.sdk=on` when the bridge is built, else `off`), `native-claude` (`claude -p`, its own tools, the control),
`tc-codex` (`codex@termorcharness`). Defaults: `claude-opus-5-5` and `gpt-6.2-sol`, effort `medium`.

Limits (flags): `--timeout 5400` s of wall time per run, `--max-turns 300` model requests (lean, `claude -p`),
`--max-tool-calls 300` (lean, termorcharness), `--budget-usd 20` and `--budget-tokens 40000000` (termorcharness).

`--turn-timeout 1200` and `--cell-timeout` (termorcharness, default its own 60 s).

Refusals: `--refusal-fallback` lets Claude Code go on with another model after a refusal (lean `--refusal-fallback`,
termorcharness `--flag claude.refusal_fallback=on` plus `--claude-refusal-fallback` for its report); `native-claude`
keeps Claude Code's own setting, on as shipped. `--dry-run --dry-refusal [--refusal-fallback]` makes the fakes refuse
the first request (lean needs a leanharness whose fake knows the `refuse` step). `HV2_LEAN_BIN` and `HV2_TC_BIN` pick
another binary (a worktree's: its checkout then gives the fakes and the SDK bridge). Each `result.json` holds a
`manifest` (effort, command, binaries with sha256, Claude Code version, load average, UTC start and end) and, in
`metrics`, `model_usage` per model, `refusals` and `first_switch_request`.

Layout: `runs/<arm>-<n>/` (`work/` the starting folder, the harness's logs, `grade/` the grading copy,
`result.json`), `runs/results.jsonl`; `dry/` the same for dry runs; `regrade/` the published runs.

Confinement: the graders and everything they run (the submissions and their tests) run in bubblewrap with no
network, no home, a tmpfs `/tmp`, the grading copy read-only and only its `results/` writable; the runner checks
that before grading and grades nothing otherwise. The `native-claude` arm runs inside a bwrap that hides the clone,
this folder, the artifacts folder, `/tmp` and the agents' transcripts (`~/.claude/projects`, `~/.codex/sessions`) behind empty tmpfs; lean
and termorcharness rely on their own sandboxes, which do not mount or deny `/home`. A run whose trace names the
clone, a grading copy or a grader is reported `suspect`.

## FreeHand and termorcharness on the GitHub task

Run the offline comparison before making a provider request. `FREEHAND_SRC` points to a local
snapshot of Microsoft FreeHand at `608160a91accf4c7c445c4a6c0e793cf3388a59a`.

```sh
python3 -I -B hv2.py play --arms freehand,tc-codex --run 6203 --dry-run \
  --freehand-source "$FREEHAND_SRC" --codex-model gpt-6.2-sol --effort medium
```

The runner verifies the FreeHand runtime and prompt checksums. The FreeHand container uses a pinned
local image ID and no network in dry runs. A loopback Responses fixture asserts the model, effort
and absence of credentials. The real runtime uses a shell tool call to write the fixture submission.
Both arms run the same graders. Dry-run scores measure the published fixture solution.

To launch a real pair, provide an internal Docker bridge dedicated to the Responses relay and the
relay's credential-free URL ending in `/v1`. Its upstream must serve the declared model and enforce
the agreed spending cap. The relay keeps upstream credentials outside the agent container. The
runner mounts the starter copy and its FreeHand session directory. The grader runs separately, with
network and host files outside its sandbox.

```sh
python3 -I -B hv2.py play --arms freehand,tc-codex --run 1 \
  --freehand-source "$FREEHAND_SRC" --codex-model gpt-6.2-sol --effort medium \
  --freehand-network "$BENCH_NETWORK" --freehand-relay "$BENCH_RELAY"
```

FreeHand uses Responses HTTP. The existing `tc-codex` arm uses the Codex app-server's configured
account. Record the provider and account before comparing tool loops in isolation. Until there is
a shared upstream, the pair measures the two end-to-end configurations. Compare engineering and
compliance scores, code runtime, harness wall time, requests and token categories. FreeHand USD
cost stays unknown until upstream billing is available. The runner's `--budget-usd` covers
termorcharness. The relay supplies the FreeHand spending limit.

When both CLIs already have their own ChatGPT sign-ins, use the local OAuth path:

```sh
python3 -I -B hv2.py play --arms freehand,tc-codex --run 6205 \
  --freehand-source "$FREEHAND_SRC" --freehand-chatgpt --codex-home "$HOME/.codex" \
  --codex-model gpt-6.2-sol --effort medium --timeout 1200 --max-turns 80 --budget-usd 10
```

The pinned FreeHand runtime authenticates on the host. Its bash subprocess is confined with
bubblewrap. It receives the task worktree and session artifacts with a writable transcript,
without direct network access or access to the host login files. A write to the existing transcript
file works inside the sandbox. Replacing it by renaming a new file requires directory write access.
The timeout is per arm. `--max-turns` limits FreeHand model requests. The Codex arm has its own
tool-call limit. The dollar limit uses each runtime's accounting and the reported costs are estimates
on subscription runs. The two sign-ins and runtimes control their own request headers and caching.

### Public delivery checks for the Codex arm

Add `--delivery-check` to an HV2 pair to measure the opt-in termorcharness variant. It uses
the existing `runtime.verify` loop to check the required files, the byte-identical notice, the
heading template from the task prompt, and three reproducible command examples. A failed
check allows one correction in the same task. The policy does not launch a reviewer model.
The original prompt, hidden graders and FreeHand configuration are shared with the baseline.
The results record the check configuration hash, per-check outcomes and whether a second
candidate was inspected. A passed public check is separate from the final grader score.

Use `--cart-regression-check` to include the delivery checks and a focused regression probe.
It runs `test_shopkit.py` against the submitted code and then in a fresh process with
an in-memory cache that makes cart subtotals stale after a catalog price change. The
normal run must pass, and the second must fail an assertion. Import errors, empty
suites and timeouts do not qualify. The probe follows the public cart specification
and leaves submitted files untouched.

Use `--full-delivery-check` to include the cart probe and two additional checks.
`test_corelib.py` must detect an in-memory CSV parser regression that drops
the final empty field after a quoted field followed by a comma. The README
must include a prose paragraph that discusses the regex engine's mechanism
for avoiding exponential exploration or backtracking. The README check uses
text patterns, so it can miss valid wording and cannot prove the explanation
matches the implementation.

Compare completed pairs with `python3 -I -B hv2.py compare-delivery RUN [RUN ...]`.
It reports the matched scores, elapsed times, estimated costs and median of each arm.
