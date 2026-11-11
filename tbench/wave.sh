#!/usr/bin/env bash
# Terminal-Bench wave on the escape side, detached from the session that starts it.
#   setsid nohup harness/tbench/wave.sh <job> [task pattern…] > <log> 2>&1 &
# Without a pattern: the 63 tasks without GPUs from poc-testing-tmp/tbench/tasks (dataset downloaded by Harbor).
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
job=$1; shift
cd "$root"
export PYTHONPATH=harness/tbench
filters=()
if [ $# -eq 0 ]; then
  for t in poc-testing-tmp/tbench/tasks/terminal-bench/*/; do
    name=$(basename "$t")
    grep -q 'gpus = 1' "$t/task.toml" && continue
    filters+=(-i "terminal-bench/$name")
  done
else
  for name in "$@"; do filters+=(-i "terminal-bench/$name"); done
fi
exec harbor run -y -q -d terminal-bench/terminal-bench@4.0.0 "${filters[@]}" \
  -a escape_agent:EscapeAgent -m openai/gpt-6.1-sol \
  --ak bin_dir=${BIN:-poc-testing-tmp/tbench/bin} --ak effort=xhigh \
  -k "${K:-1}" -o poc-testing-tmp/tbench/jobs --job-name "$job" -n "${N:-4}"
