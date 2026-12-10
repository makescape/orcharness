#!/usr/bin/env bash
# Importe les cas du banc termorcharness (lecture seule sur leur dépôt, au commit REF, HEAD par défaut) dans
# bench/tc/cases, bench/tc/code-mode et bench/tc/pilot, puis génère les tâches bench/local/tasks/t13..t20 et t24..t28.
# Du pilote, seules les parties publiques sont copiées (case.json, repo/, protocol.json) et le coffre chiffré
# hidden.enc tel quel. usage: bench/tc/import.sh <repo termorcharness> [REF]
set -eu
S="$1"; REF="${2:-HEAD}"; H="$(cd "$(dirname "$0")" && pwd)"
X="$(mktemp -d)"; trap 'rm -rf "$X"' EXIT
git -C "$S" archive "$REF" tools/bench/ladder/cases tools/bench/code-mode/workload.py tools/bench/pilot/cases \
  tools/bench/pilot/hidden.enc tools/bench/pilot/protocol.json | tar -x -C "$X"
for c in slug wordfreq ratelimit ledger slots exprcalc orders; do
  rm -rf "$H/cases/$c"; mkdir -p "$H/cases"; cp -a "$X/tools/bench/ladder/cases/$c" "$H/cases/$c"
  find "$H/cases/$c" -name __pycache__ -prune -exec rm -rf {} +
done
mkdir -p "$H/code-mode"; cp "$X/tools/bench/code-mode/workload.py" "$H/code-mode/workload.py"
rm -rf "$H/pilot"; mkdir -p "$H/pilot"
cp -a "$X/tools/bench/pilot/cases" "$X/tools/bench/pilot/hidden.enc" "$X/tools/bench/pilot/protocol.json" "$H/pilot/"
echo "$(git -C "$S" log -1 --format='%H %cs %s' "$REF")" > "$H/SOURCE_COMMIT"
python3 "$H/gen_tasks.py"
