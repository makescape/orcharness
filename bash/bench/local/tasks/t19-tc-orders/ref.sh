#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
C="$T/../../../tc/cases/orders"
cp -r "$C/reference/." "$1/"
