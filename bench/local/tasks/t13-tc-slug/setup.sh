#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
C="$T/../../../tc/cases/slug"
mkdir -p "$1"
cp -r "$C/repo/." "$1/"
