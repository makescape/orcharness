# Provenance des cas importés

Source : dépôt termorcharness (Makescape), `tools/bench/ladder/cases/*` (slug, wordfreq, ratelimit, ledger, slots,
exprcalc, orders) et `tools/bench/code-mode/workload.py`, commit `268579f` (voir `SOURCE_COMMIT`), copiés en lecture
seule par `bench/tc/import.sh`. Licence : Apache-2.0 (LICENSE et NOTICE de termorcharness, usage interne ici).
`bench/local/tasks/t10..t12` viennent de `native-comparison` (inventory) et `crates/termorcharness-bench/fixtures` (bug, ventes).

Non importés : `decisive` (parqué chez eux : Harbor, SWE-bench, orchestration spawn_task via `termorcharnessd`),
`repeat-maison` (protocole d'une campagne sur les cas de native-comparison, aucun cas nouveau),
`runtime/context-lifecycle` (teste la compaction et la reprise de session de termorcharness), `code-mode` en mode
interactif (PTY) ; seul son workload de lecture seule est repris (t20).
Les checks de chaque `case.json` sont rejoués par `bench/tc/tcverify.py` (types `cell`, `unchanged`, `onlyChanged`).
