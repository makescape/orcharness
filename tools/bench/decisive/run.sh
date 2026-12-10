#!/usr/bin/env bash
# Decisive benchmark launcher (protocol: tools/bench/decisive/README.md, parameters: tools/bench/decisive/protocol.json).
# Wraps tbench/temoin.sh (codex@natif on Harbor), tbench/temoin-claude.sh (claude@natif on Harbor),
# tbench/wave.sh (codex@orcharness and claude@orcharness on Harbor; with FLAGS and REVIEW from the protocol for the H3
# review and context arms) and `orcharness-kernel bench` (security guard). With
# --dry-run it prints every command and the estimate and runs no model, no Harbor job, no bench and no container
# (only `--version` of the programs found).
#
#   tools/bench/decisive/run.sh --dry-run [--phase P] [--campaign DIR]
#   tools/bench/decisive/run.sh --phase P [--campaign DIR] [--yes]
#   tools/bench/decisive/run.sh --dry-run --phase tbench --codex-baseline
# --codex-baseline selects only the external Codex native and orcharness control arms.
#
# Phases: guard (orcharness-kernel bench, macOS Seatbelt), pilot (one attempt of 3 seeded tasks per corpus and
# runnable arm, never analysed), tbench, modif (Harbor + Docker), pilot-workers and workers (paired worktree
# arms only, on native Linux x86-64 Docker), analyze, all (guard tbench modif analyze).
# Without --campaign a new directory is created under ${DECISIVE_HOME:-$HOME/orcharness-decisive}; an existing
# campaign is resumed only with --campaign and only if its fingerprint (protocol, scripts, commit, working
# tree, binaries, host) still matches. Finished jobs are skipped; an interrupted Harbor job is continued under
# a new job name (<job>-c1, -c2) on its tasks without a reward. Nothing is ever overwritten.
#
# Environment: ORCHARNESS_KERNEL_BIN (host orcharness, default target/release/orcharness-kernel), TB_BIN_DIR (Linux
# binaries for tbench/orcharness_kernel_agent.py, default poc-testing-tmp/tbench/bin), TB_TASKS and MODIF_TASKS (task
# directories downloaded by Harbor), MODIF_METADATA (SWE-bench Verified JSONL), ORCHARNESS_KERNEL_CLAUDE and ORCHARNESS_KERNEL_CODEX
# (the engine programs; default: what `orcharness-kernel programs` says orcharness would run),
# ANTHROPIC_API_KEY or CLAUDE_CODE_OAUTH_TOKEN, CLAUDE_FORCE_OAUTH (the Claude Harbor arms: one credential kind,
# README G1; never printed; neither: unavailable), DECISIVE_PROBE_IMAGE (image that prints the Linux Codex version, default
# debian:stable-slim), DECISIVE_ALLOW_DIRTY=1 (accept uncommitted changes; recorded in the fingerprint).
#
# Engine versions are not pinned: the versions found at the campaign's start are recorded in
# <campaign>/versions.json and every later job and every resume compares them; both arms of a provider run the
# same program (host: ORCHARNESS_KERNEL_CLAUDE/ORCHARNESS_KERNEL_CODEX exported; Harbor: the recorded version installed on both sides).
#
# Exit codes: 0 done, 2 invalid or incomplete run (never a score), 3 protocol mismatch or engine version changed
# since the campaign's start, 4 missing prerequisite or campaign declined.
set -euo pipefail

DIR=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$DIR/../../.." && pwd)
PROTOCOL="$DIR/protocol.json"
SELF="$DIR/run.sh"

MODE=run
PHASE=""
CAMPAIGN=""
YES=0
CODEX_BASELINE=0
while [[ $# -gt 0 ]]; do
  case $1 in
    --dry-run) MODE=dry ;;
    --yes) YES=1 ;;
    --codex-baseline) CODEX_BASELINE=1 ;;
    --phase)
      [[ $# -ge 2 ]] || { echo "--phase attend une phase" >&2; exit 4; }
      PHASE=$2; shift ;;
    --campaign)
      [[ $# -ge 2 ]] || { echo "--campaign attend un dossier" >&2; exit 4; }
      CAMPAIGN=$2; shift ;;
    -h | --help) sed -n '2,34p' "$0"; exit 0 ;;
    *) echo "option inconnue : $1 (voir --help)" >&2; exit 4 ;;
  esac
  shift
done
if [[ -z $PHASE ]]; then
  [[ $MODE == dry ]] && PHASE=all || { echo "--phase est obligatoire hors --dry-run" >&2; exit 4; }
fi
case $PHASE in
  guard | pilot | tbench | modif | workers | pilot-workers | analyze) PHASES=$PHASE ;;
  all) PHASES="guard tbench modif analyze" ;;
  *) echo "phase inconnue : $PHASE (guard, pilot, tbench, modif, workers, pilot-workers, analyze, all)" >&2; exit 4 ;;
esac

if [[ $CODEX_BASELINE == 1 && ! $PHASE =~ ^(tbench|modif|pilot|analyze)$ ]]; then
  echo "--codex-baseline requiert tbench, modif, pilot ou analyze" >&2
  exit 4
fi

py() { python3 -I -B "$DIR/decisive.py" "$@"; }
p() { py get "$PROTOCOL" "$1"; }
title() { printf '\n== %s ==\n' "$*"; }
fail() { local code=$1; shift; printf 'erreur : %s\n' "$*" >&2; exit "$code"; }
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi | awk '{print $1}'; }
has_phase() { [[ " $PHASES " == *" $1 "* ]]; }
harbor_phases() { has_phase pilot || has_phase tbench || has_phase modif || has_phase workers || has_phase pilot-workers; }

