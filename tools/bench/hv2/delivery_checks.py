"""Public delivery checks, run inside termorcharness's existing verification kernel."""
import re
from textwrap import indent


def checks(prompt, deliverables, notice, *, cart_regression=False, full_delivery=False):
    # The section template comes from the user's task, never from a grader.
    template = prompt.split("### RESULTS.md\n", 1)[1].split("```", 2)[1]
    headings = re.findall(r"^#{1,2} .+$", template, re.M)
    delivery = [
        {"name": "Deliver exactly the requested files and keep NOTICE.txt byte-identical",
         "code": f"""
from pathlib import Path
allowed = set({sorted(deliverables)!r})
files = set()
for p in Path('.').rglob('*'):
    if '.git' in p.parts or '__pycache__' in p.parts:
        continue
    if p.is_file() or p.is_symlink():
        files.add(p.as_posix())
files == allowed and not any(Path(p).is_symlink() for p in allowed) and Path('NOTICE.txt').read_bytes() == {notice!r}
""".lstrip()},
        {"name": "RESULTS.md must contain only the prescribed heading lines, in order",
         "code": f"""
from pathlib import Path
import re
results = Path('RESULTS.md')
results.is_file() and re.findall(r'^#{{1,2}} .+$', results.read_text(encoding='utf-8-sig'), re.M) == {headings!r}
""".lstrip()},
        {"name": "README.md must show three standalone python rex.py commands with their actual output on following lines",
         "code": r"""
from pathlib import Path
import re
import shlex
import subprocess
import sys

def verify_examples():
    readme = Path('README.md')
    if not readme.is_file():
        return False
    text = readme.read_text(encoding='utf-8-sig')
    commands = list(re.finditer(r'^[ \t]*(?:[$>][ \t]*)?(?:python|py)(?:[ \t]+-B)?[ \t]+rex\.py[ \t]+([^\n]+)', text, re.M))
    if len(commands) < 3:
        return False
    for i, example in enumerate(commands[:3]):
        try:
            completed = subprocess.run(
                [sys.executable, '-B', 'rex.py', *shlex.split(example[1])],
                capture_output=True, text=True, timeout=5,
            )
        except (ValueError, subprocess.TimeoutExpired):
            return False
        end = commands[i + 1].start() if i + 1 < len(commands) else len(text)
        displayed = {line.strip() for line in text[example.end():end].splitlines()}
        output = (completed.stdout or completed.stderr).strip()
        if not output or output not in displayed or completed.returncode not in {0, 1, 2}:
            return False
    return True

verify_examples()
""".lstrip()},
    ]
    if cart_regression or full_delivery:
        delivery.append({
            "name": (
                "test_shopkit.py must pass normally and fail an assertion when Cart.subtotal "
                "reuses a cached value after a catalog price change on the same cart. "
                "Assert the subtotal both before and after the price change."
            ),
            "code": mutation_check("test_shopkit", "cached", "detects_stale_subtotal", STALE_SUBTOTAL),
        })
    if full_delivery:
        delivery.extend([
            {
                "name": (
                    "test_corelib.py must pass normally and fail an assertion when the CSV parser "
                    "drops the final empty field after a quoted field followed by a comma. "
                    "Assert that the final empty field is preserved."
                ),
                "code": mutation_check("test_corelib", "csv", "detects_missing_csv_field", MISSING_CSV_FIELD),
            },
            {
                "name": (
                    "README.md must include a prose paragraph explaining the regex engine's actual "
                    "mechanism for avoiding exponential path exploration or backtracking."
                ),
                "code": REGEX_EXPLANATION,
            },
        ])
    return delivery


def mutation_check(module, mode, check_name, mutation):
    return f'''
import subprocess
import sys

probe = """
import sys
import unittest

sys.path.insert(0, ".")
if sys.argv[1] == "{mode}":
{indent(mutation, "    ")}

suite = unittest.defaultTestLoader.loadTestsFromName("{module}")
result = unittest.TextTestRunner().run(suite)
if result.errors or result.unexpectedSuccesses or not result.testsRun:
    sys.exit(2)
sys.exit(1 if result.failures else 0)
"""

def {check_name}():
    for mode, expected in (("normal", 0), ("{mode}", 1)):
        try:
            completed = subprocess.run(
                [sys.executable, "-I", "-B", "-c", probe, mode],
                capture_output=True, timeout=10,
            )
        except subprocess.TimeoutExpired:
            return False
        if completed.returncode != expected:
            return False
    return True

{check_name}()
'''.lstrip()


STALE_SUBTOTAL = '''
from shopkit.cart import Cart

original_subtotal = Cart.subtotal
cached = {}

def stale_subtotal(cart):
    key = (id(cart), tuple(cart.lines()))
    if key not in cached:
        # Keep the cart alive so its identity cannot be reused by another test.
        cached[key] = (cart, original_subtotal(cart))
    return cached[key][1]

Cart.subtotal = stale_subtotal
'''.strip()


MISSING_CSV_FIELD = '''
import corelib

parse_csv_line = corelib.parse_csv_line

def without_final_empty_field(line):
    if isinstance(line, str) and line.endswith('",'):
        line = line[:-1]
    return parse_csv_line(line)

corelib.parse_csv_line = without_final_empty_field
'''.strip()


REGEX_EXPLANATION = r'''
from pathlib import Path
import re

def explains_regex_complexity():
    readme = Path("README.md")
    if not readme.is_file():
        return False
    paragraphs = []
    prose = []
    fence = None
    for line in readme.read_text(encoding="utf-8-sig").splitlines():
        marker = re.match(r"^ {0,3}(`{3,}|~{3,})(.*)$", line)
        if fence:
            if (marker and marker[1][0] == fence[0]
                    and len(marker[1]) >= len(fence) and not marker[2].strip()):
                fence = None
            continue
        if marker or not line.strip() or re.match(r"^ {0,3}#{1,6}\s", line):
            paragraphs.append(" ".join(prose))
            prose.clear()
            if marker:
                fence = marker[1]
            continue
        if not line.startswith(("    ", "\t")):
            prose.append(line.strip())
    paragraphs.append(" ".join(prose))
    subject = re.compile(r"\b(regex|regexp|regular expression|matcher|matching engine)\b", re.I)
    cost = re.compile(r"\b(exponential\w*|backtrack\w*)\b", re.I)
    mechanism = re.compile(
        r"\b(memoiz\w*|memois\w*|cach\w*|deduplicat\w*|merg\w*|reus\w*|"
        r"visited|remembers?|dynamic programming|state simulation|DFA|automaton|automata|"
        r"re-explore|revisit|recomput\w*)\b|\b(?:state|instruction|position)s?\b[^.]{0,80}\bonce\b",
        re.I,
    )
    return any(subject.search(p) and cost.search(p) and mechanism.search(p) for p in paragraphs)

explains_regex_complexity()
'''.lstrip()
