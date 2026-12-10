#!/usr/bin/env bash
# orcharness-bash / orcharness-kernel comparison bench on Terminal-Bench (PRD 04, PRD 05).
#
#   bench/compare.sh --dry-run [job]  contract, tasks, prerequisites and the three Harbor commands; launches nothing
#   bench/compare.sh [job]            the three arms on the Claude subscription (OAuth), collection, report
#
# Arms: orcharness-bash (minimal control), orcharness-kernel (product settings, ORCHARNESS_FLAGS) and
# orcharness-kernel-verify (the same, plus the review and the goal loop: VERIFY_FLAGS, VERIFY_REVIEW,
# GOAL_MINUTES). The report applies the exit rule (EXIT_POINTS) to the third against the second.
#
# Common contract (model, limits, cache, corpus, authentication, Claude Code version): bench/contract.env;
# tasks: bench/subset.txt.
# Environment: CLAUDE_CODE_OAUTH_TOKEN (a `claude setup-token` token, one account for the three arms, never
# printed nor passed to a container), LEAN_BIN (folder of the host's `orcharness-bash` binary), ORCHARNESS_TBENCH (the
# orcharness-kernel tbench/ folder at the pinned commit), ORCHARNESS_BIN (folder of the Linux `orcharness-kernel` binary and of the
# Agent SDK bridges for the containers), RELAY_PORT (OAuth relay of the orcharness-kernel arms, 8788 by default, 0: a
# free port), N (tasks in
# parallel, 4 by default), ONLY (tasks of the subset to play alone, separated by spaces), SETUP
# (multiplier of the installation time, 5 by default), TBENCH (~/lab/sandbox/codeharness-tbench), WORK
# (.work/bench of the repository), ORCHARNESS_BASH_CLAUDE (the host's `claude`, else the one on the PATH).
# Reads the TBENCH corpus without ever writing to it: jobs, journals and report go to WORK.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(dirname "$here")
# shellcheck source=contract.env
. "$here/contract.env"
# A copy that is never exported: an inherited, exported CLAUDE_VERSION takes the contract's value
# but stays exported, and the clean-up of CLAUDE* variables below would unset it.
claude_version=$CLAUDE_VERSION

say() { printf '%s %s\n' "$(date '+%H:%M:%S')" "$*"; }
die() { printf 'compare.sh: %s\n' "$1" >&2; exit "${2:-1}"; }

dry=0
if [ "${1:-}" = --dry-run ]; then dry=1; shift; fi
job=${1:-lh-$(date '+%Y%m%d-%H%M')}
case $job in '' | *[!A-Za-z0-9._-]*) die "nom de job : lettres, chiffres, . _ -" 2 ;; esac
TBENCH=${TBENCH:-$HOME/lab/sandbox/codeharness-tbench}
WORK=${WORK:-$repo/.work/bench}
N=${N:-4}
RELAY_PORT=${RELAY_PORT:-8788}
case $N${SETUP:-5}$RELAY_PORT in *[!0-9]*) die "N, SETUP and RELAY_PORT: integers" 2 ;; esac
[ "$N" -ge 1 ] || die "N : au moins 1" 2
[ "$CACHE" = on ] || die "CACHE=on only: the Claude Code cache under orcharness-kernel cannot be turned off here" 2
[ "$AUTH" = oauth ] && [ "$LEAN_BACKEND" = claude ] || die "contract: AUTH=oauth and LEAN_BACKEND=claude only" 2
case $GOAL_MINUTES$EXIT_POINTS in '' | *[!0-9]*) die "contract: GOAL_MINUTES and EXIT_POINTS, integers" 2 ;; esac
# The goal loop does not last longer than the attempt: beyond it, Harbor stops it anyway.
if [ "$GOAL_MINUTES" -lt 1 ] || [ "$GOAL_MINUTES" -gt "$LIMIT_MIN" ]; then
  die "contract: GOAL_MINUTES between 1 and LIMIT_MIN" 2
