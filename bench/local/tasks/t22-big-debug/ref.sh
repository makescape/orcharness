#!/usr/bin/env bash
# Reference solution: the package with its six bugs fixed.
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
rm -rf "$1/plankit"
cp -r "$T/ref/plankit" "$1/plankit"
