#!/usr/bin/env bash
# Native Codex control (Harbor's `codex` agent) on tasks, detached.
#   K=2 N=2 setsid nohup harness/tbench/temoin.sh <job> <task…> > <log> 2>&1 &
set -euo pipefail
cd "$(dirname "$0")/../.."
job=$1; shift
filters=()
for name in "$@"; do filters+=(-i "terminal-bench/$name"); done
export CODEX_AUTH_JSON_PATH="$HOME/.codex/auth.json"
exec harbor run -y -q -d terminal-bench/terminal-bench@4.0.0 "${filters[@]}" \
  -a codex -m openai/gpt-6.1-sol \
  --ak version=0.164.0 --ak reasoning_effort=xhigh --ak disable_web_search=true \
  --agent-setup-timeout-multiplier "${SETUP:-1}" -k "${K:-2}" -o poc-testing-tmp/tbench/jobs --job-name "$job" -n "${N:-2}"