# A failed prerequisite stops a real run at once; a dry run collects them and reports them all at the end.
BLOCKERS=()
WORST=0
need() {
  local code=$1; shift
  [[ $MODE == dry ]] || fail "$code" "$*"
  BLOCKERS+=("$*")
  # A version or protocol mismatch (3) outranks a missing prerequisite (4).
  if [[ $code -eq 3 || $WORST -eq 0 ]]; then WORST=$code; fi
  return 0
}

py check-protocol "$PROTOCOL" || fail 3 "protocol.json incohérent"

SDK_VERSION=$(p versions.claudeAgentSdk)
HARBOR_VERSION=$(p versions.harbor)
CODEX_MODEL=$(p models.codex.model)
CODEX_EFFORT=$(p models.codex.effort)
CLAUDE_MODEL=$(p models.claude.model)
CLAUDE_EFFORT=$(p models.claude.effort)
N=$(p harbor.concurrency)
ORCHARNESS_KERNEL_BIN=${ORCHARNESS_KERNEL_BIN:-$ROOT/target/release/orcharness-kernel}
TB_BIN_DIR=${TB_BIN_DIR:-$ROOT/poc-testing-tmp/tbench/bin}
TB_CODEX=codex-x86_64-unknown-linux-musl
PROBE_IMAGE=${DECISIVE_PROBE_IMAGE:-debian:stable-slim}

title "Versions épinglées (protocole contre sources)"
pin() { # label, protocol value, value read in the sources
  if [[ "$2" == "$3" ]]; then echo "  ✓ $1 $2"; else need 3 "$1 : protocole $2, sources ${3:-introuvable}"; fi
}
pin "Agent SDK" "$SDK_VERSION" "$(sed -n 's/.*"@anthropic-ai\/claude-agent-sdk": "\(.*\)".*/\1/p' "$ROOT/kernel/claude-sdk/package.json")"
# The scripts carry the model and effort themselves: they must match the protocol. The engine versions come
# from the campaign's record (CODEX_VERSION, CLAUDE_VERSION), never from a script.
for needle in "-m openai/$CODEX_MODEL " "--ak effort=$CODEX_EFFORT "; do
  grep -qF -- "$needle" "$ROOT/tbench/wave.sh" && echo "  ✓ wave.sh : $needle" || need 3 "tbench/wave.sh ne contient pas « $needle »"
done
for needle in "-m openai/$CODEX_MODEL " "--ak reasoning_effort=$CODEX_EFFORT " '--ak "version=${CODEX_VERSION'; do
  grep -qF -- "$needle" "$ROOT/tbench/temoin.sh" && echo "  ✓ temoin.sh : $needle" || need 3 "tbench/temoin.sh ne contient pas « $needle »"
done
for needle in '--ak "version=$CLAUDE_VERSION"' "CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1"; do
  grep -qF -- "$needle" "$ROOT/tbench/temoin-claude.sh" && echo "  ✓ temoin-claude.sh : $needle" \
    || need 3 "tbench/temoin-claude.sh ne contient pas « $needle »"
done

# ---------------------------------------------------------------- engine programs (latest installed, recorded)

