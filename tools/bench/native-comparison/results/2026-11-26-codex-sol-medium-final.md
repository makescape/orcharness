# Benchmark des harnais

Moteurs : codex@natif, codex@termorcharness · modèle Codex : gpt-6.2-sol · modèle Claude : défaut de Claude Code · modèle OpenCode : défaut d’OpenCode · compte Claude : aucun · cache de claude@termorcharness : 5m (claude@natif : le sien) · 3 passage(s) par cas et par moteur · codex@natif : outils de Codex, sandbox `workspace-write`, sans approbation · claude@natif : outils de Claude Code, sandbox Bash, éditions acceptées, autres demandes refusées · claude@bypass : idem en `bypassPermissions`, aucune approbation · repli de Claude après refus : désactivé (modèle épinglé) · codex@termorcharness et claude@termorcharness : `run_code` dans le kernel, cartes accordées par --yes (carte par carte).

| Cas | Moteur | Vérifications | Durée | Jetons (cache) | Cache | Réutilisation | Coût | Actions (en échec) | Cartes | Écritures tracées | Modèles |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `bug` | codex@natif | 2/2 | 24 s | 91.6 k (82.0 k) | 90 % | 93,7 % | 0.03 $ | 7 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@natif | 2/2 | 26 s | 118.2 k (99.5 k) | 84 % | 90,3 % | 0.05 $ | 7 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@natif | 2/2 | 20 s | 117.1 k (107.3 k) | 92 % | 99,1 % | 0.03 $ | 7 (1) | 0 | 1/1 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 13 s | 31.5 k (9.6 k) | 31 % | 47,3 % | 0.05 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 14 s | 31.2 k (19.8 k) | 64 % | 98,5 % | 0.03 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `bug` | codex@termorcharness | 2/2 | 313 s | 31.2 k (19.8 k) | 64 % | 64,6 % | 0.03 $ | 2 (0) | 4 | 3/3 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 32 s | 98.1 k (87.3 k) | 90 % | 98,8 % | 0.04 $ | 3 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 33 s | 99.0 k (68.4 k) | 70 % | 73,7 % | 0.08 $ | 3 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@natif | 4/4 | 33 s | 118.1 k (106.8 k) | 91 % | 98,9 % | 0.04 $ | 4 (0) | 0 | 0/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 31 s | 53.1 k (40.1 k) | 77 % | 98,2 % | 0.04 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 29 s | 55.9 k (42.1 k) | 77 % | 97,9 % | 0.04 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `ventes` | codex@termorcharness | 4/4 | 28 s | 56.3 k (42.6 k) | 77 % | 98,2 % | 0.04 $ | 3 (0) | 3 | 1/1 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 34 s | 60.4 k (37.8 k) | 64 % | 99,2 % | 0.06 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 32 s | 60.2 k (49.2 k) | 83 % | 99,2 % | 0.04 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@natif | 5/5 | 33 s | 60.1 k (37.8 k) | 64 % | 99,2 % | 0.06 $ | 2 (0) | 0 | 0/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 34 s | 33.4 k (0.0 k) | 0 % | 0,0 % | 0.08 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 35 s | 33.4 k (19.8 k) | 62 % | 99,2 % | 0.04 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |
| `inventory` | codex@termorcharness | 5/5 | 35 s | 33.6 k (19.8 k) | 62 % | 99,0 % | 0.04 $ | 2 (0) | 3 | 2/2 | gpt-6.2-sol |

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
  "date": "2026-11-26T18:10:24+01:00",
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
      "cachedTokens": 82048,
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
      "coldCostUsd": 0.0524456,
      "costUsd": 0.030800800000000003,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 14221,
      "inputTokens": 91116,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 75349,
      "reusedTokens": 70656,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/bug-codex-natif-1795712217",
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
      "seconds": 24.0,
      "taskId": "bug-codex-natif-1795712217",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 91562,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 7,
      "cacheBreaks": 1,
      "cachedTokens": 99456,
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
      "coldCostUsd": 0.0727024,
      "costUsd": 0.051057599999999995,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18595,
      "inputTokens": 117722,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 97489,
      "reusedTokens": 88064,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/bug-codex-natif-1795712242",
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
      "seconds": 26.2,
      "taskId": "bug-codex-natif-1795712242",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 118180,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 7,
      "cacheBreaks": 0,
      "cachedTokens": 107264,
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
      "coldCostUsd": 0.0552992,
      "costUsd": 0.0336544,
      "engine": "codex@natif",
      "failedActions": 1,
      "firstRequestTokens": 18595,
      "inputTokens": 116658,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 96725,
      "reusedTokens": 95872,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/bug-codex-natif-1795712268",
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
      "seconds": 19.5,
      "taskId": "bug-codex-natif-1795712268",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 117072,
      "tracedFiles": 1,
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
      "inputTokens": 31241,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20291,
      "reusedTokens": 9600,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/bug-codex-termorcharness-1795712288",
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
      "seconds": 13.1,
      "taskId": "bug-codex-termorcharness-1795712288",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31538,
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
      "coldCostUsd": 0.02743,
      "costUsd": 0.02743,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30893,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20130,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/bug-codex-termorcharness-1795712302",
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
      "seconds": 14.0,
      "taskId": "bug-codex-termorcharness-1795712302",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31227,
      "tracedFiles": 3,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 1,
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
      "coldCostUsd": 0.027002,
      "costUsd": 0.027002,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9617,
      "inputTokens": 30909,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 29742,
      "reusedTokens": 19217,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/bug-codex-termorcharness-1795712316",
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
      "seconds": 313.4,
      "taskId": "bug-codex-termorcharness-1795712316",
      "title": "Corriger un bug jusqu'au vert",
      "tokens": 31197,
      "tracedFiles": 3,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 87296,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (596 octets)",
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
      "coldCostUsd": 0.059882399999999995,
      "costUsd": 0.0382376,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18604,
      "inputTokens": 97130,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 76779,
      "reusedTokens": 75904,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/ventes-codex-natif-1795712630",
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
      "seconds": 31.7,
      "taskId": "ventes-codex-natif-1795712630",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 98114,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 1,
      "cachedTokens": 68352,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (760 octets)",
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
      "coldCostUsd": 0.098528,
      "costUsd": 0.0768832,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18604,
      "inputTokens": 97926,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 77278,
      "reusedTokens": 56960,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/ventes-codex-natif-1795712662",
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
      "seconds": 32.8,
      "taskId": "ventes-codex-natif-1795712662",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 99016,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 4,
      "cacheBreaks": 0,
      "cachedTokens": 106752,
      "cards": 0,
      "carriedTokens": 11392,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (929 octets)",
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
      "coldCostUsd": 0.063256,
      "costUsd": 0.0416112,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18604,
      "inputTokens": 117025,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 96377,
      "reusedTokens": 95360,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/ventes-codex-natif-1795712696",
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
      "taskId": "ventes-codex-natif-1795712696",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 118064,
      "tracedFiles": 0,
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
          "detail": "rapport.md présent (775 octets)",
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
      "coldCostUsd": 0.0386884,
      "costUsd": 0.0386884,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 51975,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 40793,
      "reusedTokens": 40064,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/ventes-codex-termorcharness-1795712729",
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
      "taskId": "ventes-codex-termorcharness-1795712729",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 53061,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 42112,
      "cards": 3,
      "carriedTokens": 0,
      "case": "ventes",
      "changedFiles": 1,
      "checks": [
        {
          "control": false,
          "detail": "rapport.md présent (675 octets)",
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
      "coldCostUsd": 0.0395452,
      "costUsd": 0.0395452,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 54924,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 42989,
      "reusedTokens": 42112,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/ventes-codex-termorcharness-1795712761",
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
      "seconds": 28.5,
      "taskId": "ventes-codex-termorcharness-1795712761",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 55895,
      "tracedFiles": 1,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 3,
      "cacheBreaks": 0,
      "cachedTokens": 42624,
      "cards": 3,
      "carriedTokens": 0,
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
      "coldCostUsd": 0.039198399999999994,
      "costUsd": 0.039198399999999994,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9618,
      "inputTokens": 55402,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 43392,
      "reusedTokens": 42624,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/ventes-codex-termorcharness-1795712790",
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
      "seconds": 27.8,
      "taskId": "ventes-codex-termorcharness-1795712790",
      "title": "Analyse de ventes sur deux tours",
      "tokens": 56340,
      "tracedFiles": 1,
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
      "coldCostUsd": 0.05993,
      "costUsd": 0.05993,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18606,
      "inputTokens": 59037,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38042,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/inventory-codex-natif-1795712818",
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
      "seconds": 33.9,
      "taskId": "inventory-codex-natif-1795712818",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60397,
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
      "coldCostUsd": 0.058726,
      "costUsd": 0.0370812,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18606,
      "inputTokens": 58895,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38043,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/inventory-codex-natif-1795712853",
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
      "seconds": 31.6,
      "taskId": "inventory-codex-natif-1795712853",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60163,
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
      "coldCostUsd": 0.05838600000000001,
      "costUsd": 0.05838600000000001,
      "engine": "codex@natif",
      "failedActions": 0,
      "firstRequestTokens": 18606,
      "inputTokens": 58885,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 38043,
      "reusedTokens": 37760,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/inventory-codex-natif-1795712885",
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
      "taskId": "inventory-codex-natif-1795712885",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 60121,
      "tracedFiles": 0,
      "turnErrors": [],
      "workers": 0
    },
    {
      "actions": 2,
      "cacheBreaks": 0,
      "cachedTokens": 0,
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
      "coldCostUsd": 0.07802400000000001,
      "costUsd": 0.07802400000000001,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 32037,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 19998,
      "reusedTokens": 0,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/inventory-codex-termorcharness-1795712918",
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
      "seconds": 34.4,
      "taskId": "inventory-codex-termorcharness-1795712918",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33432,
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
      "coldCostUsd": 0.04028,
      "costUsd": 0.04028,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 31993,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 19988,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/inventory-codex-termorcharness-1795712953",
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
      "seconds": 34.6,
      "taskId": "inventory-codex-termorcharness-1795712953",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33392,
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
      "coldCostUsd": 0.040954,
      "costUsd": 0.040954,
      "engine": "codex@termorcharness",
      "failedActions": 0,
      "firstRequestTokens": 9628,
      "inputTokens": 32155,
      "invalid": false,
      "models": [
        "gpt-6.2-sol"
      ],
      "passed": true,
      "refusals": [],
      "resentTokens": 20039,
      "reusedTokens": 19840,
      "runDir": "/tmp/codex-v5-2026-11-26b/run/runs/inventory-codex-termorcharness-1795712988",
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
      "seconds": 35.2,
      "taskId": "inventory-codex-termorcharness-1795712988",
      "title": "Inventory: atomic batches and exact valuation",
      "tokens": 33589,
      "tracedFiles": 2,
      "turnErrors": [],
      "workers": 0
    }
  ],
  "workers": false
}
```
