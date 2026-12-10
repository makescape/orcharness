#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$1"
cp -r "$T/../../../tc/pilot/cases/long-context/repo/." "$1/"
