#!/usr/bin/env bash
# Terminal-Bench wave on the termorcharness side, detached from the session that starts it.
#   setsid nohup tbench/wave.sh <job> [task pattern…] > <log> 2>&1 &
# Without a pattern: the 63 tasks without GPUs from poc-testing-tmp/tbench/tasks (dataset downloaded by Harbor).
# Optional environment (defaults reproduce the 1/11 audit): DATASET (Harbor dataset), TASK_PREFIX (task name
# prefix in -i filters), TASKS (downloaded task directory, used without a pattern), JOBS (Harbor jobs directory),
# BIN (Linux binaries), K (attempts per task), N (concurrent trials), ENGINE (codex, default, or claude: claude@termorcharness
# with CLAUDE_MODEL, TB_CLAUDE_EFFORT or CLAUDE_EFFORT (max by default, see
# tools/bench/decisive/README.md#engine-versions-and-models), CLAUDE_VERSION (the Claude Code installed in each
# container), and CLAUDE_AUTH,
# api-key with the operator's ANTHROPIC_API_KEY or oauth with his CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`,
# passed through by Harbor as for its claude-code agent, see tbench/termorcharness_agent.py and tbench/temoin-claude.sh).
# H3 arms (tools/bench/decisive/README.md, G2): FLAGS (termorcharness flags, comma-separated, replacing the agent's default
# `search.grep`) and REVIEW (termorcharness's review trigger: always, on_failure, manual), passed as agent kwargs;
# With ENGINE=claude, FLAGS naming claude.sdk=on installs the Agent SDK bridge from BIN (needed by REVIEW).
# G5 worktree pairs set WORKTREE=on with WORKERS=off or on.
# AGENT_TIMEOUT scales every task's agent time limit (Harbor's --agent-timeout-multiplier), for a run with a time budget;
# SETUP scales the agent's setup time limit (--agent-setup-timeout-multiplier), which many parallel installs exceed.
# HARBOR_ENV picks Harbor's environment type (-e, docker by default), e.g. modal for the GPU tasks;
# HARBOR_APP names the Modal app the sandboxes are grouped under (tbench-termorcharness by default).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
job=$1; shift
cd "$root"
export PYTHONPATH=tbench
dataset=${DATASET:-terminal-bench/terminal-bench@4.0.0}
prefix=${TASK_PREFIX:-terminal-bench}
tasks=${TASKS:-poc-testing-tmp/tbench/tasks/terminal-bench}
filters=()
if [ $# -eq 0 ]; then
  for t in "$tasks"/*/; do
    # A missing TASKS leaves the pattern as is: `-i terminal-bench/*` would select every task, GPU ones included.
    [ -f "$t/task.toml" ] || { echo "wave.sh : pas de tâche dans $tasks (TASKS)" >&2; exit 2; }
    name=$(basename "$t")
    grep -q 'gpus = 1' "$t/task.toml" && continue
    filters+=(-i "$prefix/$name")
  done
else
  for name in "$@"; do filters+=(-i "$prefix/$name"); done
fi
[ ${#filters[@]} -gt 0 ] || { echo "wave.sh : aucune tâche sans GPU dans $tasks" >&2; exit 2; }
if [ "${ENGINE:-codex}" = claude ]; then
  # A Claude Code session exports its own CLAUDE_EFFORT (CLAUDECODE=1): taken for the bench's, it silently ran
  # both arms below max (18/11/2026). TB_CLAUDE_EFFORT names the bench's effort; inside a session, a CLAUDE_EFFORT
  # alone is refused rather than guessed.
  if [ -n "${TB_CLAUDE_EFFORT:-}" ]; then
    claude_effort=$TB_CLAUDE_EFFORT
  elif [ -n "${CLAUDECODE:-}" ] && [ -n "${CLAUDE_EFFORT:-}" ]; then
    echo "CLAUDE_EFFORT=$CLAUDE_EFFORT vient sans doute de la session Claude Code : donner TB_CLAUDE_EFFORT" >&2
    exit 2
  else
    claude_effort=${CLAUDE_EFFORT:-max}
  fi
  : "${CLAUDE_VERSION:?CLAUDE_VERSION : la version de Claude Code des deux bras}"
  # One credential, never both, as tbench/temoin-claude.sh does for the native arm. Values never printed.
  case ${CLAUDE_AUTH:-} in
    api-key)
      : "${ANTHROPIC_API_KEY:?ANTHROPIC_API_KEY absente, demandée par CLAUDE_AUTH=api-key}"
      unset CLAUDE_CODE_OAUTH_TOKEN CLAUDE_FORCE_OAUTH ANTHROPIC_AUTH_TOKEN ;;
    oauth)
      : "${CLAUDE_CODE_OAUTH_TOKEN:?CLAUDE_CODE_OAUTH_TOKEN absente : lancer soi-même claude setup-token et exporter le jeton}"
      unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN
      export CLAUDE_FORCE_OAUTH=1 ;;
    *) echo "CLAUDE_AUTH : api-key ou oauth (le même pour les deux bras Claude)" >&2; exit 2 ;;
  esac
  engine=(-m "anthropic/${CLAUDE_MODEL:-claude-opus-5-5}" --ak engine=claude --ak "claude_auth=$CLAUDE_AUTH"
    --ak "claude_version=$CLAUDE_VERSION" --ak "effort=$claude_effort")
else
  engine=(-m openai/gpt-6.1-sol --ak effort=xhigh )
fi
agent=()
if [ -n "${FLAGS:-}" ]; then agent+=(--ak "flags=$FLAGS"); fi
if [ -n "${REVIEW:-}" ]; then agent+=(--ak "review=$REVIEW"); fi
# GOAL=<minutes>: termorcharness's goal loop (`run --goal`), the task's instruction as its objective.
if [ -n "${GOAL:-}" ]; then agent+=(--ak "goal_minutes=$GOAL"); fi
if [ "${WORKTREE:-off}" = on ]; then
  platform=$(docker info --format '{{.OSType}}/{{.Architecture}}')
  case $platform in
    linux/x86_64 | linux/amd64) ;;
    *) echo "WORKTREE=on requires native Linux x86-64 Docker (current: $platform)" >&2; exit 4 ;;
  esac
  export DOCKER_DEFAULT_PLATFORM=linux/amd64
  agent+=(--ak worktree=on --ak "workers=${WORKERS:-off}"
    --extra-docker-compose "$root/tbench/worktrees.compose.yml")
elif [ "${WORKERS:-off}" = on ]; then
  echo "WORKERS=on requires WORKTREE=on" >&2
  exit 2
fi
limits=()
if [ -n "${AGENT_TIMEOUT:-}" ]; then limits+=(--agent-timeout-multiplier "$AGENT_TIMEOUT"); fi
if [ -n "${SETUP:-}" ]; then limits+=(--agent-setup-timeout-multiplier "$SETUP"); fi
case ${HARBOR_ENV:-docker} in
  docker) ;;
  modal) limits+=(-e modal --ek "app_name=${HARBOR_APP:-tbench-termorcharness}") ;;
  *) echo "wave.sh : HARBOR_ENV docker ou modal, pas ${HARBOR_ENV}" >&2; exit 2 ;;
esac
exec harbor run -y -q -d "$dataset" "${filters[@]}" \
  -a termorcharness_agent:TermorcharnessAgent "${engine[@]}" ${agent[@]+"${agent[@]}"} ${limits[@]+"${limits[@]}"} \
  --ak "bin_dir=${BIN:-poc-testing-tmp/tbench/bin}" \
  -k "${K:-1}" -o "${JOBS:-poc-testing-tmp/tbench/jobs}" --job-name "$job" -n "${N:-4}"
