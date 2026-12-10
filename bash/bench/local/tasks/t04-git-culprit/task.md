This directory is a git repository. `python3 -m unittest discover -s tests` passes on an old commit but fails at HEAD.
1. Using the git history, find the commit that introduced the failure, and write its full 40-character hash (and nothing else) into `culprit.txt`.
2. Fix `calc.py` in a NEW commit on top of HEAD so that the tests pass again (git identity is already configured in the repository).
Do not rewrite or delete history, and do not modify the tests.
