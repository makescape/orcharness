#!/usr/bin/env bash
# Banc de comparaison leanharness / termorcharness sur Terminal-Bench (PRD 04, PRD 05).
#
#   bench/compare.sh --dry-run [job]  contrat, tâches, prérequis et les trois commandes Harbor ; ne lance rien
#   bench/compare.sh [job]            les trois bras sur l'abonnement Claude (OAuth), collecte, rapport
#
# Bras : leanharness (témoin minimal), termorcharness (réglages produit, TERMORCH_FLAGS) et
# termorcharness-verify (le même, plus la revue et la boucle d'objectif : VERIFY_FLAGS, VERIFY_REVIEW,
# GOAL_MINUTES). Le rapport applique la règle de sortie (EXIT_POINTS) au troisième face au deuxième.
#
# Contrat commun (modèle, limites, cache, corpus, authentification, version de Claude Code) : bench/contract.env ;
# tâches : bench/subset.txt.
# Environnement : CLAUDE_CODE_OAUTH_TOKEN (jeton `claude setup-token`, un seul compte pour les trois bras, jamais
# affiché ni passé à un conteneur), LEAN_BIN (dossier du binaire `leanharness` de l'hôte), TERMORCH_TBENCH (dossier
# tbench/ de termorcharness au commit épinglé), TERMORCH_BIN (dossier du binaire Linux `termorcharness` et des
# ponts Agent SDK pour les conteneurs), RELAY_PORT (relais OAuth des bras termorcharness, 8788 par défaut, 0 : un
# port libre), N (tâches en
# parallèle, 4 par défaut), ONLY (tâches du sous-ensemble à jouer seules, séparées par des espaces), SETUP
# (multiplicateur du temps d'installation, 5 par défaut), TBENCH (~/lab/sandbox/codeharness-tbench), WORK
# (.work/bench du dépôt), LEANHARNESS_CLAUDE (le `claude` de l'hôte, sinon celui du PATH).
# Lit le corpus de TBENCH sans jamais y écrire : jobs, journaux et rapport vont dans WORK.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(dirname "$here")
# shellcheck source=contract.env
. "$here/contract.env"
# A copy that is never exported: an inherited, exported CLAUDE_VERSION takes the contract's value
# but stays exported, and the clean-up of CLAUDE* variables below would unset it.
claude_version=$CLAUDE_VERSION

say() { printf '%s %s\n' "$(date '+%H:%M:%S')" "$*"; }
die() { printf 'compare.sh : %s\n' "$1" >&2; exit "${2:-1}"; }

dry=0
if [ "${1:-}" = --dry-run ]; then dry=1; shift; fi
job=${1:-lh-$(date '+%Y%m%d-%H%M')}
case $job in '' | *[!A-Za-z0-9._-]*) die "nom de job : lettres, chiffres, . _ -" 2 ;; esac
TBENCH=${TBENCH:-$HOME/lab/sandbox/codeharness-tbench}
WORK=${WORK:-$repo/.work/bench}
N=${N:-4}
RELAY_PORT=${RELAY_PORT:-8788}
case $N${SETUP:-5}$RELAY_PORT in *[!0-9]*) die "N, SETUP et RELAY_PORT : des entiers" 2 ;; esac
[ "$N" -ge 1 ] || die "N : au moins 1" 2
[ "$CACHE" = on ] || die "CACHE=on seulement : le cache de Claude Code sous termorcharness ne se coupe pas ici" 2
[ "$AUTH" = oauth ] && [ "$LEAN_BACKEND" = claude ] || die "contrat : AUTH=oauth et LEAN_BACKEND=claude seulement" 2
case $GOAL_MINUTES$EXIT_POINTS in '' | *[!0-9]*) die "contrat : GOAL_MINUTES et EXIT_POINTS, des entiers" 2 ;; esac
# La boucle d'objectif ne dure pas plus que l'essai : au-delà, Harbor l'arrête de toute façon.
if [ "$GOAL_MINUTES" -lt 1 ] || [ "$GOAL_MINUTES" -gt "$LIMIT_MIN" ]; then
  die "contrat : GOAL_MINUTES entre 1 et LIMIT_MIN" 2
fi
arms=(leanharness termorcharness termorcharness-verify)

# Le sous-ensemble, dans son ordre ; ONLY n'en garde que certaines tâches.
tasks=()
while read -r task; do
  case $task in '' | '#'*) continue ;; esac
  if [ -z "${ONLY:-}" ] || [[ " $ONLY " == *" $task "* ]]; then tasks+=("$task"); fi
