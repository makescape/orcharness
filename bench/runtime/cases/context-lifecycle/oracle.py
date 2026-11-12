from pathlib import Path
import json
from ledger import total
assert total([2, -3, 8]) == 7
assert total([]) == 0
assert Path("receipt.txt").read_text() == "INIT\n"
assert json.loads(Path("export.json").read_text()) == {"label":"CEDAR", "schema":3, "total":7}
