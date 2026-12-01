#!/usr/bin/env bash
# Native Codex control (Harbor's `codex` agent) on tasks, detached.
#   K=2 N=2 setsid nohup tbench/temoin.sh <job> <task…> > <log> 2>&1 &
# Optional environment (defaults reproduce the 1/11 audit): DATASET (Harbor dataset), TASK_PREFIX (task name
# prefix in -i filters), JOBS (Harbor jobs directory), SETUP, AGENT_TIMEOUT, K, N, CODEX_VERSION (the Codex release Harbor
# installs; tools/bench/decisive/run.sh passes the one recorded for the campaign, the same as termorcharness's side).
set -euo pipefail
cd "$(dirname "$0")/.."
job=$1; shift
prefix=${TASK_PREFIX:-terminal-bench}
filters=()
for name in "$@"; do filters+=(-i "$prefix/$name"); done
[ ${#filters[@]} -gt 0 ] || { echo "temoin.sh : au moins une tâche" >&2; exit 2; }
# AGENT_TIMEOUT: the same agent time limit as a wave.sh run it controls.
limits=()
if [ -n "${AGENT_TIMEOUT:-}" ]; then limits+=(--agent-timeout-multiplier "$AGENT_TIMEOUT"); fi
export CODEX_AUTH_JSON_PATH="$HOME/.codex/auth.json"
exec harbor run -y -q -d "${DATASET:-terminal-bench/terminal-bench@4.0.0}" "${filters[@]}" ${limits[@]+"${limits[@]}"} \
  -a codex -m openai/gpt-6.1-sol \
  --ak "version=${CODEX_VERSION:-0.164.0}" --ak reasoning_effort=xhigh --ak disable_web_search=true \
  --agent-setup-timeout-multiplier "${SETUP:-1}" -k "${K:-2}" -o "${JOBS:-poc-testing-tmp/tbench/jobs}" \
  --job-name "$job" -n "${N:-2}"
