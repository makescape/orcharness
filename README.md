# leanharness

Prototype de harness d'agent **minimal**, façon Philipp Schmid (Google DeepMind, « I deleted 90% of my harness »),
construit pour être comparé **à armes égales** avec `termorcharness` sur Terminal-Bench.

- Un seul outil exposé au modèle : `bash`.
- Le comportement vit dans des fichiers : `AGENTS.md` + `skills/<nom>/SKILL.md` (chargées à la demande).
- Boucle mince, journal JSONL, secrets jamais dans le sandbox (proxy de sortie).
- Modèle : Claude via l'API Anthropic (même modèle que termorcharness pendant le benchmark).

## Utilisation

```sh
export ANTHROPIC_API_KEY=...   # lue uniquement depuis l'environnement, retirée de celui de bash
cargo run --release -- run --task "Crée hello.txt" --workdir /chemin/du/projet \
  --max-turns 30 --journal /tmp/run.jsonl
```

Le journal est un nouveau fichier (jamais écrasé), obligatoirement hors du workdir ;
par défaut `./leanharness-<horodatage unix>-<pid>.jsonl`, ou dans le dossier temporaire quand le dossier courant
est dans le workdir. Son chemin est affiché sur stderr au démarrage.
Le client API ne suit aucune redirection (la clé n'est envoyée qu'à l'hôte configuré).

Options : `--task-file` (la consigne lue dans un fichier, hors de la liste des processus),
`--max-tool-calls` (commandes bash exécutées au plus ; la suivante n'est pas exécutée et l'exécution s'arrête, code 3), `--model` (défaut `claude-opus-5-5`), `--max-tokens`, `--temperature`, `--no-cache`,
`--max-output-bytes` (sortie bash gardée, tête + queue), `--timeout` / `--max-timeout` (secondes),
`--skills-dir` (défaut `<workdir>/skills`), `--base-url` (défaut `$ANTHROPIC_BASE_URL`).
`cargo run -- run` sans argument affiche l'aide complète.

- Contexte : prompt système court + `AGENTS.md` du workdir + index des skills (nom, description, chemin).
  Le corps d'une skill n'entre dans le contexte que si le modèle le lit avec `cat`.
- Cache de prompt : points de cache sur le bloc système (outil + système) et sur le dernier message.
- Sandbox (PRD 01) : `bash -c` dans le workdir, environnement vidé sauf `PATH HOME USER LANG LC_ALL TERM TMPDIR`,
  groupe de processus tué au timeout, sortie bornée pendant l'exécution. Les processus lancés en arrière-plan
  survivent à l'appel (un serveur reste disponible pour la suite de la tâche).
  Au démarrage, le harness se relance sans la clé dans son environnement (clé passée par un pipe) : bash ne peut
  pas la lire dans `/proc/<pid du harness>/environ`. Sa valeur est aussi masquée (`[REDACTED]`) dans les sorties
  et le journal. **Limite connue** : bash tourne sous le même utilisateur et peut encore lire l'environnement du
  processus qui a lancé le harness (shell, `cargo`, script de benchmark) ; seul le PRD 02 (utilisateur ou namespace
  séparé, proxy de secrets) ferme ce chemin.
  L'isolation réelle et le proxy de secrets arrivent avec le PRD 02.
- Journal JSONL : une ligne `assistant` par tour (tokens entrée, sortie, cache lu et écrit, durée, raison d'arrêt),
  une ligne `tool` par commande (commande, code de sortie, timeout, durée ; `is_error` vrai si timeout ou code
  différent de 0), une ligne `summary` finale,
  aussi imprimée sur stdout.
- Codes de sortie : 0 fin normale, 3 limite de tours ou d'appels d'outil atteinte, 2 usage invalide, 1 autre arrêt (erreur API, `max_tokens`, erreur d'E/S).

Vérifications : `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
(les tests utilisent un serveur HTTP local qui imite l'API, jamais la vraie API).

Banc de comparaison avec termorcharness sur Terminal-Bench (PRD 04) : [`bench/README.md`](bench/README.md).

Les PRD sont dans `docs/prd/`, chacun se termine par un prompt prêt à coller dans `/speckit.specify`.
Ordre : 00 → 01 → 02 → 04 (benchmark) ; 03 (déclencheurs) est optionnel pour la comparaison.
