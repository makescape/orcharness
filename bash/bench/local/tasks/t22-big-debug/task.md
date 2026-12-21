This directory holds `plankit`, our task planner (dependencies, working-day calendar, billing, schedule cache, plan text import/export, CLI), with its tests under `tests/` (`python3 -m unittest discover -s tests`). Several tests are red and users have filed the reports below. Find and fix the root causes in `plankit/`. Some reports are not covered by any test yet, and a symptom can come from code you would not suspect at first: read the code, do not only make the red tests green.

Bug reports:

- "A two-day task that starts on a Friday is shown ending on the Saturday. Durations are in working days, so it should end on the Monday. Same thing around public holidays."
- "Invoice amounts are sometimes one cent below what accounting computes. Our rule is to round each amount to the cent, halves away from zero (2.125 gives 2.13); the VAT too."
- "Our scheduling service keeps planners alive and shares one schedule cache between teams that each have their own calendar. After someone adds or removes a holiday, the dates do not move until the service restarts."
- "Tasks with the same priority must be scheduled in the order they were added to the project. With ids like t2 and t10 we get t10 first."
- "Through the Python API, when I add a dependency or a tag to one task with `Project.add_dependency` / `Project.add_tag`, other tasks sometimes get it too, and then `check` reports a cycle that does not exist."
- "Plans saved by the Windows desktop tool (CRLF line endings) fail to import with 'invalid date', or end up with tags containing a stray character."

Do not modify the existing files under `tests/` (you may add new test files). Keep the public API unchanged. Use only the Python standard library. Keep the final answer concise: list each root cause you fixed.
