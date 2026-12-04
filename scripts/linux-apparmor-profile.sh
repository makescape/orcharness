#!/bin/sh
# Grants user namespaces to one harness executable only, on a Linux whose AppArmor restricts them
# (kernel.apparmor_restrict_unprivileged_userns = 1, Ubuntu 23.10 and later): writes an AppArmor
# profile with `userns,` in /etc/apparmor.d/<name> and loads it. The machine-wide sysctl stays as
# it is (docs/agents/linux.md).
#
#   linux-apparmor-profile.sh --package <dir> --launcher <file> --into <base> [--name <prefix>] [--print] [--force]
#   linux-apparmor-profile.sh --path <exe> [--name <prefix>] [--print] [--force]
#   linux-apparmor-profile.sh --dev <repo-root> [--name <prefix>] [--print] [--force]
#   linux-apparmor-profile.sh --prune --into <base> --keep <copy> [--name <prefix>]
#   linux-apparmor-profile.sh --remove --name <name>
#
#   --package <dir>   an installed harness package, read with the caller's rights (never run it as
#                     root) and copied as root into a new folder <base>/<id>/<package folder>.XXXXXX,
#                     where <id> is 16 hex of the SHA-256 of the package's real parent folder (one per
#                     installation): folders 0755, files readable by all and writable by root only.
#                     The profile covers the copy of --launcher (the program the caller starts, inside
#                     the package) and nothing else. Prints the copy's path on stdout: the caller
#                     points to it once this succeeded, then runs --prune
#   --path <exe>      an exact executable, root-owned in root-owned folders (none writable by group or others)
#   --dev <root>      DEVELOPER MACHINES ONLY: the build outputs of a checkout,
#                     <root>/{,.claude/worktrees/*/}target/{debug,release}/**, which the user can replace:
#                     this lifts the restriction for anything built there
#   --prune           removes the copies of <base>/<id> other than --keep (the one in use), and their profiles
#   --remove          unloads the profile <name> and deletes its file; both are kept if it cannot be unloaded
#   --name <prefix>   profile names are <prefix>-<16 hex of the SHA-256 of the covered real path>
#                     (default termorcharness, termorcharness-dev for --dev; the full name for --remove)
#   --print           only print the profile; nothing is copied, written or loaded
#   --force           go on even when the restriction or AppArmor looks absent
#
# Everything done as root is one step, through sudo when not root. It rebuilds the profile from its
# own arguments, attaches it to the real path (symbolic links resolved, the file and every folder
# above it root-owned and not writable by group or others), works in root-owned folders only, checks
# the profile with apparmor_parser, writes it as a dot file of /etc/apparmor.d (skipped at boot),
# loads it from there and only then gives it its name: a refusal leaves the previous file and profile
# as they were. The first line of a profile, `# covers: <path>`, names the file it covers, for anyone
# to read.
# shellcheck disable=SC2015 # `a && b || fail`: fail always exits, so it never runs after b
set -eu
# Every command from the system folders: a folder of PATH the user can write never chooses what runs.
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
umask 022

fail() { printf 'erreur : %s\n' "$1" >&2; exit 1; }
say() { printf '%s\n' "$1" >&2; }
usage() { sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//'; }

# A value from the command line: no control character (a newline would end the profile line, an
# escape sequence would hide in what is shown).
check_text() {
    case "$2" in
        *[[:cntrl:]]*) fail "caractère de contrôle refusé dans $1" ;;
    esac
}

