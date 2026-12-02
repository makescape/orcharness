#!/usr/bin/env bash
# Reference solution: the refactored package and the adapted visible tests.
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
rm -rf "$1/shopkit"
cp -r "$T/ref/." "$1/"
