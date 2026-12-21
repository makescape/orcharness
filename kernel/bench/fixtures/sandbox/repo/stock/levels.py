"""Stock levels per warehouse, and the warehouses under their alert threshold."""

import tomllib
from pathlib import Path


def load_config(path: Path = Path("config/app.toml")) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


def alerts(levels: dict[str, int], config: dict) -> list[str]:
    warehouses = config["warehouses"]
    return sorted(
        name
        for name, level in levels.items()
        if name in warehouses and level < warehouses[name]["alert_below"]
    )
