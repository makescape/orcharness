#!/usr/bin/env bash
# Repeated local bench: run the cases in tools/bench/repeat-maison/protocol.env with each engine, REPEAT times,
# and save the table in tools/bench/repeat-maison/results.
#
# Usage: tools/bench/scripts/repeat-maison.sh [--check | --dry-run] [--yes] [--claude-account ID] [--engines LIST]
#   --check               check that the protocol matches the project (cases, engines, CLI options), without building or running
#   --dry-run             check, build, show programs, accounts, kernel Python, estimate and command, without running anything
#   --yes                 run without asking for confirmation
#   --claude-account ID   force a Claude account (default, cli, or an orcharness account) instead of CLAUDE_ACCOUNTS
#   --engines LIST        play only these engines of the protocol's ENGINES (comma-separated), e.g. the Claude-only
#                         campaign: --engines claude@orcharness,claude@natif. Recorded in campagnes.md; such a campaign is
#                         comparable only with campaigns of the same engine set.
# ORCHARNESS_KERNEL_BENCH_DATA: harness data directory (default: the app's, where connected accounts are stored).
# ORCHARNESS_KERNEL_CLAUDE_SDK: Agent SDK bridge used by claude@orcharness (default: kernel/claude-sdk/dist/orcharness-kernel-claude-sdk, built by
#                    `bun run build` in kernel/claude-sdk).
#
# Exit code: that of `bench` (0 valid campaign, therefore a score, even with failed cases; 2 invalid campaign:
# failed control or engine not started, never a score), 3 protocol out of date with the project,
# 4 missing prerequisite or campaign refused.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
DIR="$ROOT/tools/bench/repeat-maison"
CASE_DIR="$ROOT/kernel/bench/fixtures"
RESULTS="$DIR/results"
CAMPAIGNS="$DIR/campagnes.md"
BIN="$ROOT/target/release/orcharness-kernel"
# shellcheck source=../repeat-maison/protocol.env
. "$DIR/protocol.env"

