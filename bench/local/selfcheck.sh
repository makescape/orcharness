#!/usr/bin/env bash
# Validates the verifiers without any model: pristine workdir must FAIL, reference solution must PASS.
H="$(cd "$(dirname "$0")" && pwd)"
bad=0
for t in "$H"/tasks/t*; do
  D=$(mktemp -d)
  bash "$t/setup.sh" "$D/w" >/dev/null 2>&1
  pre=$(bash "$t/verify.sh" "$D/w" 2>&1 | tail -1)
  bash "$t/ref.sh" "$D/w" >/dev/null 2>&1
  post=$(bash "$t/verify.sh" "$D/w" 2>&1 | tail -1)
  if [ "$pre" = "PASS" ] || [ "$post" != "PASS" ]; then bad=1; fi
  echo "$(basename "$t") pristine_pass=$([ "$pre" = PASS ] && echo yes || echo no) ref_pass=$([ "$post" = PASS ] && echo yes || echo no)"
  rm -rf "$D"
done
exit $bad
