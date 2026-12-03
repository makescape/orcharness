#!/usr/bin/env python3
"""Vérifieur des cas du pilote termorcharness (t24..t28) : l'oracle caché n'est descellé que le temps d'un verdict.

usage: pilotcase.py verify CAS WORKDIR | ref CAS WORKDIR | mutants CAS
- verify : rejoue les checks de case.json (tcverify.py) sur une copie privée de WORKDIR, avec l'oracle descellé dans
  un dossier privé (0700) hors du workdir ; n'affiche que le verdict (PASS, ou FAIL et l'étiquette publique du check),
  jamais la sortie de l'oracle ;
- ref : pose la solution de référence descellée sur WORKDIR (selfcheck seulement) ;
- mutants : chaque mauvaise réponse prévue (dépôt, référence, puis mutant) doit échouer ; affiche le compte.
Le dossier privé est supprimé quoi qu'il arrive (exception, SIGTERM, SIGINT, SIGHUP ; pas un SIGKILL).
Le descellement passe par pilot_unseal.ts, donc par pilot-vault.ts de termorcharness :
- LH_TERMORCH_DIR : checkout termorcharness qui fournit tools/bench/scripts/pilot-vault.ts (obligatoire) ;
- LH_PILOT_KEY_FILE : fichier de la clé du coffre (défaut ~/.config/termorcharness-pilot/vault.key), ouvert ici
  comme entrée standard de bun et jamais lu par ce script.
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
    repo = os.environ.get("LH_TERMORCH_DIR", "")
    if not os.path.isfile(os.path.join(repo, "tools", "bench", "scripts", "pilot-vault.ts")):
        fail("LH_TERMORCH_DIR doit nommer un checkout termorcharness (tools/bench/scripts/pilot-vault.ts)")
    key = os.path.expanduser(os.environ.get("LH_PILOT_KEY_FILE") or "~/.config/termorcharness-pilot/vault.key")
    try:
        k = open(key, "rb")
    except OSError as e:
        fail("clé du coffre illisible (LH_PILOT_KEY_FILE) : %s" % e.strerror)
    with k:
        r = subprocess.run(["bun", os.path.join(H, "pilot_unseal.ts"), repo, os.path.join(P, "hidden.enc"), source(name),
                            out, *parts], stdin=k, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if r.returncode:
        fail("descellement refusé (code %d)" % r.returncode)


def overlay(src, dst):
    for root, _, files in os.walk(src):
        for f in files:
            to = os.path.join(dst, os.path.relpath(os.path.join(root, f), src))
            os.makedirs(os.path.dirname(to), exist_ok=True)
            shutil.copyfile(os.path.join(root, f), to)


def case_dir(name, priv, *parts):
    """priv/case : case.json public, repo/ public (lien), et les parties cachées demandées."""
    case = os.path.join(priv, "case")
    os.makedirs(case)
    unseal(name, case, *parts)
    shutil.copy(os.path.join(P, "cases", name, "case.json"), case)
    os.symlink(os.path.join(P, "cases", source(name), "repo"), os.path.join(case, "repo"))
    return case


def judge(case, work):
    """Verdict seul : la première ligne de tcverify (PASS, ou FAIL: <étiquette>), jamais le détail de l'oracle."""
    r = subprocess.run([sys.executable, "-B", os.path.join(H, "tcverify.py"), case, work], capture_output=True,
                       text=True, timeout=600)
    first = (r.stdout.strip().splitlines() or [""])[0]
    if r.returncode == 0 and first == "PASS":
        return "PASS"
    return first if first.startswith("FAIL: ") else "FAIL: vérifieur en erreur"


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
    print("mutants %s : %d refusés sur %d" % (name, len(mutants) - accepted, len(mutants)))
    return 1 if accepted else 0


if __name__ == "__main__":
    if len(sys.argv) < 3 or sys.argv[1] not in ("verify", "ref", "mutants") or (sys.argv[1] != "mutants") != (len(sys.argv) == 4):
        sys.exit(__doc__)
    cmd, name = sys.argv[1], sys.argv[2]
    work = os.path.abspath(sys.argv[3]) if len(sys.argv) == 4 else None
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(1))
    priv = tempfile.mkdtemp(prefix="lhpilot-")  # 0700, hors du workdir
    try:
        if work and (priv + os.sep).startswith(work + os.sep):
            fail("dossier privé dans le workdir")
        rc = main(cmd, name, work, priv)
    finally:
        shutil.rmtree(priv, ignore_errors=True)
    sys.exit(rc)
