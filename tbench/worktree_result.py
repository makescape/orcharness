"""Transfer only the coordinator's journaled result to Harbor's checkout."""

from __future__ import annotations

import json
import sqlite3
import subprocess
import sys
from contextlib import closing
from pathlib import Path


def git(repo: Path, *args: str, patch: bytes | None = None) -> bytes:
    return subprocess.run(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
         "-C", str(repo), *args],
        input=patch, stdout=subprocess.PIPE, check=True,
    ).stdout


def clean_head(repo: Path) -> str:
    root = Path(git(repo, "rev-parse", "--show-toplevel").decode().rstrip("\n")).resolve()
    if root != repo:
        raise ValueError("Harbor must start at the repository root")
    if git(repo, "status", "--porcelain=v1", "-z", "--untracked-files=all"):
        raise ValueError("Harbor's checkout has changes outside HEAD")
    return git(repo, "rev-parse", "--verify", "HEAD").decode().strip()


def transfer(repo: Path, journal: Path, baseline: str) -> None:
    repo = repo.resolve(strict=True)
    if clean_head(repo) != baseline:
        raise ValueError("Harbor's checkout moved during the run")
    with closing(sqlite3.connect(journal.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        roots = [
            (task, event) for task, payload in db.execute(
                "SELECT task_id, payload FROM events WHERE kind = 'task.created' ORDER BY seq"
            )
            if not (event := json.loads(payload)).get("worker")
        ]
        if len(roots) != 1:
            raise ValueError("expected one coordinator task in the journal")
        task, created = roots[0]
        if (created.get("inPlace") or created.get("repo") != str(repo)
                or created.get("base") != baseline):
            raise ValueError("coordinator task does not match the Harbor checkout and baseline")
        if db.execute(
            "SELECT 1 FROM events WHERE task_id = ? AND kind = 'turn.started' LIMIT 1", (task,)
        ).fetchone() is None:
            raise ValueError("the coordinator did not start a turn")
        row = db.execute(
            "SELECT payload FROM events WHERE task_id = ? AND kind = 'checkpoint.created' "
            "ORDER BY seq DESC LIMIT 1", (task,),
        ).fetchone()
    if row is None:
        return
    commit = json.loads(row[0])["commit"]
    if not isinstance(commit, str) or len(commit) not in (40, 64) or any(
        char not in "0123456789abcdef" for char in commit
    ):
        raise ValueError("invalid coordinator checkpoint")
    if git(repo, "rev-parse", "--verify", created["checkpointRef"]).decode().strip() != commit:
        raise ValueError("coordinator checkpoint differs from its Git ref")
    patch = git(repo, "diff", "--binary", "--no-ext-diff", "--no-textconv", baseline, commit, "--")
    if patch:
        git(repo, "apply", "--check", "--whitespace=nowarn", "-", patch=patch)
        git(repo, "apply", "--whitespace=nowarn", "-", patch=patch)


if __name__ == "__main__":
    try:
        if len(sys.argv) == 2:
            print(clean_head(Path(sys.argv[1]).resolve(strict=True)))
        elif len(sys.argv) == 4:
            transfer(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
        else:
            raise ValueError("usage: worktree_result.py REPO [JOURNAL BASELINE]")
    except (OSError, ValueError, KeyError, sqlite3.Error, subprocess.CalledProcessError) as error:
        sys.exit(f"Harbor worktree handoff: {error}")
