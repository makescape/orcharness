#!/usr/bin/env bash
# Terminal-Bench wave on the escape side, detached from the session that starts it.
#   setsid nohup tbench/wave.sh <job> [task pattern…] > <log> 2>&1 &
# Without a pattern: the 63 tasks without GPUs from poc-testing-tmp/tbench/tasks (dataset downloaded by Harbor).
# Optional environment (defaults reproduce the 1/11 audit): DATASET (Harbor dataset), TASK_PREFIX (task name
# prefix in -i filters), TASKS (downloaded task directory, used without a pattern), JOBS (Harbor jobs directory),
# BIN (Linux binaries), K (attempts per task), N (concurrent trials), ENGINE (codex, default, or claude: claude@escape
# with CLAUDE_MODEL, CLAUDE_EFFORT, CLAUDE_VERSION, the Claude Code installed in each container, and CLAUDE_AUTH,
# api-key with the operator's ANTHROPIC_API_KEY or oauth with his CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`,
# passed through by Harbor as for its claude-code agent, see tbench/escape_agent.py and tbench/temoin-claude.sh).
# H3 arms (bench/decisive/README.md, G2): FLAGS (escape flags, comma-separated, replacing the agent's default
# `search.grep`) and REVIEW (escape's review trigger: always, on_failure, manual), passed as agent kwargs.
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
    name=$(basename "$t")
    grep -q 'gpus = 1' "$t/task.toml" && continue
    filters+=(-i "$prefix/$name")
  done
else
  for name in "$@"; do filters+=(-i "$prefix/$name"); done
fi
if [ "${ENGINE:-codex}" = claude ]; then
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
    --ak "claude_version=$CLAUDE_VERSION" --ak "effort=${CLAUDE_EFFORT:-medium}")
else
  engine=(-m openai/gpt-6.1-sol --ak effort=xhigh )
fi
agent=()
if [ -n "${FLAGS:-}" ]; then agent+=(--ak "flags=$FLAGS"); fi
if [ -n "${REVIEW:-}" ]; then agent+=(--ak "review=$REVIEW"); fi
exec harbor run -y -q -d "$dataset" "${filters[@]}" \
  -a escape_agent:EscapeAgent "${engine[@]}" ${agent[@]+"${agent[@]}"} \
  --ak "bin_dir=${BIN:-poc-testing-tmp/tbench/bin}" \
  -k "${K:-1}" -o "${JOBS:-poc-testing-tmp/tbench/jobs}" --job-name "$job" -n "${N:-4}"
