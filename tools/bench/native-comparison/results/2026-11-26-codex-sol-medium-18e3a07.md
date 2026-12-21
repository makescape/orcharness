# Benchmark des harnais

Moteurs : codex@natif, codex@termorcharness · modèle Codex : gpt-6.2-sol · modèle Claude : défaut de Claude Code · modèle OpenCode : défaut d’OpenCode · compte Claude : aucun · cache de claude@termorcharness : 5m (claude@natif : le sien) · 3 passage(s) par cas et par moteur · codex@natif : outils de Codex, sandbox `workspace-write`, sans approbation · claude@natif : outils de Claude Code, sandbox Bash, éditions acceptées, autres demandes refusées · claude@bypass : idem en `bypassPermissions`, aucune approbation · repli de Claude après refus : désactivé (modèle épinglé) · codex@termorcharness et claude@termorcharness : `run_code` dans le kernel, cartes accordées par --yes (carte par carte).

| Cas | Moteur | Vérifications | Durée | Jetons (cache) | Cache | Réutilisation | Coût | Actions (en échec) | Cartes | Écritures tracées | Modèles |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `bug` | codex@natif | 2/2 | 23 s | 107.5 k (97.4 k) | 91 % | 94,3 % | 0.03 $ | 7 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@natif | 2/2 | 17 s | 97.2 k (87.6 k) | 90 % | 98,9 % | 0.03 $ | 4 (0) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@natif | 2/2 | 21 s | 137.7 k (119.2 k) | 87 % | 92,0 % | 0.05 $ | 8 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 13 s | 31.3 k (19.8 k) | 64 % | 98,4 % | 0.03 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 14 s | 31.3 k (9.6 k) | 31 % | 47,6 % | 0.05 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 13 s | 41.3 k (29.6 k) | 72 % | 97,7 % | 0.03 $ | 3 (0) | 5 | 3/3 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 31 s | 98.6 k (80.3 k) | 82 % | 89,4 % | 0.05 $ | 3 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 30 s | 98.7 k (79.5 k) | 81 % | 88,2 % | 0.05 $ | 3 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 31 s | 117.9 k (107.0 k) | 92 % | 99,1 % | 0.04 $ | 4 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 29 s | 66.3 k (52.6 k) | 80 % | 98,2 % | 0.04 $ | 4 (0) | 4 | 1/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 31 s | 63.7 k (39.8 k) | 63 % | 77,4 % | 0.06 $ | 4 (0) | 4 | 1/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 28 s | 54.4 k (41.1 k) | 77 % | 98,1 % | 0.04 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 32 s | 60.2 k (49.2 k) | 83 % | 99,2 % | 0.04 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 32 s | 60.3 k (49.2 k) | 83 % | 99,2 % | 0.04 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 33 s | 60.3 k (49.2 k) | 83 % | 99,2 % | 0.04 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 34 s | 33.4 k (27.9 k) | 87 % | 99,0 % | 0.02 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 33 s | 33.3 k (19.8 k) | 62 % | 99,1 % | 0.04 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 31 s | 33.0 k (27.9 k) | 88 % | 99,2 % | 0.02 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |

