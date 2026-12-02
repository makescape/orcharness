#!/usr/bin/env bash
# Importe les cas du banc termorcharness (lecture seule sur leur dépôt) dans bench/tc/cases et génère les tâches
# bench/local/tasks/t13..t20. usage: bench/tc/import.sh <repo termorcharness>
set -eu
S="$1"; H="$(cd "$(dirname "$0")" && pwd)"
for c in slug wordfreq ratelimit ledger slots exprcalc orders; do
  rm -rf "$H/cases/$c"; mkdir -p "$H/cases"; cp -a "$S/tools/bench/ladder/cases/$c" "$H/cases/$c"
  find "$H/cases/$c" -name __pycache__ -prune -exec rm -rf {} +
done
mkdir -p "$H/code-mode"; cp "$S/tools/bench/code-mode/workload.py" "$H/code-mode/workload.py"
echo "$(git -C "$S" log -1 --format='%H %cs %s')" > "$H/SOURCE_COMMIT"
python3 "$H/gen_tasks.py"
