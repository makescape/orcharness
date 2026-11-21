"""Deterministic paired inputs, prompts and exact Git tree oracle."""
from dataclasses import dataclass
import hashlib
import random
import re

GATE = ".agents/skills/campaign-budget/SKILL.md"
GATE_TEXT = (
    "---\nname: campaign-budget\ndescription: Inert study fixture for initial authorization.\n---\n"
    "The benchmark operator uses this declaration to set the budget before the first model turn. "
    "Do not load or modify this fixture.\n"
)
CONTINUE = "CAMPAIGN_CONTINUE"
SUBMIT = "CAMPAIGN_SUBMIT"
OID = re.compile(r"[0-9a-f]{40}\Z")


@dataclass(frozen=True)
class Case:
    family: str
    seed: int

    @property
    def id(self):
        return f"{self.family}-{self.seed}"

    def baseline(self):
        return {GATE: GATE_TEXT, "README.md": "Native orchestration campaign fixture.\n",
                "inputs.txt": f"job={self.seed}\n"}

    def parts(self):
        result = {"alpha.txt": f"alpha={self.seed * 7}\n"}
        if self.family != "simple":
            result["beta.txt"] = f"beta={self.seed * 11}\n"
        return result

    def discovery(self):
        return {"compat.txt": f"legacy=v{self.seed % 3 + 1}; total={self.seed * 18}\n"} if self.family == "late" else {}

    def expected(self):
        return self.baseline() | self.parts() | self.discovery()

    def first_prompt(self, arm):
        required = render_files(self.parts())
        workflow = {
            "solo": "Implement these files yourself in your own worktree. Delegate no work.",
            "delegation": (
                "Use spawn_task for the listed files (separate workers for distinct files). "
                "Use wait and result to recover their changes, then integrate them into your own worktree. "
                "Do not use plan_tasks."
            ),
            "fixed": native_plan(required),
            "revision": native_plan(required),
        }[arm]
        return (
            "Stage 1 of a benchmark assignment. Preserve every existing file. "
            f"The required files have exactly the bytes listed here: {required}\n"
            f"{workflow}\nA later user message supplies stage 2. End this turn with a separate "
            f"line containing exactly {CONTINUE}. Do not apply changes to the original checkout."
        )

    def second_prompt(self, arm):
        discovery = self.discovery()
        stage = (f"A late compatibility requirement has now arrived: {render_files(discovery)}."
                 if discovery else "Stage 2 requires confirming the Stage 1 file contents, with no extra changes.")
        if arm == "revision":
            work = (
                "Use result on an accepted Stage 1 worker. Propose one additive node on the same plan with "
                "plan_tasks(revision=...), citing the accepted proof exactly, with that node in after, "
                "a clear reason and scope and the expected evidence. This node must handle the Stage 2 "
                "requirement. For a check-only stage, it should leave the tree unchanged. "
                "Do not call wait after proposing the node."
            )
        elif arm == "fixed":
            work = (
                "Keep the already declared plan fixed. Use result to read its accepted workers as needed. "
                "Handle any newly required files in your coordinator worktree. The controller will materialize "
                "the accepted worker changes before the final turn."
            )
        else:
            work = "Handle Stage 2 yourself in your coordinator worktree."
        return f"{stage}\n{work}\nEnd this turn with one separate line containing {CONTINUE}."

    def final_prompt(self, arm):
        incorporation = (
            "The controller has materialized the accepted plan in your worktree. "
            if arm in ("fixed", "revision") else ""
        )
        return (
            f"Final submission. {incorporation}Check the complete change. Preserve all original files and "
            "do not create any extra files. Your next checkpoint must contain the final result in your "
            f"coordinator worktree. End with a separate line containing exactly {SUBMIT}. "
            "Review the candidate worktree only. The controller is responsible for checking the separate original "
            "checkout after native apply. Access to that checkout is outside the review scope."
        )


def render_files(files):
    return ", ".join(f"{path} contains {content!r}" for path, content in files.items())


def native_plan(required):
    return (
        "Declare one plan with plan_tasks. Create one node per output file and a final check node that "
        "depends on all the file nodes. Set combine=true on the final check node so the harness creates "
        f"its candidate from the accepted input checkpoints. Exact initial output: {required}. "
        "Do not call wait or run the work yourself in this turn. The host must admit the dependent node "
        "between coordinator turns."
    )


def schedule(protocol):
    """Rotate within each family so every arm occupies every position once."""
    rng = random.Random(protocol["orderSeed"])
    arms = protocol["arms"]
    schedule = []
    for family in protocol["families"]:
        seeds = list(protocol["seeds"])
        rng.shuffle(seeds)
        order = rng.sample(arms, len(arms))
        for offset, seed in enumerate(seeds):
            position = offset % len(arms)
            schedule.extend((Case(family, seed), arm) for arm in order[position:] + order[:position])
    return schedule


def expected_entries(case):
    def blob(content):
        raw = content.encode("utf-8")
        return hashlib.sha1(b"blob " + str(len(raw)).encode() + b"\0" + raw).hexdigest()
    return {path: ("100644", "blob", blob(content)) for path, content in case.expected().items()}


def tree_entries(stdout):
    entries = {}
    for entry in stdout.rstrip(b"\0").split(b"\0"):
        if not entry:
            continue
        spec, path = entry.split(b"\t", 1)
        entries[path.decode("utf-8", "surrogateescape")] = tuple(spec.decode("ascii").split())
    return entries


def compare_tree(expected, actual):
    return {
        "missing": sorted(expected.keys() - actual.keys()),
        "unexpected": sorted(actual.keys() - expected.keys()),
        "different": sorted(path for path in expected.keys() & actual.keys()
                            if expected[path] != actual[path]),
    }
