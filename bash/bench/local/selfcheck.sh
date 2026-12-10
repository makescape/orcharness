#!/usr/bin/env bash
# Validates the verifiers without any model: pristine workdir must FAIL, reference solution must PASS.
H="$(cd "$(dirname "$0")" && pwd)"
bad=0
for t in "$H"/tasks/t*; do
  D=$(mktemp -d); export LH_FINAL_TEXT="$D/final.txt"; : > "$LH_FINAL_TEXT"
  bash "$t/setup.sh" "$D/w" >/dev/null 2>&1
  pre=$(bash "$t/verify.sh" "$D/w" 2>&1 | tail -1)
  bash "$t/ref.sh" "$D/w" >/dev/null 2>&1
  post=$(bash "$t/verify.sh" "$D/w" 2>&1 | tail -1)
  if [ "$pre" = "PASS" ] || [ "$post" != "PASS" ]; then bad=1; fi
  echo "$(basename "$t") pristine_pass=$([ "$pre" = PASS ] && echo yes || echo no) ref_pass=$([ "$post" = PASS ] && echo yes || echo no)"
  rm -rf "$D"
done
# Mutants (plausible wrong answers) of the imported cases: the verifier must refuse them.
for m in "$H"/../tc/cases/*/mutants/*; do
  name=$(basename "$(dirname "$(dirname "$m")")"); t=$(ls -d "$H"/tasks/t*-tc-"$name")
  D=$(mktemp -d); bash "$t/setup.sh" "$D/w" >/dev/null 2>&1
  cp -r "$m/." "$D/w/"
  res=$(bash "$t/verify.sh" "$D/w" 2>&1 | tail -1)
  [ "$res" = "PASS" ] && { echo "mutant $name/$(basename "$m") ACCEPTE"; bad=1; }
  rm -rf "$D"
done
# Sealed mutants of the pilot (t24..t26): unsealed in a private folder for the time of the check (pilotcase.py).
for name in multifile tool-heavy long-context; do
  python3 -B "$H/../tc/pilotcase.py" mutants "$name" || bad=1
done
echo "mutants verifies"
exit $bad
