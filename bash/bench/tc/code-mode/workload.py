"""Deterministic Markdown workload and acceptance check for the three runners."""

import json
from pathlib import Path
import re

PROMPT = """Audit the Markdown links under docs/agents recursively. For each local relative
link, resolve its destination relative to the Markdown file containing it. Ignore
external URLs and fragment-only links. Strip a trailing fragment from a local
path. Leave the fixture unchanged. In your final answer include exactly one
RESULT line, followed by a compact JSON object on the same line, with the number
of local relative links checked under "checked" and an array of [source, target]
pairs under "broken". Use source paths relative to the project root and the
original target spelling from the Markdown, and include every broken link once."""

RESULT = re.compile(r"^\s*RESULT\s+(\{[^\n]+\})\s*$", re.MULTILINE)


def fixture(root):
    # Keep the contents synthetic, including the filenames.
    paths = [f"docs/agents/{section}/page-{i:02}.md"
             for section in ("access", "runtime", "tools") for i in range(1, 7)]
    for index, name in enumerate(paths):
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        cross = paths[(index + 6) % len(paths)].removeprefix("docs/agents/")
        sibling = f"page-{index % 6 + 1:02}.md"
        missing = f"missing-{index // 3:02}.md" if index % 3 == 0 else "page-01.md"
        path.write_text(
            "# Reference\n\n"
            f"[Section](../{cross})\n[Page]({sibling}#reference)\n"
            f"[Related]({missing})\n"
            "[Index](#reference)\n[External](https://example.org/guide)\n",
            encoding="utf-8",
        )


def snapshot(root):
    return {str(p.relative_to(root)): p.read_bytes() for p in root.rglob("*") if p.is_file()}


def expected(root):
    checked, broken = 0, []
    for path in sorted((root / "docs/agents").rglob("*.md")):
        for target in re.findall(r"\[[^\]]+\]\(([^)]+)\)", path.read_text(encoding="utf-8")):
            if target.startswith(("#", "https://")):
                continue
            checked += 1
            if not (path.parent / target.split("#", 1)[0]).is_file():
                broken.append([str(path.relative_to(root)), target])
    return {"checked": checked, "broken": broken}


def check(answer, oracle):
    matches = RESULT.findall(answer)
    if len(matches) != 1:
        raise ValueError("Expected exactly one RESULT line")
    result = json.loads(matches[0])
    if not isinstance(result, dict) or type(result.get("checked")) is not int:
        raise ValueError("RESULT.checked must be an integer")
    pairs = result.get("broken")
    if not isinstance(pairs, list) or any(
        not isinstance(pair, list) or len(pair) != 2 or any(not isinstance(v, str) for v in pair)
        for pair in pairs
    ):
        raise ValueError("RESULT.broken must contain [source, target] pairs")
    if result["checked"] != oracle["checked"] or sorted(pairs) != sorted(oracle["broken"]):
        raise ValueError(f"Answer differs from oracle: {result}")
    return result