MODE=run
YES=0
SELECTED_ENGINES=""
while [[ $# -gt 0 ]]; do
  case $1 in
    --check) MODE=check ;;
    --dry-run) MODE=dry ;;
    --yes) YES=1 ;;
    --claude-account)
      [[ $# -ge 2 && -n "$2" ]] || { echo "--claude-account attend un compte (default, cli…)" >&2; exit 4; }
      CLAUDE_ACCOUNTS=$2
      shift
      ;;
    --engines)
      [[ $# -ge 2 && -n "$2" ]] || { echo "--engines attend une liste de moteurs du protocole (ex. claude@orcharness,claude@natif)" >&2; exit 4; }
      SELECTED_ENGINES=$2
      shift
      ;;
    -h | --help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "option inconnue : $1 (voir --help)" >&2; exit 4 ;;
  esac
  shift
done
CLAUDE_ACCOUNT=""
# The protocol's engine set stays the reference; --engines plays a subset of it, never another engine.
PROTOCOL_ENGINES=$ENGINES
if [[ -n "$SELECTED_ENGINES" ]]; then
  for name in ${SELECTED_ENGINES//,/ }; do
    [[ ",$PROTOCOL_ENGINES," == *",$name,"* ]] \
      || { echo "--engines : $name n'est pas un moteur du protocole ($PROTOCOL_ENGINES)" >&2; exit 4; }
  done
  ENGINES=$SELECTED_ENGINES
fi

fail() { local code=$1; shift; printf 'erreur : %s\n' "$*" >&2; exit "$code"; }
title() { printf '\n== %s ==\n' "$*"; }
# Engines named provider@harness (engines.rs): a Claude engine starts with claude@.
uses_claude() { [[ ",$ENGINES," == *",claude@"* ]]; }
uses_codex() { [[ ",$ENGINES," == *",codex@"* ]]; }

# Does the protocol match the project? Each discrepancy is reported; none is fixed here (skill bench-maison).
check() {
  local drift=0 name dir excluded option item known
  title "Protocole contre le projet"
  for name in $CASES; do
    [[ -f "$CASE_DIR/$name/case.json" ]] || { echo "  ✗ cas $name absent de $CASE_DIR"; drift=1; }
  done
  excluded=" "
  for item in $EXCLUDED; do
    name=${item%%:*}
    [[ "$item" == *:?* ]] || { echo "  ✗ $name exclu sans raison (nom:raison)"; drift=1; }
    [[ -d "$CASE_DIR/$name" ]] || { echo "  ✗ $name exclu mais absent de $CASE_DIR : à retirer"; drift=1; }
    excluded="$excluded$name "
  done
  for dir in "$CASE_DIR"/*/; do
    name=$(basename "$dir")
    [[ -f "$dir/case.json" ]] || continue
    [[ " $CASES " == *" $name "* || "$excluded" == *" $name "* ]] || {
      echo "  ✗ nouveau cas $name : à jouer (CASES) ou à exclure avec sa raison (EXCLUDED)"
      drift=1
    }
  done
  # The engines accepted by the CLI, read from its refusal message (engines.rs, `EngineKind::parse`).
  known=$(sed -n 's/.*moteur inconnu : {name} (\(.*\))".*/\1/p' "$ROOT/kernel/cli/src/bin/orcharness-kernel/engines.rs" | tr -d ' ')
  [[ -n "$known" ]] || { echo "  ✗ liste des moteurs introuvable dans engines.rs : --check est à revoir"; drift=1; }
  for name in ${ENGINES//,/ }; do
    [[ ",$known," == *",$name,"* ]] || { echo "  ✗ moteur $name inconnu du CLI, ou ancien nom à remplacer ($known)"; drift=1; }
  done
  for option in --yes --repeat --engines --bench-dir --grant --account --data --model --claude-model --claude-effort --json; do
    grep -q "\"$option\" =>" "$ROOT/kernel/cli/src/bin/orcharness-kernel/cli.rs" \
      || { echo "  ✗ option $option absente du CLI (cli.rs)"; drift=1; }
  done
  # The programs a campaign records are the ones orcharness says it runs (programs.rs), never looked up here.
  grep -q '\["programs"\]' "$ROOT/kernel/cli/src/bin/orcharness-kernel/main.rs" \
    || { echo "  ✗ commande programs absente du CLI : la campagne ne peut plus enregistrer les programmes des moteurs"; drift=1; }
  grep -q '\["python-env", "prepare"\]' "$ROOT/kernel/cli/src/bin/orcharness-kernel/main.rs" \
    || { echo "  ✗ commande python-env prepare absente du CLI : l'environnement Python du kernel n'est plus préparé"; drift=1; }
  grep -rq '"orcharness-kernel-bench/1"' "$ROOT/kernel/bench/src/usecase/report.rs" \
    || { echo "  ✗ le format du bloc JSON de bench a changé : estimate.ts et le skill sont à revoir"; drift=1; }
  if uses_claude && [[ -z "${CLAUDE_ACCOUNTS// /}" ]]; then
    echo "  ✗ CLAUDE_ACCOUNTS vide alors qu'un moteur Claude est joué"
    drift=1
  fi
  if uses_claude && [[ "$CLAUDE_MODEL" != claude-opus-* || "$CLAUDE_EFFORT" != medium ]]; then
    echo "  ✗ les benchmarks Claude de référence exigent Opus medium"
    drift=1
  fi
  if [[ $drift -eq 0 ]]; then
    echo "  ✓ cas, exclusions, moteurs, options et format de sortie à jour"
  fi
  [[ "$ENGINES" == "$PROTOCOL_ENGINES" ]] || echo "  moteurs joués : $ENGINES (sous-ensemble de $PROTOCOL_ENGINES, --engines)"
  # Programs are not pinned (latest installed, decision of 12/11/2026): the campaign records the ones orcharness runs.
  echo "  Versions validées par les tests de contrat : Codex $(sed -n 's/.*CODEX_VERSION: &str = "\(.*\)";/\1/p' "$ROOT/kernel/engine-codex/src/release.rs")" \
    "· Claude Code $(sed -n 's/.*CLAUDE_VERSION: &str = "\(.*\)";/\1/p' "$ROOT/kernel/engine-claude/src/lib.rs")" \
    "(la campagne enregistre les programmes que lance orcharness : orcharness-kernel programs)"
  return $drift
}

estimate() {
  title "Estimation"
  # shellcheck disable=SC2086
  bun "$ROOT/tools/bench/scripts/estimate.ts" "$RESULTS" $CASES -- "$ENGINES" "$GRANT" "${CLAUDE_ACCOUNT:-default}" "$REPEAT" \
    "$REF_TOKENS_PER_PASS" "$REF_SECONDS_PER_PASS" "$REF_CLAUDE_USD_PER_PASS" "$REF_SOURCE"
}

data_args=()
blocker=""
[[ -n "${ORCHARNESS_KERNEL_BENCH_DATA:-}" ]] && data_args=(--data "$ORCHARNESS_KERNEL_BENCH_DATA")

# What each engine would run, asked of orcharness (`programs`): the record of the campaign is by construction what runs.
programs() { # file: writes the JSON, prints Claude Code's and Codex's program and version
  "$BIN" programs --json "${data_args[@]+"${data_args[@]}"}" >"$1" || fail 4 "orcharness-kernel programs a échoué"
  bun -e '
    const p = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))
    const line = (e) => `${e.path ?? "introuvable"} ${e.version ?? "version illisible"} (${e.status ?? "?"}${e.locallyValidated ? ", validée sur cette machine" : ""})`
    console.log(`  Claude Code : ${line(p.claude)}`)
    console.log(`  Codex       : ${line(p.codex)}`)
    console.log(`  SDK Claude  : ${p.claudeSdk?.path ?? "introuvable (ORCHARNESS_KERNEL_CLAUDE_SDK)"}`)
  ' "$1"
}
field() { bun -e 'const v = process.argv[2].split(".").reduce((o, k) => o?.[k], JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))); console.log(v ?? "")' "$1" "$2"; }

accounts() {
  title "Comptes et quotas"
  # Codex's account and quotas only when a Codex engine is played: a Claude-only campaign never reaches ChatGPT.
  if uses_codex; then
    "$BIN" status "${data_args[@]+"${data_args[@]}"}" || fail 4 "orcharness-kernel status a échoué"
  fi
  if uses_claude; then
    # The first connected account in CLAUDE_ACCOUNTS is used for claude@orcharness and claude@natif.
    local listing id line tried=""
    listing=$("$BIN" accounts "${data_args[@]+"${data_args[@]}"}") || fail 4 "orcharness-kernel accounts a échoué"
    for id in $CLAUDE_ACCOUNTS; do
      line=$(awk -v id="$id" '$1 == id' <<<"$listing")
      if [[ -z "$line" ]]; then
        tried="$tried $id (inconnu)"
      elif [[ "$line" == *"not logged in"* ]]; then
        tried="$tried $id (non connecté)"
      else
        CLAUDE_ACCOUNT=$id
        echo "Claude (bench) : $line"
        [[ -z "$tried" ]] || echo "  écartés :$tried"
        return 0
      fi
    done
    blocker="aucun compte Claude connecté parmi :$tried. Connecter le compte de orcharness (orcharness-kernel login --engine claude) ou Claude Code sur ce Mac (claude auth login, compte cli)"
    # A dry run still shows the estimate and command, then exits with 4.
    [[ $MODE == dry ]] || fail 4 "$blocker"
    echo "  ⚠ $blocker"
  fi
}

command_line() {
  # shellcheck disable=SC2206
  cmd=("$BIN" bench $CASES --yes --repeat "$REPEAT" --engines "$ENGINES" --bench-dir "$RESULTS")
  if uses_claude && [[ -n "$CLAUDE_ACCOUNT" ]]; then cmd+=(--account "$CLAUDE_ACCOUNT"); fi
  [[ -n "$GRANT" ]] && cmd+=(--grant "$GRANT")
  [[ -n "$CODEX_MODEL" ]] && cmd+=(--model "$CODEX_MODEL")
  [[ -n "$CLAUDE_MODEL" ]] && cmd+=(--claude-model "$CLAUDE_MODEL")
  [[ -n "$CLAUDE_EFFORT" ]] && cmd+=(--claude-effort "$CLAUDE_EFFORT")
  if [[ ${#data_args[@]} -gt 0 ]]; then cmd+=("${data_args[@]}"); fi
  return 0
}

if ! check; then
  [[ $MODE == check ]] && exit 3
  fail 3 "protocole en retard sur le projet : le mettre à jour (skill bench-maison) avant de jouer"
fi
[[ $MODE == check ]] && exit 0

title "Compilation (release)"
(cd "$ROOT" && cargo build --release --locked -q --bin orcharness) || fail 4 "compilation de orcharness impossible"
echo "  $BIN"
# claude@orcharness goes through the Agent SDK bridge by default (flag claude.sdk, 12/11/2026). A harness run from
# target/ has no bridge beside it: the campaign names the one built in this tree and stops if it is not built,
# rather than failing run after run.
if [[ ",$ENGINES," == *",claude@orcharness,"* ]]; then
  export ORCHARNESS_KERNEL_CLAUDE_SDK="${ORCHARNESS_KERNEL_CLAUDE_SDK:-$ROOT/kernel/claude-sdk/dist/orcharness-kernel-claude-sdk}"
  [[ -f "$ORCHARNESS_KERNEL_CLAUDE_SDK" ]] \
    || fail 4 "pont Claude Agent SDK absent ($ORCHARNESS_KERNEL_CLAUDE_SDK) : le construire (cd kernel/claude-sdk && bun run build) ou définir ORCHARNESS_KERNEL_CLAUDE_SDK"
fi
PROGRAMS_FILE=$(mktemp "${TMPDIR:-/tmp}/repeat-maison-programs.XXXXXX")
trap 'rm -f "$PROGRAMS_FILE"' EXIT
title "Programmes des moteurs (les derniers installés, enregistrés pour la campagne)"
programs "$PROGRAMS_FILE"
accounts
# The Python environment orcharness's kernels will use (DEV-ESC-83): no network here, prepared just before the campaign.
title "Python du kernel"
"$BIN" python-env "${data_args[@]+"${data_args[@]}"}" || fail 4 "orcharness-kernel python-env a échoué"
estimate
command_line
title "Commande"
printf ' %s' "${cmd[@]}"; echo
if [[ $MODE == dry ]]; then
  [[ -z "$blocker" ]] || fail 4 "$blocker"
  exit 0
fi

if [[ $YES -eq 0 ]]; then
  read -r -p $'\nLancer la campagne ? Elle consomme les quotas ChatGPT et Claude. [o/N] ' answer
  [[ $answer == [oOyY]* ]] || fail 4 "campagne non lancée"
fi

commit=$(git -C "$ROOT" rev-parse --short HEAD)
git -C "$ROOT" diff --quiet HEAD 2>/dev/null || commit="$commit (modifié)"
# Recorded from orcharness's own choice, and pinned for the campaign: both arms of a provider run this very program.
claude_version="$(field "$PROGRAMS_FILE" claude.version) ($(field "$PROGRAMS_FILE" claude.path))"
export ORCHARNESS_KERNEL_CLAUDE ORCHARNESS_KERNEL_CODEX
ORCHARNESS_KERNEL_CLAUDE=$(field "$PROGRAMS_FILE" claude.path)
ORCHARNESS_KERNEL_CODEX=$(field "$PROGRAMS_FILE" codex.path)
[[ -n "$ORCHARNESS_KERNEL_CLAUDE" ]] || unset ORCHARNESS_KERNEL_CLAUDE
[[ -n "$ORCHARNESS_KERNEL_CODEX" ]] || unset ORCHARNESS_KERNEL_CODEX
before=$(ls "$RESULTS"/*.md 2>/dev/null || true)
started=$(date '+%Y-%m-%d %H:%M')

# Prepared outside turns (downloaded the first time, ~30 s): otherwise a campaign would mix runs
# with and without pandas, numpy, matplotlib, pillow, and python-dotenv.
title "Python du kernel : environnement de orcharness"
"$BIN" python-env prepare "${data_args[@]+"${data_args[@]}"}" \
  || fail 4 "environnement Python du kernel non préparé (orcharness-kernel python-env prepare, ou flag kernel.python_env=off)"

title "Campagne"
set +e
"${cmd[@]}"
code=$?
set -e
# A program that changed during the campaign (Claude Code updates itself) makes it incomparable: said in the verdict.
after_file=$(mktemp "${TMPDIR:-/tmp}/repeat-maison-programs.XXXXXX")
"$BIN" programs --json "${data_args[@]+"${data_args[@]}"}" >"$after_file" 2>/dev/null || true
changed=""
for engine in claude codex; do
  [[ "$(field "$PROGRAMS_FILE" "$engine.version")" == "$(field "$after_file" "$engine.version")" ]] || changed="$changed $engine"
done
rm -f "$after_file"

file=""
for path in "$RESULTS"/*.md; do
  [[ -e "$path" ]] || continue
  grep -qxF "$path" <<<"$before" || file=$(basename "$path")
done
# `bench` exits 0 even if cases fail: a failure is still a score. The verdict therefore counts passes.
passed=""
if [[ -n "$file" ]]; then
  passed=$(bun -e '
    const text = require("fs").readFileSync(process.argv[1], "utf8")
    const runs = JSON.parse(text.match(/```json (?:termorcharness|termorch-kernel|orcharness-kernel)-bench\n([\s\S]*?)\n```/)[1]).runs
    console.log(`${runs.filter((run) => run.passed).length}/${runs.length} réussis`)
  ' "$RESULTS/$file" 2>/dev/null || true)
fi
case $code in
  0) verdict="valide${passed:+ · $passed}${changed:+ · version changée pendant la campagne :$changed}" ;;
  2) verdict="INVALIDE : pas un score" ;;
  *) verdict="arrêt (code $code)" ;;
esac
if [[ ! -f "$CAMPAIGNS" ]]; then
  printf '# Campagnes du banc maison\n\nUne ligne par lancement de tools/bench/scripts/repeat-maison.sh. Une campagne invalide ne compte jamais comme un score.\n\n| Début | Commit | Claude Code | Protocole | Verdict | Tableau |\n| --- | --- | --- | --- | --- | --- |\n' >"$CAMPAIGNS"
fi
printf '| %s | %s | %s | %s · %s · ×%s · cartes %s · compte %s | %s | %s |\n' \
  "$started" "$commit" "${claude_version:-?}" "$CASES" "$ENGINES" "$REPEAT" "${GRANT:-once}" "${CLAUDE_ACCOUNT:-aucun}" \
  "$verdict" "${file:+results/$file}" >>"$CAMPAIGNS"
title "Résultat"
echo "  $verdict${file:+ · tools/bench/repeat-maison/results/$file}"
echo "  consigné dans tools/bench/repeat-maison/campagnes.md ; à reporter dans le journal local du benchmark (skill bench-maison)"
exit $code
