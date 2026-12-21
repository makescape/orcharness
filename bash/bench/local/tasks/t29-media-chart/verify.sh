#!/usr/bin/env bash
set -u
W="$1"
test -f "$W/chart.png" || { echo "chart.png missing"; exit 1; }
got="$(tr -s ' \t\n' ' ' < "$W/answer.txt" 2>/dev/null | sed 's/^ //; s/ $//')"
[ "$got" = "MAR 1067" ] || { echo "answer.txt: '$got'"; exit 1; }
echo PASS
