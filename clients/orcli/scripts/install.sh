#!/usr/bin/env bash
# Builds orcli and the orcharness-kernel daemon from the workspace and installs both, so that
# `orcli` starts the app from any terminal. Linux and macOS; on Windows, scripts/install.cmd.
#
# Installs, under the orcli folder (ORCLI_HOME, else ~/Library/Application Support/orcli
# on macOS, $XDG_DATA_HOME/orcli or ~/.local/share/orcli on Linux):
#   bin/orcli                           the app
#   harness/<version>+<commit>-local/       a harness package: harness.json and bin/orcharness-kerneld
#   harness/current                         the name of that package
# and links ~/.local/bin/orcli to the app. Run it again after a change to rebuild and replace.
#
#   scripts/install.sh [--harness <dir>] [--home <dir>] [--debug] [--bash|--skip-harness] [--no-link]
#
#   --harness <dir>   the orcharness checkout to build the daemon from (default: ../..)
#   --home <dir>      the orcli folder (default: see above)
#   --debug           build both in the dev profile: faster to compile, slower to run
#   --skip-harness    only rebuild and install orcli; keep the installed harness (refused if its RPC protocol differs)
#   --bash            install orcli and the Bash harness (Linux or macOS)
#   --no-link         do not link ~/.local/bin/orcli
set -euo pipefail

# Every message exists in English and in French, as in orcli itself (src/i18n.rs): English
# unless ORCLI_LANG is fr.
t() { if [ "${ORCLI_LANG:-}" = fr ]; then printf '%s' "$2"; else printf '%s' "$1"; fi; }
step() { printf '\033[33m==> %s\033[0m\n' "$1"; }
fail() { printf '%s%s\n' "$(t 'error: ' 'erreur : ')" "$1" >&2; exit 1; }
usage() {
    if [ "${ORCLI_LANG:-}" != fr ]; then
        sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
        return
    fi
    cat <<'EOF'
Compile orcli et le daemon orcharness depuis des dépôts locaux et installe les deux, pour que
`orcli` lance l'application depuis n'importe quel terminal. Linux et macOS ; sous Windows, scripts/install.cmd.

Installe, sous le dossier de orcli (ORCLI_HOME, sinon ~/Library/Application Support/orcli
sous macOS, $XDG_DATA_HOME/orcli ou ~/.local/share/orcli sous Linux) :
  bin/orcli                           l'application
  harness/<version>+<commit>-local/       un paquet du harness : harness.json et bin/orcharness-kerneld
  harness/current                         le nom de ce paquet
et lie ~/.local/bin/orcli à l'application. Relance-le après un changement pour recompiler et remplacer.

  scripts/install.sh [--harness <dossier>] [--home <dossier>] [--debug] [--bash|--skip-harness] [--no-link]

  --harness <dossier>   le dépôt orcharness d'où compiler le daemon (défaut : ../..)
  --home <dossier>      le dossier de orcli (défaut : voir plus haut)
  --debug               compile les deux en profil dev : plus rapide à compiler, plus lent à l'usage
  --skip-harness        recompile et installe orcli seul ; garde le harness installé (refusé si son protocole RPC diffère)
  --bash                installe orcli et le harness Bash (Linux ou macOS)
  --no-link             ne lie pas ~/.local/bin/orcli
EOF
}

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
harness="" home="${ORCLI_HOME:-}" flavor=release skip_harness=0 link=1 bash_harness=0
while [ $# -gt 0 ]; do
    case "$1" in
        --harness) [ $# -ge 2 ] || fail "$(t "--harness expects a folder" "--harness attend un dossier")"; harness="$2"; shift 2 ;;
        --home) [ $# -ge 2 ] || fail "$(t "--home expects a folder" "--home attend un dossier")"; home="$2"; shift 2 ;;
        --debug) flavor=debug; shift ;;
        --skip-harness) skip_harness=1; shift ;;
        --bash) bash_harness=1; shift ;;
        --no-link) link=0; shift ;;
        -h|--help) usage; exit 0 ;;
        *) fail "$(t "unknown option: $1 (see --help)" "option inconnue : $1 (voir --help)")" ;;
    esac
done

system="$(uname -s)"
case "$system" in
    Darwin|Linux) ;;
    MINGW*|MSYS*|CYGWIN*) fail "$(t "on Windows, run scripts\\install.cmd" "sous Windows, lance scripts\\install.cmd")" ;;
    *) fail "$(t "unsupported system: $system (Linux or macOS)" "système non pris en charge : $system (Linux ou macOS)")" ;;
esac
if [ "$bash_harness" = 1 ]; then
    [ "$skip_harness" = 0 ] || fail "$(t 'Choose --bash or --skip-harness' 'Choisis --bash ou --skip-harness')"
