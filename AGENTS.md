# Règles du dépôt leanharness

- Objectif n°1 : rester minimal. Toute fonctionnalité ajoutée doit être justifiée par le benchmark.
- Budget de code : le cœur (boucle + outil bash + chargement des skills + journal) reste sous ~1 500 lignes de Rust.
- Un seul outil exposé au modèle (`bash`). Pas de nouvel outil typé sans PRD.
- Les secrets ne sont jamais passés au processus du sandbox (ni env, ni argv, ni fichiers montés).
- Chaque tour est journalisé (JSONL) avec les tokens d'entrée, de sortie, de cache lu/écrit.
- `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` doivent passer avant tout commit.
- Langue des docs : français. Identifiants et code : anglais.