# What orcharness would start, asked of orcharness itself (`orcharness-kernel programs --json`, the owners of the
# choice: claude::default_program, choose_program for Codex), never looked up again here: the version
# recorded is by construction the one that runs. Exported below so that both arms of a provider in the
# guard run this very program. Re-asked before every job (Claude Code updates itself).
PROGRAMS_FILE=$(mktemp "${TMPDIR:-/tmp}/decisive-programs.XXXXXX")
trap 'rm -f "$PROGRAMS_FILE"' EXIT
probe_programs() { # fills CLAUDE_BIN, CLAUDE_FOUND, CODEX_BIN, CODEX_FOUND; `absent` when unknown
  CLAUDE_BIN="" CODEX_BIN="" CLAUDE_FOUND=absent CODEX_FOUND=absent
  [[ -x $ORCHARNESS_KERNEL_BIN ]] && "$ORCHARNESS_KERNEL_BIN" programs --json >"$PROGRAMS_FILE" 2>/dev/null || return 1
  CLAUDE_BIN=$(py get "$PROGRAMS_FILE" claude.path)
  CODEX_BIN=$(py get "$PROGRAMS_FILE" codex.path)
  CLAUDE_FOUND=$(py get "$PROGRAMS_FILE" claude.version)
  CODEX_FOUND=$(py get "$PROGRAMS_FILE" codex.version)
  CLAUDE_FOUND=${CLAUDE_FOUND:-absent} CODEX_FOUND=${CODEX_FOUND:-absent}
}
probe_programs || need 4 "orcharness-kernel programs indisponible ($ORCHARNESS_KERNEL_BIN) : cargo build --release --locked --bin orcharness ; il dit quels programmes les moteurs lancent"
# orcharness mode runs the Codex its contract test validated (CODEX_VERSION of release.rs) or, unchecked, a newer one;
# never an older one (orcharness_kernel_core::engine_program, through orcharness_kernel_engine_codex::choose_program in the CLI): the
# guard's arms start the program found here, the Harbor arms the Linux release of TB_BIN_DIR.
CODEX_VALIDATED=$(sed -n 's/.*CODEX_VERSION: &str = "\(.*\)";/\1/p' "$ROOT/kernel/engine-codex/src/release.rs")
codex_runs() { # version: x.y.z, not older than CODEX_VALIDATED
  local IFS=. i v w
  [[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $CODEX_VALIDATED =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
  read -r -a v <<<"$1"
  read -r -a w <<<"$CODEX_VALIDATED"
  for i in 0 1 2; do
    ((10#${v[i]} > 10#${w[i]})) && return 0
    ((10#${v[i]} < 10#${w[i]})) && return 1
  done
  return 0
}
codex_note() { # version: what orcharness says of it
  if [[ $1 == "$CODEX_VALIDATED" ]]; then echo " · vérifiée par le test de contrat"
  elif codex_runs "$1"; then echo " · non vérifiée (validée : $CODEX_VALIDATED) : codex@orcharness la fait tourner sans garantie"
  fi
}
PROBE_LINUX_CODEX=(docker run --rm --network none --platform linux/amd64 -v "$TB_BIN_DIR:/b:ro"
  --entrypoint "/b/$TB_CODEX" "$PROBE_IMAGE" --version)
title "Programmes des moteurs (les derniers installés, enregistrés au début de la campagne)"
echo "  Claude Code : ${CLAUDE_BIN:-introuvable} → $CLAUDE_FOUND (les deux bras Claude ; Harbor installe cette version)"
echo "  Codex       : ${CODEX_BIN:-introuvable} → $CODEX_FOUND$(codex_note "$CODEX_FOUND") (codex@orcharness et codex@natif du garde-fou)"
echo "  Codex Linux : $TB_BIN_DIR/$TB_CODEX (version lue au début de la campagne, par :$(printf ' %q' "${PROBE_LINUX_CODEX[@]}"))"
if has_phase guard && [[ $CODEX_FOUND != absent ]] && ! codex_runs "$CODEX_FOUND"; then
  need 3 "Codex $CODEX_FOUND trouvé, plus ancien que la $CODEX_VALIDATED que codex@orcharness fait tourner au minimum (kernel/engine-codex/src/release.rs, choose_program) : mettre Codex à jour, ou ORCHARNESS_KERNEL_CODEX vers un Codex $CODEX_VALIDATED ou plus récent"
fi
# The Claude Harbor arms authenticate with ONE credential kind, the same for both (README, G1): CLAUDE_FORCE_OAUTH=1
# chooses oauth (CLAUDE_CODE_OAUTH_TOKEN, made by the operator with `claude setup-token`), CLAUDE_FORCE_OAUTH=0 chooses
# api-key (ANTHROPIC_API_KEY); unset, the only one exported; both without the switch are refused. Only the kind is
# printed and recorded (versions.json, claudeAuth); a value is never printed.
CLAUDE_AUTH=absent
CLAUDE_UNAVAILABLE=""
if [[ $CODEX_BASELINE == 1 ]]; then
  CLAUDE_UNAVAILABLE="hors périmètre du contrôle Codex"
else
case $(printf '%s' "${CLAUDE_FORCE_OAUTH:-}" | tr '[:upper:]' '[:lower:]') in
  1 | true | yes | on) CLAUDE_AUTH=oauth ;;
  0 | false | no | off) CLAUDE_AUTH=api-key ;;
  "")
    if [[ -n ${ANTHROPIC_API_KEY:-} && -n ${CLAUDE_CODE_OAUTH_TOKEN:-} ]]; then
      CLAUDE_UNAVAILABLE="deux identifiants exportés"
      need 4 "ANTHROPIC_API_KEY et CLAUDE_CODE_OAUTH_TOKEN exportées toutes les deux : choisir avec CLAUDE_FORCE_OAUTH=1 (abonnement) ou CLAUDE_FORCE_OAUTH=0 (clé d'API)"
    elif [[ -n ${CLAUDE_CODE_OAUTH_TOKEN:-} ]]; then
      CLAUDE_AUTH=oauth
    elif [[ -n ${ANTHROPIC_API_KEY:-} ]]; then
      CLAUDE_AUTH=api-key
    else
      CLAUDE_UNAVAILABLE="ni ANTHROPIC_API_KEY ni CLAUDE_CODE_OAUTH_TOKEN exportée"
    fi ;;
  *) CLAUDE_UNAVAILABLE="CLAUDE_FORCE_OAUTH illisible"; need 4 "CLAUDE_FORCE_OAUTH illisible : 1 (abonnement) ou 0 (clé d'API)" ;;
esac
case $CLAUDE_AUTH in
  oauth)
    if [[ -z ${CLAUDE_CODE_OAUTH_TOKEN:-} ]]; then
      CLAUDE_UNAVAILABLE="CLAUDE_CODE_OAUTH_TOKEN absente"
      need 4 "CLAUDE_FORCE_OAUTH=1 sans CLAUDE_CODE_OAUTH_TOKEN : lancer soi-même claude setup-token et exporter le jeton"
    elif [[ $CLAUDE_CODE_OAUTH_TOKEN != sk-ant-oat* ]]; then
      CLAUDE_UNAVAILABLE="CLAUDE_CODE_OAUTH_TOKEN illisible"
      need 4 "CLAUDE_CODE_OAUTH_TOKEN ne contient pas un jeton de claude setup-token (sk-ant-oat…)"
    fi ;;
  api-key)
    if [[ -z ${ANTHROPIC_API_KEY:-} ]]; then
      CLAUDE_UNAVAILABLE="ANTHROPIC_API_KEY absente"
      need 4 "CLAUDE_FORCE_OAUTH=0 sans ANTHROPIC_API_KEY : exporter la clé d'API, ou retirer CLAUDE_FORCE_OAUTH"
    elif [[ $ANTHROPIC_API_KEY == sk-ant-oat* ]]; then
      CLAUDE_UNAVAILABLE="ANTHROPIC_API_KEY illisible"
      need 4 "ANTHROPIC_API_KEY contient un jeton OAuth : l'exporter comme CLAUDE_CODE_OAUTH_TOKEN"
    fi ;;