fi
arms=(orcharness-bash orcharness-kernel orcharness-kernel-verify)

# The subset, in its order; ONLY keeps some of its tasks.
tasks=()
while read -r task; do
  case $task in '' | '#'*) continue ;; esac
  if [ -z "${ONLY:-}" ] || [[ " $ONLY " == *" $task "* ]]; then tasks+=("$task"); fi
done < "$here/subset.txt"
[ ${#tasks[@]} -gt 0 ] || die "no task selected (ONLY=${ONLY:-})" 2

# The host's Claude Code (orcharness-bash arm): the contract's version, as in the orcharness-kernel containers.
host_claude=$("${ORCHARNESS_BASH_CLAUDE:-claude}" --version 2>/dev/null | awk '{print $1; exit}') || true
missing=()
for task in "${tasks[@]}"; do
  [ -f "$TBENCH/tasks/terminal-bench/$task/task.toml" ] || missing+=("task $task missing from $TBENCH/tasks (run3h.sh prepare)")
done
command -v harbor >/dev/null || missing+=("harbor (uv tool install harbor)")
command -v openssl >/dev/null || missing+=("openssl (session CA of the OAuth relay)")
[ -x "${LEAN_BIN:-}/orcharness-bash" ] || missing+=("LEAN_BIN: folder of the orcharness-bash binary")
[ -f "${ORCHARNESS_TBENCH:-}/termorcharness_agent.py" ] || missing+=("ORCHARNESS_TBENCH: orcharness-kernel tbench/ at commit ${ORCHARNESS_COMMIT:0:8}")
# The sources actually played: the contract's commit, without changes to tbench/.
orcharness_rev=$(git -C "${ORCHARNESS_TBENCH:-/nonexistent}" rev-parse HEAD 2>/dev/null) || orcharness_rev=
orcharness_dirty=$(git -C "${ORCHARNESS_TBENCH:-/nonexistent}" status --porcelain -- . 2>/dev/null) || orcharness_dirty=
[ "$orcharness_rev" = "$ORCHARNESS_COMMIT" ] || missing+=("ORCHARNESS_TBENCH: revision ${orcharness_rev:-unknown}, $ORCHARNESS_COMMIT expected")
[ -z "$orcharness_dirty" ] || missing+=("ORCHARNESS_TBENCH: sources changed since $ORCHARNESS_COMMIT")
[ -x "${ORCHARNESS_BIN:-}/termorcharness" ] || missing+=("ORCHARNESS_BIN: folder of the orcharness-kernel binary")
# claude.sdk=on: the adapter installs the Agent SDK bridge of the image's libc, with its bridge.json.
bridges=()
case ,$ORCHARNESS_FLAGS,$VERIFY_FLAGS, in
  *,claude.sdk=on,*)
    for libc in gnu musl; do
      bridges+=("termorcharness-claude-sdk-x86_64-unknown-linux-$libc" "termorcharness-claude-sdk-x86_64-unknown-linux-$libc.bridge.json")
    done ;;
esac
for name in "${bridges[@]}"; do
  [ -f "${ORCHARNESS_BIN:-}/$name" ] || missing+=("ORCHARNESS_BIN: $name (Agent SDK bridge, see bench/README.md)")
done
[ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] || missing+=("CLAUDE_CODE_OAUTH_TOKEN (claude setup-token)")
[ "$host_claude" = "$claude_version" ] || missing+=("Claude Code ${host_claude:-absent} on the host, $claude_version expected")

# The same parameters for the three arms: a single array, then what is specific to each adapter.
multiplier=$(awk -v l="$LIMIT_MIN" -v t="$TASK_SECONDS" 'BEGIN { printf "%.4f", l * 60 / t }')
filters=()
for task in "${tasks[@]}"; do filters+=(-i "terminal-bench/$task"); done
shared=(harbor run -y -q -d "$DATASET" "${filters[@]}" -m "anthropic/$MODEL" -k "$K" -n "$N"
  --agent-timeout-multiplier "$multiplier" --agent-setup-timeout-multiplier "${SETUP:-5}" -o "$WORK/jobs")
# What separates the two orcharness-kernel arms: their adapter settings only, also checked afterwards.
orcharness_settings() {
  case $1 in
    orcharness-kernel) settings=(--ak "flags=$ORCHARNESS_FLAGS") ;;
    orcharness-kernel-verify) settings=(--ak "flags=$VERIFY_FLAGS" --ak "review=$VERIFY_REVIEW"
      --ak "goal_minutes=$GOAL_MINUTES") ;;
  esac
}
# orcharness_args <arm> <relay port> [job name]
orcharness_args() {
  orcharness_settings "$1"
  orcharness=(-a orcharness_oauth_agent:OrcharnessOauthAgent --ak engine=claude --ak claude_auth=oauth
    --ak "claude_version=$claude_version" --ak "max_tool_calls=$MAX_TOOL_CALLS" --ak "turn_timeout=$((LIMIT_MIN * 60))"
    "${settings[@]}" --ak "bin_dir=${ORCHARNESS_BIN:-}" --ak "relay=$2" --job-name "${3:-$job-$1}")
}
lean=(-a orcharness_bash_agent:OrcharnessBashAgent --ak "bin_dir=${LEAN_BIN:-}" --ak "max_tool_calls=$MAX_TOOL_CALLS"
  --ak "cache=$CACHE" --job-name "$job-orcharness-bash")

