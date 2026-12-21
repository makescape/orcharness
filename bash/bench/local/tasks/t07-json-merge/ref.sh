#!/usr/bin/env bash
cat > "$1/merge.py" <<'PY'
import argparse, json, sys


def merge(a, b):
    for k, v in b.items():
        if v is None:
            a.pop(k, None)
        elif isinstance(v, dict) and isinstance(a.get(k), dict):
            merge(a[k], v)
        elif isinstance(v, dict):
            a[k] = merge({}, v)
        else:
            a[k] = v
    return a


def main():
    p = argparse.ArgumentParser()
    p.add_argument("inputs", nargs="*")
    p.add_argument("-o", dest="out")
    try:
        a = p.parse_args()
    except SystemExit:
        sys.exit(2)
    if not a.out or len(a.inputs) < 2:
        print("usage", file=sys.stderr); sys.exit(2)
    res = {}
    for f in a.inputs:
        try:
            d = json.load(open(f))
        except (OSError, ValueError) as e:
            print("error: %s" % e, file=sys.stderr); sys.exit(2)
        if not isinstance(d, dict):
            print("error: top-level not an object", file=sys.stderr); sys.exit(2)
        merge(res, d)
    json.dump(res, open(a.out, "w"))


main()
PY
