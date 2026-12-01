# PRD 02 — Sandbox et proxy de sortie pour les secrets

## Périmètre
- Les commandes bash tournent dans un sandbox : conteneur (Docker/Podman) ou Landlock+namespaces sur Linux, workdir seul monté en écriture.
- Réseau du sandbox : uniquement vers un proxy HTTP(S) local.
- Le sandbox ne voit que des **jetons factices** (`LEAN_SECRET_<NOM>`). Le proxy remplace le jeton par la vraie valeur
  sur les domaines autorisés pour ce secret, et refuse le reste. La vraie valeur n'apparaît jamais dans le sandbox, le journal ni le contexte du modèle.
- La clé Anthropic reste côté hôte (la boucle appelle l'API, pas le sandbox).

## Prompt /speckit.specify
```
/speckit.specify Ajouter à leanharness l'isolation d'exécution et la gestion des secrets à la manière de Philipp Schmid. Les commandes bash du modèle s'exécutent dans un sandbox (conteneur ou Landlock sur Linux) où seul le dossier de travail est monté en écriture et où le réseau ne sort que via un proxy local. Le sandbox ne reçoit que des jetons factices ; le proxy de sortie remplace chaque jeton par la vraie valeur uniquement pour les domaines déclarés pour ce secret et bloque toute autre destination. La clé de l'API du modèle reste côté hôte. Critères de succès : un test prouve qu'aucune valeur réelle n'apparaît dans l'environnement, l'argv, les fichiers du sandbox, le journal ou le contexte du modèle ; un appel vers un domaine autorisé réussit avec la vraie clé ; un appel vers un domaine non autorisé est refusé et journalisé.
```
