# Quick local comparison

orcharness-bash (`claude` backend, bubblewrap sandbox, a single `bash` tool) against `claude -p` alone
(Claude Code with its native tools), same model, same `claude` binary, same OAuth login of the host.

- `tasks/tNN-*/`: `task.md` (instructions), `setup.sh <workdir>` (fresh, deterministic starting folder),
  `verify.sh <workdir>` (prints `PASS` on its last line), `ref.sh <workdir>` (reference solution,
  used to validate the verifier), an optional `hidden_test.py` (never visible to the agent).
- `run.py run --out DIR`: plays each task with both arms (order alternating from one task to the next),
  writes `DIR/results.jsonl`, `DIR/runs/<task>/<arm>/attempt-*/` (raw stream, journal, verdict, final workdir) and
  `DIR/rapport.md`. Running the same command again resumes the same contract with the digests of the fixtures
  and of the executables. An invalid attempt can be replaced once at the next launch.
  The report keeps its cost and its verdict on top of the replacement's result.
- `run.py report --out DIR`: regenerates the report.

`claude -p` arm: `claude -p <instructions> --output-format stream-json --verbose --model M --max-turns N
--no-session-persistence --disable-slash-commands --strict-mcp-config --setting-sources= --safe-mode
--permission-mode acceptEdits --allowedTools Bash Read Edit Write Glob Grep NotebookEdit TodoWrite
--disallowedTools WebSearch WebFetch`, started in the temporary workdir (`/tmp/lhbench-*`), without
`CLAUDE.md`, MCP or hooks (OAuth login kept). orcharness-bash arm: `orcharness-bash run --model M
--max-turns N --sandbox bwrap`. No token is read, printed or stored; `CLAUDE_CODE_OAUTH_TOKEN` and
`ANTHROPIC_*` are removed from the environment of both arms.

With `--effort L`, the `claude -p` arm receives `CLAUDE_CODE_EFFORT_LEVEL=L` and the orcharness-bash arm
`--effort L` (orcharness-bash passes only a filtered environment to `claude`). Cache TTL: orcharness-bash
writes for 5 min by default (`--cache-ttl 5m`, $5/M instead of $8/M for 1 h), `claude -p` keeps the
subscription's default (1 h); the value appears in the journal's `start` line (`cache_ttl`).

## Ablations on the Messages API

