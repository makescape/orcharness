#!/usr/bin/env bash
# Native Claude Code control (Harbor's `claude-code` agent) on tasks, detached; the counterpart of temoin.sh.
#   CLAUDE_VERSION=2.1.322 CLAUDE_AUTH=api-key K=1 N=4 setsid nohup tbench/temoin-claude.sh <job> <task…> > <log> 2>&1 &
# Harbor installs CLAUDE_VERSION in each container (official bootstrap script, npm on Alpine) and authenticates
# from the operator's environment with the credential kind CLAUDE_AUTH names, the same as tbench/wave.sh passes
# to claude@escape: api-key (ANTHROPIC_API_KEY) or oauth (CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`, run by
# the operator, through Harbor's CLAUDE_FORCE_OAUTH). The other credential is removed from Harbor's environment.
# Optional environment: DATASET, TASK_PREFIX, JOBS, SETUP, K, N, CLAUDE_MODEL, CLAUDE_EFFORT.
set -euo pipefail
cd "$(dirname "$0")/.."
job=$1; shift
: "${CLAUDE_VERSION:?CLAUDE_VERSION : la version de Claude Code des deux bras}"
# One credential, never both: Claude Code would prefer the key (bench/decisive/README.md, G1). Values never printed.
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
prefix=${TASK_PREFIX:-terminal-bench}
filters=()
for name in "$@"; do filters+=(-i "$prefix/$name"); done
# The model under test answers every request: no refusal fallback (BENCH.md), as escape sets it for its own.
exec harbor run -y -q -d "${DATASET:-terminal-bench/terminal-bench@4.0.0}" "${filters[@]}" \
  -a claude-code -m "anthropic/${CLAUDE_MODEL:-claude-opus-5-5}" \
  --ak "version=$CLAUDE_VERSION" --ak "reasoning_effort=${CLAUDE_EFFORT:-medium}" --ak disable_web_search=true \
  --ae CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1 \
  --agent-setup-timeout-multiplier "${SETUP:-1}" -k "${K:-1}" -o "${JOBS:-poc-testing-tmp/tbench/jobs}" \
  --job-name "$job" -n "${N:-4}"