done < "$here/subset.txt"
[ ${#tasks[@]} -gt 0 ] || die "aucune tâche retenue (ONLY=${ONLY:-})" 2

# Claude Code de l'hôte (bras leanharness) : la version du contrat, comme dans les conteneurs de termorcharness.
host_claude=$("${LEANHARNESS_CLAUDE:-claude}" --version 2>/dev/null | awk '{print $1; exit}') || true
missing=()
for task in "${tasks[@]}"; do
  [ -f "$TBENCH/tasks/terminal-bench/$task/task.toml" ] || missing+=("tâche $task absente de $TBENCH/tasks (run3h.sh prepare)")
done
command -v harbor >/dev/null || missing+=("harbor (uv tool install harbor)")
command -v openssl >/dev/null || missing+=("openssl (CA de session du relais OAuth)")
[ -x "${LEAN_BIN:-}/leanharness" ] || missing+=("LEAN_BIN : dossier du binaire leanharness")
[ -f "${TERMORCH_TBENCH:-}/termorcharness_agent.py" ] || missing+=("TERMORCH_TBENCH : tbench/ de termorcharness au commit ${TERMORCH_COMMIT:0:8}")
# Les sources réellement jouées : le commit du contrat, sans modification de tbench/.
termorch_rev=$(git -C "${TERMORCH_TBENCH:-/nonexistent}" rev-parse HEAD 2>/dev/null) || termorch_rev=
termorch_dirty=$(git -C "${TERMORCH_TBENCH:-/nonexistent}" status --porcelain -- . 2>/dev/null) || termorch_dirty=
[ "$termorch_rev" = "$TERMORCH_COMMIT" ] || missing+=("TERMORCH_TBENCH : révision ${termorch_rev:-inconnue}, $TERMORCH_COMMIT attendue")
[ -z "$termorch_dirty" ] || missing+=("TERMORCH_TBENCH : sources modifiées depuis $TERMORCH_COMMIT")
[ -x "${TERMORCH_BIN:-}/termorcharness" ] || missing+=("TERMORCH_BIN : dossier du binaire termorcharness")
# claude.sdk=on : l'adaptateur installe le pont Agent SDK de la libc de l'image, avec son bridge.json.
bridges=()
case ,$TERMORCH_FLAGS,$VERIFY_FLAGS, in
  *,claude.sdk=on,*)
    for libc in gnu musl; do
      bridges+=("termorcharness-claude-sdk-x86_64-unknown-linux-$libc" "termorcharness-claude-sdk-x86_64-unknown-linux-$libc.bridge.json")
    done ;;
esac
for name in "${bridges[@]}"; do
  [ -f "${TERMORCH_BIN:-}/$name" ] || missing+=("TERMORCH_BIN : $name (pont Agent SDK, voir bench/README.md)")
done
[ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] || missing+=("CLAUDE_CODE_OAUTH_TOKEN (claude setup-token)")
[ "$host_claude" = "$claude_version" ] || missing+=("Claude Code ${host_claude:-absent} sur l'hôte, $claude_version attendu")

# Mêmes paramètres pour les trois bras : un seul tableau, puis ce qui est propre à chaque adaptateur.
multiplier=$(awk -v l="$LIMIT_MIN" -v t="$TASK_SECONDS" 'BEGIN { printf "%.4f", l * 60 / t }')
filters=()
for task in "${tasks[@]}"; do filters+=(-i "terminal-bench/$task"); done
shared=(harbor run -y -q -d "$DATASET" "${filters[@]}" -m "anthropic/$MODEL" -k "$K" -n "$N"
  --agent-timeout-multiplier "$multiplier" --agent-setup-timeout-multiplier "${SETUP:-5}" -o "$WORK/jobs")
# Ce qui sépare les deux bras termorcharness : leurs seuls réglages d'adaptateur, aussi vérifiés après coup.
termorch_settings() {
  case $1 in
    termorcharness) settings=(--ak "flags=$TERMORCH_FLAGS") ;;
    termorcharness-verify) settings=(--ak "flags=$VERIFY_FLAGS" --ak "review=$VERIFY_REVIEW"
      --ak "goal_minutes=$GOAL_MINUTES") ;;
  esac
}
# termorch_args <bras> <port du relais> [nom du job]
termorch_args() {
  termorch_settings "$1"
  termorch=(-a termorch_oauth_agent:TermorchOauthAgent --ak engine=claude --ak claude_auth=oauth
    --ak "claude_version=$claude_version" --ak "max_tool_calls=$MAX_TOOL_CALLS" --ak "turn_timeout=$((LIMIT_MIN * 60))"
    "${settings[@]}" --ak "bin_dir=${TERMORCH_BIN:-}" --ak "relay=$2" --job-name "${3:-$job-$1}")
}
lean=(-a leanharness_agent:LeanharnessAgent --ak "bin_dir=${LEAN_BIN:-}" --ak "max_tool_calls=$MAX_TOOL_CALLS"
  --ak "cache=$CACHE" --job-name "$job-leanharness")

