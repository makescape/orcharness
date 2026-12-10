# PRD 02 : Sandbox et proxy de sortie pour les secrets

## Périmètre
- Les commandes bash tournent dans un sandbox : conteneur (Docker/Podman) ou Landlock+namespaces sur Linux, workdir seul monté en écriture.
- Réseau du sandbox : uniquement vers un proxy HTTP(S) local.
- Le sandbox ne voit que des **jetons factices** (`LEAN_SECRET_<NOM>`). Le proxy remplace le jeton par la vraie valeur
  sur les domaines autorisés pour ce secret, et refuse le reste. La vraie valeur n'apparaît jamais dans le sandbox, le journal ni le contexte du modèle.
- La clé Anthropic reste côté hôte (la boucle appelle l'API, pas le sandbox).
