#!/usr/bin/env bash
# Reference solution: the full miniq package.
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
rm -rf "$1/miniq"
cp -r "$T/ref/miniq" "$1/miniq"
