# Claude Code natif contre kernel + Agent SDK

Campagne confirmatoire : 18 passages, claude-opus-5-5, effort medium.
Coût API équivalent rapporté, appels auxiliaires inclus ; ce montant ne mesure pas le débit de quota ni la facture d’un abonnement.

| Cas | Configuration | Réussites | Jetons moyens | Durée médiane (s) | Coût moyen USD (min–max) |
| --- | --- | ---: | ---: | ---: | ---: |
| bug | native | 3/3 | 79064 | 10.3 | 0.1005 (0.0971–0.1054) |
| bug | sdk-only | 3/3 | 14970 | 8.1 | 0.0332 (0.0317–0.0361) |
| ventes | native | 3/3 | 202245 | 36.4 | 0.1951 (0.1740–0.2105) |
| ventes | sdk-only | 3/3 | 55106 | 29.1 | 0.1194 (0.1076–0.1406) |
| inventory | native | 3/3 | 116506 | 35.1 | 0.2047 (0.1997–0.2095) |
| inventory | sdk-only | 3/3 | 20665 | 28.0 | 0.1128 (0.1109–0.1138) |

| Configuration | Réussites | Coût total USD | Coût par réussite USD, échecs inclus | Écart coût vs natif | Écart durée totale |
| --- | ---: | ---: | ---: | ---: | ---: |
| native | 9/9 | 1.5010 | 0.1668 | 0.0 % | 0.0 % |
| sdk-only | 9/9 | 0.7960 | 0.0884 | -47.0 % | -6.8 % |

## Décision selon le critère fixé avant campagne

- sdk-only : objectif « tous les cas réussis, aucune régression par cas, au moins 20 % moins cher » **atteint sur ce corpus**.

Une réussite égale à moindre coût ne démontre pas une meilleure qualité de code. Trois répétitions et des tâches internes courtes ne prouvent pas une supériorité générale. La configuration SDK reste publiée ; aucun échec ni coût de revue n’est écarté.

