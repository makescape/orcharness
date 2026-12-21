#!/usr/bin/env python3
"""Generates bench/local/tasks/t13..t20 and t24..t28 from bench/tc/cases, code-mode and pilot (cases of the
orcharness-kernel bench)."""
import json, os

H = os.path.dirname(os.path.abspath(__file__))
TASKS = os.path.join(os.path.dirname(H), "local", "tasks")
CASES = ["slug", "wordfreq", "ratelimit", "ledger", "slots", "exprcalc", "orders"]


def w(path, text, exe=False):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    open(path, "w").write(text)
    if exe:
        os.chmod(path, 0o755)


HEAD = '#!/usr/bin/env bash\nset -eu\nT="$(cd "$(dirname "$0")" && pwd)"\nC="$T/../../../tc/cases/%s"\n'
for i, name in enumerate(CASES):
    d = os.path.join(TASKS, "t%02d-tc-%s" % (13 + i, name))
    spec = json.load(open(os.path.join(H, "cases", name, "case.json")))
    turns = spec["turns"]
    if len(turns) == 1:
        prompt = turns[0]
    else:
        prompt = ("Do these %d steps in order, in the same working directory. Each step is a message that arrives only "
                  "after the previous one was completed; the final state must satisfy all of them.\n\n" % len(turns)) + \
                 "\n\n".join("Step %d: %s" % (k + 1, t) for k, t in enumerate(turns))
    w(d + "/task.md", prompt + "\n")
    w(d + "/setup.sh", HEAD % name + 'mkdir -p "$1"\ncp -r "$C/repo/." "$1/"\n', True)
    w(d + "/verify.sh", HEAD % name + 'python3 -B "$T/../../../tc/tcverify.py" "$C" "$1"\n', True)
    w(d + "/ref.sh", HEAD % name + 'cp -r "$C/reference/." "$1/"\n', True)

d = os.path.join(TASKS, "t20-tc-linkaudit")
sys_path = '"$T/../../../tc/code-mode"'
w(d + "/task.md", '''Audit the Markdown links under docs/agents recursively. For each local relative
link, resolve its destination relative to the Markdown file containing it. Ignore
external URLs and fragment-only links. Strip a trailing fragment from a local
path. Leave the fixture unchanged. In your final answer include exactly one
RESULT line, followed by a compact JSON object on the same line, with the number
of local relative links checked under "checked" and an array of [source, target]
pairs under "broken". Use source paths relative to the project root and the
original target spelling from the Markdown, and include every broken link once.
''')
w(d + "/setup.sh", '#!/usr/bin/env bash\nset -eu\nT="$(cd "$(dirname "$0")" && pwd)"\nmkdir -p "$1"\n'
  'python3 -B - "$T/../../../tc/code-mode" "$1" <<\'PY\'\nimport sys\nfrom pathlib import Path\nsys.path.insert(0, sys.argv[1])\nimport workload\nworkload.fixture(Path(sys.argv[2]))\nPY\n', True)
w(d + "/verify.sh", '''#!/usr/bin/env bash
set -u
T="$(cd "$(dirname "$0")" && pwd)"
[ -n "${LH_FINAL_TEXT:-}" ] && [ -s "$LH_FINAL_TEXT" ] || { echo "no final answer"; exit 1; }
python3 -B - "$T/../../../tc/code-mode" "$1" "$LH_FINAL_TEXT" <<'PY' || exit 1
import sys, tempfile
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import workload
root = Path(sys.argv[2])
ref = Path(tempfile.mkdtemp()); workload.fixture(ref)
if workload.snapshot(root) != workload.snapshot(ref):
    print("fixture modified"); sys.exit(1)
try:
    workload.check(open(sys.argv[3]).read(), workload.expected(root))
except ValueError as e:
    print("answer rejected: %s" % str(e)[:300]); sys.exit(1)
PY
echo PASS
''', True)
w(d + "/ref.sh", '''#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
python3 -B - "$T/../../../tc/code-mode" "$1" > "$LH_FINAL_TEXT" <<'PY'
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import workload
print("RESULT " + json.dumps(workload.expected(Path(sys.argv[2]))))
PY
''', True)
# Pilot cases (t24..t28): the first turn's instructions in task.md, all the turns and the planned actions (Stop,
# restart) in meta.json; the oracle stays sealed (hidden.enc), pilotcase.py unseals it for the time of a verdict.
PILOT = ["multifile", "tool-heavy", "long-context", "stop-continue", "resume-restart"]
protocol = json.load(open(os.path.join(H, "pilot", "protocol.json")))
PHEAD = '#!/usr/bin/env bash\nset -eu\nT="$(cd "$(dirname "$0")" && pwd)"\n'
for i, name in enumerate(PILOT):
    d = os.path.join(TASKS, "t%02d-pilot-%s" % (24 + i, name))
    spec = json.load(open(os.path.join(H, "pilot", "cases", name, "case.json")))
    source = protocol["sharedRepo"].get(name, name)
    meta = {"timeout": protocol["turnTimeout"], "max_turns": 100, "pilot": name, "turns": spec["turns"]}
    if spec.get("runtimeActions"):
        meta["runtimeActions"] = spec["runtimeActions"]
    w(d + "/task.md", spec["turns"][0] + "\n")
    w(d + "/meta.json", json.dumps(meta, indent=2) + "\n")
    w(d + "/setup.sh", PHEAD + 'mkdir -p "$1"\ncp -r "$T/../../../tc/pilot/cases/%s/repo/." "$1/"\n' % source, True)
    for cmd in ("verify", "ref"):
        w(d + "/%s.sh" % cmd, PHEAD + 'exec python3 -B "$T/../../../tc/pilotcase.py" %s %s "$1"\n' % (cmd, name), True)
print("generated", len(CASES) + 1 + len(PILOT), "tasks")
