# Claude Code natif contre kernel + Agent SDK

Campagne confirmatoire : 27 passages, claude-opus-5-5, effort medium.
Coût API équivalent rapporté, appels auxiliaires inclus ; ce montant ne mesure pas le débit de quota ni la facture d’un abonnement.

| Cas | Configuration | Réussites | Jetons moyens | Durée médiane (s) | Coût moyen USD (min–max) |
| --- | --- | ---: | ---: | ---: | ---: |
| bug | native | 3/3 | 109303 | 13.1 | 0.1085 (0.1003–0.1142) |
| bug | sdk | 3/3 | 12869 | 10.7 | 0.0324 (0.0322–0.0325) |
| bug | verified | 3/3 | 30601 | 21.3 | 0.1033 (0.0997–0.1054) |
| ventes | native | 3/3 | 229291 | 32.6 | 0.2021 (0.1758–0.2348) |
| ventes | sdk | 3/3 | 44963 | 31.9 | 0.1038 (0.0937–0.1091) |
| ventes | verified | 3/3 | 100242 | 55.8 | 0.3161 (0.3061–0.3340) |
| inventory | native | 3/3 | 102909 | 35.7 | 0.2028 (0.1836–0.2162) |
| inventory | sdk | 3/3 | 19704 | 33.0 | 0.1236 (0.1168–0.1294) |
| inventory | verified | 3/3 | 54601 | 41.9 | 0.2328 (0.2234–0.2457) |

| Configuration | Réussites | Coût total USD | Coût par réussite USD, échecs inclus | Écart coût vs natif | Écart durée totale |
| --- | ---: | ---: | ---: | ---: | ---: |
| native | 9/9 | 1.5400 | 0.1711 | 0.0 % | 0.0 % |
| sdk | 9/9 | 0.7793 | 0.0866 | -49.4 % | -8.5 % |
| verified | 9/9 | 1.9567 | 0.2174 | 27.1 % | 47.5 % |

## Décision selon le critère fixé avant campagne

- sdk : objectif « tous les cas réussis, aucune régression par cas, au moins 20 % moins cher » **atteint sur ce corpus**.
- verified : objectif « tous les cas réussis, aucune régression par cas, au moins 20 % moins cher » **non démontré**.

Une réussite égale à moindre coût ne démontre pas une meilleure qualité de code. Trois répétitions et des tâches internes courtes ne prouvent pas une supériorité générale. Les deux configurations SDK restent publiées ; aucun échec ni coût de revue n’est écarté.


## Preuves et périmètre

- Protocole v3 : Opus 5.5 **medium**, trois cas × trois répétitions × trois configurations. Le CLI a consigné `claudeEffort: medium` dans les 27 rapports ; un effort absent ou divergent aurait invalidé le passage.
- 27 audits de journal sans erreur. Hashes des exécutables, du runner, du protocole et des fixtures vérifiés après le dernier passage. [Données publiques](2026-11-09-opus-medium.json).
- Données brutes privées : `/tmp/termorcharness-native-opus-medium-20261109`. Les résultats low du même jour restent dans `2026-11-09.md` ; ils ne sont pas mélangés à ceux-ci.
- Cache demandé à 1 h côté SDK, politique native conservée ; modèles auxiliaires et corrections inclus dans le budget normalisé. Aucun repli après refus, aucun mode bypass. Les réglages personnels, hooks et MCP de l'utilisateur sont exclus du natif.
- Le bras `sdk` n'a pas de revue LLM indépendante, comme le natif. Les tests finaux indépendants sont communs aux trois bras. Ne pas présenter sa fin de tour produit comme `verified`.
- Corpus interne court Python/CSV : pas de mesure de l'API Hono DDD complète, des gros dépôts, de la qualité générale du code ni du débit de quota OAuth. Trois répétitions ne constituent pas une preuve de supériorité générale.
- Machine de développement interactive. Le retrait des trois boutons du thread a été vérifié dans l'app pendant la campagne ; aucun binaire d'inférence ou fixture du banc n'a changé. Les durées sont descriptives, pas un résultat de laboratoire avec charge et cache froid contrôlés.

## Revue programmable et test croisé

La revue ne dépend plus obligatoirement du modèle principal. `ReviewConfig` permet
`always`, `on_failure` ou `manual`, un relecteur hérité, un moteur/modèle/effort
explicite ou un agent déclaré comme `codex-review`, et des limites de cellules et
de corrections. Les contrôles restent exécutés si la revue est sautée ; cette fin
reste `unverified`. La configuration est journalisée et les demandes manuelles
sont consommées une seule fois. [Contrat et commandes](../../../../docs/agents/task-runtime.md#programmable-review),
[exemple JSON](../../../../docs/review-codex.example.json).

Test fonctionnel réel distinct : acteur Opus medium, agent `codex-review` utilisant
`gpt-6.1-sol` (effort medium demandé au CLI), contrôles verts, fin `verified`,
audit sans anomalie. [Preuve](2026-11-09-codex-review.json). Ce passage unique utilise
un cache 5 min et ne sert à aucune comparaison de coût contre les bras ci-dessus.

## Validation locale

- `cargo clippy --workspace --all-targets -- -D warnings` et `cargo test --workspace` dans `harness` : succès.
- `bun run rust:lint`, `bun run rust:test`, format Rust et `bun x tsc -b` dans `console` : succès.
- 493 tests frontend réussis après le retrait des boutons, dont le refus d'une revue programmable sur un ancien hôte.
- 11 tests de boucle réussis : reprise d'une demande manuelle, déclenchement conditionnel, limites, relecteur distinct, budget partagé, lecture seule, relecteur hors ligne sans repli.
- Contrat SDK rejoué avec `TERMORCHARNESS_CLAUDE_SDK` et `TERMORCHARNESS_CONTRACT_REQUIRED=1` : succès, sans inférence.
- 4 tests du rapport, 5 auto-tests de l'oracle et contrôle négatif refusant low avant toute inférence : succès.
- Tests réseau/installation/SSH ignorés par les suites ; le test d'image matplotlib est sauté faute de matplotlib dans l'interpréteur sélectionné. Windows et SSH réels non rejoués pour cette modification.

Coût de cette campagne : **4.2760 USD API équivalents**. Test croisé distinct : 0.063453 USD API équivalents.
