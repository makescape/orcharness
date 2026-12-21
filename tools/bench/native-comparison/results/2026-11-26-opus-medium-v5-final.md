# Claude Code natif contre kernel + Agent SDK

Campagne confirmatoire : 18 passages, claude-opus-5-5, effort medium.
Coût API équivalent rapporté, appels auxiliaires inclus ; ce montant ne mesure pas le débit de quota ni la facture d’un abonnement.

| Cas | Configuration | Réussites | Jetons moyens | Durée médiane (s) | Coût moyen USD (min–max) |
| --- | --- | ---: | ---: | ---: | ---: |
| bug | native | 3/3 | 87924 | 15.6 | 0.1479 (0.0971–0.2367) |
| bug | sdk-only | 3/3 | 14850 | 17.8 | 0.0331 (0.0306–0.0348) |
| ventes | native | 3/3 | 242833 | 58.7 | 0.2232 (0.1971–0.2539) |
| ventes | sdk-only | 3/3 | 45834 | 45.6 | 0.1005 (0.0993–0.1019) |
| inventory | native | 3/3 | 114263 | 36.7 | 0.1892 (0.1774–0.1994) |
| inventory | sdk-only | 3/3 | 20727 | 37.0 | 0.1164 (0.1112–0.1216) |

| Configuration | Réussites | Coût total USD | Coût par réussite USD, échecs inclus | Écart coût vs natif | Écart durée totale |
| --- | ---: | ---: | ---: | ---: | ---: |
| native | 9/9 | 1.6810 | 0.1868 | 0.0 % | 0.0 % |
| sdk-only | 9/9 | 0.7500 | 0.0833 | -55.4 % | -6.4 % |

## Décision selon le critère fixé avant campagne

- sdk-only : objectif « tous les cas réussis, aucune régression par cas, au moins 20 % moins cher » **atteint sur ce corpus**.

Une réussite égale à moindre coût ne démontre pas une meilleure qualité de code. Trois répétitions et des tâches internes courtes ne prouvent pas une supériorité générale. La configuration SDK reste publiée ; aucun échec ni coût de revue n’est écarté.