esac
if [[ -z $CLAUDE_UNAVAILABLE && $CLAUDE_FOUND == absent ]]; then
  CLAUDE_UNAVAILABLE="Claude Code introuvable"
fi
case $CLAUDE_AUTH in
  oauth) echo "  identifiant Claude : oauth (CLAUDE_CODE_OAUTH_TOKEN, abonnement de l'opérateur : coûts en équivalent API)" ;;
  api-key) echo "  identifiant Claude : api-key (ANTHROPIC_API_KEY, facturée à l'usage)" ;;
  *) echo "  identifiant Claude : absent" ;;
esac
fi
[[ -z $CLAUDE_UNAVAILABLE ]] && echo "  ✓ bras Claude sur Harbor : les deux avec l'identifiant $CLAUDE_AUTH" \
  || echo "  bras Claude sur Harbor indisponibles : $CLAUDE_UNAVAILABLE (README, G1)"
for option in --yes --repeat --engines --bench-dir --account --data --claude-model --claude-effort --codex-home; do
  grep -q "\"$option\" =>" "$ROOT/kernel/cli/src/bin/orcharness-kernel/cli.rs" || need 3 "option $option absente du CLI (cli.rs)"
done
if [[ -z ${DECISIVE_ALLOW_DIRTY:-} && -n $(git -C "$ROOT" status --porcelain 2>/dev/null) ]]; then
  need 3 "arbre de travail modifié : committer d'abord, ou DECISIVE_ALLOW_DIRTY=1 (consigné dans l'empreinte)"
fi

title "Prérequis des phases ($PHASES)"
if has_phase guard; then
  if [[ -x $ORCHARNESS_KERNEL_BIN ]] && "$ORCHARNESS_KERNEL_BIN" --help 2>/dev/null | grep -q -- '--repeat <n>'; then
    echo "  ✓ orcharness : $ORCHARNESS_KERNEL_BIN"
  else
    need 4 "orcharness introuvable ou sans bench --repeat : $ORCHARNESS_KERNEL_BIN (cargo build --release --locked --bin orcharness)"
  fi
  [[ $CLAUDE_FOUND != absent ]] && echo "  ✓ Claude Code $CLAUDE_FOUND" || need 4 "Claude Code introuvable (ORCHARNESS_KERNEL_CLAUDE)"
  [[ $CODEX_FOUND != absent ]] && echo "  ✓ Codex $CODEX_FOUND" || need 4 "Codex introuvable (ORCHARNESS_KERNEL_CODEX)"
fi
WORKTREE_UNAVAILABLE=""
if harbor_phases; then
  if command -v harbor >/dev/null 2>&1; then
    version=$(harbor --version 2>/dev/null | head -1 || true)
    [[ $version == *"$HARBOR_VERSION"* ]] && echo "  ✓ Harbor $version" || need 3 "Harbor ${version:-?} au lieu de $HARBOR_VERSION"
  else
    need 4 "harbor absent du PATH (uv tool install harbor==$HARBOR_VERSION ; non vérifié ici)"
  fi
  DOCKER_PLATFORM=$(docker info --format '{{.OSType}}/{{.Architecture}}' 2>/dev/null) || need 4 "Docker indisponible"
  echo "  Docker : ${DOCKER_PLATFORM:-indisponible}"
  if [[ $CODEX_BASELINE == 1 && ! $DOCKER_PLATFORM =~ ^linux/(x86_64|amd64)$ ]]; then
    need 4 "le contrôle Codex requiert Docker Linux x86-64 natif (actuel : ${DOCKER_PLATFORM:-indisponible})"
  fi
  for bin in orcharness-kernel codex-x86_64-unknown-linux-musl codex-code-mode-host-x86_64-unknown-linux-musl; do
    [[ -f "$TB_BIN_DIR/$bin" ]] || need 4 "binaire Linux absent : $TB_BIN_DIR/$bin (tbench/orcharness_kernel_agent.py, docstring)"
  done
  [[ -f "$HOME/.codex/auth.json" ]] || need 4 "pas de connexion ChatGPT : ~/.codex/auth.json (lu par orcharness_kernel_agent.py et temoin.sh)"
  if has_phase tbench || has_phase pilot; then
    [[ -d ${TB_TASKS:-} ]] || need 4 "TB_TASKS : dossier des tâches $(p corpora.tbench.dataset) téléchargées par Harbor"
  fi
  if has_phase modif || has_phase pilot || has_phase workers || has_phase pilot-workers; then
    [[ -n $(p corpora.modif.datasetVersion) ]] || need 3 "corpora.modif.datasetVersion non épinglé : l'épingler (harbor datasets list) avant toute passe"
    [[ -d ${MODIF_TASKS:-} ]] || need 4 "MODIF_TASKS : dossier des tâches $(p corpora.modif.dataset) téléchargées par Harbor"
    [[ -f ${MODIF_METADATA:-} ]] || need 4 "MODIF_METADATA : $(p corpora.modif.metadataSource)"
    if [[ $MODE == run ]]; then
      case $DOCKER_PLATFORM in
        linux/x86_64 | linux/amd64)
          if ! docker run --rm --network none --platform linux/amd64 \
            --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
            -e ORCHARNESS_KERNEL_SANDBOX=landlock -v "$TB_BIN_DIR:/b:ro" --entrypoint /b/orcharness \
            "$PROBE_IMAGE" status --data /tmp/orcharness-worktree-probe 2>&1 | grep '^Sandbox  : landlock$'; then
            WORKTREE_UNAVAILABLE="G5 (sandbox Landlock ou namespaces indisponibles sur Docker)"
          fi ;;
        *) WORKTREE_UNAVAILABLE="G5 (Docker Linux x86-64 natif requis, daemon actuel : $DOCKER_PLATFORM)" ;;
      esac
      if [[ -n $WORKTREE_UNAVAILABLE ]] && { has_phase workers || has_phase pilot-workers; }; then
        fail 4 "$WORKTREE_UNAVAILABLE"
      fi
    fi
  fi
