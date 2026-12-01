#!/bin/sh
# Grants user namespaces to the harness executables only, on a Linux whose AppArmor restricts them
# (kernel.apparmor_restrict_unprivileged_userns = 1, Ubuntu 23.10 and later): writes an AppArmor
# profile with `userns,` for each executable, in /etc/apparmor.d/<name>, and loads it. The
# machine-wide sysctl stays as it is (docs/agents/linux.md).
#
#   scripts/linux-apparmor-profile.sh --package <dir> --into <base> --name <prefix> [--pointer <file>] [--print] [--force]
#   scripts/linux-apparmor-profile.sh --path <exe> [--path <exe>...] [--name <name>] [--print] [--force]
#   scripts/linux-apparmor-profile.sh --dev <repo-root> [--print] [--force]
#   scripts/linux-apparmor-profile.sh --remove --name <name>
#
#   --package <dir>   an installed harness package (harness.json): copied as root into
#                     <base>/<id>/<package folder>, root-owned and not writable by others, where <id> is
#                     8 hex of the SHA-256 of its parent folder (one per installation); the profile
#                     <prefix>-<id> names its launcher (`launch.program`) and nothing else; the older
#                     packages of <base>/<id> are removed
#   --pointer <file>  with --package: once loaded, writes the copy's path there (termorcli's harness/current)
#   --path <exe>      an exact executable, root-owned in root-owned folders (none writable by group or
#                     others); profile name: --name, else termorcharness-<8 hex of the path>
#   --dev <root>      DEVELOPER MACHINES ONLY: the build outputs of a checkout,
#                     <root>/{,.claude/worktrees/*/}target/{debug,release}/**, which the user can replace:
#                     this lifts the restriction for anything built there. Named termorcharness-dev-<8 hex>
#   --remove          unloads and deletes /etc/apparmor.d/<name>
#   --print           only print the profile; nothing is copied, written or loaded
#   --force           go on even when the restriction or AppArmor looks absent
#
# The profile is checked by apparmor_parser before anything is written, loaded from a temporary file
# in /etc/apparmor.d, and moved to its name only once loaded: a failure leaves the previous file and
# profile as they were. Every command run as root is an absolute path, root-owned (never one of PATH),
# through sudo when not run as root. Run again with the same arguments: it replaces its own profile.
set -eu
# Every command, root or not, from the system folders: a folder of PATH the user can write never
# chooses what runs here.
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

fail() { printf 'erreur : %s\n' "$1" >&2; exit 1; }
usage() { sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; }

