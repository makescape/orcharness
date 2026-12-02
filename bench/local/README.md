# Comparatif local rapide (sans Harbor, sans Docker)

leanharness (backend `claude`, sandbox bubblewrap, un seul outil `bash`) contre `claude -p` seul
(Claude Code avec ses outils natifs), même modèle, même binaire `claude`, même login OAuth de l'hôte.

- `tasks/tNN-*/` : `task.md` (consigne), `setup.sh <workdir>` (répertoire de départ neuf et déterministe),
  `verify.sh <workdir>` (affiche `PASS` en dernière ligne), `ref.sh <workdir>` (solution de référence,
  sert à valider le vérificateur), `hidden_test.py` éventuel (jamais visible par l'agent).
- `run.py run --out DIR` : joue chaque tâche avec les deux bras (ordre alterné d'une tâche à l'autre),
  écrit `DIR/results.jsonl`, `DIR/runs/<tâche>/<bras>/` (flux brut, journal, verdict, workdir final) et
  `DIR/rapport.md`. Relancer la même commande reprend après une interruption.
- `run.py report --out DIR` : régénère le rapport.

Bras `claude -p` : `claude -p <consigne> --output-format stream-json --verbose --model M --max-turns N
--no-session-persistence --disable-slash-commands --strict-mcp-config --setting-sources= --safe-mode
--permission-mode acceptEdits --allowedTools Bash Read Edit Write Glob Grep NotebookEdit TodoWrite
--disallowedTools WebSearch WebFetch`, lancé dans le workdir temporaire (`/tmp/lhbench-*`), sans
`CLAUDE.md`, MCP ni hooks (login OAuth conservé). Bras leanharness : `leanharness run --model M
--max-turns N --sandbox bwrap`. Aucun jeton n'est lu, affiché ni stocké ; `CLAUDE_CODE_OAUTH_TOKEN` et
`ANTHROPIC_*` sont retirés de l'environnement des deux bras.

Vérifier les vérificateurs sans modèle : pour chaque tâche, `setup.sh` puis `verify.sh` doit échouer,
puis `ref.sh` puis `verify.sh` doit afficher `PASS`.