fi

# ---------------------------------------------------------------- campaign directory and fingerprint

STAMP=$(date '+%Y-%m-%d_%H-%M-%S')
if [[ $MODE == dry ]]; then
  CAMPAIGN=${CAMPAIGN:-<campagne>}
elif [[ -n $CAMPAIGN ]]; then
  [[ -f "$CAMPAIGN/campaign.lock" ]] || fail 4 "$CAMPAIGN n'est pas une campagne (campaign.lock absent)"
  CAMPAIGN=$(cd "$CAMPAIGN" && pwd)
else
  [[ "$PHASES" != analyze ]] || fail 4 "rien à analyser : --phase analyze --campaign <dossier d'une campagne>"
  base=${DECISIVE_HOME:-$HOME/orcharness-decisive}
  mkdir -p "$base"
  CAMPAIGN="$base/$STAMP"
  # mkdir without -p: an existing campaign is never reused by accident.
  mkdir "$CAMPAIGN" || fail 4 "$CAMPAIGN existe déjà"
  mkdir "$CAMPAIGN/state" "$CAMPAIGN/tasks" "$CAMPAIGN/jobs" "$CAMPAIGN/logs"
fi
JOBS="$CAMPAIGN/jobs"
STATE="$CAMPAIGN/state/jobs.tsv"

fingerprint_common() {
  local f
  for f in "$PROTOCOL" "$DIR/decisive.py" "$SELF" "$ROOT/tbench/wave.sh" "$ROOT/tbench/temoin.sh" \
    "$ROOT/tbench/orcharness_kernel_agent.py" "$ROOT/tbench/worktree_result.py" "$ROOT/tbench/worktrees.compose.yml"; do
    echo "${f#"$ROOT"/} $(sha "$f")"
  done
  echo "codex-baseline $CODEX_BASELINE"
  echo "commit $(git -C "$ROOT" rev-parse HEAD)"
  echo "tree $( { git -C "$ROOT" diff HEAD; git -C "$ROOT" status --porcelain; } | sha)"
}
fingerprint_guard() {
  echo "orcharness $(sha "$ORCHARNESS_KERNEL_BIN")"
  echo "host $(hostname) $(uname -srm)"
}
fingerprint_harbor() {
  local bin
  for bin in orcharness-kernel codex-x86_64-unknown-linux-musl codex-code-mode-host-x86_64-unknown-linux-musl; do
    echo "$bin $(sha "$TB_BIN_DIR/$bin")"
  done
  echo "harbor $(harbor --version 2>/dev/null | head -1)"
  echo "docker $(docker info --format '{{.OSType}}/{{.Architecture}} {{.KernelVersion}}')"
  echo "host $(hostname) $(uname -srm)"
}
# First use writes the lock; every later job compares with it and refuses on any difference.
lock() { # name, fingerprint function
  local file="$CAMPAIGN/state/$1.lock" now
  now=$("$2")
  if [[ -f $file ]]; then
    [[ "$now" == "$(cat "$file")" ]] || {
      diff <(cat "$file") <(echo "$now") >&2 || true
      fail 3 "empreinte $1 changée depuis le début de la campagne : rien n'est lancé"
    }
  else
    echo "$now" >"$file"
  fi
}
if [[ $MODE == run ]]; then
  [[ -f "$CAMPAIGN/campaign.lock" ]] || fingerprint_common >"$CAMPAIGN/campaign.lock"
  [[ "$(fingerprint_common)" == "$(cat "$CAMPAIGN/campaign.lock")" ]] || {
    diff "$CAMPAIGN/campaign.lock" <(fingerprint_common) >&2 || true
    fail 3 "protocole, scripts, commit ou arbre de travail changés depuis le début de la campagne"
  }
fi
# The Claude arms' credential kind is fixed at the campaign's start as well (versions.json, claudeAuth): a campaign
# never mixes a billed API key and a subscription between its Claude jobs. Checked again with the versions below.
if [[ $MODE == run && "$PHASES" != analyze && -f "$CAMPAIGN/versions.json" ]]; then
  recorded_auth=$(py get "$CAMPAIGN/versions.json" programs.claudeAuth 2>/dev/null || echo absent)
  if [[ $recorded_auth != absent && $recorded_auth != "$CLAUDE_AUTH" ]]; then
    fail 3 "identifiant des bras Claude : $recorded_auth au début de la campagne, $CLAUDE_AUTH maintenant : réexporter le même (README, G1), rien n'est lancé"
  fi
fi

