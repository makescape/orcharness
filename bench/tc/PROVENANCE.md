# Provenance des cas importés

Source : dépôt termorcharness (Makescape), `tools/bench/ladder/cases/*` (slug, wordfreq, ratelimit, ledger, slots,
exprcalc, orders), `tools/bench/code-mode/workload.py` et `tools/bench/pilot/` (parties publiques et coffre chiffré),
commit `24def84` (voir `SOURCE_COMMIT`), extraits en lecture seule par `bench/tc/import.sh <dépôt> [REF]`
(`git archive` du commit `REF`). Les cas ladder et code-mode n'ont pas changé depuis leur import au commit `268579f`. Licence : Apache-2.0 (LICENSE et NOTICE de termorcharness, usage interne ici).
`bench/local/tasks/t10..t12` viennent de `native-comparison` (inventory) et `crates/termorcharness-bench/fixtures` (bug, ventes).

Non importés : `decisive` (parqué chez eux : Harbor, SWE-bench, orchestration spawn_task via `termorcharnessd`),
`repeat-maison` (protocole d'une campagne sur les cas de native-comparison, aucun cas nouveau),
`runtime/context-lifecycle` (teste la compaction et la reprise de session de termorcharness), `code-mode` en mode
interactif (PTY) ; seul son workload de lecture seule est repris (t20).
Les checks de chaque `case.json` sont rejoués par `bench/tc/tcverify.py` (types `cell`, `unchanged`, `onlyChanged`).

## Pilote (t24 à t28)

`bench/tc/pilot/` reprend le banc pilote de termorcharness (`tools/bench/pilot/`) : `protocol.json`, chaque
`cases/<cas>/case.json`, le `repo/` des cas `multifile`, `tool-heavy` et `long-context`, et `hidden.enc` copié tel quel.
`stop-continue` et `resume-restart` rejouent le dépôt et l'oracle de `multifile` (`sharedRepo` du protocole). Les
fichiers cachés (oracles, références, mutants de `tool-heavy`) ne sont jamais copiés en clair : ils restent dans
`hidden.enc` (AES-256-GCM).

Les tâches générées (`gen_tasks.py`) sont `bench/local/tasks/t24..t28`. Leur `verify.sh` et `ref.sh` descellent la
partie utile du cas (`pilotcase.py`, puis `pilot_unseal.ts` qui appelle le `pilot-vault.ts` de termorcharness par
`bun`) dans un dossier privé supprimé après usage ; deux variables : `LH_TERMORCH_DIR` (checkout termorcharness) et
`LH_PILOT_KEY_FILE` (clé du coffre, défaut `~/.config/termorcharness-pilot/vault.key`, passée sur l'entrée standard de
`bun` seulement). Voir `bench/local/README.md`, section « Cas du pilote ».