fi
# The folder orcli itself looks for (src/install.rs): both must agree.
if [ -z "$home" ]; then
    [ -n "${HOME:-}" ] || fail "$(t "HOME is not set: give --home <folder>" "HOME n'est pas défini : donne --home <dossier>")"
    if [ "$system" = Darwin ]; then
        home="$HOME/Library/Application Support/orcli"
    else
        if [[ ${XDG_DATA_HOME:-} == /* ]]; then
            home="$XDG_DATA_HOME/orcli"
        else
            home="$HOME/.local/share/orcli"
        fi
    fi
fi
if [ "$link" = 1 ]; then
    [ -n "${HOME:-}" ] || fail "$(t 'HOME is not set: use --no-link' 'HOME n’est pas défini : utilise --no-link')"
    links="$HOME/.local/bin"
    if [ -e "$links/orcli" ] || [ -L "$links/orcli" ]; then
        if [ ! -L "$links/orcli" ] || [ "$(readlink "$links/orcli")" != "$home/bin/orcli" ]; then
            fail "$(t "Keep the existing $links/orcli by using --no-link" "Utilise --no-link pour conserver $links/orcli")"
        fi
    fi
fi
command -v cargo >/dev/null 2>&1 || fail "$(t "cargo not found: install Rust (https://rustup.rs), then run this script again" "cargo est introuvable : installe Rust (https://rustup.rs) puis relance ce script")"

build_args=(build --locked --message-format=json-render-diagnostics)
[ "$flavor" = release ] && build_args+=(--release)

# Cargo can redirect the target directory or add a platform subdirectory. Accept
# just the executable from this build, even if an old target tree still exists.
build_program() {
    local dir=$1 package=$2 name=$3 program
    program="$(
        cd "$dir" && cargo "${build_args[@]}" -p "$package" --bin "$name" |
            sed -En '/"reason":"compiler-artifact"/s/^.*"executable":"(([^"\\]|\\["\\])*)".*$/\1/p' |
            sed -E 's/\\(["\\])/\1/g'
    )" || return 1
    if [[ "$program" != /*/"$name" || "$program" == *$'\n'* || ! -f "$program" || ! -x "$program" ]]; then
        fail "$(t "Cargo did not report one executable for $name" "Cargo n’a pas indiqué un exécutable unique pour $name")"
    fi
    printf '%s\n' "$program"
}

# The value of a "key": "text" pair of a small JSON file, without a JSON tool.
json_text() {
    sed -n "s/.*\"$2\"[[:space:]]*:[[:space:]]*\"\\([^\"]*\\)\".*/\\1/p" "$1" | head -n 1
}

step "$(t "Building orcli ($flavor)" "Compilation de orcli ($flavor)")"
# The compiled CLI commits the pair under the same lock as the updater.
cli="$(build_program "$root" orcli orcli)"

candidate="$("$cli" --version)"
if [ "$skip_harness" = 0 ]; then
    [ -n "$harness" ] || harness="$root"
    [ -f "$harness/Cargo.toml" ] || fail "$(t "orcharness checkout not found in $harness: give --harness <folder>" "dépôt orcharness introuvable dans $harness : donne --harness <dossier>")"
    harness="$(cd "$harness" && pwd)"
    version="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$harness/Cargo.toml" | head -n 1)"
    [ "$candidate" = "orcli $version" ] || fail "$(t "The harness checkout must match $candidate." "Le dépôt du harness doit correspondre à $candidate.")"
fi

if [ "$bash_harness" = 1 ]; then
    step "$(t 'Building the Bash harness' 'Compilation du harness Bash')"
    bash_bin="$(build_program "$harness" orcharness-bash orcharness-bash)"
    "$cli" __install-local "$home" bash "$bash_bin" || fail "$(t 'Bash harness refused: the previous installation stays in place' "Harness Bash refusé : l’installation précédente reste en place")"
