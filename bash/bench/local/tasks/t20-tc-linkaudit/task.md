Audit the Markdown links under docs/agents recursively. For each local relative
link, resolve its destination relative to the Markdown file containing it. Ignore
external URLs and fragment-only links. Strip a trailing fragment from a local
path. Leave the fixture unchanged. In your final answer include exactly one
RESULT line, followed by a compact JSON object on the same line, with the number
of local relative links checked under "checked" and an array of [source, target]
pairs under "broken". Use source paths relative to the project root and the
original target spelling from the Markdown, and include every broken link once.