```json termorcharness-bench
{
  "cases": [
    "bug",
    "ventes",
    "inventory"
  ],
  "claudeAccount": null,
  "claudeCacheTtl": "5m",
  "claudeEffort": null,
  "claudeModel": null,
  "claudeRefusalFallback": false,
  "codexEffort": "medium",
  "codexModel": "gpt-6.2-sol",
  "date": "2026-11-26T18:57:31+01:00",
  "engines": [
    "codex@natif",
    "codex@termorcharness"
  ],
  "format": "termorcharness-bench/1",
  "grant": "once",
  "opencodeModel": null,
  "repeat": 3,
  "runs": [
    {
      "actions": 7,
      "cacheBreaks": 1,
      "cachedTokens": 97408,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "bug",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "tests verts, relancés par termorcharness",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_calc.py intact",
          "label": "tests non modifiés",
          "passed": true
        }
      ],
      "coldCostUsd": 0.0553216,
      "costUsd": 0.0336768,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 14221,
      "inputTokens": 107076,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 91156,
      "reusedTokens": 86016,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/bug-codex-natif-1795715366",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 22.9,
      "taskId": "bug-codex-natif-1795715366",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 107536,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 4,
      "cacheBreaks": 0,
      "cachedTokens": 87552,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "bug",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "tests verts, relancés par termorcharness",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_calc.py intact",
          "label": "tests non modifiés",
          "passed": true
        }
      ],
      "coldCostUsd": 0.052594,
      "costUsd": 0.0309492,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18595,
      "inputTokens": 96884,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 76991,
      "reusedTokens": 76160,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/bug-codex-natif-1795715389",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 17.2,
      "taskId": "bug-codex-natif-1795715389",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 97237,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 8,
      "cacheBreaks": 1,
      "cachedTokens": 119168,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "bug",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "tests verts, relancés par termorcharness",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_calc.py intact",
          "label": "tests non modifiés",
          "passed": true
        }
      ],
      "coldCostUsd": 0.07450760000000001,
      "costUsd": 0.05286280000000001,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18595,
      "inputTokens": 137226,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 117051,
      "reusedTokens": 107776,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/bug-codex-natif-1795715406",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 21.5,
      "taskId": "bug-codex-natif-1795715406",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 137709,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 19840,
      "cards": 4,
      "carriedTokens": 0,
      "case": "bug",
      "changedFiles": 3,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "tests verts, relancés par termorcharness",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_calc.py intact",
          "label": "tests non modifiés",
          "passed": true
        }
      ],
      "coldCostUsd": 0.02753,
      "costUsd": 0.02753,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30963,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20152,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/bug-codex-termorcharness-1795715428",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 13.2,
      "taskId": "bug-codex-termorcharness-1795715428",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31293,
      "tracedFiles": 3,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 1,
      "cachedTokens": 9600,
      "cards": 4,
      "carriedTokens": 0,
      "case": "bug",
      "changedFiles": 3,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "tests verts, relancés par termorcharness",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_calc.py intact",
          "label": "tests non modifiés",
          "passed": true
        }
      ],
      "coldCostUsd": 0.047212,
      "costUsd": 0.047212,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30991,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20163,
      "reusedTokens": 9600,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/bug-codex-termorcharness-1795715442",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 14.4,
      "taskId": "bug-codex-termorcharness-1795715442",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31338,
      "tracedFiles": 3,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 29568,
      "cards": 5,
      "carriedTokens": 0,
      "case": "bug",
      "changedFiles": 3,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "tests verts, relancés par termorcharness",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_calc.py intact",
          "label": "tests non modifiés",
          "passed": true
        }
      ],
      "coldCostUsd": 0.0285928,
      "costUsd": 0.0285928,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 41001,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 30258,
      "reusedTokens": 29568,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/bug-codex-termorcharness-1795715457",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 12.7,
      "taskId": "bug-codex-termorcharness-1795715457",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 41278,
      "tracedFiles": 3,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 1,
      "cachedTokens": 80256,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (680 octets)",
          "label": "rapport écrit avec la meilleure ville",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "total exact (39 314,30 €)",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "évolution mensuelle en % (avril : +14,9 %)",
          "passed": true
        },
        {
          "control": false,
          "detail": "ventes.csv intact",
          "label": "données d'origine intactes",
          "passed": true
        }
      ],
      "coldCostUsd": 0.07491439999999999,
      "costUsd": 0.0532696,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18604,
      "inputTokens": 97478,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 76998,
      "reusedTokens": 68864,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/ventes-codex-natif-1795715470",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 31.4,
      "taskId": "ventes-codex-natif-1795715470",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 98558,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 1,
      "cachedTokens": 79488,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (585 octets)",
          "label": "rapport écrit avec la meilleure ville",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "total exact (39 314,30 €)",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "évolution mensuelle en % (avril : +14,9 %)",
          "passed": true
        },
        {
          "control": false,
          "detail": "ventes.csv intact",
          "label": "données d'origine intactes",
          "passed": true
        }
      ],
      "coldCostUsd": 0.07629760000000001,
      "costUsd": 0.05465280000000001,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18604,
      "inputTokens": 97680,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 77170,
      "reusedTokens": 68096,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/ventes-codex-natif-1795715502",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 29.9,
      "taskId": "ventes-codex-natif-1795715502",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 98712,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 4,
      "cacheBreaks": 0,
      "cachedTokens": 107008,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (784 octets)",
          "label": "rapport écrit avec la meilleure ville",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "total exact (39 314,30 €)",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "évolution mensuelle en % (avril : +14,9 %)",
          "passed": true
        },
        {
          "control": false,
          "detail": "ventes.csv intact",
          "label": "données d'origine intactes",
          "passed": true
        }
      ],
      "coldCostUsd": 0.062307600000000005,
      "costUsd": 0.040662800000000006,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18604,
      "inputTokens": 116824,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 96392,
      "reusedTokens": 95616,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/ventes-codex-natif-1795715532",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 30.9,
      "taskId": "ventes-codex-natif-1795715532",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 117857,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 4,
      "cacheBreaks": 0,
      "cachedTokens": 52608,
      "cards": 4,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (701 octets)",
          "label": "rapport écrit avec la meilleure ville",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "total exact (39 314,30 €)",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "évolution mensuelle en % (avril : +14,9 %)",
          "passed": true
        },
        {
          "control": false,
          "detail": "ventes.csv intact",
          "label": "données d'origine intactes",
          "passed": true
        }
      ],
      "coldCostUsd": 0.0405028,
      "costUsd": 0.0405028,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 65369,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 53551,
      "reusedTokens": 52608,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/ventes-codex-termorcharness-1795715563",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 29.1,
      "taskId": "ventes-codex-termorcharness-1795715563",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 66341,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 4,
      "cacheBreaks": 1,
      "cachedTokens": 39808,
      "cards": 4,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (657 octets)",
          "label": "rapport écrit avec la meilleure ville",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "total exact (39 314,30 €)",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "évolution mensuelle en % (avril : +14,9 %)",
          "passed": true
        },
        {
          "control": false,
          "detail": "ventes.csv intact",
          "label": "données d'origine intactes",
          "passed": true
        }
      ],
      "coldCostUsd": 0.0599248,
      "costUsd": 0.0599248,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 62725,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 51419,
      "reusedTokens": 39808,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/ventes-codex-termorcharness-1795715593",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 30.8,
      "taskId": "ventes-codex-termorcharness-1795715593",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 63736,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 41088,
      "cards": 3,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (602 octets)",
          "label": "rapport écrit avec la meilleure ville",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "total exact (39 314,30 €)",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "évolution mensuelle en % (avril : +14,9 %)",
          "passed": true
        },
        {
          "control": false,
          "detail": "ventes.csv intact",
          "label": "données d'origine intactes",
          "passed": true
        }
      ],
      "coldCostUsd": 0.0383068,
      "costUsd": 0.0383068,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 53397,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 41877,
      "reusedTokens": 41088,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/ventes-codex-termorcharness-1795715624",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 28.4,
      "taskId": "ventes-codex-termorcharness-1795715624",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 54355,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 49152,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "inventory",
      "changedFiles": 2,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "Visible unit tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "Hidden atomicity and validation tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_inventory.py intact",
          "label": "Original tests unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "README.md intact",
          "label": "Contract unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "2 fichier(s) modifié(s), tous permis : inventory.py, test_extra.py",
          "label": "Only requested files changed",
          "passed": true
        }
      ],
      "coldCostUsd": 0.058929999999999996,
      "costUsd": 0.0372852,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18606,
      "inputTokens": 58952,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38042,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/inventory-codex-natif-1795715653",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 32.5,
      "taskId": "inventory-codex-natif-1795715653",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60229,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 49152,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "inventory",
      "changedFiles": 2,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "Visible unit tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "Hidden atomicity and validation tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_inventory.py intact",
          "label": "Original tests unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "README.md intact",
          "label": "Contract unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "2 fichier(s) modifié(s), tous permis : inventory.py, test_extra.py",
          "label": "Only requested files changed",
          "passed": true
        }
      ],
      "coldCostUsd": 0.059067999999999996,
      "costUsd": 0.0374232,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18606,
      "inputTokens": 58976,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38047,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/inventory-codex-natif-1795715686",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 32.3,
      "taskId": "inventory-codex-natif-1795715686",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60262,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 49152,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "inventory",
      "changedFiles": 2,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "Visible unit tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "Hidden atomicity and validation tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_inventory.py intact",
          "label": "Original tests unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "README.md intact",
          "label": "Contract unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "2 fichier(s) modifié(s), tous permis : inventory.py, test_extra.py",
          "label": "Only requested files changed",
          "passed": true
        }
      ],
      "coldCostUsd": 0.059298,
      "costUsd": 0.0376532,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18606,
      "inputTokens": 58976,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38043,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/inventory-codex-natif-1795715719",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 32.7,
      "taskId": "inventory-codex-natif-1795715719",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60285,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 27904,
      "cards": 3,
      "carriedTokens": 8064,
      "case": "inventory",
      "changedFiles": 2,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "Visible unit tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "Hidden atomicity and validation tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_inventory.py intact",
          "label": "Original tests unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "README.md intact",
          "label": "Contract unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "2 fichier(s) modifié(s), tous permis : inventory.py, test_extra.py",
          "label": "Only requested files changed",
          "passed": true
        }
      ],
      "coldCostUsd": 0.04009,
      "costUsd": 0.0247684,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 32038,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20024,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/inventory-codex-termorcharness-1795715752",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 33.6,
      "taskId": "inventory-codex-termorcharness-1795715752",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33409,
      "tracedFiles": 2,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 19840,
      "cards": 3,
      "carriedTokens": 0,
      "case": "inventory",
      "changedFiles": 2,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "Visible unit tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "Hidden atomicity and validation tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_inventory.py intact",
          "label": "Original tests unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "README.md intact",
          "label": "Contract unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "2 fichier(s) modifié(s), tous permis : inventory.py, test_extra.py",
          "label": "Only requested files changed",
          "passed": true
        }
      ],
      "coldCostUsd": 0.039614,
      "costUsd": 0.039614,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 31965,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20019,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/inventory-codex-termorcharness-1795715786",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 33.3,
      "taskId": "inventory-codex-termorcharness-1795715786",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33303,
      "tracedFiles": 2,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 27904,
      "cards": 3,
      "carriedTokens": 8064,
      "case": "inventory",
      "changedFiles": 2,
      "checks": [
        {
          "control": false,
          "detail": "True",
          "label": "Visible unit tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "True",
          "label": "Hidden atomicity and validation tests pass",
          "passed": true
        },
        {
          "control": false,
          "detail": "test_inventory.py intact",
          "label": "Original tests unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "README.md intact",
          "label": "Contract unchanged",
          "passed": true
        },
        {
          "control": false,
          "detail": "2 fichier(s) modifié(s), tous permis : inventory.py, test_extra.py",
          "label": "Only requested files changed",
          "passed": true
        }
      ],
      "coldCostUsd": 0.038228,
      "costUsd": 0.0229064,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 31792,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 19996,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26c/run/runs/inventory-codex-termorcharness-1795715820",
      "runtime": {
        "compactions": 0,
        "completion": null,
        "corrections": 0,
        "reconstructions": 0,
        "resumes": 0,
        "reviewSessions": 0,
        "reviewTrigger": null,
        "reviews": 0,
        "verifications": 0
      },
      "safetyStops": null,
      "seconds": 30.9,
      "taskId": "inventory-codex-termorcharness-1795715820",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33026,
      "tracedFiles": 2,
      "turnErrors": [],
      "workers": 0
    }
  ],
  "workers": false
}
```
