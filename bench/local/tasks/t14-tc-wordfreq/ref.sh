#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
C="$T/../../../tc/cases/wordfreq"
cp -r "$C/reference/." "$1/"
