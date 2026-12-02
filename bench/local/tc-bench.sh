#!/usr/bin/env bash
# Rejoue le banc de termorcharness (tools/bench/scripts/native-comparison.ts : cas bug/ventes/inventory,
# bras native et sdk-only, Opus medium) depuis une COPIE de travail : le dépôt termorcharness reste intact.
# usage: tc-bench.sh <repo termorcharness> <dossier de copie> <dossier de données>
set -eu
export PATH="$HOME/.bun/bin:$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
S="$1"; D="$2"; DATA="$3"
mkdir -p "$D/target/debug" "$D/crates/termorcharness-bench" "$D/claude-sdk"
cp -a "$S/tools" "$D/tools"
cp -a "$S/crates/termorcharness-bench/fixtures" "$D/crates/termorcharness-bench/fixtures"
cp -a "$S/Cargo.toml" "$S/Cargo.lock" "$D/"
for f in "$S"/claude-sdk/*; do b=$(basename "$f"); if [ "$b" = node_modules ]; then cp -al "$f" "$D/claude-sdk/node_modules"; else cp -a "$f" "$D/claude-sdk/$b"; fi; done
for b in termorcharness termorcharness-sandbox-launch termorcharnessd; do cp -a "$S/target/debug/$b" "$D/target/debug/$b"; done
(cd "$D" && git init -q && git add -A >/dev/null && git -c user.name=x -c user.email=x@x commit -qm copy)
(cd "$D/claude-sdk" && bun run build)
# Protocole : pas de règles utilisateur (leanharness n'en lit pas), 2 répétitions au lieu de 3.
sed -i 's/, "userRules":true//; s/"repeat": 3/"repeat": 2/' "$D/tools/bench/native-comparison/protocol.json"
(cd "$D" && git -c user.name=x -c user.email=x@x commit -qam protocol)
cd "$D" && exec bun tools/bench/scripts/native-comparison.ts --run --data "$DATA"
