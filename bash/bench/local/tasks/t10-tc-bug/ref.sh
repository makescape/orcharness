#!/usr/bin/env bash
set -eu
W="$1"
sed -i 's|/ (len(valeurs) - 1)|/ len(valeurs)|; s|total \* 10, 1|total * 100, 1|' "$W/calc.py"