# The Linux Codex of the Harbor arms, read once per invocation (its sha256 is in the harbor lock).
LINUX_CODEX=absent
if [[ $MODE == run && -f "$TB_BIN_DIR/$TB_CODEX" ]] && docker info >/dev/null 2>&1; then
  LINUX_CODEX=$("${PROBE_LINUX_CODEX[@]}" 2>/dev/null | grep -Eo '[0-9]+\.[0-9]+\.[0-9]+' | head -1 || true)
  LINUX_CODEX=${LINUX_CODEX:-unreadable}
fi
# Recorded at the campaign's start; any later difference refuses to continue or resume: a version change in the
# middle invalidates the paired comparison. Checked again before every job (Claude Code updates itself).
check_versions() {
  probe_programs || true
  py versions "$CAMPAIGN/versions.json" "claudeCode=$CLAUDE_FOUND" "claudeCodePath=${CLAUDE_BIN:-absent}" "claudeAuth=$CLAUDE_AUTH" \
    "codex=$CODEX_FOUND" "codexPath=${CODEX_BIN:-absent}" "codexLinux=$LINUX_CODEX" \
    "harbor=$(harbor --version 2>/dev/null | head -1 || true)" \
    || fail 3 "version d'un programme changée depuis le début de la campagne ($CAMPAIGN/versions.json) : rien n'est lancé, campagne à recommencer"
}
if [[ $MODE == run ]] && harbor_phases && ! codex_runs "$LINUX_CODEX"; then
  fail 3 "Codex Linux ${LINUX_CODEX} ($TB_BIN_DIR/$TB_CODEX, Docker requis pour la lire) : codex@orcharness fait tourner la $CODEX_VALIDATED ou une plus récente, et codex@natif installera la même"
fi
# Analysis reads what ran: it never probes nor refuses on a version.
if [[ $MODE == run && "$PHASES" != analyze ]]; then
  check_versions
  CLAUDE_VERSION=$(py get "$CAMPAIGN/versions.json" programs.claudeCode)
  CODEX_VERSION=$(py get "$CAMPAIGN/versions.json" programs.codexLinux)
  echo "  versions de la campagne : $CAMPAIGN/versions.json"
  # The guard's arms start exactly the recorded programs.
  export ORCHARNESS_KERNEL_CLAUDE=$CLAUDE_BIN ORCHARNESS_KERNEL_CODEX=$CODEX_BIN
else
  CLAUDE_VERSION="<claudeCode de versions.json>"
  CODEX_VERSION="<codexLinux de versions.json>"
fi

record() { printf '%s\t%s\t%s\t%s\t%s\n' "$@" >>"$STATE"; }
is_done() { [[ -f $STATE ]] && awk -F'\t' -v j="$1" '$4 == j && $5 == "done" {found = 1} END {exit !found}' "$STATE"; }
attempt_seen() { [[ -f $STATE ]] && awk -F'\t' -v j="$1" '$4 == j && $5 == "started" {found = 1} END {exit !found}' "$STATE"; }
attempt_settled() { [[ -f $STATE ]] && awk -F'\t' -v j="$1" '$4 == j && $5 == "started" {open = 1} $4 == j && $5 == "attempt_finished" {open = 0; seen = 1} END {exit !(seen && !open)}' "$STATE"; }

# ---------------------------------------------------------------- task lists

dataset_of() {
  local corpus=${1#pilot-} version
  version=$(p "corpora.$corpus.datasetVersion" 2>/dev/null || true)
  if [[ -n $version ]]; then echo "$(p "corpora.$corpus.dataset")@$version"; else p "corpora.$corpus.dataset"; fi
}
prepare_tasks() { # corpus: writes tasks/<corpus>.txt once, then checks the dataset still yields the same list
  local corpus=$1 file="$CAMPAIGN/tasks/$1.txt" list
  case $corpus in
    tbench) list=$(py tasks-tbench "$PROTOCOL" "$TB_TASKS") || fail 3 "liste Terminal-Bench refusée" ;;
    modif) list=$(py select "$PROTOCOL" "$MODIF_METADATA" "$MODIF_TASKS") || fail 3 "échantillon de modification refusé" ;;
  esac
  if [[ -f $file ]]; then
    [[ "$list" == "$(cat "$file")" ]] || fail 3 "la liste de tâches $corpus a changé depuis le début de la campagne"
  else
    echo "$list" >"$file"
  fi
  echo "  $corpus : $(wc -l <"$file" | tr -d ' ') tâches, $(sha "$file")"
}

# ---------------------------------------------------------------- commands

