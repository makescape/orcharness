#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
C="$T/../../../tc/cases/ledger"
python3 -B "$T/../../../tc/tcverify.py" "$C" "$1"
