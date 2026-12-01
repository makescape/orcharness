# Benchmark des harnais

Moteurs : codex@natif, codex@termorcharness · modèle Codex : gpt-6.2-sol · modèle Claude : défaut de Claude Code · modèle OpenCode : défaut d’OpenCode · compte Claude : aucun · cache de claude@termorcharness : 5m (claude@natif : le sien) · 3 passage(s) par cas et par moteur · codex@natif : outils de Codex, sandbox `workspace-write`, sans approbation · claude@natif : outils de Claude Code, sandbox Bash, éditions acceptées, autres demandes refusées · claude@bypass : idem en `bypassPermissions`, aucune approbation · repli de Claude après refus : désactivé (modèle épinglé) · codex@termorcharness et claude@termorcharness : `run_code` dans le kernel, cartes accordées par --yes (carte par carte).

| Cas | Moteur | Vérifications | Durée | Jetons (cache) | Cache | Réutilisation | Coût | Actions (en échec) | Cartes | Écritures tracées | Modèles |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `bug` | codex@natif | 2/2 | 20 s | 117.5 k (76.4 k) | 65 % | 78,7 % | 0.09 $ | 7 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@natif | 2/2 | 24 s | 138.0 k (99.2 k) | 72 % | 74,9 % | 0.09 $ | 7 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@natif | 2/2 | 20 s | 137.3 k (107.5 k) | 79 % | 82,3 % | 0.07 $ | 10 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 13 s | 31.3 k (19.8 k) | 64 % | 98,4 % | 0.03 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 14 s | 31.3 k (19.8 k) | 64 % | 98,4 % | 0.03 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 13 s | 31.3 k (9.6 k) | 31 % | 47,6 % | 0.05 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 34 s | 98.4 k (68.9 k) | 71 % | 74,7 % | 0.07 $ | 3 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 38 s | 118.4 k (76.9 k) | 65 % | 79,4 % | 0.10 $ | 4 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 31 s | 98.4 k (87.6 k) | 90 % | 98,9 % | 0.04 $ | 3 (1) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 30 s | 54.8 k (31.4 k) | 58 % | 74,1 % | 0.06 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 29 s | 53.0 k (40.1 k) | 77 % | 98,0 % | 0.04 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 28 s | 54.7 k (30.6 k) | 57 % | 72,5 % | 0.06 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 34 s | 60.3 k (49.2 k) | 83 % | 99,2 % | 0.04 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 32 s | 60.0 k (49.2 k) | 84 % | 99,3 % | 0.04 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 33 s | 60.3 k (37.8 k) | 64 % | 99,2 % | 0.06 $ | 2 (1) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 37 s | 33.6 k (27.9 k) | 87 % | 99,0 % | 0.03 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 36 s | 33.4 k (19.8 k) | 62 % | 99,2 % | 0.04 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 36 s | 33.5 k (19.8 k) | 62 % | 99,2 % | 0.04 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |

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
  "date": "2026-11-26T16:24:06+01:00",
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
      "cachedTokens": 76416,
      "cards": 0,
      "carriedTokens": 0,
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
      "coldCostUsd": 0.0929816,
      "costUsd": 0.0929816,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18587,
      "inputTokens": 117071,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 97020,
      "reusedTokens": 76416,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/bug-codex-natif-1795706135",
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
      "seconds": 20.0,
      "taskId": "bug-codex-natif-1795706135",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 117474,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 7,
      "cacheBreaks": 2,
      "cachedTokens": 99200,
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
      "coldCostUsd": 0.11327480000000001,
      "costUsd": 0.09163000000000002,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18587,
      "inputTokens": 137435,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 117177,
      "reusedTokens": 87808,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/bug-codex-natif-1795706156",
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
      "seconds": 24.5,
      "taskId": "bug-codex-natif-1795706156",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 137959,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 10,
      "cacheBreaks": 1,
      "cachedTokens": 107520,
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
      "coldCostUsd": 0.0954488,
      "costUsd": 0.073804,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18587,
      "inputTokens": 136886,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 116780,
      "reusedTokens": 96128,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/bug-codex-natif-1795706180",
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
      "seconds": 20.5,
      "taskId": "bug-codex-natif-1795706180",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 137318,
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
      "coldCostUsd": 0.02731,
      "costUsd": 0.02731,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30958,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20162,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/bug-codex-termorcharness-1795706201",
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
      "taskId": "bug-codex-termorcharness-1795706201",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31267,
      "tracedFiles": 3,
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
      "coldCostUsd": 0.0277,
      "costUsd": 0.0277,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30973,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20155,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/bug-codex-termorcharness-1795706214",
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
      "seconds": 13.9,
      "taskId": "bug-codex-termorcharness-1795706214",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31318,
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
      "coldCostUsd": 0.046772,
      "costUsd": 0.046772,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30966,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20166,
      "reusedTokens": 9600,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/bug-codex-termorcharness-1795706229",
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
      "taskId": "bug-codex-termorcharness-1795706229",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31274,
      "tracedFiles": 3,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 1,
      "cachedTokens": 68864,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (610 octets)",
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
      "coldCostUsd": 0.09631319999999999,
      "costUsd": 0.0746684,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18596,
      "inputTokens": 97355,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 76917,
      "reusedTokens": 57472,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/ventes-codex-natif-1795706242",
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
      "seconds": 34.0,
      "taskId": "ventes-codex-natif-1795706242",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 98435,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 4,
      "cacheBreaks": 0,
      "cachedTokens": 76928,
      "cards": 0,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (763 octets)",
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
      "coldCostUsd": 0.0986428,
      "costUsd": 0.0986428,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18596,
      "inputTokens": 117448,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 96790,
      "reusedTokens": 76928,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/ventes-codex-natif-1795706276",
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
      "seconds": 37.9,
      "taskId": "ventes-codex-natif-1795706276",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 118439,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 87552,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (665 octets)",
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
      "coldCostUsd": 0.060746,
      "costUsd": 0.0391012,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18596,
      "inputTokens": 97295,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 76950,
      "reusedTokens": 76160,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/ventes-codex-natif-1795706315",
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
      "seconds": 31.2,
      "taskId": "ventes-codex-natif-1795706315",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 98381,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 1,
      "cachedTokens": 31360,
      "cards": 3,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (594 octets)",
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
      "coldCostUsd": 0.057448,
      "costUsd": 0.057448,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 53891,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 42303,
      "reusedTokens": 31360,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/ventes-codex-termorcharness-1795706346",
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
      "seconds": 29.6,
      "taskId": "ventes-codex-termorcharness-1795706346",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 54816,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 40064,
      "cards": 3,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (581 octets)",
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
      "coldCostUsd": 0.037678399999999994,
      "costUsd": 0.037678399999999994,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 52045,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 40871,
      "reusedTokens": 40064,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/ventes-codex-termorcharness-1795706376",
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
      "seconds": 28.6,
      "taskId": "ventes-codex-termorcharness-1795706376",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 53016,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 1,
      "cachedTokens": 30592,
      "cards": 3,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (595 octets)",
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
      "coldCostUsd": 0.0588132,
      "costUsd": 0.0588132,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 53729,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 42147,
      "reusedTokens": 30592,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/ventes-codex-termorcharness-1795706405",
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
      "taskId": "ventes-codex-termorcharness-1795706405",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 54677,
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
      "coldCostUsd": 0.059488,
      "costUsd": 0.0378432,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18598,
      "inputTokens": 58986,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38047,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/inventory-codex-natif-1795706434",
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
      "seconds": 34.2,
      "taskId": "inventory-codex-natif-1795706434",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60312,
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
      "coldCostUsd": 0.05802,
      "costUsd": 0.0363752,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18598,
      "inputTokens": 58832,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38023,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/inventory-codex-natif-1795706469",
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
      "taskId": "inventory-codex-natif-1795706469",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60042,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 37760,
      "cards": 0,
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
      "coldCostUsd": 0.059436,
      "costUsd": 0.059436,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18598,
      "inputTokens": 59015,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38035,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/inventory-codex-natif-1795706502",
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
      "taskId": "inventory-codex-natif-1795706502",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60330,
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
      "coldCostUsd": 0.041164,
      "costUsd": 0.0258424,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 32115,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20029,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/inventory-codex-termorcharness-1795706536",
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
      "seconds": 37.1,
      "taskId": "inventory-codex-termorcharness-1795706536",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33578,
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
      "coldCostUsd": 0.0403,
      "costUsd": 0.0403,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 31973,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 19995,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/inventory-codex-termorcharness-1795706573",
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
      "seconds": 35.5,
      "taskId": "inventory-codex-termorcharness-1795706573",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33378,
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
      "coldCostUsd": 0.04096,
      "costUsd": 0.04096,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 32043,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 19995,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26/run/runs/inventory-codex-termorcharness-1795706609",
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
      "seconds": 36.1,
      "taskId": "inventory-codex-termorcharness-1795706609",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33500,
      "tracedFiles": 2,
      "turnErrors": [],
      "workers": 0
    }
  ],
  "workers": false
}
```
