#!/usr/bin/env python3
"""Replays the checks of a orcharness-kernel case.json without their harness.

usage: tcverify.py CASE_DIR WORKDIR
CASE_DIR holds case.json, oracle.py and repo/ (initial state). Supported check types:
`cell` (Python code whose last expression must be true, `{case}` replaced by CASE_DIR, cwd = WORKDIR),
`unchanged` (file identical to repo/), `onlyChanged` (only these files differ from repo/; __pycache__ and
.pyc ignored). Prints the label of the first failing check, otherwise PASS on the last line.
"""
import ast, json, os, subprocess, sys

case, work = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
spec = json.load(open(os.path.join(case, "case.json")))
repo = os.path.join(case, "repo")


def files(root):
    out = {}
    for r, ds, fs in os.walk(root):
        ds[:] = [d for d in ds if d != "__pycache__" and d != ".git"]
        for f in fs:
            if f.endswith(".pyc"):
                continue
            p = os.path.join(r, f)
            out[os.path.relpath(p, root)] = open(p, "rb").read()
    return out


RUNNER = (
    "import ast, sys\n"
    "src = sys.stdin.read()\n"
    "tree = ast.parse(src)\n"
    "last = tree.body.pop()\n"
    "ns = {'__name__': '__main__'}\n"
    "exec(compile(tree, 'cell', 'exec'), ns)\n"
    "val = eval(compile(ast.Expression(last.value), 'cell', 'eval'), ns) if isinstance(last, ast.Expr) else True\n"
    "sys.exit(0 if val else 1)\n"
)


def fail(label, extra=""):
    print("FAIL: " + label + (("\n" + extra) if extra else ""))
    sys.exit(1)


for ch in spec["checks"]:
    label = ch.get("label", "?")
    if "unchanged" in ch:
        a, b = os.path.join(repo, ch["unchanged"]), os.path.join(work, ch["unchanged"])
        if not os.path.exists(b) or open(a, "rb").read() != open(b, "rb").read():
            fail(label)
    elif "onlyChanged" in ch:
        before, after = files(repo), files(work)
        changed = {p for p in set(before) | set(after) if before.get(p) != after.get(p)}
        extra = sorted(changed - set(ch["onlyChanged"]))
        if extra:
            fail(label, "unexpected changes: " + ", ".join(extra))
    elif "cell" in ch:
        code = ch["cell"].replace("{case}", case)
        r = subprocess.run([sys.executable, "-B", "-c", RUNNER], input=code, cwd=work, capture_output=True, text=True, timeout=300)
        if r.returncode != 0:
            fail(label, (r.stdout + r.stderr)[-600:])
    else:
        fail(label + " (unsupported check type)")
print("PASS")
