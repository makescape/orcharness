#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
exec python3 -B "$T/../../../tc/pilotcase.py" verify resume-restart "$1"