if [ "$dry" = 1 ]; then
  echo "contrat   : $MODEL, $MAX_TOOL_CALLS appels d'outil, $LIMIT_MIN min par tâche (multiplicateur $multiplier), cache $CACHE, k=$K"
  echo "corpus    : $DATASET, ${#tasks[@]} tâches, $N à la fois, bras ${arms[*]}"
  echo "auth      : $AUTH pour les trois bras, Claude Code $claude_version (hôte : ${host_claude:-absent}) ; jeton $([ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ] && echo défini || echo absent)"
  echo "leanharness : backend $LEAN_BACKEND sur l'hôte, bash dans le conteneur de la tâche (--sandbox docker:<conteneur>)"
  echo "termorch  : commit $TERMORCH_COMMIT, Claude Code dans le conteneur avec un jeton factice, relais OAuth de l'hôte port $RELAY_PORT, validé par une sonde sur ${tasks[0]} avant chaque bras"
  echo "termorcharness : flags $TERMORCH_FLAGS"
  echo "termorcharness-verify : flags $VERIFY_FLAGS, revue $VERIFY_REVIEW, objectif $GOAL_MINUTES min"
  echo "règle     : termorcharness-verify retenu s'il dépasse termorcharness d'au moins $EXIT_POINTS points de réussite"
  printf 'PYTHONPATH=%q ' "$here"; printf '%q ' "${shared[@]}" "${lean[@]}"; echo
  for arm in termorcharness termorcharness-verify; do
    termorch_args "$arm" "$RELAY_PORT"
    printf 'PYTHONPATH=%q ' "$here:${TERMORCH_TBENCH:-<tbench/ de termorcharness>}"; printf '%q ' "${shared[@]}" "${termorch[@]}"; echo
  done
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
# Les ponts Agent SDK envoyés dans les conteneurs font partie de ce qui joue : leurs empreintes aussi.
bridge_sums=()
for name in "${bridges[@]}"; do
  bridge_sums+=("SHA256 $name=$(sha256sum < "$TERMORCH_BIN/$name" | cut -d' ' -f1)")
done
contract=$(printf '%s\n' "DATASET=$DATASET" "MODEL=$MODEL" "MAX_TOOL_CALLS=$MAX_TOOL_CALLS" "LIMIT_MIN=$LIMIT_MIN" \
  "TASK_SECONDS=$TASK_SECONDS" "CACHE=$CACHE" "K=$K" "SETUP=${SETUP:-5}" "TERMORCH_COMMIT=$TERMORCH_COMMIT" \
  "AUTH=$AUTH" "LEAN_BACKEND=$LEAN_BACKEND" "CLAUDE_VERSION=$claude_version" \
  "TERMORCH_FLAGS=$TERMORCH_FLAGS" "VERIFY_FLAGS=$VERIFY_FLAGS" "VERIFY_REVIEW=$VERIFY_REVIEW" \
  "GOAL_MINUTES=$GOAL_MINUTES" "LEAN_SHA256=$(sha256sum < "$LEAN_BIN/leanharness" | cut -d' ' -f1)" \
  "TERMORCH_SHA256=$(sha256sum < "$TERMORCH_BIN/termorcharness" | cut -d' ' -f1)" \
  ${bridge_sums[@]+"${bridge_sums[@]}"} "TASKS=${tasks[*]}")
if [ -f "$out/contract.txt" ]; then
  if [ "$(cat "$out/contract.txt")" != "$contract" ]; then
    diff "$out/contract.txt" - <<< "$contract" >&2 || true
    die "le contrat du job $job a changé (ci-dessus) : relancer avec les mêmes paramètres ou un autre nom de job"
  fi
elif [ -e "$WORK/jobs/$job-leanharness" ] || [ -e "$WORK/jobs/$job-termorcharness" ] \
  || [ -e "$WORK/jobs/$job-termorcharness-verify" ]; then
  # Rien ne dit quels binaires ont joué ces essais : les inscrire sous les empreintes actuelles serait faux.
  die "le job $job a des essais sans contrat enregistré : choisir un autre nom de job"
