#!/usr/bin/env bash
# Replays the orcharness-kernel bench (tools/bench/scripts/native-comparison.ts: cases bug/ventes/inventory,
# native and sdk-only arms, Opus medium) from a working COPY: the orcharness-kernel checkout stays intact.
# usage: tc-bench.sh <orcharness-kernel checkout> <copy folder> <data folder>
set -eu
export PATH="$HOME/.bun/bin:$HOME/.local/bin:$HOME/.cargo/bin:$PATH"
S="$1"; D="$2"; DATA="$3"
mkdir -p "$D/target/debug" "$D/kernel/bench" "$D/kernel/claude-sdk"
cp -a "$S/tools" "$D/tools"
cp -a "$S/kernel/bench/fixtures" "$D/kernel/bench/fixtures"
cp -a "$S/Cargo.toml" "$S/Cargo.lock" "$D/"
for f in "$S"/kernel/claude-sdk/*; do b=$(basename "$f"); if [ "$b" = node_modules ]; then cp -al "$f" "$D/kernel/claude-sdk/node_modules"; else cp -a "$f" "$D/kernel/claude-sdk/$b"; fi; done
for b in orcharness-kernel orcharness-kernel-sandbox-launch orcharness-kerneld; do cp -a "$S/target/debug/$b" "$D/target/debug/$b"; done
(cd "$D" && git init -q && git add -A >/dev/null && git -c user.name=x -c user.email=x@x commit -qm copy)
(cd "$D/kernel/claude-sdk" && bun run build)
# Protocol: no user rules (orcharness-bash reads none), 2 repetitions instead of 3.
sed -i 's/, "userRules":true//; s/"repeat": 3/"repeat": 2/' "$D/tools/bench/native-comparison/protocol.json"
(cd "$D" && git -c user.name=x -c user.email=x@x commit -qam protocol)
cd "$D" && exec bun tools/bench/scripts/native-comparison.ts --run --data "$DATA"
