#!/usr/bin/env bash
# Native Claude Code control (Harbor's `claude-code` agent) on tasks, detached; the counterpart of temoin.sh.
#   CLAUDE_VERSION=2.1.322 CLAUDE_AUTH=api-key K=1 N=4 setsid nohup tbench/temoin-claude.sh <job> <task…> > <log> 2>&1 &
# Harbor installs CLAUDE_VERSION in each container (official bootstrap script, npm on Alpine) and authenticates
# from the operator's environment with the credential kind CLAUDE_AUTH names, the same as tbench/wave.sh passes
# to claude@termorcharness: api-key (ANTHROPIC_API_KEY) or oauth (CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`, run by
# the operator, through Harbor's CLAUDE_FORCE_OAUTH). The other credential is removed from Harbor's environment.
# Optional environment: DATASET, TASK_PREFIX, JOBS, SETUP, K, N, CLAUDE_MODEL, TB_CLAUDE_EFFORT or CLAUDE_EFFORT
# (max by default, see tools/bench/decisive/README.md#engine-versions-and-models), AGENT_TIMEOUT (Harbor's
# --agent-timeout-multiplier, as tbench/wave.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
job=$1; shift
: "${CLAUDE_VERSION:?CLAUDE_VERSION : la version de Claude Code des deux bras}"
# One credential, never both: Claude Code would prefer the key (tools/bench/decisive/README.md, G1). Values never printed.
case ${CLAUDE_AUTH:-} in
  api-key)
    : "${ANTHROPIC_API_KEY:?ANTHROPIC_API_KEY absente, demandée par CLAUDE_AUTH=api-key}"
    unset CLAUDE_CODE_OAUTH_TOKEN CLAUDE_FORCE_OAUTH ANTHROPIC_AUTH_TOKEN ;;
  oauth)
    : "${CLAUDE_CODE_OAUTH_TOKEN:?CLAUDE_CODE_OAUTH_TOKEN absente : lancer soi-même claude setup-token et exporter le jeton}"
    unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN
    export CLAUDE_FORCE_OAUTH=1 ;;
  *) echo "CLAUDE_AUTH : api-key ou oauth (le même pour les deux bras Claude)" >&2; exit 2 ;;
esac
# A Claude Code session exports its own CLAUDE_EFFORT (CLAUDECODE=1): taken for the bench's, it silently ran
# both arms below max (18/11/2026). TB_CLAUDE_EFFORT names the bench's effort; inside a session, a CLAUDE_EFFORT
# alone is refused rather than guessed.
if [ -n "${TB_CLAUDE_EFFORT:-}" ]; then
  claude_effort=$TB_CLAUDE_EFFORT
elif [ -n "${CLAUDECODE:-}" ] && [ -n "${CLAUDE_EFFORT:-}" ]; then
  echo "CLAUDE_EFFORT=$CLAUDE_EFFORT vient sans doute de la session Claude Code : donner TB_CLAUDE_EFFORT" >&2
  exit 2
else
  claude_effort=${CLAUDE_EFFORT:-max}
fi
prefix=${TASK_PREFIX:-terminal-bench}
filters=()
for name in "$@"; do filters+=(-i "$prefix/$name"); done
[ ${#filters[@]} -gt 0 ] || { echo "temoin-claude.sh : au moins une tâche" >&2; exit 2; }
limits=()
if [ -n "${AGENT_TIMEOUT:-}" ]; then limits+=(--agent-timeout-multiplier "$AGENT_TIMEOUT"); fi
# Refusal fallback is off for both arms so that a refusal stays attributable to the model under test
# (see tools/bench/decisive/README.md#arms).
exec harbor run -y -q -d "${DATASET:-terminal-bench/terminal-bench@4.0.0}" "${filters[@]}" ${limits[@]+"${limits[@]}"} \
  -a claude-code -m "anthropic/${CLAUDE_MODEL:-claude-opus-5-5}" \
  --ak "version=$CLAUDE_VERSION" --ak "reasoning_effort=$claude_effort" --ak disable_web_search=true \
  --ae CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1 \
  --agent-setup-timeout-multiplier "${SETUP:-1}" -k "${K:-1}" -o "${JOBS:-poc-testing-tmp/tbench/jobs}" \
  --job-name "$job" -n "${N:-4}"
