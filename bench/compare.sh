#!/usr/bin/env bash
# Banc de comparaison leanharness / termorcharness sur Terminal-Bench (PRD 04).
#
#   bench/compare.sh --dry-run [job]  contrat, tâches, prérequis et les deux commandes Harbor ; ne lance rien
#   bench/compare.sh [job]            leanharness sur le sous-ensemble, collecte d'un job termorcharness déjà joué
#                                     (ce bras n'est jamais lancé ici : la clé entrerait dans son conteneur), rapport
#
# Contrat commun (modèle, limites, cache, corpus) : bench/contract.env ; tâches : bench/subset.txt.
# Environnement : ANTHROPIC_API_KEY (jamais affichée, gardée sur l'hôte par bench/key_relay.py), RELAY_PORT
# (port du relais, 8787 par défaut), CLAUDE_VERSION (Claude Code attendu dans le job termorcharness collecté),
# LEAN_BIN (dossier du binaire Linux x86_64 statique `leanharness`), TERMORCH_BIN (facultatif : dossier du
# binaire `termorcharness`, pour la commande de référence de --dry-run), N (tâches en parallèle, 4 par défaut),
# ONLY (tâches du sous-ensemble à jouer seules, séparées par des espaces), SETUP (multiplicateur du temps
# d'installation, 5 par défaut), TBENCH (~/lab/sandbox/codeharness-tbench), WORK (.work/bench du dépôt).
# Lit le corpus de TBENCH sans jamais y écrire : jobs, journaux et rapport vont dans WORK.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(dirname "$here")
# shellcheck source=contract.env
. "$here/contract.env"

say() { printf '%s %s\n' "$(date '+%H:%M:%S')" "$*"; }
die() { printf 'compare.sh : %s\n' "$1" >&2; exit "${2:-1}"; }

dry=0
if [ "${1:-}" = --dry-run ]; then dry=1; shift; fi
job=${1:-lh-$(date '+%Y%m%d-%H%M')}
case $job in '' | *[!A-Za-z0-9._-]*) die "nom de job : lettres, chiffres, . _ -" 2 ;; esac
TBENCH=${TBENCH:-$HOME/lab/sandbox/codeharness-tbench}
WORK=${WORK:-$repo/.work/bench}
N=${N:-4}
RELAY_PORT=${RELAY_PORT:-8787}
# Lue ici : le nettoyage des variables CLAUDE* plus bas l'efface de l'environnement.
claude_version=${CLAUDE_VERSION:-}
case $N${SETUP:-5}$RELAY_PORT in *[!0-9]*) die "N, SETUP et RELAY_PORT : des entiers" 2 ;; esac
[ "$CACHE" = on ] || die "CACHE=on seulement : le cache de Claude Code sous termorcharness ne se coupe pas ici" 2

# Le sous-ensemble, dans son ordre ; ONLY n'en garde que certaines tâches.
tasks=()
while read -r task; do
  case $task in '' | '#'*) continue ;; esac
  if [ -z "${ONLY:-}" ] || [[ " $ONLY " == *" $task "* ]]; then tasks+=("$task"); fi