# A path from the command line: absolute, without a control character (a newline would end the
# profile line, an escape sequence would hide in what is shown).
check_path() {
    case "$1" in
        /*) ;;
        *) fail "chemin relatif refusé : $1 (un chemin absolu est attendu)" ;;
    esac
    case "$1" in
        *[[:cntrl:]]*) fail "caractère de contrôle refusé dans un chemin" ;;
    esac
}

# The path as an AppArmor literal: every glob, alternation, variable and quoting character escaped.
literal() {
    printf '%s\n' "$1" | sed 's/[][\\*?{}^,"@]/\\&/g'
}

hash8() {
    printf '%s' "$1" | sha256sum | cut -c1-8
}

# Whether `$1` and every folder above it are owned by root and writable by no one else: what the
# user cannot replace. Symbolic links resolved: AppArmor attaches to the real path.
owned_by_root() {
    p=$(readlink -f -- "$1") || return 1
    while :; do
        # shellcheck disable=SC2046 # two words wanted: owner and octal mode
        set -- $(stat -c '%u %a' -- "$p") || return 1
        [ "$1" = 0 ] && [ $((0$2 & 022)) = 0 ] || return 1
        [ "$p" = / ] && return 0
        p=$(dirname -- "$p")
    done
}

# A program run as root, from the system folders only: never resolved from the user's PATH.
trusted() {
    for dir in /usr/sbin /sbin /usr/bin /bin; do
        if [ -f "$dir/$1" ] && [ -x "$dir/$1" ] && owned_by_root "$dir/$1"; then
            printf '%s\n' "$dir/$1"
            return 0
        fi
    done
    fail "$1 introuvable dans /usr/sbin, /sbin, /usr/bin ou /bin (appartenant à root, non modifiable par d'autres)"
}

nl='
'
name="" paths="" globs="" print=0 force=0 dev="" package="" into="" pointer="" remove=0
while [ $# -gt 0 ]; do
    case "$1" in
        --name) [ $# -ge 2 ] || fail "--name attend un nom"; name="$2"; shift 2 ;;
        --path) [ $# -ge 2 ] || fail "--path attend un chemin"; check_path "$2"; paths="$paths$2$nl"; shift 2 ;;
        --package) [ $# -ge 2 ] || fail "--package attend un dossier"; check_path "$2"; package="$2"; shift 2 ;;
        --into) [ $# -ge 2 ] || fail "--into attend un dossier"; check_path "$2"; into="${2%/}"; shift 2 ;;
        --pointer) [ $# -ge 2 ] || fail "--pointer attend un fichier"; check_path "$2"; pointer="$2"; shift 2 ;;
        --dev) [ $# -ge 2 ] || fail "--dev attend le dossier du dépôt"; check_path "$2"; dev="${2%/}"; shift 2 ;;
        --remove) remove=1; shift ;;
        --print) print=1; shift ;;
        --force) force=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) fail "option inconnue : $1 (voir --help)" ;;
    esac
done

modes=0
for mode in "$paths" "$package" "$dev"; do
    [ -z "$mode" ] || modes=$((modes + 1))
done
[ "$remove" = 1 ] && modes=$((modes + 1))
[ "$modes" = 1 ] || fail "un seul de --package, --path, --dev ou --remove (voir --help)"

copy=""
if [ -n "$package" ]; then
    [ -n "$into" ] || fail "--package attend --into <dossier de base>"
    [ -n "$name" ] || fail "--package attend --name <préfixe du profil>"
    package=$(readlink -f -- "$package") || fail "paquet introuvable : $package"
    [ -f "$package/harness.json" ] || fail "$package/harness.json introuvable : pas un paquet du harness"
    program=$(sed -n 's/.*"program"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$package/harness.json" | head -n 1)
    case "$program" in
        ''|/*|..|../*|*/..|*/../*) fail "$package/harness.json : programme de lancement invalide : $program" ;;
    esac
    [ -f "$package/$program" ] || fail "$package/$program introuvable"
    id=$(hash8 "$(dirname -- "$package")")
    name="$name-$id"
    copy="$into/$id/$(basename -- "$package")"
    check_path "$copy"
    # The daemon is its own sandbox launcher (`--termorcharness-sandbox-launch`): the only
    # executable that creates the namespaces.
    paths="$copy/$program$nl"
elif [ -n "$dev" ]; then
    [ -n "$name" ] || name="termorcharness-dev-$(hash8 "$dev")"
    globs="$(literal "$dev")/{,.claude/worktrees/*/}target/{debug,release}/**$nl"
    {
        echo "ATTENTION : --dev accorde les espaces de noms utilisateur à tout ce qui est compilé dans"
        echo "  $dev/target et ses worktrees, des dossiers que ton compte peut modifier : la restriction"
        echo "  d'Ubuntu est affaiblie pour ces fichiers. Réservé à une machine de développement."
    } >&2
elif [ -n "$paths" ]; then
    [ -n "$name" ] || name="termorcharness-$(hash8 "$(printf '%s' "$paths" | head -n 1)")"
fi
case "$name" in
    *[!A-Za-z0-9._-]*|.*|'') fail "nom de profil invalide : $name (lettres, chiffres, . _ -)" ;;
esac
target="/etc/apparmor.d/$name"

# An exact path that the user can replace would carry the exception to any program put there.
if [ -n "$paths" ] && [ -z "$package" ] && [ "$print" = 0 ]; then
    printf '%s' "$paths" | while IFS= read -r exe; do
        [ -f "$exe" ] || fail "$exe introuvable"
        owned_by_root "$exe" || fail "$exe ou un dossier au-dessus n'appartient pas à root ou est modifiable par d'autres : le profil couvrirait tout programme mis à sa place. Installe le binaire dans un dossier de root (termorcli : scripts/install.sh), ou --dev sur une machine de développement"
    done
fi

profile() {
    printf '# Written by scripts/linux-apparmor-profile.sh of termorcharness: run it again rather than editing.\n'
    printf '# Grants user namespaces to the harness executables only, under\n'
    printf '# kernel.apparmor_restrict_unprivileged_userns = 1.\n\n'
    printf 'abi <abi/4.0>,\n'
    printf 'include <tunables/global>\n'
    n=0
    {
        printf '%s' "$paths" | while IFS= read -r exe; do literal "$exe"; done
        printf '%s' "$globs"
    } | while IFS= read -r attach; do
        n=$((n + 1))
        printf '\nprofile %s-%s "%s" flags=(unconfined) {\n' "$name" "$n" "$attach"
        printf '  userns,\n\n'
        printf '  include if exists <local/%s>\n' "$name"
        printf '}\n'
    done
}

if [ "$print" = 1 ]; then
    [ "$remove" = 1 ] && fail "--print ne s'applique pas à --remove"
    [ -z "$paths" ] || [ -n "$package" ] || echo "(--print : propriétaire des chemins non vérifié)" >&2
    profile
    exit 0
fi

if [ "$force" = 0 ] && [ "$remove" = 0 ]; then
    restrict=$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || true)
    if [ "$restrict" != 1 ]; then
        echo "kernel.apparmor_restrict_unprivileged_userns est absent ou à 0 : les espaces de noms utilisateur ne sont pas restreints, aucun profil n'est nécessaire (--force pour l'écrire quand même)."
        exit 0
    fi
    if [ ! -d /sys/kernel/security/apparmor ]; then
        echo "erreur : la restriction est active mais AppArmor n'est pas visible ici (securityfs absent, souvent un conteneur) : le profil ne peut pas être chargé depuis cette machine. Il se charge sur l'hôte ; voir les remèdes pour un conteneur dans docs/agents/linux.md de termorcharness." >&2
        exit 2
    fi
fi

parser=$(trusted apparmor_parser)
run_install=$(trusted install)
run_mv=$(trusted mv)
run_rm=$(trusted rm)
if [ "$(id -u)" != 0 ]; then
    sudo=$(trusted sudo)
fi
as_root() {
    if [ "$(id -u)" = 0 ]; then
        "$@"
    else
        "$sudo" "$@"
    fi
}

if [ "$remove" = 1 ]; then
    [ -n "$name" ] || fail "--remove attend --name <nom>"
    if [ ! -e "$target" ]; then
        echo "$target absent : rien à retirer."
        exit 0
    fi
    as_root "$parser" -R -K "$target" || echo "    (profil $name déjà absent du noyau)"
    as_root "$run_rm" -f -- "$target"
    echo "Profil $name retiré."
    exit 0
fi

work=$(mktemp)
staged="/etc/apparmor.d/.$name.new.$$"
copied=""
cleanup() {
    rm -f "$work"
    if [ -n "$staged" ] && [ -e "$staged" ]; then as_root "$run_rm" -f -- "$staged"; fi
    if [ -n "$copied" ] && [ -e "$copied" ]; then as_root "$run_rm" -rf -- "$copied"; fi
}
trap cleanup EXIT
profile > "$work"
# Checked by the parser before anything is written: no cache, nothing loaded.
"$parser" -Q -K -T "$work" || fail "profil refusé par apparmor_parser : rien n'a été écrit"

if [ -n "$package" ]; then
    run_mkdir=$(trusted mkdir)
    run_cp=$(trusted cp)
    run_chown=$(trusted chown)
    run_chmod=$(trusted chmod)
    above="$into"
    while [ ! -e "$above" ]; do above=$(dirname -- "$above"); done
    owned_by_root "$above" || fail "$above appartient à un autre que root ou est modifiable par d'autres : choisis un --into sous un dossier de root"
    echo "Copie de $package dans $copy (root, non modifiable par d'autres)"
    as_root "$run_mkdir" -p -m 0755 -- "$into/$id"
    copied="$into/$id/.$(basename -- "$package").new.$$"
    as_root "$run_cp" -RP -- "$package" "$copied"
    as_root "$run_chown" -R root:root -- "$copied"
    as_root "$run_chmod" -R go-w -- "$copied"
    if [ -e "$copy" ]; then
        as_root "$run_mv" -T -- "$copy" "$copied.old"
        as_root "$run_mv" -T -- "$copied" "$copy"
        as_root "$run_rm" -rf -- "$copied.old"
    else
        as_root "$run_mv" -T -- "$copied" "$copy"
    fi
    copied=""
    owned_by_root "$copy/$program" || fail "$copy/$program n'est pas protégé en écriture après la copie"
fi

echo "Profil AppArmor $target :"
sed 's/^/    /' "$work"
as_root "$run_install" -o root -g root -m 0644 -- "$work" "$staged"
# Loaded from the staged file (a dot file, skipped when the folder is loaded at boot): a refusal
# leaves the previous file and the profile already loaded untouched.
as_root "$parser" -r -K "$staged" || fail "chargement refusé par apparmor_parser : $target est inchangé"
as_root "$run_mv" -f -- "$staged" "$target"
staged=""
echo "Profil $name chargé : seuls les exécutables ci-dessus peuvent créer des espaces de noms utilisateur."

if [ -n "$package" ]; then
    for old in "$into/$id"/*; do
        [ "$old" = "$copy" ] || [ ! -e "$old" ] || as_root "$run_rm" -rf -- "$old"
    done
    if [ -n "$pointer" ]; then
        printf '%s\n' "$copy" > "$pointer.new.$$"
        mv -f "$pointer.new.$$" "$pointer"
        echo "$pointer désigne maintenant $copy"
    fi
fi
