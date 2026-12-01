#!/bin/sh
# Grants user namespaces to the harness binaries only, on a Linux whose AppArmor restricts them
# (kernel.apparmor_restrict_unprivileged_userns = 1, Ubuntu 23.10 and later): writes an AppArmor
# profile with `userns,` for each path given, in /etc/apparmor.d/<name>, then loads it with
# `apparmor_parser -r`. The machine-wide sysctl stays as it is (docs/agents/linux.md).
#
#   scripts/linux-apparmor-profile.sh --name <profile-name> --path <glob> [--path <glob>...] [--print] [--force]
#   scripts/linux-apparmor-profile.sh --dev <repo-root> [--print] [--force]
#
#   --name <name>     the profile file in /etc/apparmor.d and the prefix of its profiles
#   --path <glob>     an absolute AppArmor attachment glob (`*`, `**`, `?`), one profile each
#   --dev <root>      the binaries a checkout builds: <root>/{,.claude/worktrees/*/}target/{debug,release}/**,
#                     named termorcharness-dev
#   --print           only print the profile; nothing is written or loaded
#   --force           write and load it even when the restriction or AppArmor looks absent
#
# Run again with the same arguments: it rewrites the same file and reloads it. Privileged steps go
# through sudo when not run as root.
set -eu

fail() { printf 'erreur : %s\n' "$1" >&2; exit 1; }
usage() { sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; }
nl='
'

# A path is written in the profile between double quotes: no quote, no newline, absolute.
# `braces` is 1 only for the glob this script builds itself (--dev).
check_path() {
    case "$1" in
        /*) ;;
        *) fail "chemin relatif refusé : $1 (un chemin absolu est attendu)" ;;
    esac
    case "$1" in
        *'"'*|*"'"*) fail "guillemet refusé dans le chemin : $1" ;;
    esac
    case "$1" in
        *"$nl"*) fail "retour à la ligne refusé dans le chemin" ;;
    esac
    if [ "$2" = 0 ]; then
        case "$1" in
            *'{'*|*'}'*) fail "accolade refusée dans le chemin : $1" ;;
        esac
    fi
}

name="" paths="" print=0 force=0 dev=""
while [ $# -gt 0 ]; do
    case "$1" in
        --name) [ $# -ge 2 ] || fail "--name attend un nom"; name="$2"; shift 2 ;;
        --path)
            [ $# -ge 2 ] || fail "--path attend un chemin"
            check_path "$2" 0
            paths="$paths$2$nl"
            shift 2 ;;
        --dev) [ $# -ge 2 ] || fail "--dev attend le dossier du dépôt"; dev="$2"; shift 2 ;;
        --print) print=1; shift ;;
        --force) force=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) fail "option inconnue : $1 (voir --help)" ;;
    esac
done

if [ -n "$dev" ]; then
    check_path "$dev" 0
    dev="${dev%/}"
    [ -n "$name" ] || name=termorcharness-dev
    paths="$paths$dev/{,.claude/worktrees/*/}target/{debug,release}/**$nl"
fi
[ -n "$name" ] || fail "--name est requis (voir --help)"
case "$name" in
    *[!A-Za-z0-9._-]*|.*) fail "nom de profil invalide : $name (lettres, chiffres, . _ -)" ;;
esac
[ -n "$paths" ] || fail "au moins un --path est requis (voir --help)"

profile() {
    printf '# Written by scripts/linux-apparmor-profile.sh of termorcharness: run it again rather than editing.\n'
    printf '# Grants user namespaces to the harness binaries only, under\n'
    printf '# kernel.apparmor_restrict_unprivileged_userns = 1.\n\n'
    printf 'abi <abi/4.0>,\n'
    printf 'include <tunables/global>\n'
    n=0
    printf '%s' "$paths" | while IFS= read -r glob; do
        n=$((n + 1))
        printf '\nprofile %s-%s "%s" flags=(unconfined) {\n' "$name" "$n" "$glob"
        printf '  userns,\n\n'
        printf '  include if exists <local/%s>\n' "$name"
        printf '}\n'
    done
}

if [ "$print" = 1 ]; then
    profile
    exit 0
fi

if [ "$force" = 0 ]; then
    restrict=$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || true)
    if [ "$restrict" != 1 ]; then
        echo "kernel.apparmor_restrict_unprivileged_userns est absent ou à 0 : les espaces de noms utilisateur ne sont pas restreints, aucun profil n'est nécessaire (--force pour l'écrire quand même)."
        exit 0
    fi
    if [ ! -d /sys/kernel/security/apparmor ]; then
        echo "AppArmor n'est pas actif sur ce noyau : aucun profil à charger (--force pour l'écrire quand même)."
        exit 0
    fi
fi

parser=$(PATH="$PATH:/usr/sbin:/sbin" command -v apparmor_parser || true)
[ -n "$parser" ] || fail "apparmor_parser introuvable : installe le paquet apparmor"

as_root() {
    if [ "$(id -u)" = 0 ]; then
        "$@"
    else
        sudo "$@"
    fi
}

target="/etc/apparmor.d/$name"
temp=$(mktemp)
trap 'rm -f "$temp"' EXIT
profile > "$temp"

echo "Écriture du profil AppArmor $target :"
sed 's/^/    /' "$temp"
as_root install -m 0644 "$temp" "$target"
echo "Chargement : $parser -r $target"
as_root "$parser" -r "$target"
echo "Profil $name chargé : les binaires ci-dessus peuvent créer des espaces de noms utilisateur."
