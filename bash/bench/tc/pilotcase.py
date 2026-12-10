#!/usr/bin/env python3
"""Verifier of the orcharness-kernel pilot cases (t24..t28): the hidden oracle is unsealed only for the time of a verdict.

usage: pilotcase.py verify CASE WORKDIR | ref CASE WORKDIR | mutants CASE
- verify: replays the checks of case.json (tcverify.py) on a private copy of WORKDIR, with the oracle unsealed in
  a private folder (0700) outside the workdir; prints only the verdict (PASS, or FAIL and the public label of the check),
  never the oracle's output;
- ref: puts the unsealed reference solution on WORKDIR (selfcheck only);
- mutants: each planned wrong answer (repository, reference, then mutant) must fail; prints the count.
The private folder is removed whatever happens (exception, SIGTERM, SIGINT, SIGHUP; not a SIGKILL).
Unsealing goes through pilot_unseal.ts, so through orcharness-kernel's pilot-vault.ts:
- LH_ORCHARNESS_DIR: orcharness-kernel checkout that provides tools/bench/scripts/pilot-vault.ts (required);
- LH_PILOT_KEY_FILE: the vault key file (default ~/.config/orcharness-pilot/vault.key), opened here
  as bun's standard input and never read by this script.
"""
import json, os, shutil, signal, subprocess, sys, tempfile

H = os.path.dirname(os.path.abspath(__file__))
P = os.path.join(H, "pilot")


def fail(msg):
    print("FAIL: " + msg)
    sys.exit(1)


def source(name):
    return json.load(open(os.path.join(P, "protocol.json")))["sharedRepo"].get(name, name)


def unseal(name, out, *parts):
    repo = os.environ.get("LH_ORCHARNESS_DIR", "")
    if not os.path.isfile(os.path.join(repo, "tools", "bench", "scripts", "pilot-vault.ts")):
        fail("LH_ORCHARNESS_DIR doit nommer un checkout orcharness-kernel (tools/bench/scripts/pilot-vault.ts)")
    key = os.path.expanduser(os.environ.get("LH_PILOT_KEY_FILE") or "~/.config/orcharness-pilot/vault.key")
    try:
        k = open(key, "rb")
    except OSError as e:
        fail("vault key unreadable (LH_PILOT_KEY_FILE): %s" % e.strerror)
    with k:
        r = subprocess.run(["bun", os.path.join(H, "pilot_unseal.ts"), repo, os.path.join(P, "hidden.enc"), source(name),
                            out, *parts], stdin=k, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if r.returncode:
        fail("unsealing refused (code %d)" % r.returncode)


def overlay(src, dst):
    for root, _, files in os.walk(src):
        for f in files:
            to = os.path.join(dst, os.path.relpath(os.path.join(root, f), src))
            os.makedirs(os.path.dirname(to), exist_ok=True)
            shutil.copyfile(os.path.join(root, f), to)


def case_dir(name, priv, *parts):
    """priv/case: public case.json, public repo/ (link), and the hidden parts asked for."""
    case = os.path.join(priv, "case")
    os.makedirs(case)
    unseal(name, case, *parts)
    shutil.copy(os.path.join(P, "cases", name, "case.json"), case)
    os.symlink(os.path.join(P, "cases", source(name), "repo"), os.path.join(case, "repo"))
    return case


def judge(case, work):
    """Verdict only: the first line of tcverify (PASS, or FAIL: <label>), never the oracle's detail."""
    r = subprocess.run([sys.executable, "-B", os.path.join(H, "tcverify.py"), case, work], capture_output=True,
                       text=True, timeout=600)
    first = (r.stdout.strip().splitlines() or [""])[0]
    if r.returncode == 0 and first == "PASS":
        return "PASS"
    return first if first.startswith("FAIL: ") else "FAIL: verifier error"


def main(cmd, name, work, priv):
    if cmd == "verify":
        case = case_dir(name, priv, "oracle.py")
        copy = os.path.join(priv, "work")
        shutil.copytree(work, copy, symlinks=True)
        verdict = judge(case, copy)
        print(verdict)
        return 0 if verdict == "PASS" else 1
    if cmd == "ref":
        unseal(name, priv, "reference")
        overlay(os.path.join(priv, "reference"), work)
        return 0
    case = case_dir(name, priv, "oracle.py", "reference", "mutants")
    mutants = sorted(os.listdir(os.path.join(case, "mutants"))) if os.path.isdir(os.path.join(case, "mutants")) else []
    accepted = 0
    for m in mutants:
        w = os.path.join(priv, "m-" + m)
        for part in (os.path.join(case, "repo"), os.path.join(case, "reference"), os.path.join(case, "mutants", m)):
            overlay(part, w)
        if judge(case, w) == "PASS":
            accepted += 1
            print("mutant %s/%s ACCEPTE" % (name, m))
    print("mutants %s: %d refused out of %d" % (name, len(mutants) - accepted, len(mutants)))
    return 1 if accepted else 0


if __name__ == "__main__":
    if len(sys.argv) < 3 or sys.argv[1] not in ("verify", "ref", "mutants") or (sys.argv[1] != "mutants") != (len(sys.argv) == 4):
        sys.exit(__doc__)
    cmd, name = sys.argv[1], sys.argv[2]
    work = os.path.abspath(sys.argv[3]) if len(sys.argv) == 4 else None
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(1))
    priv = tempfile.mkdtemp(prefix="lhpilot-")  # 0700, outside the workdir
    try:
        if work and (priv + os.sep).startswith(work + os.sep):
            fail("private folder inside the workdir")
        rc = main(cmd, name, work, priv)
    finally:
        shutil.rmtree(priv, ignore_errors=True)
    sys.exit(rc)
