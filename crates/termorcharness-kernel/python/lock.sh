#!/usr/bin/env bash
# Regenerate requirements.lock (DEV-ESC-83): pinned versions and sha256 hashes for every published file,
# for all platforms and Python 3.11 and later (--universal). The only command that accesses the network
# for this file; termorcharness then installs it with pip --require-hashes. Nothing is written outside this directory:
# uv runs without its configuration (UV_NO_CONFIG) and with a temporary cache.
#
# Usage: harness/crates/termorcharness-kernel/python/lock.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cache=$(mktemp -d)
trap 'rm -rf "$cache"' EXIT
body="$cache/requirements.lock"
UV_NO_CONFIG=1 UV_CACHE_DIR="$cache/uv" uvx --from uv==0.13.5 uv pip compile "$here/requirements.in" \
  --universal --generate-hashes --python-version 3.11 \
  --index-url https://pypi.org/simple --no-header --quiet -o "$body"
{
  cat <<'EOF'
# Paquets de l'environnement Python qu'termorcharness prépare pour le kernel (DEV-ESC-83).
# Fichier généré par lock.sh (à côté), ne pas modifier à la main. Chaque sha256 est vérifié par
# pip (--require-hashes) ; changer ce fichier change l'empreinte de l'environnement, donc termorcharness
# en prépare un nouveau. Détail : docs/agents/kernel-python.md.
EOF
  cat "$body"
} >"$here/requirements.lock"
echo "$here/requirements.lock : $(grep -c 'sha256:' "$here/requirements.lock") empreintes"
