#!/usr/bin/env bash
# Builds a native orcli package on Linux x86_64, macOS arm64 or Windows x64 (Git Bash).
# Each output contains orcli-<target>.tar.gz, SHA256SUMS and the installer for the host.
# Store each native output under <matrix-dir>/<target>, then use --assemble to verify all
# three archives and produce a single SHA256SUMS and both installers for the release.
# The CLI archive and the harness package share one workspace version and one release tag.
#
#   scripts/package-release.sh [--assemble <matrix-dir>] [--out <dir>]
set -euo pipefail

step() { printf '\033[33m==> %s\033[0m\n' "$1"; }
fail() { printf 'error: %s\n' "$1" >&2; exit 1; }

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="$root/dist/release"
matrix=""
targets=(x86_64-unknown-linux-gnu aarch64-apple-darwin x86_64-pc-windows-msvc)
while [ $# -gt 0 ]; do
    case "$1" in
        --out) [ $# -ge 2 ] || fail "--out expects a folder"; out="$2"; shift 2 ;;
        --assemble) [ $# -ge 2 ] || fail "--assemble expects a matrix folder"; matrix="$2"; shift 2 ;;
        -h|--help) sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) fail "unknown option: $1 (see --help)" ;;
    esac
done
sums() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
version="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$root/../../Cargo.toml" | head -n 1)"
[ -n "$version" ] || fail "missing workspace version"
windows_installer() {
    cp "$root/scripts/install-release.ps1" "$work/release/install.ps1"
    cp "$root/scripts/install.cmd" "$work/release/install.cmd"
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/release"

if [ -n "$matrix" ]; then
    archives=()
    for target in "${targets[@]}"; do
        archive="orcli-$target.tar.gz"
        platform="$matrix/$target"
        if [ ! -f "$platform/$archive" ] || [ ! -f "$platform/SHA256SUMS" ]; then
            fail "missing $archive or SHA256SUMS in $platform"
        fi
        cp "$platform/$archive" "$work/release/"
        expected="$(awk -v name="$archive" '{ sub(/\r$/, "") } $2 == name || $2 == "*" name { print $1 }' "$platform/SHA256SUMS")"
        actual="$(sums "$work/release/$archive" | cut -d' ' -f1)"
        [ "$actual" = "$expected" ] || fail "$archive does not match $platform/SHA256SUMS"
        program=orcli
        [ "$target" != x86_64-pc-windows-msvc ] || program=orcli.exe
        entry="orcli-$version-$target/$program"
        (cd "$work/release" && tar -tzf "$archive" "$entry" >/dev/null) \
            || fail "$archive does not contain $entry"
        archives+=("$archive")
    done
    cp "$root/scripts/install-release.sh" "$work/release/install.sh"
    windows_installer
else
    target="$(rustc -vV | sed -n 's/^host: //p')"
    case "$target" in
        x86_64-unknown-linux-gnu|aarch64-apple-darwin) program=orcli ;;
        x86_64-pc-windows-msvc) program=orcli.exe ;;
        *) fail "unsupported Rust host: $target" ;;
    esac
    # Published binaries must omit the builder's home. Cargo's encoded flags keep paths that
    # contain spaces together. Windows rustc uses native paths even when invoked from Git Bash.
    builder_home="$HOME"
    if [ "$program" = orcli.exe ]; then
        builder_home="$(cygpath -w "$builder_home")"
    fi
    encoded_flags=${CARGO_ENCODED_RUSTFLAGS:-}
    if [ -z "$encoded_flags" ] && [ -n "${RUSTFLAGS:-}" ]; then
        read -r -a rust_flags <<< "$RUSTFLAGS"
        printf -v encoded_flags '%s\x1f' "${rust_flags[@]}"
        encoded_flags=${encoded_flags%$'\x1f'}
    fi
    encoded_flags="${encoded_flags:+$encoded_flags$'\x1f'}--remap-path-prefix=$builder_home=/build"
    if [ "$program" = orcli.exe ]; then
        # A Windows installation should not need the MSVC redistributable for orcli itself.
        encoded_flags+=$'\x1f-Ctarget-feature=+crt-static'
    fi
    export CARGO_ENCODED_RUSTFLAGS="$encoded_flags"
    export ORCLI_RELEASE_BUILD=1

    step "Building orcli $version ($target)"
    (cd "$root" && cargo build --release --locked --target "$target" --target-dir target)
    binary="$root/target/$target/release/$program"
    ! LC_ALL=C grep -qaF -- "$builder_home" "$binary" || fail "orcli still names the builder's home"
    [ "$("$binary" --version)" = "orcli $version" ] || fail "orcli does not match the workspace version"
    app="orcli-$version-$target"
    archive="orcli-$target.tar.gz"
    mkdir -p "$work/$app"
    cp "$binary" "$root/README.md" "$root/LICENSE" "$work/$app/"
    (cd "$work" && COPYFILE_DISABLE=1 tar -czf "release/$archive" "$app")
    archives=("$archive")
    if [ "$program" = orcli.exe ]; then
        windows_installer
    else
        cp "$root/scripts/install-release.sh" "$work/release/install.sh"
    fi
fi

(cd "$work/release" && sums "${archives[@]}" > SHA256SUMS)
mkdir -p "$out"
cp "$work/release/"* "$out/"
step "Release files in $out"
ls -l "$out"
