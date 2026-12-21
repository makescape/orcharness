#!/usr/bin/env python3
"""Prepares, for the orcharness-kernel harness (sdk-only arm), a folder of cases without solutions or mutants.

usage: stage_cases.py OUT_DIR name [name...]   (name = ladder case, or task bench/local/tasks/tNN-xxx)
- ladder case: case.json + oracle.py + repo/;
- local task: repo/ = output of setup.sh, verify.sh and its hidden files, a generated case.json (instructions, a check that
  runs verify.sh); ref.sh and ref/ are not copied.
"""
import json, os, shutil, subprocess, sys, tempfile

H = os.path.dirname(os.path.abspath(__file__))
TASKS = os.path.join(os.path.dirname(H), "local", "tasks")
out = os.path.abspath(sys.argv[1])
os.makedirs(out, exist_ok=True)
for name in sys.argv[2:]:
    dst = os.path.join(out, name)
    shutil.rmtree(dst, ignore_errors=True)
    ladder = os.path.join(H, "cases", name)
    if os.path.isdir(ladder):
        os.makedirs(dst)
        for f in ("case.json", "oracle.py"):
            shutil.copy(os.path.join(ladder, f), dst)
        shutil.copytree(os.path.join(ladder, "repo"), os.path.join(dst, "repo"))
        continue
    task = os.path.join(TASKS, name)
    shutil.copytree(task, dst, ignore=shutil.ignore_patterns("ref", "ref.sh", "task.md", "meta.json", "__pycache__"))
    subprocess.run(["bash", os.path.join(task, "setup.sh"), os.path.join(dst, "repo")], check=True)
    cell = ("import os, subprocess\nr = subprocess.run(['bash', '{case}/verify.sh', os.getcwd()], capture_output=True, text=True)\n"
            "print(r.stdout[-1500:], r.stderr[-500:])\nr.stdout.strip().splitlines()[-1:] == ['PASS']")
    json.dump({"title": name, "goal": "task of bench/local", "turns": [open(os.path.join(task, "task.md")).read().strip()],
               "checks": [{"label": "verify.sh passes", "cell": cell}]}, open(os.path.join(dst, "case.json"), "w"), indent=2)
print("staged", len(sys.argv) - 2, "cases in", out)