The historical comparison uses the `lean,native` arms on Claude Code OAuth. The optional `lean-api` arm
uses the orcharness-bash binary built with the Cargo feature `api`, the `--api-base` endpoint (Anthropic
by default) and the `ANTHROPIC_API_KEY` key. The model is chosen with `--model`. The cap per request is
8,192 output tokens. `--effort` configures the OAuth arms. The [FreeHand control is collected in Harbor](../README.md#freehand-harbor-control).

The Stop and resume cases of the pilot are shown as unavailable for the direct arm, whose local protocol
does not reproduce these two turns. The report pairs the tasks by transport. It separates the catalog cost,
computed on four token categories (uncached input, output, cache read, cache written with its TTL), from the amount
reported by Claude Code. The catalog cost rests on the bench's fixed common table. An unknown cost is shown
as a dash.

`--arms lean-api --factorial meter,context,cache,prompt` adds 16 configurations in total (every setting
off and the 15 remaining combinations). A subset of the axes can be given. The axes turn on
`--meter`, `--editable-context`, `--cache-history` and `--no-python-rule` respectively. The report pairs the
runs that differ by a single axis. Cache reads measure the cache actually obtained. A
new results folder does not guarantee a cold provider cache.

## Cost analysis

`analyze_cost.py RUNDIR [RUNDIR...] [--md OUT.md]` breaks down the cost of each run by category
(uncached input, output, 5 min and 1 h cache write, cache read) and by turn. `RUNDIR` is
a `--out` folder of `run.py` (it holds `runs/<task>/{lean,native}/`). The prices per category are
fitted by least squares on the cost of each run reported by Claude Code, then compared with the assumed
price. Example: `python3 bash/bench/local/analyze_cost.py .work/bench-local-* --md .work/diag-cout.md`.

Check the verifiers without a model: for each task, `setup.sh` then `verify.sh` must fail,
then `ref.sh` then `verify.sh` must print `PASS`.

## Big tasks (t21 to t23)

Three long tasks (several files, exploration, many round trips with the tests). The starting
repository is in `repo/`, the reference solution in `ref/`, the hidden tests in `hidden/` (never copied
into the workdir); `verify.sh` runs the tests on a private copy of the workdir and does not change it.
`meta.json` gives the planned budget (`timeout` 2400 s, `max_turns` 100); `run.py` reads it for each task
(`bash/bench/local/run.py`, loop of `run_campaign`).

- `t21-big-refactor`: migration of the `shopkit` package (`CONFIG` singleton replaced by an injected `Settings`,
  `get_item` renamed `find_item`, audit log, CSV export), specified by section 2.0 of its README.
- `t22-big-debug`: `plankit` scheduler with six independent bugs; the visible tests reveal four,
  the other two (shared mutable defaults, CRLF line endings) are checked only by the hidden tests.
- `t23-big-spec`: full implementation of the `miniq` query engine from its specification
  (README) and a skeleton.

## orcharness-kernel bench cases (t10 to t12) and comparison

`t10-tc-bug`, `t11-tc-ventes` and `t12-tc-inventory` take the three cases of
`tools/bench/native-comparison` (same repositories, same instructions, same oracles; the two turns of
`ventes` are merged into a single instruction). `tc-bench.sh` replays their bun harness (`native` and `sdk-only` arms)
from a working copy; `compare_tc.py` sets their results (`campaign.json`) next to those of `run.py`
(orcharness-bash before/after, native `claude -p`). The costs of the two harnesses are comparable only with a comparable
prompt cache: their native arm has a prompt prefix different from ours (added instructions, settings) and its cost depends on the state of the cache at the time of the run (first run cold).

## Batch t10 to t23 (orcharness-kernel cases + three big tasks)

`compare_big.py` aggregates two repetitions of `run.py` (orcharness-bash and `claude -p` arms) and a
orcharness-kernel sdk-only campaign (`campaign.json`). The ladder cases and the code-mode workload are in `bash/bench/tc/`
(see `PROVENANCE.md`). t21 to t23 are longer in-house tasks (`meta.json`: 2400 s, 100 turns).

## orcharness-kernel pilot cases (t24 to t28)

The five cases of orcharness-kernel's pilot bench (`tools/bench/pilot/`, campaign of 03/12/2026), imported by
`bash/bench/tc/import.sh` (see `bash/bench/tc/PROVENANCE.md`):

- `t24-pilot-multifile`: migration of `ledger` from floating-point euros to integer cents, four files and the tests;
- `t25-pilot-tool-heavy`: audit (`audit.json`) then migration of 31 calls in 16 files;
- `t26-pilot-long-context`: ten rules and two amendments spread over a 110 KB specification;
- `t27-pilot-stop-continue`: the `multifile` task, Stop at the second tool of turn 1, then the message `continue`;
- `t28-pilot-resume-restart`: the same, with a restart of the process before `continue`.

t27 and t28 replay the repository and the oracle of t24. `meta.json` gives all the turns (`turns`), the planned actions
(`runtimeActions`), the pilot's delay per turn (`timeout` 1200 s) and `max_turns` 100; `run.py` reads it.

### Sealed oracle

The pilot's oracles, references and mutants are in this repository only encrypted (`bash/bench/tc/pilot/hidden.enc`, copied
as is). `verify.sh` and `ref.sh` call `bash/bench/tc/pilotcase.py`, which unseals only the useful part of the case
(`oracle.py`, or `reference/` for the selfcheck) with orcharness-kernel's `pilot-vault.ts`, run by `bun`
(`bash/bench/tc/pilot_unseal.ts`, no cryptography copied), in a private folder (0700) outside the workdir. The
verifier judges a private copy of the workdir, prints only the verdict (`PASS`, or `FAIL:` and the public label of the
check) and removes the private folder whatever happens (exception, SIGTERM, SIGINT, SIGHUP; a SIGKILL can leave a
`/tmp/lhpilot-*`, to remove by hand). A run's `verify.txt` and `work.tar.gz` therefore hold no hidden text.

Two variables:

- `LH_ORCHARNESS_DIR` (required): a orcharness-kernel checkout that holds `tools/bench/scripts/pilot-vault.ts`;
- `LH_PILOT_KEY_FILE` (default `~/.config/orcharness-pilot/vault.key`): the key file, passed on `bun`'s standard
  input only, never read by the bench scripts nor printed.

Limit: the pilot keeps its key out of any file because the native arms read the whole home folder. Here the
`claude -p` arm can read `hidden.enc` and the key file. `run.py` invalidates a run whose stream or journal
names the hidden material (the same markers as the pilot's `hiddenMarkers`, plus `pilotcase.py`, `pilot_unseal` and
`lhpilot-`), but does not see an agent that would reach it without naming it.

### Stop and restart

The Stop is the pilot's (`stopAfterActions` 2), once the second tool of turn 1 has started:

- `claude -p` arm: as soon as `run.py` reads the `tool_use` block of this tool in the stream, it sends Claude Code's
  interruption (`control_request` `interrupt`, what a user's Stop does);
- orcharness-bash arm: `run.py` passes `--stop-file <file>` (outside the workdir) and rereads the journal every 20 ms;
  at the second `tool_start` line, it creates the file. orcharness-bash then stops the running bash command (bwrap),
  sends the same interruption, journals a `stop` line (`lag_ms`: delay between the creation of the file and
  the interruption) and removes the file.

Turn 2 (`continue`) resumes the same session. For t27, in the same process: `claude -p` receives a second user
message, orcharness-bash `--then continue`. For t28, the process is closed then started again on the session opened at
turn 1: `--session-id <uuid>` then `--resume <uuid>`, for both arms (orcharness-bash then writes a second journal,
`journal-2.jsonl`). The transcript of this session is Claude Code's, in its own folder
(`~/.claude/projects/`); orcharness-bash keeps no memory (PRD 05, decision of 03/12/2026).

Each run records `stops_planned`, `stops_fired`, `stop_lag_ms`, `late_stops` and `restarts`. A late Stop (the counted
tool had already finished: orcharness-bash had journaled its `tool` line before the file was created, or Claude Code
returned its result without an error after the interruption) is counted separately, never as a failure, like the
pilot's `lateStop`. A run whose Stop never fired is invalid, as in the pilot: its turn 2 is not played, it
counts as not successful, and the next `run.py run` on the same folder replays it.

### Commands

From the workspace root:

```sh
cargo build --release -p orcharness-bash                     # the orcharness-bash arm's binary (target/release)
export LH_ORCHARNESS_DIR=<orcharness-kernel checkout>
export LH_PILOT_KEY_FILE=~/.config/orcharness-pilot/vault.key   # the default value
bash bash/bench/local/selfcheck.sh                       # without a model: failing start, reference and mutants
cargo build -p orcharness-bash                               # target/debug/orcharness-bash, for test_run.py
python3 -I -B -m unittest discover -s bash/bench/local -t bash/bench/local   # Stop, continue, restart (fake claude)
T=t24-pilot-multifile,t25-pilot-tool-heavy,t26-pilot-long-context,t27-pilot-stop-continue,t28-pilot-resume-restart
for i in 1 2 3; do python3 bash/bench/local/run.py run --out .work/pilot-$i --tasks $T --effort medium --offset $i; done
python3 bash/bench/local/compare_pilot.py "$LH_ORCHARNESS_DIR/tools/bench/pilot/results/2026-12-03-pilot.json" \
  .work/pilot-1 .work/pilot-2 .work/pilot-3 --md .work/pilot-comparaison.md
```

Three repetitions like the pilot (Opus 5.5, effort `medium`): 3 × (5 orcharness-bash runs + 5 `claude -p` runs), that is
30 paid runs, of which 12 have two turns (plus one replay per invalid run).

## Schmid's metrics, ablations, and image and long tasks (PRD 07)

### Metrics per arm

The report adds, for each transport, a table per arm:

- tokens per delivered task: uncached input, output, cache read and cache written of all attempts (invalid ones
  included), divided by the number of successful tasks;
- share of cache read: cache read / (cache read + cache written), over all attempts;
- bash calls and commands per call: each command of a `bash` call is split on `&&`, `||`, `;`, `|` and
  line ends (`split_commands` of `run.py`), without cutting quoted strings, comments,
  `$((...))` or a heredoc's body. The `tool` lines of the orcharness-bash journal count if they have no
  `tool` key or have `tool: "bash"` (a `view_media` call does not count); for `claude -p`, they are the
  `tool_use` blocks of the stream's `Bash` tool;
- prefix in bytes: `system_bytes + tools_bytes` of the journal's first `start` line, that is the system prompt and
  the tool definitions sent at turn 0. A dash when the line does not carry them (`claude -p` arm, old
  runs); two values `min to max` when they vary from one attempt to the next.

These metrics are read back from each attempt's traces (`journal*.jsonl`, `stream.jsonl`) at report
time: `run.py report --out DIR` also gives them for an earlier results folder.

### Ablation arms

- `lean-nomedia`: the `lean` arm with `--no-view-media` (the model has only `bash`);
- `lean-nobg`: the `lean` arm with `--no-background` (a command is killed at its delay instead of moving to the
  background).

They go through the same OAuth transport as `lean`, with the same campaign contract, and also play the two-turn
cases. Example:

```sh
python3 bash/bench/local/run.py run --out .work/prd07-media-1 --arms lean,lean-nomedia \
  --tasks t29-media-chart,t30-media-screenshot --effort medium
python3 bash/bench/local/run.py run --out .work/prd07-long-1 --arms lean,lean-nobg \
  --tasks t31-long-build,t32-long-server --effort medium
```

The first arm selected is the reference of the paired comparisons: put `lean` first.

### Image tasks (t29, t30)

`setup.sh` draws the PNGs with `pngdraw.py` (standard library only: `zlib` and `struct`, a 5 x 7 bitmap font).
The text exists only as compressed pixels: `strings` or `grep` on the file do not find it. The digest of
`pngdraw.py` is part of the campaign contract.

- `t29-media-chart`: `chart.png`, a histogram of monthly sign-ups; the answer (month of the highest bar
  and the value printed above it) can only be read on the image;
- `t30-media-screenshot`: `mockup.png`, the approved mockup of a toolbar; `toolbar.json` has a color and a
  label that do not match it, and nothing in the text files says which.

### Long tasks (t31, t32)

Each requires a command of more than 120 s, the default delay of a `bash` call:

- `t31-long-build`: `./build.sh` lasts about 150 s and writes `dist/app.bin`, which holds bytes drawn at
  build time; the answer is its checksum. The verifier also checks that the build lasted at least
  145 s (`dist/build.log`);
- `t32-long-server`: `server.py` takes about 130 s to start, then answers on a free local port (printed and
  written to `server.port`). The verifier requires the right answer and the request in `server.log`, the server's
  access log. The server stops by itself 15 min after its start if it was forgotten.

`ref.sh` plays the real duration: `selfcheck.sh` therefore takes about five more minutes.