else
  printf '%s\n' "$contract" > "$out/contract.txt"
fi
# Le jeton quitte l'environnement : Harbor transmet le sien à `docker compose`, où le fichier compose d'une
# tâche pourrait l'interpoler dans le conteneur. Il reste dans une variable non exportée de ce script, et,
# le temps du bras leanharness seulement, dans un fichier 0600 d'un dossier privé (0700) que seul
# l'adaptateur de leanharness lit (LEANHARNESS_TOKEN_FILE). Ce dossier est pris hors du dépôt et des
# résultats ($XDG_RUNTIME_DIR, un tmpfs propre au compte, sinon $TMPDIR ou /tmp) : ni une archive des
# résultats ni un leanharness qui monte le dépôt ne le voient.
oauth_token=$CLAUDE_CODE_OAUTH_TOKEN
# Un `oauth_token` hérité et exporté le resterait : Harbor et Docker Compose recevraient le vrai jeton.
export -n oauth_token
token_dir=
relay_pid=
cleanup() {
  [ -z "$relay_pid" ] || kill "$relay_pid" 2>/dev/null || true
  [ -z "$token_dir" ] || rm -rf "$token_dir"
}
trap cleanup EXIT
# Rien d'ambiant ne choisit le modèle, l'effort ou une autre identité (une session Claude Code exporte
# CLAUDE_EFFORT), ni ne porte le jeton.
for name in $(env | grep -E '^(CLAUDE|ANTHROPIC_)[A-Z0-9_]*=' | cut -d= -f1); do
  unset "$name"
done

