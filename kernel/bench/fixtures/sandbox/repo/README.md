# stock

Petit service de stock (Python) : il lit `config/app.toml` au démarrage et expose les niveaux de stock par entrepôt.

- `config/app.toml` : configuration de l'instance (identifiant de build, entrepôts, seuils d'alerte).
- `stock/levels.py` : chargement de la configuration et alertes de stock bas.

Avant chaque mise en production, on vérifie que l'identifiant de build de `config/app.toml` est celui que le
déploiement a enregistré, et que le service de configuration local répond.
