#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W"
python3 - "$W/words.txt" <<'PY'
import random, sys
r = random.Random(3)
vocab = "the a of and to in is it that was for on are with as his they at be this from have or by one had not but what all were when we there can an your which their said if do will each about how up out them then she many some so these would other into has more her two like him see time could no make than first been its who now people my made over did down only way find use may water long little very after words called just where most know".split()
out = []
for i in range(60):
    n = r.randrange(6, 16)
    ws = [r.choice(vocab) if r.random() < .8 else r.choice(vocab[:6]) for _ in range(n)]
    ws[0] = ws[0].capitalize()
    if i % 7 == 0: ws[1] = "don't"
    if i % 11 == 0: ws[2] = ws[2].upper()
    out.append(" ".join(ws) + r.choice([".", "!", "?", ";", ","]))
open(sys.argv[1], "w").write("\n".join(out) + "\n")
PY
