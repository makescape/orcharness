# orcharness-bash / orcharness-kernel comparison bench (PRD 04, PRD 05)

Runs orcharness-bash and orcharness-kernel on a Terminal-Bench subset, with the same model, the same limits, the
same Claude account (OAuth, subscription) and the same Claude Code version, writes one JSON line per task in the
common format of PRD 00, then a Markdown report.

Three arms, one after the other:

| Arm | Settings (`contract.env`) |
| --- | --- |
| `orcharness-bash` | Minimal control: `claude -p` on the host, a single `bash` tool in the container |
| `orcharness-kernel` | Product settings: `ORCHARNESS_FLAGS=claude.sdk=on` (the product's default transport since 12/11/2026; without it, the adapter would fall back to `claude -p`), every other flag at its product value |
| `orcharness-kernel-verify` | The same, plus `runtime.verify=on` with the `always` review (`VERIFY_REVIEW`) and the goal loop (`GOAL_MINUTES`) |

Why the `always` review: `runtime.verify=on` alone does nothing on Terminal-Bench. Without a declared verification,
the default review (`on_failure`) never triggers and no correction is asked for
(orcharness-kernel's `runtime/verification.rs`, `verify_candidate`). With `always`, an independent reviewer (same
model, read-only kernel) rereads each candidate answer and can ask for two corrections. The goal
loop (`run --goal`) restarts the model as long as it has not declared the task finished, with an audit of each
requirement; as no verification is declared, the model's declaration closes the goal. Its time limit
(`GOAL_MINUTES`, at most `LIMIT_MIN`) is the attempt's: the review restart that follows this limit takes no
working time before Harbor stops.

Exit rule (owner's decision): `orcharness-kernel-verify` is kept only if it beats `orcharness-kernel`
by at least `EXIT_POINTS` (5) points of success rate. The report applies it on the tasks judged for these two
arms, with the extra cost in tokens and in dollars.

| File | Role |
| --- | --- |
| [`contract.env`](contract.env) | Common contract: corpus, model, tool call and time limit, cache, orcharness-kernel commit, authentication, Claude Code version |
| [`subset.txt`](subset.txt) | The 63 GPU-free tasks of corpus 4.1.0 of `~/lab/sandbox/codeharness-tbench`, in order |
| [`orcharness_bash_agent.py`](orcharness_bash_agent.py) | External Harbor adapter: orcharness-bash on the host, its bash commands in the task's container |
| [`orcharness_oauth_agent.py`](orcharness_oauth_agent.py) | Subclass of orcharness-kernel's pinned adapter: fake token, proxy and session CA in the container |
| [`oauth_relay.py`](oauth_relay.py) | Host-side OAuth relay: replaces the fake token with the real one for `api.anthropic.com` only |
| [`compare.sh`](compare.sh) | Single script: the three arms, collection, report |
| [`bench_results.py`](bench_results.py) | Common format (`collect`), report (`report`), reproducibility within 1 task (`repro`) |
| [`test_bench.py`](test_bench.py) | Tests without Harbor, Docker, a model, Claude Code or a real token |

## What is reused, without writing to it

- The Terminal-Bench 4.1.0 corpus and its images, prepared by `~/lab/sandbox/codeharness-tbench/run3h.sh prepare`.
- Harbor (`harbor run`), with the same common options for the three arms.

## Prerequisites of a real launch

1. Harbor installed (`uv tool install harbor`), Docker, `openssl`, and the corpus prepared (see above).
2. The host's orcharness-bash binary in a folder (it runs on the host, no longer in the container):

   ```sh
   cargo build --release -p orcharness-bash && mkdir -p .work/bin && cp target/release/orcharness-bash .work/bin/
   ```

3. Claude Code on the host, at the contract's `CLAUDE_VERSION` (`claude --version`, checked by `compare.sh`).
4. A `claude setup-token` token (run by the operator) in `CLAUDE_CODE_OAUTH_TOKEN`: one account for the
   three arms.
5. orcharness-kernel's `tbench/` folder at commit `ORCHARNESS_COMMIT` (`24def84`, `ORCHARNESS_TBENCH`), for example
   `git worktree add ../orcharness-24def84 24def84` in the orcharness-kernel repository. `compare.sh` checks that
   `ORCHARNESS_TBENCH` is a git working copy at this commit, without changes to `tbench/`.
6. `ORCHARNESS_BIN`, a folder holding, built from this working copy (see its adapter's
   docstring): the pinned Linux `termorcharness` binary (feature `tbench`; `orchestration`, which
   `runtime.verify` needs, is among the default features) and the Agent SDK bridge of each libc with its
   `bridge.json` (`claude.sdk=on`):

   ```sh
   CARGO_TARGET_DIR=target/linux cargo zigbuild --release --target x86_64-unknown-linux-musl --features tbench
   (cd claude-sdk && bun run build && bun run build --server)
   bin=<ORCHARNESS_BIN> && mkdir -p "$bin" && sdk=termorcharness-claude-sdk-x86_64-unknown-linux
   cp target/linux/x86_64-unknown-linux-musl/release/termorcharness "$bin/"
   cp claude-sdk/dist/termorcharness-claude-sdk "$bin/$sdk-gnu"
   cp claude-sdk/dist/bridge.json "$bin/$sdk-gnu.bridge.json"
   cp claude-sdk/dist/x86_64-unknown-linux-musl/termorcharness-claude-sdk "$bin/$sdk-musl"
   cp claude-sdk/dist/x86_64-unknown-linux-musl/bridge.json "$bin/$sdk-musl.bridge.json"
   ```
7. Step 0, before a first full pass: a manual attempt on one task (`ONLY=<task>`) shows that Claude Code
   of the contract's version accepts, in the container, the proxy and the fake token. On failure, the
   orcharness-kernel arm is collected separately as in PRD 04 and the report says so.

## Commands

Check without launching anything (no call to the model, no container):

```sh
bash/bench/compare.sh --dry-run
```

Launch the three arms (uses the subscription: one full pass of each arm), then the report:

```sh
CLAUDE_CODE_OAUTH_TOKEN=... LEAN_BIN="$PWD/.work/bin" ORCHARNESS_TBENCH=<working copy 24def84>/tbench \
  ORCHARNESS_BIN=<folder of the orcharness-kernel binaries> bash/bench/compare.sh lh-$(date +%Y%m%d-%H%M)
```

`N=<tasks in parallel>` (4 by default), `ONLY="<task> <task>"` (a part of the subset),
`RELAY_PORT` (port of the OAuth relay, 8788 by default, 0 for a free port) and `ORCHARNESS_BASH_CLAUDE` (the host's
`claude`) are optional. Harbor jobs, journals and results go to `bash/.work/bench/` (`WORK`):
`.work/bench/<job>/orcharness-kernel.jsonl`, `orcharness-kernel-verify.jsonl`, `orcharness-bash.jsonl` and `rapport.md`. Running the same command again
with the same job name resumes after a stop: an arm whose Harbor job exists (`.work/bench/jobs/<job>-<arm>`)
is not replayed, only collected. The first launch records the job's effective contract
(`.work/bench/<job>/contract.txt`: parameters of `contract.env`, including `AUTH`, `LEAN_BACKEND` and `CLAUDE_VERSION`,
`SETUP`, SHA-256 digests of the orcharness-bash and orcharness-kernel binaries and of the Agent SDK bridges, list of tasks); a resume that
changes one term (another `ONLY`, another binary, another Claude Code version) is refused with the difference, as is a job (orcharness-bash or imported orcharness-kernel) that has attempts without a contract: nothing would say which binary ran them,
or an arm that has attempts outside the task list. Each orcharness-kernel job is checked attempt by attempt
(`bench_results.py check`, on the configuration Harbor records in each `result.json`): agent
(`orcharness_oauth_agent:OrcharnessOauthAgent`), model, `engine=claude`, `claude_auth=oauth`, `max_tool_calls`,
`turn_timeout`, `claude_version`, time multipliers, the settings of its arm (`flags`, and for
`orcharness-kernel-verify` `review` and `goal_minutes`) and no other (`effort`...; only `bin_dir` and `relay` are
free), a single attempt per
task and the same `task_checksum` as the task's orcharness-bash attempt; a gap stops the script. The
orcharness-kernel binary is not there: its digest is the job contract's. Each orcharness-kernel arm has its
probe (below). If a job does not have an attempt for each task (Harbor interrupted), the script
stops and lists the missing tasks: remove that folder and run again to replay the arm.

Reproducibility (PRD 04 criterion, within 1 task) between two launches of the same harness on the same set of
tasks, counted on the tasks judged in both (without an infrastructure error). Two different harnesses, two
different task sets (an `ONLY` launch against a full pass) or no common task give a
failure; if the unjudged tasks could exceed the tolerance, the result is an "incomplete" failure:

```sh
python3 -I bash/bench/bench_results.py repro .work/bench/<job1>/orcharness-bash.jsonl .work/bench/<job2>/orcharness-bash.jsonl
```

Tests (build the debug binary first, which the simulated task starts with `tests/fake_claude.py` as
`claude` and a fake `docker` that runs `docker exec` locally):

```sh
cargo build -p orcharness-bash && python3 -I -B -m unittest discover -s bash/bench -t bash/bench
```

## Common format

One JSON line per attempt: `harness`, `task_id`, `success`, `turns`, `input_tokens` (input outside the cache),
`output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cost_usd`, `duration_s`, `tool_errors`, plus
`journal` (path of the attempt's journal), `infra_error` (see below, otherwise `null`) and `stop` (orcharness-bash's stop
cause: `end_turn`, `max_tool_calls`, `api_error`...; `null` for orcharness-kernel).

| Field | orcharness-bash (`agent/orcharness-bash.jsonl`) | orcharness-kernel (`agent/journal.sqlite3`) |
| --- | --- | --- |
| `turns` | `summary` line, otherwise `assistant` lines (requests to the model, the last line of each `message_id`) | `engine.claude.request` events |
| tokens | `summary` line (reconciled with Claude Code's `result`), otherwise the sum of the `assistant` lines, one per `message_id` (cut attempt) | sum of `budget.usage` (`cacheWrite` + `cacheWriteLong` for writes) |
| `cost_usd` | per observed model (`model` of each request, raised to the `result`'s `modelUsage` when it counts more, and, for a single model, to the `result`'s `usage`), at orcharness-kernel's prices (Claude rows of its table at the pinned commit; Opus 5.5: input 4, cache read 0.20, cache written 5 (5 min) or 8 (1 h), output 20 $ per million); the 5 min cache writes that the `result`'s `usage` counts on top of the frames go to the writes the frames did not break down; the rest, with no known lifetime, at the one-hour price, like orcharness-kernel's `split()`, except for the `api` backend (lines without `message_id`), which asks only for the 5 min cache; a model without a price (Haiku): unknown cost | last `budget.usage` if priced |
| `tool_errors` | `tool` lines with `is_error` (non-zero code or timeout) | `kernel.result` cells whose status is not `ok` (Python exception): not the same measure, the report says so |
| `duration_s` | Harbor's `agent_execution` | same |

Infrastructure errors (`infra_error`): `AgentSetupTimeoutError`, `EnvironmentStartTimeoutError`,
`NonZeroAgentExitCodeError` (the list of `codeharness-tbench/bilan.py`), any other exception without a
verifier grade (Docker failure, cancelled job), `ClaudeError`: a orcharness-bash attempt where Claude Code ended on a failure
of the login, the account, the network or the service (logged out, API unreachable or overloaded, quota; the `result`
or `error` line of the journal says which; a model failure, `model_error`, an exceeded output limit for example,
or its refusal, `refusal`, stays a judged attempt), `ToolCheck`: a
orcharness-bash attempt stopped because `system/init` showed a tool other than `bash`, or never came (another
Claude Code version),
`ApiError`: the same failure with the `api` backend (connection error, key refused 401/403, unknown model 404, 429
or 5xx after the retries; a 400, a conversation too long for example, stays a harness failure), and
`NoJournal`: a orcharness-bash attempt without a journal, so never started (usage error 2, binary that cannot start; the
reason is in `agent/orcharness-bash.txt`). An attempt cut by the time limit
(`AgentTimeoutError`) keeps its grade and stays in the comparison. The orcharness-bash adapter never fails
the attempt on a non-zero exit code (tool call limit, API error): the verifier judges, and the journal says
why orcharness-bash stopped (`stop`, carried into the common line).

For orcharness-kernel, the collection reads the last state of the turn and classifies provider failures
on the structured reason or the HTTP status. An error followed by a successful turn does not reclassify that attempt.
The report also gives the tasks delivered over all attempts and their cost, exclusions included.

The report compares the tasks played by all arms without an infrastructure error (none: it refuses to
be written and `compare.sh` fails): success, total cost and
cost per successful task, median and p90 (nearest rank) of turns, tokens, cost, duration and tool errors, the exit
rule (`orcharness-kernel-verify` against `orcharness-kernel`, on the tasks judged for these two arms), then the
5 tasks with the largest gap (different verdict first, then gap in total tokens) with the path of their journals.
An orcharness-bash arm must hold one harness profile (the `profile` of its journals' `start` line: prompt and tool
hashes, flags), and `repro` pairs two runs only when their profiles are the same: a run with another prompt, the meter
off or another request cap is another harness. The bench runs the daemon's profile (no request cap, meter on,
view_media offered), so product and bench journals describe the same harness.

## Secrets

A single secret: the `claude setup-token` token of `CLAUDE_CODE_OAUTH_TOKEN`, on the host. `compare.sh` removes it from
its environment, with every other `CLAUDE*` or `ANTHROPIC_*` variable, keeps a copy that is never exported (even
if the caller already exported a variable of the same name) and never prints the token. Neither of the
two Harbor runs has it in its environment: Harbor passes its own to `docker compose`, and a task's compose file
could interpolate it into the container.

orcharness-bash: the adapter is an external agent. orcharness-bash runs on the host with the `claude` backend and
`--sandbox docker:<user>@<task container>`. For the duration of the orcharness-bash arm only, the token is
written by `compare.sh` to a 0600 file in a private 0700 folder taken outside the repository and the results
(`$XDG_RUNTIME_DIR/orcharness-bash-token.*`, else under `$TMPDIR` or `/tmp`), removed as soon as the arm ends; Harbor
receives only its path (`ORCHARNESS_BASH_TOKEN_FILE`), the adapter reads it and passes it to orcharness-bash alone, which restarts itself
without it and gives it only to `claude`. Both adapters refuse to be built if the token is in
Harbor's environment: Harbor builds the agent before starting the attempt's environment, so before any
`docker compose`. orcharness-bash and its `claude` write their temporary files (socket, system prompt) in a
private folder of the adapter (`TMPDIR`), removed after orcharness-bash stops, even when killed at the time limit.
Only the model's bash commands enter the container (`docker exec ... timeout -s KILL <s> bash -c
<command>`), with the reading of `AGENTS.md` and the skills (tasks with `skills_dir`: the adapter declares the
`skills` capability): no token, no relay, no orcharness-bash binary, no Claude Code. The container is the
`main` service of the attempt's Compose project (Harbor's session identifier), found by its labels then proven: a
random file written by Harbor's exec must be read back by `docker exec` in this container. The commands
run with the user (`id -u:id -g`) and the folder of Harbor's exec (the task's `agent.user`). The journal
is written straight into the attempt's log folder; this folder is mounted in the container, so
`orcharness-bash.txt` and the journal are created there exclusively (`O_EXCL`, without following a link): an entry
left there by the task fails the attempt instead of overwriting a host file. When Harbor cancels the attempt
(time limit), the adapter kills orcharness-bash and its `claude` (one process group), then, in the container,
every process that carries `ORCHARNESS_BASH_EXEC=1` in its environment (the commands and what they left in the
background, which inherits the variable, even in another session), and waits for that stop to end before
letting the cancellation go on (the result is recorded in `agent/orcharness-bash.txt`). The search runs with
the agent's identity: without `CAP_SYS_PTRACE` (a standard Docker container), root does not necessarily read
`/proc/<pid>/environ` of another user, while the agent always reads that of its own processes. One of its processes
left unreadable is counted (`unreadable`) and the line then carries a warning: the stop is not proven. Before the measurement, `setup()`
installs in the container, as root and when they are missing, the tools the pinned orcharness-kernel adapter asks
Harbor for (`git`, CA certificates, `ripgrep`): an `rg` search works the same on both sides.

orcharness-kernel: the pinned adapter (`24def84`) runs Claude Code in the container and passes it
`CLAUDE_CODE_OAUTH_TOKEN` through the exec's environment. `orcharness_oauth_agent.py` (a subclass, without changing
the adapter) gives it a fake token `sk-ant-oat01-<random>` (it passes the prefix check), plus
`HTTPS_PROXY` toward `oauth_relay.py` (through the container's default gateway, with a proxy identifier drawn for
this launch) and `NODE_EXTRA_CA_CERTS` toward the session CA, sent into the container; orcharness-kernel does not remove
these two variables. Harbor is started for this arm without the real token, and the adapter refuses to start if it
sees it. Both adapters also refuse `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY` passed through `--ae`
(Harbor applies them to the container's commands), without printing their value. `oauth_relay.py` runs on the host with the real token: at startup, `openssl` creates a CA and a certificate
for `api.anthropic.com` in a private folder, removed at the stop (only the CA's public certificate is written
to `.work/bench/<job>/relay/ca.pem`). Their validity covers the whole arm (`ORCHARNESS_BASH_CERT_DAYS`, computed by
`compare.sh`: waves of `N` attempts each counted at twice `LIMIT_MIN`, plus a day): expired certificates
would cut the following attempts for reasons unrelated to the task. A `CONNECT` toward `api.anthropic.com:443` is TLS-terminated by the relay:
only the inference routes (`POST /v1/messages` and `POST /v1/messages/count_tokens`) are relayed, every other
method or route is refused (403) before the substitution; each request must carry the fake token, replaced by the real one (a single `Authorization` header goes out, whatever
the case received), without following a redirect; the relay asks for an uncompressed body and refuses (502) a
compressed response, and the real token is masked in the responses, even when split between two reads. Every other host
is tunneled without being read, toward a public address only: the name is resolved by the relay and a loopback,
private, link-local or reserved address is refused (403), then the connection goes to the checked
address. Through the relay, the container therefore reaches no local or private service of the host. Without the proxy identifier, nothing is
relayed; the TLS handshake must end within 30 s, a request arrive in full within 60 s (32 MB at most), 64
connections at most. Each relayed request leaves a line `relayed <method> <route> <status>` in
`relay.log`; no request (parameters), header or body is journaled.

Probe: before the corpus of each orcharness-kernel arm, `compare.sh` plays one attempt of the first task with the
arm's settings (job `<job>-<arm>-sonde-<date>` in `$WORK/sondes`, outside the job and the report) and
requires a line `relayed POST /v1/messages 2xx` in `relay.log`: the proof that the pinned Claude Code got an
answer from the model through the proxy, the CA and the fake token. With `claude.sdk=on`, Claude Code is started by the
Agent SDK bridge, which passes it its environment (orcharness-kernel's `kernel/claude-sdk/src/main.ts`), proxy and CA included. Without the probe, the arm is not launched: an
authentication failure cannot be counted as a model failure.

## Known limits

- `orcharness-kernel-verify` arm: orcharness-kernel counts `max_tool_calls` per turn, and the goal loop opens a
  turn per restart (40 at most); the only effective common limit of this arm is time (`LIMIT_MIN`). The `always`
  review and the restarts spend more: the report prices this extra cost next to the exit rule.
- `claude.sdk=on` behind the OAuth relay has never run on a real Harbor: each arm's probe proves it
  or stops the arm before the corpus.

- Fake token: from a orcharness-kernel container, it allows calls to the model on the subscription, through the
  relay, for the duration of the launch; the real token never enters it. The same limit as the key relay of PRD 04.
- Not checked here (step 0 above): that Claude Code of the contract's version accepts, in the container, the proxy
  with an identifier (`http://<user>:<password>@...`), the CA of `NODE_EXTRA_CA_CERTS` and the fake token.
  `compare.sh`'s probe requires it before each launch of the arm; it has not yet run on a real Harbor.
  If Claude Code needs another `api.anthropic.com` route than the relay's, the probe shows it.
- `--ae`: the refusal assumes that Harbor passes `--ae` to the agent's constructor (`extra_env`), as the
  review states for Harbor 0.25; not checked on Harbor's code.
- Not checked here: a real `harbor run` (Harbor is not readable from the development machine), in
  particular the name of the Compose project (Harbor's session identifier, lowercase, `.` replaced by `-`)
  and the `main` service. An error on either fails the agent's installation (no container
  found, or file proof not read back): the attempt is classified as an infrastructure error, never run in another
  container. The adapters are tested against Harbor stand-ins, a simulated task, a fake
  `docker`, a fake `claude` and the real relay toward a simulated API.
- A task's compose file: the bench only prevents it from interpolating the token from Harbor's environment.
  A compose file can mount any host path (`~/.claude` included): the corpus's task definitions
  are trusted on this point, as for the orcharness-kernel arm.
- OAuth relay: a tunnel toward a public address stays open to any port, like the container's network
  itself; the check covers only what the relay would add (access to the services of the host and of
  private networks). The relay does not read the content of these tunnels.
- Stop on cancellation: a process that emptied its environment (`env -i`) no longer carries `ORCHARNESS_BASH_EXEC=1`
  and survives; a process that changed identity (`sudo`) is not readable by the agent and survives too, without
  a warning (it is not the agent's). The marker does not tell two attempts of the same container apart: the container is the attempt's,
  proven at installation.
- `compare.sh` killed by `SIGKILL` during the orcharness-bash arm: its exit trap does not run and the token
  file stays in `$XDG_RUNTIME_DIR/orcharness-bash-token.*` (0700, the account's tmpfs, emptied at logout), outside the
  repository and the results; remove it by hand. No process can remove a file after a `SIGKILL`.
- Harbor's order: the refusal of the token in `__init__` assumes that Harbor builds the agent before starting
  the environment (not checked on a real Harbor, see above); `compare.sh` itself never starts Harbor with
  the token.
- Normal end: the services the model leaves running stay up for the verifier (a task can
  ask for a server that the verifier queries), like orcharness-kernel's, which does not stop them either.
  Killing them on one side only would fail these tasks for orcharness-bash alone.

- Effort: neither orcharness-bash nor orcharness-kernel (started without `--claude-effort`) sets the effort: each keeps
  Claude Code's default value.
- System prompt: orcharness-bash replaces Claude Code's (`--system-prompt-file`, the repository's thesis), orcharness-kernel
  keeps it and adds its instructions: it is one of the measured differences.
- Tool call limit: the same number and the same rule (the call beyond is not run, the attempt stops),
  but the unit differs: a bash command for orcharness-bash, a `run_code` cell for orcharness-kernel. The
  number of requests to the model is not capped the same way (orcharness-kernel v0.2.4 has no such cap): PRD 00
  counts the turn limit in tool calls, and the report recalls it.
- OAuth relay: the orcharness-kernel container must reach the host through its default gateway (Docker on Linux,
  bridge network) and the host's firewall must let `RELAY_PORT` through from the Docker networks; a task
  without a network does not reach the relay. The orcharness-bash arm has no such dependency (Claude Code is on the host).
- A provider failure is excluded when the journal holds a recognized structured reason or HTTP status.
  An old journal without provider detail can stay classified as a task failure.
- Cache: `CACHE=on` only; the cache of Claude Code under orcharness-kernel is not set from this bench.
- Image tools: both arms receive `git`, CA certificates and `ripgrep`; orcharness-kernel also installs
  Node.js and Claude Code in the container; orcharness-bash requires `bash`, `timeout` and `realpath` (the attempt fails
  at installation otherwise, as when `ripgrep` does not install for lack of a known package manager).
- A command stopped by its timeout in the container (`timeout -s KILL`) kills the command's `bash`; its
  background processes stay until the end of the attempt (normal end) or of the cancellation.

## FreeHand Harbor control

The control uses FreeHand's Harbor adapter at commit
[`608160a91accf4c7c445c4a6c0e793cf3388a59a`](https://github.com/microsoft/FreeHand/tree/608160a91accf4c7c445c4a6c0e793cf3388a59a).
The staging command writes a dedicated Harbor set with two tasks of the local bench, a statistics
computation fix and a CSV aggregation. The folder holds the same instructions, starting files and verifiers
for each arm. The oracles stay in `tests/`, outside the build context of the task's image.

```sh
bash bash/bench/stage_witness.sh .work/freehand-cases
```

The control uses Responses through a host gateway that alone keeps the provider credentials.
Set up beforehand a `FREEHAND_PROXY_BASE` URL without credentials and reachable **only** from the network
of this campaign's ephemeral containers. The gateway must expose `POST /v1/responses`, accept the function
tools of the declared model, and apply its spending cap. No key must be passed to Harbor or to
FreeHand.

```sh
WITNESS_MODEL=anthropic/claude-opus-5-5 WITNESS_EFFORT=medium \
  FREEHAND_PROXY_BASE=http://isolated-host-address:8080/v1 \
  bash bash/bench/run_witness.sh .work/freehand-witness
```

The script prepares the two fixtures in `.work/freehand-witness/tasks` and the results in
`.work/freehand-witness/jobs/freehand`. It starts Harbor with an environment emptied of credentials.
A local adapter declares the effort capability Harbor 0.25 requires, checks the digests of the installed FreeHand
files, then uses the upstream adapter with `auth=none` and `provider=openai-responses`.
The model declared in the example must be available through the gateway used.

For each reference arm, use the same `-p` folder, the same model and a configuration whose effort
is documented. The collection checks the runtime files and the prompt brought back by Harbor against the digests
of the pinned commit, as well as the model in the control's configuration. The report checks FreeHand's effort,
the model of both arms and the Harbor digest of each common task. It shows the results per transport.
It aggregates only the pairs whose transport and effort are equal. The Responses cost stays unknown in the common
Anthropic price table. The FreeHand adapter's flat estimate does not enter this computation.

```sh
python3 -I -B bash/bench/bench_results.py collect freehand .work/freehand-witness/jobs/freehand
python3 -I -B bash/bench/bench_results.py witness .work/freehand-witness/jobs/freehand \
  orcharness-bash .work/freehand-witness/jobs/lean "$WITNESS_MODEL" "$WITNESS_EFFORT"
```

The limits of the Harbor adapter cover a single pass per task. The checks of Stop, resumption and
confinement of commands in the local bench need their own attempts. The Harbor control gives the
oracle's verdict, the duration and the tokens of the Responses stream. It does not carry the network traces outside the
session folder that Harbor downloads.