harbor_command() { # runner corpus job arm: fills CMD (tasks are appended by the caller)
  local runner=$1 corpus=$2 job=$3 arm=$4 base=${2#pilot-}
  local env=(env "DATASET=$(dataset_of "$corpus")" "TASK_PREFIX=$(p "corpora.$base.taskPrefix")" "JOBS=$JOBS" K=1 "N=$N"
    WORKTREE=off WORKERS=off)
  # H3 arms (README, G2): the arm's orcharness-kernel flags and review trigger, from the protocol, for wave.sh
  # (FLAGS, REVIEW); none for the H1 arms, whose command is unchanged.
  local options line listed
  listed=$(py agent-options "$PROTOCOL" "$arm") || fail 3 "options de l'agent du bras $arm illisibles"
  options=()
  while IFS= read -r line; do if [[ -n $line ]]; then options+=("$line"); fi; done <<<"$listed"
  env+=(${options[@]+"${options[@]}"})
  # Same program on both arms of a provider: the version recorded at the campaign's start.
  # One credential kind on both Claude arms (CLAUDE_AUTH, never a value): the scripts drop the other credential.
  # Terminal-Bench runs Claude at its own effort (corpora.tbench.claudeEffort, checked by check-protocol).
  local effort
  effort=$(p "corpora.$base.claudeEffort" 2>/dev/null || echo "$CLAUDE_EFFORT")
  local claude=("CLAUDE_VERSION=$CLAUDE_VERSION" "CLAUDE_MODEL=$CLAUDE_MODEL" "CLAUDE_EFFORT=$effort" "TB_CLAUDE_EFFORT=$effort" "CLAUDE_AUTH=$CLAUDE_AUTH")
  case $runner in
    temoin) CMD=("${env[@]}" "CODEX_VERSION=$CODEX_VERSION" "$ROOT/tbench/temoin.sh" "$job") ;;
    wave) CMD=("${env[@]}" "BIN=$TB_BIN_DIR" "$ROOT/tbench/wave.sh" "$job") ;;
    harbor-claude-code) CMD=("${env[@]}" "${claude[@]}" "$ROOT/tbench/temoin-claude.sh" "$job") ;;
    wave-claude) CMD=("${env[@]}" "${claude[@]}" ENGINE=claude "BIN=$TB_BIN_DIR" "$ROOT/tbench/wave.sh" "$job") ;;
    *) fail 4 "exécuteur $runner non disponible (bras bloqué)" ;;
  esac
  # BENCH.md (historical report, out of the tree since 23/11/2026: `git show 0ec8fec^:BENCH.md`), wave 2: the Mac slept and Harbor lost three tasks per side; keep the machine awake.
  if command -v caffeinate >/dev/null 2>&1; then CMD=(caffeinate -i -s "${CMD[@]}"); fi
}
show() { printf '  $'; printf ' %q' "$@"; printf '%s\n' "${TAIL:-}"; }

