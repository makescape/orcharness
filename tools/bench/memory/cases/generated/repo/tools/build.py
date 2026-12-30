"""Writes the modules that the service imports. Run by the release."""
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def build():
    values = json.loads((ROOT / "config/limits.json").read_text())
    lines = [f"{name.upper()} = {value}\n" for name, value in sorted(values.items())]
    (ROOT / "limits.py").write_text("".join(lines))


if __name__ == "__main__":
    build()
