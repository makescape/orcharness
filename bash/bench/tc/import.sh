#!/usr/bin/env bash
# Imports the orcharness-kernel bench cases (read only on its checkout, at commit REF, HEAD by default) into
# bench/tc/cases, bench/tc/code-mode and bench/tc/pilot, then generates the tasks bench/local/tasks/t13..t20 and t24..t28.
# From the pilot, only the public parts are copied (case.json, repo/, protocol.json) and the encrypted vault
# hidden.enc as is. usage: bench/tc/import.sh <orcharness-kernel checkout> [REF]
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
