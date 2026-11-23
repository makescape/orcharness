"""Small policy model for the orchestration design discussion.

The event round trip tests state reconstruction and launch decisions. It does
not run agents, start processes, or implement durable storage.
"""

import json
import unittest


class Run:
    def __init__(self, variant, events=()):
        self.variant = variant
        self.events = [tuple(event) for event in events]
        self.dependencies = {}
        self.approvals = {}
        self.attempts = {}
        self.results = {}
        self.running = set()
        self.held = False
        for event in self.events:
            self.apply(*event)

    def apply(self, kind, step, value):
        if kind == "step":
            self.dependencies[step] = value
        elif kind == "admitted":
            self.running.add(step)
            self.attempts[step] = value
        elif kind == "completed":
            self.running.remove(step)
            self.results[step] = value
        elif kind == "stopped":
            self.running.remove(step)
        elif kind == "approval":
            self.approvals[step] = value
        elif kind == "hold":
            self.held = value
        else:
            raise ValueError(f"unknown event {kind}")

    def record(self, kind, step, value):
        self.apply(kind, step, value)
        self.events.append((kind, step, value))

    def add_step(self, step, dependencies=()):
        if self.variant == "fixed" and self.attempts:
            raise ValueError("fixed plan has already started")
        if step in self.dependencies or any(dep not in self.dependencies for dep in dependencies):
            raise ValueError("expected a new step with known dependencies")
        self.record("step", step, list(dependencies))
        self.advance_on_event()

    def advance_on_event(self):
        if self.variant != "coordinator":
            self.advance()

    def advance(self):
        if self.held:
            return
        for step, dependencies in self.dependencies.items():
            if (
                step not in self.attempts
                and all(dep in self.results for dep in dependencies)
                and (step != "apply" or self.approvals.get(step) == self.results["check"])
            ):
                self.record("admitted", step, 1)

    def complete(self, step, attempt, checkpoint):
        if step not in self.running or self.attempts[step] != attempt:
            return False
        self.record("completed", step, checkpoint)
        self.advance_on_event()
        return True

    def hold(self, on):
        self.record("hold", None, on)
        self.advance_on_event()

    def confirm_stopped(self, step, attempt):
        if step not in self.running or self.attempts[step] != attempt:
            return False
        self.record("stopped", step, attempt)
        return True

    def retry(self, step):
        if self.held or step in self.running or step in self.results:
            raise ValueError("step is held, still active or complete")
        self.record("admitted", step, self.attempts[step] + 1)

    def approve_apply(self, candidate):
        if self.results.get("check") != candidate or candidate is None:
            raise ValueError("approval must name the verified candidate")
        self.record("approval", "apply", candidate)
        self.advance_on_event()

    def reopen(self):
        restored = Run(self.variant, json.loads(json.dumps(self.events)))
        restored.advance_on_event()
        return restored

    def admitted_attempts(self, step):
        return [attempt for kind, name, attempt in self.events if kind == "admitted" and name == step]


class OrchestrationVariants(unittest.TestCase):
    variants = ("coordinator", "fixed", "adaptive")

    def planned_run(self, variant):
        run = Run(variant)
        # Plan installation is one action. A fixed plan installs every step before admission.
        for step, dependencies in [
            ("api", []), ("client", []), ("check", ["api", "client"]), ("apply", ["check"]),
        ]:
            run.record("step", step, dependencies)
        run.advance()
        return run

    def test_join_can_advance_while_the_coordinator_is_idle(self):
        for variant in self.variants:
            with self.subTest(variant=variant):
                run = self.planned_run(variant)
                self.assertTrue(run.complete("api", 1, "api-checkpoint"))
                self.assertNotIn("check", run.running)
                self.assertTrue(run.complete("client", 1, "client-checkpoint"))
                self.assertEqual("check" in run.running, variant != "coordinator")
                run.advance()
                self.assertIn("check", run.running)

    def test_adapting_to_a_discovered_dependency_costs_a_coordinator_decision(self):
        for variant in self.variants:
            with self.subTest(variant=variant):
                run = Run(variant)
                run.add_step("inspect")
                run.advance()
                self.assertTrue(run.complete("inspect", 1, "older-client-needs-migration"))
                if variant == "fixed":
                    with self.assertRaisesRegex(ValueError, "already started"):
                        run.add_step("migration", ["inspect"])
                    continue
                # A scripted coordinator decision supplies the new step in both variants.
                run.add_step("migration", ["inspect"])
                run = run.reopen()
                self.assertEqual("migration" in run.running, variant == "adaptive")
                run.advance()
                self.assertIn("migration", run.running)

    def test_reopen_reconciles_completion_recorded_before_admission(self):
        for variant in self.variants:
            with self.subTest(variant=variant):
                run = self.planned_run(variant)
                self.assertTrue(run.complete("api", 1, "api-checkpoint"))
                run.record("completed", "client", "client-checkpoint")
                self.assertEqual(run.admitted_attempts("check"), [])
                run = run.reopen().reopen()
                expected = [] if variant == "coordinator" else [1]
                self.assertEqual(run.admitted_attempts("check"), expected)
                run.advance()
                self.assertEqual(run.admitted_attempts("check"), [1])

    def test_reopen_holds_unknown_attempt_and_rejects_its_late_result_after_retry(self):
        for variant in self.variants:
            with self.subTest(variant=variant):
                run = self.planned_run(variant).reopen()
                run.advance()
                with self.assertRaisesRegex(ValueError, "still active"):
                    run.retry("api")
                self.assertTrue(run.confirm_stopped("api", 1))
                run.retry("api")
                run = run.reopen()
                self.assertTrue(run.complete("client", 1, "client-checkpoint"))
                self.assertFalse(run.complete("api", 1, "old-checkpoint"))
                self.assertFalse(run.confirm_stopped("api", 1))
                self.assertNotIn("api", run.results)
                run.advance()
                self.assertEqual(run.admitted_attempts("check"), [])
                self.assertTrue(run.complete("api", 2, "replacement-checkpoint"))
                self.assertFalse(run.complete("api", 2, "duplicate"))
                self.assertEqual(run.results["api"], "replacement-checkpoint")
                self.assertEqual(run.admitted_attempts("api"), [1, 2])
                run.advance()
                self.assertEqual(run.admitted_attempts("check"), [1])

    def test_hold_survives_restart_and_apply_requires_exact_candidate_approval(self):
        for variant in self.variants:
            with self.subTest(variant=variant):
                run = self.planned_run(variant)
                run.hold(True)
                run = run.reopen()
                self.assertTrue(run.complete("api", 1, "api-checkpoint"))
                self.assertTrue(run.complete("client", 1, "client-checkpoint"))
                run.advance()
                self.assertNotIn("check", run.attempts)
                run.hold(False)
                run.advance()
                self.assertTrue(run.complete("check", 1, "verified-tree"))
                with self.assertRaisesRegex(ValueError, "verified candidate"):
                    run.approve_apply("different-tree")
                run = run.reopen()
                run.advance()
                self.assertNotIn("apply", run.attempts)
                run.approve_apply("verified-tree")
                run.advance()
                self.assertIn("apply", run.attempts)


if __name__ == "__main__":
    unittest.main(verbosity=2)