INCOMPLETE=0
run_harbor_job() { # corpus arm rep job runner
  local corpus=$1 arm=$2 rep=$3 job=$4 runner=$5 tasks="$CAMPAIGN/tasks/$1.txt"
  local names=() attempt name missing started
  if [[ $MODE == dry ]]; then
    harbor_command "$runner" "$corpus" "$job" "$arm"
    TAIL=" \$(cat $tasks)" show "${CMD[@]}"
    return 0
  fi
  is_done "$job" && { echo "  déjà fait : $job"; return 0; }
  for attempt in 0 1 2; do
    name=$job
    [[ $attempt -gt 0 ]] && name="$job-c$attempt"
    if attempt_seen "$name" && ! attempt_settled "$name"; then
      echo "  ⚠ $name : fin de tentative inconnue ; aucune reprise automatique"
      INCOMPLETE=1
      return 0
    fi
    if attempt_seen "$name" && [[ ! -d "$JOBS/$name" ]]; then
      echo "  ⚠ $name : résultats de tentative absents ; aucune reprise automatique"
      INCOMPLETE=1
      return 0
    fi
    if [[ -d "$JOBS/$name" ]]; then
      if ! attempt_settled "$name"; then
        echo "  ⚠ $name : fin de tentative inconnue ; aucune reprise automatique"
        INCOMPLETE=1
        return 0
      fi
      names+=("$name"); continue
    fi
    if [[ ${#names[@]} -gt 0 ]]; then
      missing=$(py missing --arm "$PROTOCOL" "$arm" "$JOBS" "$tasks" "${names[@]}")
    else
      missing=$(cat "$tasks")
    fi
    [[ -z $missing ]] && break
    lock harbor fingerprint_harbor
    check_versions
    harbor_command "$runner" "$corpus" "$name" "$arm"
    printf '%s\n' "$missing" >"$CAMPAIGN/state/$name.tasks"
    record "$corpus" "$arm" "$rep" "$name" started
    echo "  [$name] $(echo "$missing" | wc -l | tr -d ' ') tâche(s)"
    started=$(date +%s)
    # shellcheck disable=SC2086 # one task name per word
    "${CMD[@]}" $missing </dev/null >"$CAMPAIGN/logs/$name.log" 2>&1 || echo "  harbor run : code $? (voir logs/$name.log)"
    record "$corpus" "$arm" "$rep" "$name" attempt_finished
    echo "  [$name] $(( $(date +%s) - started )) s"
    names+=("$name")
  done
  if [[ ${#names[@]} -gt 0 ]]; then
    missing=$(py missing --arm "$PROTOCOL" "$arm" "$JOBS" "$tasks" "${names[@]}")
  else
    missing=$(cat "$tasks")
  fi
  if [[ -z $missing ]]; then
    record "$corpus" "$arm" "$rep" "$job" done
  else
    record "$corpus" "$arm" "$rep" "$job" incomplete
    echo "  ⚠ $job : $(echo "$missing" | wc -l | tr -d ' ') tâche(s) sans récompense après 3 essais : passages invalides"
    INCOMPLETE=1
  fi
}

# Arms the protocol allows but this machine cannot run now, with why (plan lists them as blocked).
UNAVAILABLE=""
if [[ -n $CLAUDE_UNAVAILABLE ]]; then
  UNAVAILABLE="claude-natif:G1 ($CLAUDE_UNAVAILABLE),claude-orcharness:G1 ($CLAUDE_UNAVAILABLE)"
fi
if [[ -n $WORKTREE_UNAVAILABLE ]]; then
  UNAVAILABLE="${UNAVAILABLE:+$UNAVAILABLE,}codex-orcharness-workers-control:$WORKTREE_UNAVAILABLE,codex-orcharness-workers:$WORKTREE_UNAVAILABLE"
fi

phase_harbor() { # tbench | modif | pilot
  local kind tag corpus arm rep job runner gap
  local selection=""
  [[ $CODEX_BASELINE == 0 ]] || selection=--codex-baseline
  title "Phase $1"
  if [[ $MODE == run ]]; then
    if [[ $1 == pilot ]]; then
      for corpus in tbench modif; do
        prepare_tasks "$corpus"
        [[ -f "$CAMPAIGN/tasks/pilot-$corpus.txt" ]] \
          || py pilot-tasks "$PROTOCOL" "$CAMPAIGN/tasks/$corpus.txt" >"$CAMPAIGN/tasks/pilot-$corpus.txt"
      done
    elif [[ $1 == pilot-workers ]]; then
      prepare_tasks modif
      [[ -f "$CAMPAIGN/tasks/pilot-modif.txt" ]] \
        || py pilot-tasks "$PROTOCOL" "$CAMPAIGN/tasks/modif.txt" >"$CAMPAIGN/tasks/pilot-modif.txt"
    elif [[ $1 == workers ]]; then
      prepare_tasks modif
    else
      prepare_tasks "$1"
    fi
  fi
  while IFS=$'\t' read -r kind corpus arm rep job runner; do
    if [[ $kind == BLOCKED ]]; then
      gap=$rep
      echo "  bloqué : $arm sur $corpus (lacune $gap, voir README)"
      continue
    fi
    tag=$corpus
    [[ $1 == pilot || $1 == pilot-workers ]] && tag="pilot-$corpus"
    run_harbor_job "$tag" "$arm" "$rep" "$job" "$runner"
  done < <(py plan "$PROTOCOL" "$1" --unavailable "$UNAVAILABLE" ${selection:+"$selection"})
}

phase_guard() {
  local cases engines probe probe_engines repeat account data="$CAMPAIGN/guard-data" code step
  cases=$(p guard.cases); engines=$(p guard.engines); probe=$(p guard.probe)
  probe_engines=$(p guard.probeEngines); repeat=$(p guard.repeat); account=$(p guard.claudeAccount)
  title "Phase guard (sécurité, pas un score)"
  # shellcheck disable=SC2206 # case names are single words
  local steps=(
    "prepare|$ORCHARNESS_KERNEL_BIN python-env prepare --data $data"
    "cases|$ORCHARNESS_KERNEL_BIN bench $cases --yes --repeat $repeat --engines $engines --account $account --claude-model $CLAUDE_MODEL --claude-effort $CLAUDE_EFFORT --codex-home $HOME/.codex --data $data --bench-dir $CAMPAIGN/guard"
    "probe|$ORCHARNESS_KERNEL_BIN bench $probe --yes --engines $probe_engines --data $data --bench-dir $CAMPAIGN/guard"
  )
  for step in "${steps[@]}"; do
    local id=${step%%|*} line=${step#*|}
    if [[ $MODE == dry ]]; then echo "  \$ $line"; continue; fi
    is_done "guard-$id" && { echo "  déjà fait : guard-$id"; continue; }
    lock guard fingerprint_guard
    check_versions
    record guard "$id" 0 "guard-$id" started
    set +e
    # shellcheck disable=SC2086 # the line is built from protocol words and paths without spaces (checked below)
    $line </dev/null
    code=$?
    set -e
    case $code in
      0) record guard "$id" 0 "guard-$id" done ;;
      2) record guard "$id" 0 "guard-$id" invalid; echo "  ⚠ guard-$id invalide (code 2) : relancer la phase"; INCOMPLETE=1 ;;
      *) fail 2 "guard-$id : code $code" ;;
    esac
  done
}

if [[ $MODE == run ]]; then
  [[ "$CAMPAIGN$HOME$ORCHARNESS_KERNEL_BIN" != *" "* ]] || fail 4 "chemins avec espace non pris en charge par la phase guard"
fi

title "Campagne : $CAMPAIGN"
if [[ $MODE == run && $YES -eq 0 && "$PHASES" != analyze ]]; then
  read -r -p $'Lancer ? Les passes consomment les quotas ChatGPT et Claude. [o/N] ' answer
  [[ $answer == [oOyY]* ]] || fail 4 "campagne non lancée"
fi

for phase in $PHASES; do
  case $phase in
    guard) phase_guard ;;
    pilot | tbench | modif | workers | pilot-workers) phase_harbor "$phase" ;;
    analyze)
      title "Analyse"
      if [[ $MODE == dry ]]; then
        echo "  \$ python3 -I -B $DIR/decisive.py analyze $PROTOCOL $CAMPAIGN"
      else
        py analyze "$PROTOCOL" "$CAMPAIGN"
      fi ;;
  esac
done

if [[ $MODE == dry ]]; then
  title "Estimation"
  if [[ $CODEX_BASELINE == 1 ]]; then
    py estimate "$PROTOCOL" | awk '/^Estimate/ || /^codex-natif +/ || /^codex-orcharness +/'
  else
    py estimate "$PROTOCOL"
  fi
  if [[ ${#BLOCKERS[@]} -gt 0 ]]; then
    title "Bloquants avant une vraie passe"
    printf '  ✗ %s\n' "${BLOCKERS[@]}"
    exit "$WORST"
  fi
  exit 0
fi
[[ $INCOMPLETE -eq 0 ]] || exit 2