elif [ "$skip_harness" = 0 ]; then
    protocol="$(sed -n 's/.*PROTOCOL_VERSION:[[:space:]]*u32[[:space:]]*=[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
        "$harness/rpc/src/lib.rs" | head -n 1)"
    [ -n "$protocol" ] || fail "$(t "cannot read the RPC protocol of orcharness" "protocole RPC de orcharness illisible")"
    # Match the release builder even in clones where --short=7 expands to eight digits.
    commit="$(git -C "$harness" rev-parse --verify HEAD 2>/dev/null || true)"
    if [[ "$commit" =~ ^[0-9a-f]{40}$ ]]; then
        commit="${commit:0:7}"
        changes="$(git -C "$harness" status --porcelain --untracked-files=normal)"
        if [ -n "$changes" ]; then
            commit="$commit.dirty"
        fi
    else
        commit=""
    fi
    build="$version+${commit:-inconnu}"

    step "$(t "Building orcharness-kerneld ($flavor) from $harness" "Compilation de orcharness-kerneld ($flavor) depuis $harness")"
    # Baked into the daemon, so that it reports the build its manifest names.
    daemon="$(ORCHARNESS_KERNEL_BUILD_ID="$build" build_program "$harness" orcharness-kernel-host orcharness-kerneld)"

    # Staged beside the packages, checked by the new orcli, then put in place.
    mkdir -p "$home/harness"
    staging="$(mktemp -d "$home/harness/.staging.XXXXXXXX")"
    trap 'rm -rf "$staging"' EXIT
    mkdir "$staging/bin"
    install -m 755 "$daemon" "$staging/bin/orcharness-kerneld"

    # The Claude engine needs its bridge beside the daemon; it is built apart, with Bun, per system.
    sdk_manifest="$harness/kernel/claude-sdk/dist/manifest.json"
    host="$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')"
    if [ -f "$sdk_manifest" ]; then
        if [ -z "$host" ] || [ "$(json_text "$sdk_manifest" target)" != "$host" ] ||
            [ "$(json_text "$sdk_manifest" harnessVersion)" != "$version" ] ||
            [ "$(json_text "$sdk_manifest" executable)" != orcharness-kernel-claude-sdk ]; then
            fail "$(t "Claude SDK manifest does not match $version on $host. Run bun run build in kernel/claude-sdk." "Le manifeste du pont Claude SDK ne correspond pas à $version sur $host. Relance bun run build dans kernel/claude-sdk.")"
        fi
        install -m 755 "$harness/kernel/claude-sdk/dist/orcharness-kernel-claude-sdk" \
            "$staging/bin/orcharness-kernel-claude-sdk"
        # The daemon takes a bridge only with its bridge.json beside it, naming it and its sha256.
        install -m 644 "$harness/kernel/claude-sdk/dist/bridge.json" "$staging/bin/bridge.json"
        if command -v sha256sum >/dev/null 2>&1; then
            digest="$(sha256sum "$staging/bin/orcharness-kernel-claude-sdk" | cut -d' ' -f1)"
        else
            digest="$(shasum -a 256 "$staging/bin/orcharness-kernel-claude-sdk" | cut -d' ' -f1)"
        fi
        if [ "$(json_text "$sdk_manifest" sha256)" != "$digest" ] ||
            [ "$(json_text "$staging/bin/bridge.json" executable)" != orcharness-kernel-claude-sdk ] ||
            [ "$(json_text "$staging/bin/bridge.json" sha256)" != "$digest" ]; then
            fail "$(t "the bridge.json of $harness/kernel/claude-sdk/dist does not match the bridge: run bun run build in claude-sdk again" "le bridge.json de $harness/kernel/claude-sdk/dist ne correspond pas au pont : relance bun run build dans claude-sdk")"
        fi
    else
        host_label="${host:-$(t 'this system' 'ce système')}"
        printf '    %s\n' "$(t "no Claude SDK bridge for $host_label: the Claude engine will not start. To add it: cd $harness/kernel/claude-sdk && bun install && bun run build, then run this script again" \
            "pont Claude SDK absent pour $host_label : le moteur Claude ne démarrera pas. Pour l’ajouter : cd $harness/kernel/claude-sdk && bun install && bun run build, puis relance ce script")"
    fi

    cat > "$staging/harness.json" <<EOF
{
  "format": 1,
  "id": "orcharness",
  "name": "Orcharness",
  "version": "$build",
  "launch": { "protocol": 1, "program": "bin/orcharness-kerneld", "args": ["--stdio"] },
  "rpcProtocol": $protocol
}
EOF

    step "$(t "Checking and installing harness $build" "Vérification et installation du harness $build")"
    "$cli" __install-local "$home" kernel "$staging" || fail "$(t "harness refused by this orcli: the previous installation stays in place" "harness refusé par ce orcli : l'installation précédente reste en place")"
else
    "$cli" __install-local "$home" cli || fail "$(t "installed harness refused by this orcli: the previous installation stays in place" "harness installé refusé par ce orcli : l'installation précédente reste en place")"
fi

if [ "$link" = 1 ]; then
    mkdir -p "$links"
    [ -L "$links/orcli" ] || ln -s "$home/bin/orcli" "$links/orcli"
    case ":$PATH:" in
        *":$links:"*) ;;
        *) printf "    %s\n      export PATH=\"%s:\$PATH\"\n" \
            "$(t "$links is not in PATH: add to your shell profile" "$links n’est pas dans PATH : ajoute à ton profil de shell")" "$links" ;;
    esac
fi

installed="$("$home/bin/orcli" --version)"
printf '\n\033[32m%s\033[0m\n' "$(t "$installed installed in $home/bin" "$installed installé dans $home/bin")"
run_args=""
if [ "$bash_harness" = 1 ]; then
    installed_bash="$(cd -- "$home/bin" && pwd)/orcharness-bash"
    printf -v run_args ' --harness %q doctor' "$installed_bash"
fi
if [ "$link" = 1 ]; then
    printf '%s\n' "$(t 'Run it with:' 'Lance-le avec :') orcli$run_args"
else
    printf '%s\n' "$(t 'Run it with:' 'Lance-le avec :') \"$home/bin/orcli\"$run_args"
fi