check_absolute() {
    check_text "$1" "$2"
    case "$2" in
        /*) ;;
        *) fail "$1 : un chemin absolu est attendu ($2)" ;;
    esac
}

check_prefix() {
    case "$1" in
        *[!A-Za-z0-9._-]*|.*|'') fail "nom de profil invalide : $1 (lettres, chiffres, . _ -)" ;;
    esac
}

# The path as an AppArmor literal: every glob, alternation, variable and quoting character escaped.
literal() {
    printf '%s\n' "$1" | sed 's/[][\\*?{}^,"@]/\\&/g'
}

hash16() {
    printf '%s' "$1" | sha256sum | cut -c1-16
}

# The real path of `$1` when it and every folder above it are owned by root and writable by no one
# else (what no other account can replace); fails otherwise.
root_real() {
    real=$(realpath -e -- "$1") || return 1
    p=$real
    while :; do
        # shellcheck disable=SC2046 # two words wanted: owner and octal mode
        set -- $(stat -c '%u %a' -- "$p") || return 1
        [ "$1" = 0 ] && [ $((0$2 & 022)) = 0 ] || return 1
        [ "$p" = / ] && break
        p=$(dirname -- "$p")
    done
    printf '%s\n' "$real"
}

profile() { # name, attachment (AppArmor text), covered path (empty for --dev)
    [ -z "$3" ] || printf '# covers: %s\n' "$3"
    printf '# Written by scripts/linux-apparmor-profile.sh of termorcharness: run it again rather than editing.\n'
    printf '# Grants user namespaces under kernel.apparmor_restrict_unprivileged_userns = 1.\n\n'
    printf 'abi <abi/4.0>,\n'
    printf 'include <tunables/global>\n\n'
    printf 'profile %s "%s" flags=(unconfined) {\n' "$1" "$2"
    printf '  userns,\n\n'
    printf '  include if exists <local/%s>\n' "$1"
    printf '}\n'
}

dev_glob() {
    printf '%s/{,.claude/worktrees/*/}target/{debug,release}/**' "$(literal "$1")"
}

# Whether the restriction is there and a profile can be loaded here; exits when not.
check_machine() {
    restrict=$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || true)
    if [ "$restrict" != 1 ]; then
        echo "kernel.apparmor_restrict_unprivileged_userns est absent ou à 0 : les espaces de noms utilisateur ne sont pas restreints, aucun profil n'est nécessaire (--force pour l'écrire quand même)." >&2
        exit 0
    fi
    if [ ! -d /sys/kernel/security/apparmor ]; then
        say "erreur : la restriction est active mais AppArmor n'est pas visible ici (securityfs absent, souvent un conteneur) : aucun profil ne peut être chargé depuis cette machine. Le remède vaut pour un harness lancé sur l'hôte seulement (docs/agents/linux.md de termorcharness)."
        exit 2
    fi
}

# Without this second restriction, any unconfined process may switch to a profile by its name.
warn_transitions() {
    case "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_unconfined 2>/dev/null || true)" in
        1) ;;
        *) say "ATTENTION : kernel.apparmor_restrict_unprivileged_unconfined est à 0 ou absent : un processus non confiné, de n'importe quel compte, peut passer à ce profil par son nom (aa-exec -p <nom>) et obtenir les espaces de noms utilisateur sans être le harness. Pour l'empêcher, si ce noyau a ce réglage : sudo sysctl -w kernel.apparmor_restrict_unprivileged_unconfined=1, gardé dans /etc/sysctl.d. Ce script ne le change pas." ;;
    esac
}

# The names of the loaded profiles (readable by root only on Ubuntu).
is_loaded() {
    list=$(sed 's/ ([^ ]*)$//' /sys/kernel/security/apparmor/profiles) \
        || fail "liste des profils chargés illisible (/sys/kernel/security/apparmor/profiles)"
    printf '%s\n' "$list" | grep -qxF -- "$1"
}

# Unloads the profile `$1` if it is loaded; fails when the kernel refuses.
unload() {
    if is_loaded "$1"; then
        printf '%s' "$1" > /sys/kernel/security/apparmor/.remove || return 1
        if is_loaded "$1"; then return 1; fi
    fi
}

# As root: writes, checks and loads the profile `$1` attached to `$2`, covering `$3`.
load() {
    root_real /etc/apparmor.d > /dev/null \
        || fail "/etc/apparmor.d n'appartient pas à root ou est modifiable par d'autres"
    staged=$(mktemp "/etc/apparmor.d/.$1.XXXXXX")
    profile "$@" > "$staged"
    chmod 0644 -- "$staged"
    say "Profil AppArmor /etc/apparmor.d/$1 :"
    sed 's/^/    /' "$staged" >&2
    apparmor_parser -Q -K -T "$staged" || fail "profil refusé par apparmor_parser : rien n'a été chargé"
    apparmor_parser -r -K "$staged" || fail "chargement refusé par apparmor_parser : /etc/apparmor.d/$1 est inchangé"
    is_loaded "$1" || fail "$1 n'apparaît pas dans les profils chargés après son chargement"
    mv -f -- "$staged" "/etc/apparmor.d/$1"
    staged=""
    say "Profil $1 chargé."
}

staged="" archive="" copy=""
# shellcheck disable=SC2317 # run by the EXIT trap
cleanup() {
    [ -z "$staged" ] || rm -f -- "$staged"
    [ -z "$archive" ] || rm -f -- "$archive"
    [ -z "$copy" ] || rm -rf -- "$copy"
}

# As root, from stdin: the tar of a package made with the caller's rights. Only regular files and
# folders are accepted, so nothing extracted can point or write outside the new copy.
copy_from_stdin() {
    case "$label" in
        ''|.*|*/*) fail "nom de paquet invalide : $label" ;;
    esac
    check_text "le nom du paquet" "$label"
    case "$program" in
        ''|/*|.|..|./*|../*|*/.|*/..|*/./*|*/../*) fail "programme invalide : $program" ;;
    esac
    check_text "le programme" "$program"
    case "$id" in
        *[!0-9a-f]*) fail "identifiant invalide : $id" ;;
    esac
    [ "${#id}" = 16 ] || fail "identifiant invalide : $id"
    check_absolute --into "$into"
    above=$into
    while [ ! -e "$above" ]; do above=$(dirname -- "$above"); done
    root_real "$above" > /dev/null \
        || fail "$above appartient à un autre que root ou est modifiable par d'autres : choisis un --into sous un dossier de root"
    mkdir -p -- "$into"
    base=$(root_real "$into") || fail "$into n'appartient pas à root ou est modifiable par d'autres"
    dir="$base/$id"
    [ -d "$dir" ] || mkdir -m 0755 -- "$dir"
    [ "$(root_real "$dir")" = "$dir" ] || fail "$dir n'appartient pas à root ou est modifiable par d'autres"
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    archive=$(mktemp "$dir/.archive.XXXXXX")
    cat > "$archive"
    tar -tf "$archive" > /dev/null || fail "archive du paquet illisible"
    if tar -tvf "$archive" | cut -c1 | grep -qv '^[-d]$'; then
        fail "le paquet ne doit contenir que des fichiers et des dossiers (ni lien, ni fichier spécial)"
    fi
    copy=$(mktemp -d "$dir/$label.XXXXXX")
    say "Copie du paquet dans $copy (root, non modifiable par d'autres)"
    tar -xf "$archive" -C "$copy" --no-same-owner --no-same-permissions
    [ -z "$(find "$copy" ! -type f ! -type d -print)" ] || fail "la copie contient autre chose que des fichiers et des dossiers"
    chown -R root:root -- "$copy"
    find "$copy" -type d -exec chmod 0755 {} +
    find "$copy" -type f -exec chmod a+rX,go-w,ug-s {} +
    exe="$copy/$program"
    [ -f "$exe" ] && [ -x "$exe" ] || fail "$program absent ou non exécutable dans la copie"
    [ "$(root_real "$exe")" = "$exe" ] || fail "$exe n'est pas protégé en écriture après la copie"
    load "$prefix-$(hash16 "$exe")" "$(literal "$exe")" "$exe"
    printf '%s\n' "$copy"
    copy=""
}

# As root: removes the copies of the installation of `--keep`, except it, and their profiles.
prune() {
    check_absolute --into "$into"
    check_absolute --keep "$keep"
    base=$(root_real "$into") || fail "$into n'appartient pas à root ou est modifiable par d'autres"
    kept=$(root_real "$keep") || fail "$keep introuvable ou modifiable par d'autres"
    dir=$(dirname -- "$kept")
    id=$(basename -- "$dir")
    case "$id" in
        *[!0-9a-f]*) fail "$keep n'est pas une copie de $base/<id>/" ;;
    esac
    [ -d "$kept" ] && [ "${#id}" = 16 ] && [ "$(dirname -- "$dir")" = "$base" ] \
        || fail "$keep n'est pas une copie de $base/<id>/"
    status=0
    for entry in "$dir"/* "$dir"/.[!.]* "$dir"/..?*; do
        [ -e "$entry" ] && [ "$entry" != "$kept" ] || continue
        held=0
        for file in /etc/apparmor.d/"$prefix"-*; do
            [ -f "$file" ] || continue
            case "$(sed -n '1s/^# covers: //p' "$file")" in
                "$entry"/*)
                    if unload "$(basename -- "$file")"; then
                        rm -f -- "$file"
                    else
                        say "profil $(basename -- "$file") impossible à décharger : gardé, ainsi que $entry"
                        held=1 status=1
                    fi
                    ;;
            esac
        done
        if [ "$held" = 0 ]; then
            rm -rf -- "$entry"
            say "Ancienne copie retirée : $entry"
        fi
    done
    return "$status"
}

remove() {
    [ -n "$name" ] || fail "--remove attend --name <nom>"
    check_prefix "$name"
    unload "$name" || fail "le noyau refuse de décharger $name : /etc/apparmor.d/$name est gardé"
    if [ -e "/etc/apparmor.d/$name" ]; then
        rm -f -- "/etc/apparmor.d/$name"
        say "Profil $name retiré."
    else
        say "Profil $name absent du noyau ou déchargé ; /etc/apparmor.d/$name était absent."
    fi
}

pick() {
    [ -z "$mode" ] || fail "un seul de --package, --path, --dev, --prune ou --remove (voir --help)"
    mode=$1
}

parse() {
    mode="" target="" name="" launcher="" into="" keep="" label="" program="" id="" print=0 force=0
    while [ $# -gt 0 ]; do
        case "$1" in
            --package|--path|--dev|--copy-from-stdin)
                [ $# -ge 2 ] || fail "$1 attend une valeur"; pick "${1#--}"; target="$2"; shift 2 ;;
            --launcher) [ $# -ge 2 ] || fail "--launcher attend un fichier"; launcher="$2"; shift 2 ;;
            --into) [ $# -ge 2 ] || fail "--into attend un dossier"; into="${2%/}"; shift 2 ;;
            --keep) [ $# -ge 2 ] || fail "--keep attend un dossier"; keep="$2"; shift 2 ;;
            --name) [ $# -ge 2 ] || fail "--name attend un nom"; name="$2"; shift 2 ;;
            --program) [ $# -ge 2 ] || fail "--program attend un chemin"; program="$2"; shift 2 ;;
            --id) [ $# -ge 2 ] || fail "--id attend un identifiant"; id="$2"; shift 2 ;;
            --prune|--remove) pick "${1#--}"; shift ;;
            --print) print=1; shift ;;
            --force) force=1; shift ;;
            -h|--help) usage; exit 0 ;;
            *) fail "option inconnue : $1 (voir --help)" ;;
        esac
    done
}

main() {
    self=$(realpath -e -- "$0")
    parse "$@"
    [ -n "$mode" ] || fail "un de --package, --path, --dev, --prune ou --remove est attendu (voir --help)"
    prefix=${name:-termorcharness}
    [ "$mode" = dev ] && [ -z "$name" ] && prefix=termorcharness-dev
    [ "$mode" = remove ] || check_prefix "$prefix"
    case "$print:$mode" in
        1:prune|1:remove) fail "--print ne s'applique qu'à --package, --path et --dev" ;;
    esac
    root=0
    [ "$(id -u)" != 0 ] || root=1

    case "$mode" in
        copy-from-stdin)
            [ "$root" = 1 ] || fail "--copy-from-stdin est l'étape root de --package : lance --package"
            label=$target
            copy_from_stdin
            return
            ;;
        package)
            [ -n "$launcher" ] || fail "--package attend --launcher <programme lancé>"
            [ -n "$into" ] || fail "--package attend --into <dossier de base>"
            check_absolute --package "$target"
            check_absolute --launcher "$launcher"
            check_absolute --into "$into"
            package=$(realpath -e -- "$target") && [ -d "$package" ] || fail "paquet introuvable : $target"
            exe=$(realpath -e -- "$launcher") || fail "$launcher introuvable"
            case "$exe" in
                "$package"/*) ;;
                *) fail "$launcher n'est pas dans le paquet $package" ;;
            esac
            [ -f "$exe" ] && [ -x "$exe" ] || fail "$launcher n'est pas un fichier exécutable"
            program=${exe#"$package"/}
            id=$(hash16 "$(dirname -- "$package")")
            label=$(basename -- "$package")
            if [ "$print" = 1 ]; then
                covered="$into/$id/$label.XXXXXX/$program"
                say "(--print : le suffixe XXXXXX de la copie est tiré au hasard à l'installation)"
                profile "$prefix-$(hash16 "$covered")" "$(literal "$covered")" "$covered"
                return
            fi
            # Read with the caller's rights: as root, a folder another account can change
            # could make it copy files that account may not read.
            [ "$root" = 0 ] || fail "--package se lance avec le compte qui possède le paquet, jamais en root : le paquet est lu avec ses droits"
            [ "$force" = 1 ] || check_machine
            warn_transitions
            say "Copie de $package en root dans $into/$id/, puis profil pour son $program (sudo)"
            tar -C "$package" -cf - . | sudo -- /bin/sh "$self" --copy-from-stdin "$label" \
                --program "$program" --id "$id" --into "$into" --name "$prefix"
            return
            ;;
        path)
            check_absolute --path "$target"
            if [ "$print" = 1 ]; then
                exe=$(realpath -e -- "$target") || fail "$target introuvable"
                profile "$prefix-$(hash16 "$exe")" "$(literal "$exe")" "$exe"
                return
            fi
            exe=$(root_real "$target") \
                || fail "$target introuvable, ou lui ou un dossier au-dessus n'appartient pas à root ou est modifiable par d'autres : le profil couvrirait tout programme mis à sa place. Installe le binaire dans un dossier de root (termorcli : scripts/install.sh), ou --dev sur une machine de développement"
            [ -f "$exe" ] && [ -x "$exe" ] || fail "$exe n'est pas un fichier exécutable"
            ;;
        dev)
            check_absolute --dev "$target"
            dev=$(realpath -e -- "$target") || fail "$target introuvable"
            if [ "$print" = 1 ]; then
                profile "$prefix-$(hash16 "$dev")" "$(dev_glob "$dev")" ""
                return
            fi
            say "ATTENTION : --dev accorde les espaces de noms utilisateur à tout ce qui est compilé dans $dev/target et ses worktrees, des dossiers que ton compte peut modifier : la restriction d'Ubuntu est affaiblie pour ces fichiers. Réservé à une machine de développement."
            ;;
        prune)
            [ -n "$into" ] && [ -n "$keep" ] || fail "--prune attend --into <dossier de base> et --keep <copie gardée>"
            ;;
    esac

    case "$mode" in
        path|dev)
            [ "$force" = 1 ] || check_machine
            # Checked once: the root step after sudo goes on as with --force.
            [ "$root:$force" = 1:1 ] || warn_transitions
            [ "$root" = 1 ] || exec sudo -- /bin/sh "$self" "$@" --force
            ;;
    esac
    [ "$root" = 1 ] || exec sudo -- /bin/sh "$self" "$@"

    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    case "$mode" in
        path) load "$prefix-$(hash16 "$exe")" "$(literal "$exe")" "$exe" ;;
        dev) load "$prefix-$(hash16 "$dev")" "$(dev_glob "$dev")" "" ;;
        prune) prune ;;
        remove) remove ;;
    esac
}

# Read whole before it runs: an edit of this file during the root step changes nothing.
main "$@"; exit
