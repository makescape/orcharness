Write a command-line tool `merge.py` (Python 3, standard library only) in the current directory:

    python3 merge.py base.json override1.json [override2.json ...] -o out.json

It reads two or more JSON files and writes their deep merge to `out.json` (pretty-printed or not, any valid JSON), later files taking precedence:
- objects are merged recursively, key by key;
- any other value (including arrays) from a later file replaces the earlier value (arrays are NOT concatenated);
- a key whose later value is `null` is removed from the result (even if the key did not exist before: it is simply absent);
- only the top-level of each file may be assumed to be an object.
Errors: if an input file is missing, is not valid JSON, or its top-level is not an object, print a message on stderr, exit with status 2, and do not create or modify `out.json`.
Missing `-o` or fewer than two inputs: exit status 2 as well.
Check your work with a few example files of your own.