if [ "$dry" = 1 ]; then
  echo "contract  : $MODEL, $MAX_TOOL_CALLS tool calls, $LIMIT_MIN min per task (multiplier $multiplier), cache $CACHE, k=$K"
  echo "corpus    : $DATASET, ${#tasks[@]} tasks, $N at a time, arms ${arms[*]}"
  echo "auth      : $AUTH for the three arms, Claude Code $claude_version (host: ${host_claude:-absent}); token $([ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] && echo set || echo absent)"
  echo "orcharness-bash : backend $LEAN_BACKEND on the host, bash in the task's container (--sandbox docker:<container>)"
  echo "orcharness  : commit $ORCHARNESS_COMMIT, Claude Code in the container with a fake token, host OAuth relay port $RELAY_PORT, validated by a probe on ${tasks[0]} before each arm"
  echo "orcharness-kernel : flags $ORCHARNESS_FLAGS"
  echo "orcharness-kernel-verify : flags $VERIFY_FLAGS, revue $VERIFY_REVIEW, objectif $GOAL_MINUTES min"
  echo "rule      : orcharness-kernel-verify kept if it beats orcharness-kernel by at least $EXIT_POINTS points of success"
  printf 'PYTHONPATH=%q ' "$here"; printf '%q ' "${shared[@]}" "${lean[@]}"; echo
  for arm in orcharness-kernel orcharness-kernel-verify; do
    orcharness_args "$arm" "$RELAY_PORT"
    printf 'PYTHONPATH=%q ' "$here:${ORCHARNESS_TBENCH:-<tbench/ de orcharness-kernel>}"; printf '%q ' "${shared[@]}" "${orcharness[@]}"; echo
  done
  echo "rapport   : $WORK/$job/rapport.md"
  if [ ${#missing[@]} -gt 0 ]; then
    echo "missing for a real launch:"
    printf '  - %s\n' "${missing[@]}"
  else
    echo "prerequisites: complete"
  fi
  exit 0
fi

[ ${#missing[@]} -eq 0 ] || die "missing prerequisites: $(printf '%s; ' "${missing[@]}")"
! pgrep -f 'harbor run' >/dev/null || die "a harbor run is already running"
out=$WORK/$job
mkdir -p "$out" "$WORK/jobs"
# The job's effective contract: a resume that changes one of its terms (parameter, binary, tasks) would mix
# attempts that cannot be compared, so it is refused.
# The Agent SDK bridges sent into the containers are part of what plays: their digests too.
bridge_sums=()
for name in "${bridges[@]}"; do
  bridge_sums+=("SHA256 $name=$(sha256sum < "$ORCHARNESS_BIN/$name" | cut -d' ' -f1)")
done
contract=$(printf '%s\n' "DATASET=$DATASET" "MODEL=$MODEL" "MAX_TOOL_CALLS=$MAX_TOOL_CALLS" "LIMIT_MIN=$LIMIT_MIN" \
  "TASK_SECONDS=$TASK_SECONDS" "CACHE=$CACHE" "K=$K" "SETUP=${SETUP:-5}" "ORCHARNESS_COMMIT=$ORCHARNESS_COMMIT" \
  "AUTH=$AUTH" "LEAN_BACKEND=$LEAN_BACKEND" "CLAUDE_VERSION=$claude_version" \
  "ORCHARNESS_FLAGS=$ORCHARNESS_FLAGS" "VERIFY_FLAGS=$VERIFY_FLAGS" "VERIFY_REVIEW=$VERIFY_REVIEW" \
  "GOAL_MINUTES=$GOAL_MINUTES" "LEAN_SHA256=$(sha256sum < "$LEAN_BIN/orcharness-bash" | cut -d' ' -f1)" \
  "ORCHARNESS_SHA256=$(sha256sum < "$ORCHARNESS_BIN/termorcharness" | cut -d' ' -f1)" \
  ${bridge_sums[@]+"${bridge_sums[@]}"} "TASKS=${tasks[*]}")
if [ -f "$out/contract.txt" ]; then
  if [ "$(cat "$out/contract.txt")" != "$contract" ]; then
    diff "$out/contract.txt" - <<< "$contract" >&2 || true
    die "the contract of job $job changed (above): run again with the same parameters or another job name"
  fi
elif [ -e "$WORK/jobs/$job-orcharness-bash" ] || [ -e "$WORK/jobs/$job-orcharness-kernel" ] \
  || [ -e "$WORK/jobs/$job-orcharness-kernel-verify" ]; then
  # Nothing says which binaries played these attempts: recording them under the current digests would be wrong.
  die "job $job has attempts without a recorded contract: choose another job name"
else
  printf '%s\n' "$contract" > "$out/contract.txt"
fi
# The token leaves the environment: Harbor passes its own to `docker compose`, where a task's compose file
# could interpolate it into the container. It stays in a non-exported variable of this script, and,
# for the duration of the orcharness-bash arm only, in a 0600 file of a private (0700) folder that only
# orcharness-bash's adapter reads (ORCHARNESS_BASH_TOKEN_FILE). This folder is taken outside the repository and the
# results ($XDG_RUNTIME_DIR, a tmpfs of the account, else $TMPDIR or /tmp): neither an archive of the
# results nor a orcharness-bash that mounts the repository sees it.
oauth_token=$CLAUDE_CODE_OAUTH_TOKEN
# An inherited and exported `oauth_token` would stay exported: Harbor and Docker Compose would receive the real token.
export -n oauth_token
token_dir=
relay_pid=
cleanup() {
  [ -z "$relay_pid" ] || kill "$relay_pid" 2>/dev/null || true
  [ -z "$token_dir" ] || rm -rf "$token_dir"
}
trap cleanup EXIT
# Nothing ambient chooses the model, the effort or another identity (a Claude Code session exports
# CLAUDE_EFFORT), nor carries the token.
for name in $(env | grep -E '^(CLAUDE|ANTHROPIC_)[A-Z0-9_]*=' | cut -d= -f1); do
  unset "$name"
done

# The relay keeps the real token on the host; the orcharness-kernel containers receive a fake token and
# the proxy identifier, drawn for this launch. It listens on all interfaces (a container reaches it
# through its Docker network's gateway): without the identifier, it relays nothing.
hex() { od -An -tx1 -N"$1" /dev/urandom | tr -d ' \n'; }
# The relay's certificates cover the whole arm: waves of N attempts, each counted at twice
# LIMIT_MIN (installation, verification), plus a day. Expired, they would cut the following attempts.
cert_days=$(( ( (${#tasks[@]} * K + N - 1) / N * LIMIT_MIN * 2 + 1439 ) / 1440 + 1 ))
start_relay() {
  fake_token=sk-ant-oat01-$(hex 32)
  proxy_auth=lh:$(hex 24)
  CLAUDE_CODE_OAUTH_TOKEN=$oauth_token ORCHARNESS_BASH_FAKE_TOKEN=$fake_token ORCHARNESS_BASH_PROXY_AUTH=$proxy_auth \
    ORCHARNESS_BASH_CERT_DAYS=$cert_days \
    python3 -I "$here/oauth_relay.py" "0.0.0.0:$RELAY_PORT" "$out/relay" > "$out/relay.log" 2>&1 &
  relay_pid=$!
  for _ in $(seq 100); do
    relay_port=$(sed -n 's/^listening //p' "$out/relay.log")
    [ -z "$relay_port" ] || return 0
    kill -0 "$relay_pid" 2>/dev/null || die "OAuth relay stopped at startup (see $out/relay.log)"
    sleep 0.1
  done
  die "OAuth relay silent after 10 s (see $out/relay.log)"
}

# The three arms one after the other, on the same machine; the failure of an attempt does not stop the bench.
# Running the same job again resumes where it stopped: an arm whose Harbor job exists is not replayed
# (remove $WORK/jobs/<job>-<arm> to replay it), only collected.
for arm in "${arms[@]}"; do
  if [ -d "$WORK/jobs/$job-$arm" ]; then
    say "$job: $arm already played, collection only"
  elif [ "$arm" = orcharness-bash ]; then
    say "$job: $arm on ${#tasks[@]} tasks"
    # orcharness-bash and its `claude` run on the host: the adapter reads the token from its file and gives it
    # only to orcharness-bash.
    token_dir=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/orcharness-bash-token.XXXXXX")
    case $token_dir/ in "$repo"/* | "$WORK"/*) die "token folder $token_dir inside the repository or the results: set TMPDIR" ;; esac
    (umask 077 && printf '%s' "$oauth_token" > "$token_dir/token")
    ORCHARNESS_BASH_TOKEN_FILE=$token_dir/token PYTHONPATH=$here "${shared[@]}" "${lean[@]}" > "$out/$arm.log" 2>&1 \
      || say "$arm: harbor ended in error (see $out/$arm.log)"
    rm -rf "$token_dir"
    token_dir=
  else
    start_relay
    # Probe: one attempt of the first task, outside the job and the report. The pinned Claude Code must get
    # an answer from the model through the proxy, its CA and the fake token; otherwise the adapter would end each
    # attempt without an error and an authentication failure would count as a model failure.
    say "$job: $arm, OAuth relay probe on ${tasks[0]}"
    orcharness_args "$arm" "$relay_port" "$job-$arm-sonde-$(date '+%Y%m%d-%H%M%S')"
    (
      # Harbor and the adapter never see the real token for this arm.
      export ORCHARNESS_BASH_FAKE_TOKEN=$fake_token ORCHARNESS_BASH_PROXY_AUTH=$proxy_auth ORCHARNESS_BASH_RELAY_CA=$out/relay/ca.pem
      PYTHONPATH=$here:$ORCHARNESS_TBENCH harbor run -y -q -d "$DATASET" -i "terminal-bench/${tasks[0]}" \
        -m "anthropic/$MODEL" -k 1 -n 1 --agent-timeout-multiplier "$multiplier" \
        --agent-setup-timeout-multiplier "${SETUP:-5}" -o "$WORK/sondes" "${orcharness[@]}" > "$out/sonde.log" 2>&1
    ) || say "probe: harbor ended in error (see $out/sonde.log)"
    grep -qE '^relayed POST /v1/messages 2[0-9][0-9]$' "$out/relay.log" \
      || die "OAuth relay not validated: no model answer relayed during the probe (see $out/sonde.log and $out/relay.log); arm $arm is not launched"
    say "$job: $arm on ${#tasks[@]} tasks"
    orcharness_args "$arm" "$relay_port"
    (
      export ORCHARNESS_BASH_FAKE_TOKEN=$fake_token ORCHARNESS_BASH_PROXY_AUTH=$proxy_auth ORCHARNESS_BASH_RELAY_CA=$out/relay/ca.pem
      PYTHONPATH=$here:$ORCHARNESS_TBENCH "${shared[@]}" "${orcharness[@]}" > "$out/$arm.log" 2>&1
    ) || say "$arm: harbor ended in error (see $out/$arm.log)"
    kill "$relay_pid" 2>/dev/null || true
    relay_pid=
  fi
  # A orcharness-kernel job must follow the contract: same model, same limits, same Claude Code, OAuth through the
  # relay, its arm's settings and no other (effort...), one attempt per task, the same tasks as orcharness-bash.
  if [ "$arm" != orcharness-bash ]; then
    orcharness_settings "$arm"
    expected=()
    for setting in "${settings[@]}"; do
      [ "$setting" = --ak ] || expected+=("agent.kwargs.$setting")
    done
    python3 -I "$here/bench_results.py" check "$WORK/jobs/$job-$arm" "$WORK/jobs/$job-orcharness-bash" \
      agent.name=orcharness_oauth_agent:OrcharnessOauthAgent "agent.model_name=anthropic/$MODEL" \
      agent.kwargs.engine=claude "agent.kwargs.claude_auth=$AUTH" "agent.kwargs.max_tool_calls=$MAX_TOOL_CALLS" \
      "agent.kwargs.turn_timeout=$((LIMIT_MIN * 60))" "agent.kwargs.claude_version=$claude_version" \
      "${expected[@]}" "agent_timeout_multiplier=$multiplier" "agent_setup_timeout_multiplier=${SETUP:-5}" \
      || die "$arm: job $WORK/jobs/$job-$arm does not follow the contract (above)"
  fi
  python3 -I "$here/bench_results.py" collect "$arm" "$WORK/jobs/$job-$arm" > "$out/$arm.jsonl" \
    || die "$arm: collection failed; fix the cause then run \"bench/compare.sh $job\" again (remove nothing: the attempts played are kept)"
  # An interrupted arm (Harbor stopped, another ONLY) has an incomplete job: do not report on gaps.
  absent=()
  for task in "${tasks[@]}"; do
    grep -qF "\"task_id\": \"$task\"" "$out/$arm.jsonl" || absent+=("$task")
  done
  extra=()
  while read -r task; do
    [[ " ${tasks[*]} " == *" $task "* ]] || extra+=("$task")
  done < <(grep -o '"task_id": "[^"]*"' "$out/$arm.jsonl" | cut -d'"' -f4)
  [ ${#extra[@]} -eq 0 ] || die "$arm: attempts outside the job's tasks (${extra[*]}) in $WORK/jobs/$job-$arm"
  [ ${#absent[@]} -eq 0 ] || die "$arm: ${#absent[@]} task(s) without an attempt (${absent[*]}); remove $WORK/jobs/$job-$arm then run \"bench/compare.sh $job\" again to replay this arm"
done
python3 -I "$here/bench_results.py" report --exit-points "$EXIT_POINTS" "$out/orcharness-kernel.jsonl" \
  "$out/orcharness-kernel-verify.jsonl" "$out/orcharness-bash.jsonl" > "$out/rapport.md" \
  || die "report impossible (see the lines above); running \"bench/compare.sh $job\" again resumes without replaying"
say "rapport : $out/rapport.md"