# Le relais garde le vrai jeton sur l'hôte ; les conteneurs de termorcharness reçoivent un jeton factice et
# l'identifiant du proxy, tirés pour ce lancement. Il écoute sur toutes les interfaces (un conteneur l'atteint
# par la passerelle de son réseau Docker) : sans l'identifiant, il ne relaie rien.
hex() { od -An -tx1 -N"$1" /dev/urandom | tr -d ' \n'; }
# Les certificats du relais couvrent tout le bras : des vagues de N essais, chacune comptée au double de
# LIMIT_MIN (installation, vérification), plus un jour. Expirés, ils couperaient les essais suivants.
cert_days=$(( ( (${#tasks[@]} * K + N - 1) / N * LIMIT_MIN * 2 + 1439 ) / 1440 + 1 ))
start_relay() {
  fake_token=sk-ant-oat01-$(hex 32)
  proxy_auth=lh:$(hex 24)
  CLAUDE_CODE_OAUTH_TOKEN=$oauth_token LEANHARNESS_FAKE_TOKEN=$fake_token LEANHARNESS_PROXY_AUTH=$proxy_auth \
    LEANHARNESS_CERT_DAYS=$cert_days \
    python3 -I "$here/oauth_relay.py" "0.0.0.0:$RELAY_PORT" "$out/relay" > "$out/relay.log" 2>&1 &
  relay_pid=$!
  for _ in $(seq 100); do
    relay_port=$(sed -n 's/^listening //p' "$out/relay.log")
    [ -z "$relay_port" ] || return 0
    kill -0 "$relay_pid" 2>/dev/null || die "relais OAuth arrêté au démarrage (voir $out/relay.log)"
    sleep 0.1
  done
  die "relais OAuth muet après 10 s (voir $out/relay.log)"
}

# Les trois bras l'un après l'autre, sur la même machine ; l'échec d'un essai n'arrête pas le banc.
# Relancer le même job reprend où il s'est arrêté : un bras dont le job Harbor existe n'est pas rejoué
# (supprimer $WORK/jobs/<job>-<bras> pour le rejouer), seulement collecté.
for arm in "${arms[@]}"; do
  if [ -d "$WORK/jobs/$job-$arm" ]; then
    say "$job : $arm déjà joué, collecte seule"
  elif [ "$arm" = leanharness ]; then
    say "$job : $arm sur ${#tasks[@]} tâches"
    # leanharness et son `claude` tournent sur l'hôte : l'adaptateur lit le jeton dans son fichier et ne le
    # donne qu'à leanharness.
    token_dir=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/leanharness-token.XXXXXX")
    case $token_dir/ in "$repo"/* | "$WORK"/*) die "dossier du jeton $token_dir dans le dépôt ou les résultats : régler TMPDIR" ;; esac
    (umask 077 && printf '%s' "$oauth_token" > "$token_dir/token")
    LEANHARNESS_TOKEN_FILE=$token_dir/token PYTHONPATH=$here "${shared[@]}" "${lean[@]}" > "$out/$arm.log" 2>&1 \
      || say "$arm : harbor a fini en erreur (voir $out/$arm.log)"
    rm -rf "$token_dir"
    token_dir=
  else
    start_relay
    # Sonde : un essai de la première tâche, hors du job et du rapport. Le Claude Code épinglé doit obtenir
    # une réponse du modèle par le proxy, sa CA et le jeton factice ; sinon l'adaptateur finirait chaque
    # essai sans erreur et une panne d'authentification compterait comme un échec du modèle.
    say "$job : $arm, sonde du relais OAuth sur ${tasks[0]}"
    termorch_args "$arm" "$relay_port" "$job-$arm-sonde-$(date '+%Y%m%d-%H%M%S')"
    (
      # Harbor et l'adaptateur ne voient jamais le vrai jeton pour ce bras.
      export LEANHARNESS_FAKE_TOKEN=$fake_token LEANHARNESS_PROXY_AUTH=$proxy_auth LEANHARNESS_RELAY_CA=$out/relay/ca.pem
      PYTHONPATH=$here:$TERMORCH_TBENCH harbor run -y -q -d "$DATASET" -i "terminal-bench/${tasks[0]}" \
        -m "anthropic/$MODEL" -k 1 -n 1 --agent-timeout-multiplier "$multiplier" \
        --agent-setup-timeout-multiplier "${SETUP:-5}" -o "$WORK/sondes" "${termorch[@]}" > "$out/sonde.log" 2>&1
    ) || say "sonde : harbor a fini en erreur (voir $out/sonde.log)"
    grep -qE '^relayed POST /v1/messages 2[0-9][0-9]$' "$out/relay.log" \
      || die "relais OAuth non validé : aucune réponse du modèle relayée pendant la sonde (voir $out/sonde.log et $out/relay.log) ; le bras $arm n'est pas lancé"
    say "$job : $arm sur ${#tasks[@]} tâches"
    termorch_args "$arm" "$relay_port"
    (
      export LEANHARNESS_FAKE_TOKEN=$fake_token LEANHARNESS_PROXY_AUTH=$proxy_auth LEANHARNESS_RELAY_CA=$out/relay/ca.pem
      PYTHONPATH=$here:$TERMORCH_TBENCH "${shared[@]}" "${termorch[@]}" > "$out/$arm.log" 2>&1
    ) || say "$arm : harbor a fini en erreur (voir $out/$arm.log)"
    kill "$relay_pid" 2>/dev/null || true
    relay_pid=
  fi
  # Un job termorcharness doit suivre le contrat : même modèle, mêmes limites, même Claude Code, OAuth par le
  # relais, les réglages de son bras et aucun autre (effort...), un essai par tâche, mêmes tâches que leanharness.
  if [ "$arm" != leanharness ]; then
    termorch_settings "$arm"
    expected=()
    for setting in "${settings[@]}"; do
      [ "$setting" = --ak ] || expected+=("agent.kwargs.$setting")
    done
    python3 -I "$here/bench_results.py" check "$WORK/jobs/$job-$arm" "$WORK/jobs/$job-leanharness" \
      agent.name=termorch_oauth_agent:TermorchOauthAgent "agent.model_name=anthropic/$MODEL" \
      agent.kwargs.engine=claude "agent.kwargs.claude_auth=$AUTH" "agent.kwargs.max_tool_calls=$MAX_TOOL_CALLS" \
      "agent.kwargs.turn_timeout=$((LIMIT_MIN * 60))" "agent.kwargs.claude_version=$claude_version" \
      "${expected[@]}" "agent_timeout_multiplier=$multiplier" "agent_setup_timeout_multiplier=${SETUP:-5}" \
      || die "$arm : le job $WORK/jobs/$job-$arm ne suit pas le contrat (ci-dessus)"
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
python3 -I "$here/bench_results.py" report --exit-points "$EXIT_POINTS" "$out/termorcharness.jsonl" \
  "$out/termorcharness-verify.jsonl" "$out/leanharness.jsonl" > "$out/rapport.md" \
  || die "rapport impossible (voir les lignes ci-dessus) ; relancer « bench/compare.sh $job » reprend sans rejouer"
say "rapport : $out/rapport.md"
