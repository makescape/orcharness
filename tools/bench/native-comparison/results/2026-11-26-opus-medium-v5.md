# Claude Code natif contre kernel + Agent SDK

Campagne confirmatoire : 18 passages, claude-opus-5-5, effort medium.
Coût API équivalent rapporté, appels auxiliaires inclus ; ce montant ne mesure pas le débit de quota ni la facture d’un abonnement.

| Cas | Configuration | Réussites | Jetons moyens | Durée médiane (s) | Coût moyen USD (min–max) |
| --- | --- | ---: | ---: | ---: | ---: |
| bug | native | 3/3 | 78838 | 13.7 | 0.1001 (0.0978–0.1028) |
| bug | sdk-only | 3/3 | 15007 | 18.4 | 0.0425 (0.0330–0.0611) |
| ventes | native | 3/3 | 222446 | 55.1 | 0.2068 (0.1685–0.2266) |
| ventes | sdk-only | 3/3 | 43905 | 41.6 | 0.1011 (0.0938–0.1075) |
| inventory | native | 3/3 | 116065 | 40.7 | 0.2013 (0.1972–0.2065) |
| inventory | sdk-only | 3/3 | 21127 | 47.7 | 0.1196 (0.1107–0.1279) |

| Configuration | Réussites | Coût total USD | Coût par réussite USD, échecs inclus | Écart coût vs natif | Écart durée totale |
| --- | ---: | ---: | ---: | ---: | ---: |
| native | 9/9 | 1.5247 | 0.1694 | 0.0 % | 0.0 % |
| sdk-only | 9/9 | 0.7894 | 0.0877 | -48.2 % | 3.1 % |

## Décision selon le critère fixé avant campagne

- sdk-only : objectif « tous les cas réussis, aucune régression par cas, au moins 20 % moins cher » **atteint sur ce corpus**.

Une réussite égale à moindre coût ne démontre pas une meilleure qualité de code. Trois répétitions et des tâches internes courtes ne prouvent pas une supériorité générale. La configuration SDK reste publiée ; aucun échec ni coût de revue n’est écarté.