done < "$here/subset.txt"
[ ${#tasks[@]} -gt 0 ] || die "aucune tâche retenue (ONLY=${ONLY:-})" 2

missing=()
for task in "${tasks[@]}"; do
  [ -f "$TBENCH/tasks/terminal-bench/$task/task.toml" ] || missing+=("tâche $task absente de $TBENCH/tasks (run3h.sh prepare)")
done
command -v harbor >/dev/null || missing+=("harbor (uv tool install harbor)")
[ -x "${LEAN_BIN:-}/leanharness" ] || missing+=("LEAN_BIN : dossier du binaire leanharness")
[ -n "$claude_version" ] || missing+=("CLAUDE_VERSION : version de Claude Code du job termorcharness")
[ -n "${ANTHROPIC_API_KEY:-}" ] || missing+=("ANTHROPIC_API_KEY")

# Mêmes paramètres pour les deux bras : un seul tableau, puis ce qui est propre à chaque adaptateur.
multiplier=$(awk -v l="$LIMIT_MIN" -v t="$TASK_SECONDS" 'BEGIN { printf "%.4f", l * 60 / t }')
filters=()
for task in "${tasks[@]}"; do filters+=(-i "terminal-bench/$task"); done
shared=(harbor run -y -q -d "$DATASET" "${filters[@]}" -m "anthropic/$MODEL" -k "$K" -n "$N"
  --agent-timeout-multiplier "$multiplier" --agent-setup-timeout-multiplier "${SETUP:-5}" -o "$WORK/jobs")
termorch=(-a termorcharness_agent:TermorcharnessAgent --ak engine=claude --ak claude_auth=api-key
  --ak "claude_version=$claude_version" --ak "max_tool_calls=$MAX_TOOL_CALLS" --ak "turn_timeout=$((LIMIT_MIN * 60))"
  --ak "bin_dir=${TERMORCH_BIN:-}" --job-name "$job-termorcharness")
lean=(-a leanharness_agent:LeanharnessAgent --ak "bin_dir=${LEAN_BIN:-}" --ak "max_tool_calls=$MAX_TOOL_CALLS"
  --ak "cache=$CACHE" --ak "relay=$RELAY_PORT" --job-name "$job-leanharness")

if [ "$dry" = 1 ]; then
  echo "contrat   : $MODEL, $MAX_TOOL_CALLS appels d'outil, $LIMIT_MIN min par tâche (multiplicateur $multiplier), cache $CACHE, k=$K"
  echo "corpus    : $DATASET, ${#tasks[@]} tâches, $N à la fois"
  echo "termorch  : commit $TERMORCH_COMMIT, Claude Code ${claude_version:-?}"
  echo "clé API   : $([ -n "${ANTHROPIC_API_KEY:-}" ] && echo définie || echo absente) ; leanharness par le relais de l'hôte, port $RELAY_PORT"
  echo "termorch  : bras bloqué ici (l'adaptateur épinglé met la clé dans le conteneur) ; un job déjà joué en $WORK/jobs/$job-termorcharness est collecté. Commande de référence, non lancée :"
  printf 'PYTHONPATH=<tbench/ de termorcharness au commit %s> ' "${TERMORCH_COMMIT:0:8}"; printf '%q ' "${shared[@]}" "${termorch[@]}"; echo
  printf 'PYTHONPATH=%q ' "$here"; printf '%q ' "${shared[@]}" "${lean[@]}"; echo
  echo "rapport   : $WORK/$job/rapport.md"
  if [ ${#missing[@]} -gt 0 ]; then
    echo "manquant pour un vrai lancement :"
    printf '  - %s\n' "${missing[@]}"
  else
    echo "prérequis : complets"
  fi
  exit 0
fi

[ ${#missing[@]} -eq 0 ] || die "prérequis manquants : $(printf '%s ; ' "${missing[@]}")"
! pgrep -f 'harbor run' >/dev/null || die "un harbor run tourne déjà"
out=$WORK/$job
mkdir -p "$out" "$WORK/jobs"
# Le contrat effectif du job : une reprise qui en change un terme (paramètre, binaire, tâches) mélangerait
# des essais non comparables, elle est refusée.
contract=$(printf '%s\n' "DATASET=$DATASET" "MODEL=$MODEL" "MAX_TOOL_CALLS=$MAX_TOOL_CALLS" "LIMIT_MIN=$LIMIT_MIN" \
  "TASK_SECONDS=$TASK_SECONDS" "CACHE=$CACHE" "K=$K" "SETUP=${SETUP:-5}" "TERMORCH_COMMIT=$TERMORCH_COMMIT" \
  "CLAUDE_VERSION=$claude_version" "LEAN_SHA256=$(sha256sum < "$LEAN_BIN/leanharness" | cut -d' ' -f1)" \
  "TASKS=${tasks[*]}")
if [ -f "$out/contract.txt" ]; then
  if [ "$(cat "$out/contract.txt")" != "$contract" ]; then
    diff "$out/contract.txt" - <<< "$contract" >&2 || true
    die "le contrat du job $job a changé (ci-dessus) : relancer avec les mêmes paramètres ou un autre nom de job"
  fi
elif [ -e "$WORK/jobs/$job-leanharness" ]; then
  die "le job $job a des essais sans contrat enregistré : choisir un autre nom de job"
else
  printf '%s\n' "$contract" > "$out/contract.txt"
fi
# Rien d'ambiant ne choisit le modèle, l'effort ou un autre identifiant (une session Claude Code exporte
# CLAUDE_EFFORT) : seule la clé API reste, pour le relais.
for name in $(env | grep -E '^(CLAUDE|ANTHROPIC_)[A-Z0-9_]*=' | cut -d= -f1); do
  [ "$name" = ANTHROPIC_API_KEY ] || unset "$name"
done
export ANTHROPIC_API_KEY

# Le relais garde la clé sur l'hôte ; le conteneur de leanharness ne reçoit qu'un jeton aléatoire, valable
# le temps de ce lancement. Il écoute sur toutes les interfaces (le conteneur l'atteint par la passerelle
# de son réseau Docker) : sans le jeton, il refuse tout.
relay_token=$(od -An -tx1 -N24 /dev/urandom | tr -d ' \n')
start_relay() {
  LEANHARNESS_RELAY_TOKEN=$relay_token python3 -I "$here/key_relay.py" "0.0.0.0:$RELAY_PORT" > "$out/relay.log" 2>&1 &
  relay_pid=$!
  trap 'kill "$relay_pid" 2>/dev/null' EXIT
  for _ in $(seq 50); do
    grep -q '^listening' "$out/relay.log" && return
    kill -0 "$relay_pid" 2>/dev/null || die "relais de clé arrêté au démarrage (voir $out/relay.log)"
    sleep 0.1
  done
  die "relais de clé muet après 5 s (voir $out/relay.log)"
}

# Les deux bras l'un après l'autre, sur la même machine ; l'échec d'un essai n'arrête pas le banc.
# Relancer le même job reprend où il s'est arrêté : un bras dont le job Harbor existe n'est pas rejoué
# (supprimer $WORK/jobs/<job>-<bras> pour le rejouer), seulement collecté.
# Le bras termorcharness n'est jamais lancé ici : son adaptateur épinglé passe la clé dans le conteneur
# (AGENTS.md : aucun secret dans le sandbox). Seul un job déjà présent est collecté.
for arm in leanharness termorcharness; do
  if [ -d "$WORK/jobs/$job-$arm" ]; then
    say "$job : $arm déjà joué, collecte seule"
  elif [ "$arm" = termorcharness ]; then
    die "termorcharness : bras bloqué, son adaptateur épinglé ($TERMORCH_COMMIT) mettrait la clé dans le conteneur ; placer un job Harbor de ce bras joué sans clé dans le conteneur en $WORK/jobs/$job-termorcharness puis relancer « bench/compare.sh $job » (voir bench/README.md, Secrets)"
  else
    say "$job : $arm sur ${#tasks[@]} tâches"
    start_relay
    # Harbor ne voit pas la clé pour ce bras, seulement le jeton du relais.
    (
      unset ANTHROPIC_API_KEY
      export LEANHARNESS_RELAY_TOKEN=$relay_token
      PYTHONPATH=$here "${shared[@]}" "${lean[@]}" > "$out/$arm.log" 2>&1
    ) || say "$arm : harbor a fini en erreur (voir $out/$arm.log)"
  fi
  # Un job termorcharness joué à part doit suivre le contrat : même modèle, mêmes limites, même Claude Code,
  # aucun autre réglage de l'adaptateur (effort, flags...), un essai par tâche, mêmes tâches que leanharness.
  if [ "$arm" = termorcharness ]; then
    python3 -I "$here/bench_results.py" check "$WORK/jobs/$job-$arm" "$WORK/jobs/$job-leanharness" \
      agent.name=termorcharness_agent:TermorcharnessAgent "agent.model_name=anthropic/$MODEL" \
      agent.kwargs.engine=claude agent.kwargs.claude_auth=api-key "agent.kwargs.max_tool_calls=$MAX_TOOL_CALLS" \
      "agent.kwargs.turn_timeout=$((LIMIT_MIN * 60))" "agent.kwargs.claude_version=$claude_version" \
      "agent_timeout_multiplier=$multiplier" "agent_setup_timeout_multiplier=${SETUP:-5}" \
      || die "termorcharness : le job $WORK/jobs/$job-$arm ne suit pas le contrat (ci-dessus)"
  fi
  python3 -I "$here/bench_results.py" collect "$arm" "$WORK/jobs/$job-$arm" > "$out/$arm.jsonl" \
    || die "$arm : collecte en erreur ; corriger la cause puis relancer « bench/compare.sh $job » (ne rien supprimer : les essais joués sont gardés)"
  # Un bras interrompu (Harbor arrêté, autre ONLY) a un job incomplet : ne pas rapporter sur des trous.
  absent=()
  for task in "${tasks[@]}"; do
    grep -qF "\"task_id\": \"$task\"" "$out/$arm.jsonl" || absent+=("$task")
  done
  extra=()
  while read -r task; do
    [[ " ${tasks[*]} " == *" $task "* ]] || extra+=("$task")
  done < <(grep -o '"task_id": "[^"]*"' "$out/$arm.jsonl" | cut -d'"' -f4)
  [ ${#extra[@]} -eq 0 ] || die "$arm : essais hors des tâches du job (${extra[*]}) dans $WORK/jobs/$job-$arm"
  [ ${#absent[@]} -eq 0 ] || die "$arm : ${#absent[@]} tâche(s) sans essai (${absent[*]}) ; supprimer $WORK/jobs/$job-$arm puis relancer « bench/compare.sh $job » pour rejouer ce bras"
done
python3 -I "$here/bench_results.py" report "$out/termorcharness.jsonl" "$out/leanharness.jsonl" > "$out/rapport.md" \
  || die "rapport impossible (voir les lignes ci-dessus) ; relancer « bench/compare.sh $job » reprend sans rejouer"
say "rapport : $out/rapport.md"
