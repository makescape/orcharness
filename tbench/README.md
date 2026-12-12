# Terminal-Bench credentials

The runner lends Codex only the ChatGPT access token and its account identifier.
Keep the operator's login on the host. The runner puts the values needed by the
trial in a private file, and the bench binary reads and removes that file at startup.

Do not pass credentials using Harbor's `--ae` flag. Harbor adds those environment
variables to every command it runs in the trial. Use the runner's file-based
credential options.
