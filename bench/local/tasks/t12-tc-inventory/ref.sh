#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
cp "$T/ref_inventory.py" "$1/inventory.py"
cp "$T/ref_test_extra.py" "$1/test_extra.py"
