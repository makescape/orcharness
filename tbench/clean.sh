#!/usr/bin/env bash
# Remove what the Terminal-Bench bench added to this machine to reclaim disk space.
#
#   harness/tbench/clean.sh          list what would be deleted, with sizes (nothing is deleted)
#   harness/tbench/clean.sh --yes    delete
#
# Delete: the bench's Docker containers, networks, and images (harborframework/terminal-bench, harbor-prebuilt),
# the Docker build cache (all projects: it can be rebuilt, but future builds will be slower),
# poc-testing-tmp/tbench (jobs, tasks, binaries) except AUDIT.md and rapport.html, harness/target, ~/.cache/harbor,
# the uv harbor and cargo-zigbuild tools, the Rust x86_64-unknown-linux-musl target, /tmp/escape-*.
# Keep: AUDIT.md, rapport.html, other Docker images and volumes, ~/.codex.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
bench=$root/poc-testing-tmp/tbench
apply=0
[ "${1:-}" = "--yes" ] && apply=1

if [ "$apply" = 1 ] && pgrep -f 'harbor run' >/dev/null; then
  echo "Un harbor run tourne encore : arrêter le banc d'abord." >&2
  exit 1
fi

size() { du -sh "$@" 2>/dev/null | awk '{print $1}' | paste -sd' '; }
step() { printf '\n== %s\n' "$1"; }
run() { if [ "$apply" = 1 ]; then "$@"; else printf '   (à faire) %s\n' "$*"; fi; }

step "Conteneurs et réseaux du banc"
containers=$(docker ps -a --format '{{.Names}}' | grep -E '__[a-z0-9]+__(env|verifier)' || true)
networks=$(docker network ls --format '{{.Name}}' | grep -E '__[a-z0-9]+__(env|verifier)' || true)
echo "   $(echo "$containers" | grep -c . || true) conteneur(s), $(echo "$networks" | grep -c . || true) réseau(x)"
if [ "$apply" = 1 ]; then
  [ -n "$containers" ] && docker rm -f $containers >/dev/null
  [ -n "$networks" ] && docker network rm $networks >/dev/null
fi

step "Images Docker du banc"
images=$(docker images --format '{{.Repository}} {{.ID}}' | awk '$1=="harborframework/terminal-bench" || $1=="harbor-prebuilt" {print $2}' | sort -u)
if [ -n "$images" ]; then
  bytes=$(echo "$images" | xargs docker image inspect --format '{{.Size}}' | awk '{s+=$1} END {print s}')
  echo "   $(echo "$images" | grep -c .) image(s), $(awk -v b="$bytes" 'BEGIN {printf "%.1f Go", b/1e9}')"
  [ "$apply" = 1 ] && docker rmi -f $images >/dev/null
else
  echo "   aucune"
fi

step "Cache de build Docker (tous projets)"
docker system df --format '{{.Type}} {{.Size}}' | awk '$1=="Build" {print "   " $3}'
run docker builder prune -af >/dev/null

step "Fichiers"
for path in "$root/harness/target" "$HOME/.cache/harbor" /tmp/escape-*; do
  [ -e "$path" ] || continue
  echo "   $(size "$path")  $path"
  run rm -rf "$path"
done
if [ -d "$bench" ]; then
  echo "   $(size "$bench")  $bench (AUDIT.md et rapport.html gardés)"
  if [ "$apply" = 1 ]; then
    find "$bench" -mindepth 1 -maxdepth 1 ! -name AUDIT.md ! -name rapport.html -exec rm -rf {} +
  else
    printf '   (à faire) supprimer %s sauf AUDIT.md et rapport.html\n' "$bench"
  fi
fi

step "Outils installés pour le banc"
for tool in harbor cargo-zigbuild; do
  [ -d "$HOME/.local/share/uv/tools/$tool" ] || continue
  echo "   $(size "$HOME/.local/share/uv/tools/$tool")  uv tool $tool"
  run uv tool uninstall "$tool" >/dev/null
done
if rustup target list --installed | grep -qx x86_64-unknown-linux-musl; then
  echo "   cible Rust x86_64-unknown-linux-musl"
  run rustup target remove x86_64-unknown-linux-musl
fi

[ "$apply" = 1 ] && { step "Espace Docker après nettoyage"; docker system df; df -h / | tail -1; }
[ "$apply" = 1 ] || printf '\nRien n'"'"'a été supprimé. Relancer avec --yes pour appliquer.\n'
