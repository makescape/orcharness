# Banc de comparaison leanharness / termorcharness (PRD 04, PRD 05)

Joue leanharness et termorcharness sur un sous-ensemble de Terminal-Bench, avec le même modèle, les mêmes limites, le
même compte Claude (OAuth, abonnement) et la même version de Claude Code, écrit une ligne JSON par tâche au format
commun du PRD 00, puis un rapport Markdown.

Trois bras, l'un après l'autre :

| Bras | Réglages (`contract.env`) |
| --- | --- |
| `leanharness` | Témoin minimal : `claude -p` sur l'hôte, un seul outil `bash` dans le conteneur |
| `termorcharness` | Réglages produit : `TERMORCH_FLAGS=claude.sdk=on` (le transport par défaut du produit depuis le 12/11/2026 ; sans lui, l'adaptateur passerait à `claude -p`), tout autre flag à sa valeur produit |
| `termorcharness-verify` | Le même, plus `runtime.verify=on` avec la revue `always` (`VERIFY_REVIEW`) et la boucle d'objectif (`GOAL_MINUTES`) |

Pourquoi la revue `always` : `runtime.verify=on` seul ne fait rien sur Terminal-Bench. Sans vérification déclarée,
la revue par défaut (`on_failure`) ne se déclenche jamais et aucune correction n'est demandée
(`runtime/verification.rs` de termorcharness, `verify_candidate`). Avec `always`, un relecteur indépendant (même
modèle, noyau en lecture seule) relit chaque réponse candidate et peut demander deux corrections. La boucle
d'objectif (`run --goal`) relance le modèle tant qu'il n'a pas déclaré la tâche finie, avec un audit de chaque
exigence ; aucune vérification n'étant déclarée, la déclaration du modèle clôt l'objectif. Sa limite de temps
(`GOAL_MINUTES`, au plus `LIMIT_MIN`) est celle de l'essai : la relance de bilan qui suit cette limite ne prend pas de
temps de travail avant l'arrêt de Harbor.

Règle de sortie (décision du propriétaire) : `termorcharness-verify` n'est retenu que s'il dépasse `termorcharness`
d'au moins `EXIT_POINTS` (5) points de taux de réussite. Le rapport l'applique sur les tâches jugées pour ces deux
bras, avec le surcoût en jetons et en dollars.

| Fichier | Rôle |
| --- | --- |
| [`contract.env`](contract.env) | Contrat commun : corpus, modèle, limite d'appels d'outil et de temps, cache, commit de termorcharness, authentification, version de Claude Code |
| [`subset.txt`](subset.txt) | Les 63 tâches sans GPU du corpus 4.1.0 de `~/lab/sandbox/codeharness-tbench`, dans l'ordre |
| [`leanharness_agent.py`](leanharness_agent.py) | Adaptateur Harbor externe : leanharness sur l'hôte, ses commandes bash dans le conteneur de la tâche |
| [`termorch_oauth_agent.py`](termorch_oauth_agent.py) | Sous-classe de l'adaptateur épinglé de termorcharness : jeton factice, proxy et CA de session dans le conteneur |
| [`oauth_relay.py`](oauth_relay.py) | Relais OAuth côté hôte : remplace le jeton factice par le vrai pour `api.anthropic.com` seulement |
| [`compare.sh`](compare.sh) | Script unique : les trois bras, collecte, rapport |
| [`bench_results.py`](bench_results.py) | Format commun (`collect`), rapport (`report`), reproductibilité à ±1 tâche (`repro`) |
| [`test_bench.py`](test_bench.py) | Tests sans Harbor, sans Docker, sans modèle, sans Claude Code ni vrai jeton |

## Ce qui est réutilisé, sans y écrire

- Le corpus Terminal-Bench 4.1.0 et ses images, préparés par `~/lab/sandbox/codeharness-tbench/run3h.sh prepare`.
- Harbor (`harbor run`), avec les mêmes options communes pour les trois bras.

## Prérequis d'un vrai lancement

1. Harbor installé (`uv tool install harbor`), Docker, `openssl`, et le corpus préparé (voir ci-dessus).
2. Le binaire leanharness de l'hôte dans un dossier (il tourne sur l'hôte, plus dans le conteneur) :

   ```sh
   cargo build --release && mkdir -p .work/bin && cp target/release/leanharness .work/bin/
   ```

3. Claude Code sur l'hôte, à la version `CLAUDE_VERSION` du contrat (`claude --version`, vérifiée par `compare.sh`).
4. Un jeton `claude setup-token` (lancé par l'opérateur) dans `CLAUDE_CODE_OAUTH_TOKEN` : un seul compte pour les
   trois bras.
5. Le dossier `tbench/` de termorcharness au commit `TERMORCH_COMMIT` (`24def84`, `TERMORCH_TBENCH`), par exemple
   `git worktree add ../termorch-24def84 24def84` dans le dépôt termorcharness. `compare.sh` vérifie que
   `TERMORCH_TBENCH` est une copie de travail git à ce commit, sans modification de `tbench/`.
6. `TERMORCH_BIN`, un dossier avec, construits depuis cette copie de travail (voir la docstring de son
   adaptateur) : le binaire Linux `termorcharness` (fonctionnalité `tbench` ; `orchestration`, que demande
   `runtime.verify`, est dans les fonctionnalités par défaut) et le pont Agent SDK de chaque libc avec son
   `bridge.json` (`claude.sdk=on`) :

   ```sh
   CARGO_TARGET_DIR=target/linux cargo zigbuild --release --target x86_64-unknown-linux-musl --features tbench
   (cd claude-sdk && bun run build && bun run build --server)
   bin=<TERMORCH_BIN> && mkdir -p "$bin" && sdk=termorcharness-claude-sdk-x86_64-unknown-linux
   cp target/linux/x86_64-unknown-linux-musl/release/termorcharness "$bin/"
   cp claude-sdk/dist/termorcharness-claude-sdk "$bin/$sdk-gnu"
   cp claude-sdk/dist/bridge.json "$bin/$sdk-gnu.bridge.json"
   cp claude-sdk/dist/x86_64-unknown-linux-musl/termorcharness-claude-sdk "$bin/$sdk-musl"
   cp claude-sdk/dist/x86_64-unknown-linux-musl/bridge.json "$bin/$sdk-musl.bridge.json"
   ```
7. Étape 0, avant un premier passage complet : un essai manuel sur une tâche (`ONLY=<tâche>`) montre que Claude Code
   de la version du contrat accepte, dans le conteneur, le proxy et le jeton factice. En cas d'échec, le bras
   termorcharness est collecté à part comme au PRD 04 et le rapport le dit.

## Commandes

Vérifier sans rien lancer (aucun appel au modèle, aucun conteneur) :

```sh
bench/compare.sh --dry-run
```

Lancer les trois bras (consomme l'abonnement : un passage complet de chaque bras), puis le rapport :

```sh
CLAUDE_CODE_OAUTH_TOKEN=... LEAN_BIN="$PWD/.work/bin" TERMORCH_TBENCH=<copie de travail 24def84>/tbench \
  TERMORCH_BIN=<dossier des binaires termorcharness> bench/compare.sh lh-$(date +%Y%m%d-%H%M)
```

`N=<tâches en parallèle>` (4 par défaut), `ONLY="<tâche> <tâche>"` (une partie du sous-ensemble),
`RELAY_PORT` (port du relais OAuth, 8788 par défaut, 0 pour un port libre) et `LEANHARNESS_CLAUDE` (le `claude` de
l'hôte) sont facultatifs. Les jobs Harbor, journaux et résultats vont dans `.work/bench/` :
`.work/bench/<job>/termorcharness.jsonl`, `termorcharness-verify.jsonl`, `leanharness.jsonl` et `rapport.md`. Relancer la même commande
avec le même nom de job reprend après un arrêt : un bras dont le job Harbor existe (`.work/bench/jobs/<job>-<bras>`)
n'est pas rejoué, seulement collecté. Le premier lancement enregistre le contrat effectif du job
(`.work/bench/<job>/contract.txt` : paramètres de `contract.env`, dont `AUTH`, `LEAN_BACKEND` et `CLAUDE_VERSION`,
`SETUP`, empreintes SHA-256 des binaires leanharness et termorcharness et des ponts Agent SDK, liste des tâches) ; une reprise qui en
change un terme (autre `ONLY`, autre binaire, autre version de Claude Code) est refusée avec la différence, tout comme un job (leanharness ou termorcharness importé) qui a des essais sans contrat : rien ne dirait quel binaire les a joués
ou un bras qui a des essais hors de la liste des tâches. Chaque job termorcharness est vérifié essai par essai
(`bench_results.py check`, sur la configuration que Harbor enregistre dans chaque `result.json`) : agent
(`termorch_oauth_agent:TermorchOauthAgent`), modèle, `engine=claude`, `claude_auth=oauth`, `max_tool_calls`,
`turn_timeout`, `claude_version`, multiplicateurs de temps, les réglages de son bras (`flags`, et pour
`termorcharness-verify` `review` et `goal_minutes`) et aucun autre (`effort`... ; seuls `bin_dir` et `relay` sont
libres), un seul essai par
tâche et le même `task_checksum` que l'essai leanharness de la tâche ; un écart arrête le script. Le
binaire termorcharness n'y figure pas : son empreinte est celle du contrat du job. Chaque bras termorcharness a sa
sonde (plus bas). Si un job n'a pas un essai pour chaque tâche (Harbor interrompu), le script
s'arrête en listant les tâches manquantes : supprimer ce dossier et relancer pour rejouer le bras.

Reproductibilité (critère du PRD 04, ±1 tâche) entre deux lancements du même harness sur le même ensemble de
tâches, comptée sur les tâches jugées dans les deux (sans erreur d'infrastructure). Deux harness différents, deux
ensembles de tâches différents (un lancement `ONLY` face à un passage complet) ou aucune tâche commune donnent un
échec ; si les tâches non jugées pourraient faire dépasser la tolérance, le résultat est un échec « incomplet » :

```sh
python3 -I bench/bench_results.py repro .work/bench/<job1>/leanharness.jsonl .work/bench/<job2>/leanharness.jsonl
```

Tests (construire d'abord le binaire de debug, que la tâche simulée lance avec `tests/fake_claude.py` comme
`claude` et un faux `docker` qui exécute `docker exec` en local) :

```sh
cargo build && python3 -I -B -m unittest discover -s bench -t bench
```

## Format commun

Une ligne JSON par essai : `harness`, `task_id`, `success`, `turns`, `input_tokens` (entrée hors cache),
`output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cost_usd`, `duration_s`, `tool_errors`, plus
`journal` (chemin du journal de l'essai), `infra_error` (voir plus bas, sinon `null`) et `stop` (cause d'arrêt
de leanharness : `end_turn`, `max_tool_calls`, `api_error`... ; `null` pour termorcharness).

| Champ | leanharness (`agent/leanharness.jsonl`) | termorcharness (`agent/journal.sqlite3`) |
| --- | --- | --- |
| `turns` | ligne `summary`, sinon lignes `assistant` (requêtes au modèle, la dernière ligne de chaque `message_id`) | événements `engine.claude.request` |
| jetons | ligne `summary` (réconciliée avec le `result` de Claude Code), sinon somme des lignes `assistant`, une par `message_id` (essai coupé) | somme de `budget.usage` (`cacheWrite` + `cacheWriteLong` pour l'écriture) |
| `cost_usd` | par modèle observé (`model` de chaque requête, relevé au `modelUsage` du `result` s'il en compte plus, et, pour un seul modèle, à l'`usage` du `result`), aux prix de termorcharness (lignes Claude de sa table au commit épinglé ; Opus 5.5 : entrée 4, cache lu 0,20, cache écrit 5 (5 min) ou 8 (1 h), sortie 20 $ par million) ; les écritures de cache 5 min que l'`usage` du `result` compte en plus des trames vont aux écritures que les trames n'ont pas ventilées ; le reste, sans durée connue, au tarif d'une heure, comme `split()` de termorcharness, sauf pour le backend `api` (lignes sans `message_id`), qui ne demande que le cache de 5 min ; modèle sans tarif (Haiku) : coût inconnu | dernier `budget.usage` si tarifé |
| `tool_errors` | lignes `tool` avec `is_error` (code non nul ou timeout) | cellules `kernel.result` dont le statut n'est pas `ok` (exception Python) : pas la même mesure, le rapport le dit |
| `duration_s` | `agent_execution` de Harbor | idem |

Erreurs d'infrastructure (`infra_error`) : `AgentSetupTimeoutError`, `EnvironmentStartTimeoutError`,
`NonZeroAgentExitCodeError` (la liste de `codeharness-tbench/bilan.py`), toute autre exception sans note du
vérificateur (panne Docker, job annulé), `ClaudeError` : un essai leanharness où Claude Code a fini sur une panne
du login, du compte, du réseau ou du service (déconnecté, API injoignable ou surchargée, quota ; la ligne `result`
ou `error` du journal dit laquelle ; un échec du modèle, `model_error`, une limite de sortie dépassée par exemple,
ou son refus, `refusal`, reste un essai jugé), `ToolCheck` : un essai
leanharness arrêté parce que `system/init` montrait un autre outil que `bash`, ou n'est jamais venu (une autre
version de Claude Code),
`ApiError` : la même panne avec le backend `api` (erreur de connexion, clé refusée 401/403, modèle inconnu 404, 429
ou 5xx après les reprises ; un 400, conversation trop longue par exemple, reste un échec du harness), et
`NoJournal` : un essai leanharness sans journal, donc jamais démarré (erreur d'usage 2, binaire non lançable ; la
raison est dans `agent/leanharness.txt`). Un essai coupé par la limite de temps
(`AgentTimeoutError`) garde sa note et reste dans la comparaison. L'adaptateur leanharness ne fait jamais échouer
l'essai sur un code de sortie non nul (limite d'appels d'outil, erreur d'API) : le vérificateur juge, le journal dit
pourquoi leanharness s'est arrêté (`stop`, repris dans la ligne commune).

Pour termorcharness, la collecte lit le dernier état du tour et classe les pannes fournisseur
sur le motif structuré ou le statut HTTP. Une erreur suivie d’un tour réussi ne déclasse pas cet essai.
Le rapport indique aussi les tâches livrées sur toutes les tentatives et leur coût, exclusions comprises.

Le rapport compare les tâches jouées par tous les bras sans erreur d'infrastructure (aucune : il refuse de
s'écrire et `compare.sh` échoue) : réussite, coût total et
par tâche réussie, médiane et p90 (rang le plus proche) des tours, jetons, coût, durée et erreurs d'outil, la règle
de sortie (`termorcharness-verify` face à `termorcharness`, sur les tâches jugées pour ces deux bras), puis les
5 tâches au plus gros écart (verdict différent d'abord, puis écart de jetons totaux) avec le chemin de leurs journaux.

## Secrets

Un seul secret : le jeton `claude setup-token` de `CLAUDE_CODE_OAUTH_TOKEN`, sur l'hôte. `compare.sh` le retire de
son environnement, avec toute autre variable `CLAUDE*` ou `ANTHROPIC_*`, en garde une copie jamais exportée (même
si l'appelant exportait déjà une variable du même nom) et n'affiche jamais le jeton. Aucun des
deux Harbor ne l'a dans son environnement : Harbor transmet le sien à `docker compose`, et le fichier compose d'une
tâche pourrait l'interpoler dans le conteneur.

leanharness : l'adaptateur est un agent externe. leanharness tourne sur l'hôte avec le backend `claude` et
`--sandbox docker:<utilisateur>@<conteneur de la tâche>`. Le temps du bras leanharness seulement, le jeton est
écrit par `compare.sh` dans un fichier 0600 d'un dossier privé 0700 pris hors du dépôt et des résultats
(`$XDG_RUNTIME_DIR/leanharness-token.*`, sinon sous `$TMPDIR` ou `/tmp`), supprimé dès la fin du bras ; Harbor ne
reçoit que son chemin (`LEANHARNESS_TOKEN_FILE`), l'adaptateur le lit et le passe à leanharness seul, qui se relance
sans lui et ne le donne qu'à `claude`. Les deux adaptateurs refusent d'être construits si le jeton est dans
l'environnement de Harbor : Harbor construit l'agent avant de démarrer l'environnement de l'essai, donc avant tout
`docker compose`. leanharness et son `claude` écrivent leurs fichiers temporaires (socket, prompt système) dans un
dossier privé de l'adaptateur (`TMPDIR`), supprimé après l'arrêt de leanharness, même tué à la limite de temps.
Seules les commandes bash du modèle entrent dans le conteneur (`docker exec ... timeout -s KILL <s> bash -c
<commande>`), avec la lecture d'`AGENTS.md` et des skills (tâches avec `skills_dir` : l'adaptateur déclare la
capacité `skills`) : ni jeton, ni relais, ni binaire leanharness, ni Claude Code. Le conteneur est le service
`main` du projet Compose de l'essai (identifiant de session de Harbor), trouvé par ses étiquettes puis prouvé : un
fichier aléatoire écrit par l'exec de Harbor doit se relire par `docker exec` dans ce conteneur. Les commandes
tournent avec l'utilisateur (`id -u:id -g`) et le dossier de l'exec de Harbor (`agent.user` de la tâche). Le journal
est écrit directement dans le dossier de logs de l'essai ; ce dossier est monté dans le conteneur, donc
`leanharness.txt` et le journal y sont créés de façon exclusive (`O_EXCL`, sans suivre de lien) : une entrée
laissée là par la tâche fait échouer l'essai au lieu d'écraser un fichier de l'hôte. Quand Harbor annule l'essai
(limite de temps), l'adaptateur tue leanharness et son `claude` (un groupe de processus), puis, dans le conteneur,
tout processus qui porte `LEANHARNESS_EXEC=1` dans son environnement (les commandes et ce qu'elles ont laissé en
arrière-plan, qui hérite de la variable, même dans une autre session), et attend la fin de cet arrêt avant de
laisser l'annulation continuer (le résultat est noté dans `agent/leanharness.txt`). La recherche tourne avec
l'identité de l'agent : sans `CAP_SYS_PTRACE` (conteneur Docker standard), root ne lit pas forcément
`/proc/<pid>/environ` d'un autre utilisateur, l'agent lit toujours celui de ses processus. Un de ses processus
resté illisible est compté (`unreadable`) et la ligne porte alors un avertissement : l'arrêt n'est pas prouvé. Avant la mesure, `setup()`
installe dans le conteneur, en root et s'ils manquent, les outils que l'adaptateur termorcharness épinglé demande à
Harbor (`git`, certificats CA, `ripgrep`) : une recherche `rg` marche pareil des deux côtés.

termorcharness : l'adaptateur épinglé (`24def84`) fait tourner Claude Code dans le conteneur et lui passe
`CLAUDE_CODE_OAUTH_TOKEN` par l'environnement de l'exec. `termorch_oauth_agent.py` (sous-classe, sans modifier
l'adaptateur) lui donne un jeton factice `sk-ant-oat01-<aléa>` (il passe la vérification de préfixe), plus
`HTTPS_PROXY` vers `oauth_relay.py` (par la passerelle par défaut du conteneur, avec un identifiant de proxy tiré pour
ce lancement) et `NODE_EXTRA_CA_CERTS` vers la CA de session, envoyée dans le conteneur ; termorcharness ne retire
pas ces deux variables. Harbor est lancé pour ce bras sans le vrai jeton, et l'adaptateur refuse de démarrer s'il
le voit. Les deux adaptateurs refusent aussi `CLAUDE_CODE_OAUTH_TOKEN` et `ANTHROPIC_API_KEY` passés par `--ae`
(Harbor les applique aux commandes du conteneur), sans en afficher la valeur. `oauth_relay.py` tourne sur l'hôte avec le vrai jeton : au démarrage, `openssl` crée une CA et un certificat
pour `api.anthropic.com` dans un dossier privé, supprimé à l'arrêt (seul le certificat public de la CA est écrit
dans `.work/bench/<job>/relay/ca.pem`). Leur validité couvre tout le bras (`LEANHARNESS_CERT_DAYS`, calculé par
`compare.sh` : vagues de `N` essais comptées chacune au double de `LIMIT_MIN`, plus un jour) : des certificats
expirés couperaient les essais suivants sans rapport avec la tâche. Un `CONNECT` vers `api.anthropic.com:443` est terminé en TLS par le relais :
seules les routes d'inférence (`POST /v1/messages` et `POST /v1/messages/count_tokens`) sont relayées, toute autre
méthode ou route est refusée (403) avant la substitution ; chaque requête doit porter le jeton factice, remplacé par le vrai (un seul en-tête `Authorization` part, quelle que
soit la casse reçue), sans suivre de redirection ; le relais demande un corps non compressé et refuse (502) une
réponse compressée, et le vrai jeton est masqué dans les réponses, même coupé entre deux lectures. Tout autre hôte
est tunnelé sans être lu, vers une adresse publique seulement : le nom est résolu par le relais et une adresse de
boucle locale, privée, de lien local ou réservée est refusée (403), puis la connexion part vers l'adresse
vérifiée. Le conteneur n'atteint donc par le relais aucun service local ou privé de l'hôte. Sans l'identifiant de proxy, rien n'est
relayé ; la négociation TLS doit finir sous 30 s, une requête arriver en entier sous 60 s (32 Mo au plus), 64
connexions au plus. Chaque requête relayée laisse une ligne `relayed <méthode> <route> <statut>` dans
`relay.log` ; aucune requête (paramètres), aucun en-tête ni corps n'est journalisé.

Sonde : avant le corpus de chaque bras termorcharness, `compare.sh` joue un essai de la première tâche avec les
réglages du bras (job `<job>-<bras>-sonde-<date>` dans `$WORK/sondes`, hors du job et du rapport) et
exige dans `relay.log` une ligne `relayed POST /v1/messages 2xx` : la preuve que le Claude Code épinglé a obtenu une
réponse du modèle par le proxy, la CA et le jeton factice. Avec `claude.sdk=on`, Claude Code est lancé par le pont
Agent SDK, qui lui passe son environnement (`claude-sdk/src/main.ts` de termorcharness), proxy et CA compris. Sans elle, le bras n'est pas lancé : une panne
d'authentification ne peut pas être comptée comme un échec du modèle.

## Limites connues

- Bras `termorcharness-verify` : termorcharness compte `max_tool_calls` par tour, et la boucle d'objectif ouvre un
  tour par relance (40 au plus) ; la seule limite commune effective de ce bras est le temps (`LIMIT_MIN`). La revue
  `always` et les relances dépensent davantage : le rapport chiffre ce surcoût à côté de la règle de sortie.
- `claude.sdk=on` derrière le relais OAuth n'a jamais tourné sur un vrai Harbor : la sonde de chaque bras le prouve
  ou arrête le bras avant le corpus.

- Jeton factice : depuis un conteneur termorcharness, il permet des appels au modèle sur l'abonnement, à travers le
  relais, le temps du lancement ; le vrai jeton n'y entre jamais. Même limite que le relais de clé du PRD 04.
- Non vérifié ici (étape 0 ci-dessus) : que Claude Code de la version du contrat accepte, dans le conteneur, le proxy
  avec identifiant (`http://<utilisateur>:<mot de passe>@...`), la CA de `NODE_EXTRA_CA_CERTS` et le jeton factice.
  La sonde de `compare.sh` l'exige avant chaque lancement du bras ; elle n'a pas encore tourné sur un vrai Harbor.
  Si Claude Code a besoin d'une autre route d'`api.anthropic.com` que celles du relais, la sonde le montre.
- `--ae` : le refus suppose que Harbor passe `--ae` au constructeur de l'agent (`extra_env`), comme l'indique la
  revue pour Harbor 0.25 ; non vérifié sur le code de Harbor.
- Non vérifié ici : un vrai `harbor run` (Harbor n'est pas lisible depuis la machine de développement), en
  particulier le nom du projet Compose (l'identifiant de session de Harbor, en minuscules, `.` remplacé par `-`)
  et le service `main`. Une erreur de l'un ou de l'autre fait échouer l'installation de l'agent (aucun conteneur
  trouvé, ou preuve par fichier non relue) : l'essai est classé en erreur d'infrastructure, jamais exécuté dans un
  autre conteneur. Les adaptateurs sont testés contre des substituts de Harbor, une tâche simulée, un faux
  `docker`, un faux `claude` et le vrai relais vers une API simulée.
- Fichier compose d'une tâche : le banc empêche seulement qu'il interpole le jeton depuis l'environnement de Harbor.
  Un fichier compose peut monter n'importe quel chemin de l'hôte (`~/.claude` compris) : les définitions de tâches
  du corpus sont tenues pour sûres sur ce point, comme pour le bras termorcharness.
- Relais OAuth : un tunnel vers une adresse publique reste ouvert à tout port, comme le réseau du conteneur
  lui-même ; la vérification ne porte que sur ce que le relais ajouterait (l'accès aux services de l'hôte et des
  réseaux privés). Le relais ne lit pas le contenu de ces tunnels.
- Arrêt à l'annulation : un processus qui a vidé son environnement (`env -i`) ne porte plus `LEANHARNESS_EXEC=1`
  et survit ; un processus qui a changé d'identité (`sudo`) n'est pas lisible par l'agent et survit aussi, sans
  avertissement (il n'est pas à lui). Le marqueur ne distingue pas deux essais d'un même conteneur : le conteneur est celui de l'essai,
  prouvé à l'installation.
- `compare.sh` tué par `SIGKILL` pendant le bras leanharness : son piège de sortie ne tourne pas et le fichier du
  jeton reste dans `$XDG_RUNTIME_DIR/leanharness-token.*` (0700, tmpfs du compte, vidé à la déconnexion), hors du
  dépôt et des résultats ; le supprimer à la main. Aucun processus ne peut retirer un fichier après un `SIGKILL`.
- Ordre de Harbor : le refus du jeton dans `__init__` suppose que Harbor construit l'agent avant de démarrer
  l'environnement (non vérifié sur un vrai Harbor, voir plus haut) ; `compare.sh`, lui, ne lance jamais Harbor avec
  le jeton.
- Fin normale : les services que le modèle laisse tourner restent actifs pour le vérificateur (une tâche peut
  demander un serveur que le vérificateur interroge), comme ceux de termorcharness, qui ne les arrête pas non plus.
  Les tuer d'un seul côté ferait échouer ces tâches pour leanharness seul.

- Effort : ni leanharness ni termorcharness (lancé sans `--claude-effort`) ne règlent l'effort : chacun garde la
  valeur par défaut de Claude Code.
- Prompt système : leanharness remplace celui de Claude Code (`--system-prompt-file`, thèse du dépôt), termorcharness
  le garde et y ajoute ses consignes : c'est une des différences mesurées.
- Limite d'appels d'outil : le même nombre et la même règle (l'appel au-delà n'est pas exécuté, l'essai s'arrête),
  mais l'unité diffère : une commande bash pour leanharness, une cellule `run_code` pour termorcharness. Le
  nombre de requêtes au modèle n'est pas plafonné à l'identique (termorcharness v0.2.4 n'a pas ce plafond) : le
  PRD 00 compte la limite de tours en appels d'outil, et le rapport le rappelle.
- Relais OAuth : le conteneur termorcharness doit joindre l'hôte par sa passerelle par défaut (Docker sous Linux,
  réseau en pont) et le pare-feu de l'hôte doit laisser passer `RELAY_PORT` depuis les réseaux Docker ; une tâche
  sans réseau ne joint pas le relais. Le bras leanharness n'a pas cette dépendance (Claude Code est sur l'hôte).
- Une panne fournisseur est exclue lorsque le journal contient un motif structuré ou un statut HTTP reconnu.
  Un ancien journal sans détail fournisseur peut rester classé en échec de la tâche.
- Cache : `CACHE=on` seulement ; le cache de Claude Code sous termorcharness ne se règle pas depuis ce banc.
- Outils de l'image : les deux bras reçoivent `git`, les certificats CA et `ripgrep` ; termorcharness installe en
  plus Node.js et Claude Code dans le conteneur ; leanharness exige `bash`, `timeout` et `realpath` (l'essai échoue
  à l'installation sinon, comme si `ripgrep` ne s'installe pas, faute de gestionnaire de paquets connu).
- Une commande arrêtée par son timeout dans le conteneur (`timeout -s KILL`) tue le `bash` de la commande ; ses
  processus en arrière-plan restent jusqu'à la fin de l'essai (fin normale) ou de l'annulation.

## Témoin Harbor FreeHand

Le témoin utilise l’adaptateur Harbor de FreeHand au commit
[`608160a91accf4c7c445c4a6c0e793cf3388a59a`](https://github.com/microsoft/FreeHand/tree/608160a91accf4c7c445c4a6c0e793cf3388a59a).
La commande de préparation écrit un jeu Harbor dédié avec deux tâches du banc local, une correction de calcul
statistique et une agrégation CSV. Le dossier contient les mêmes consignes, fichiers de départ et vérificateurs
pour chaque bras. Les oracles restent dans `tests/`, hors du contexte de construction de l’image de la tâche.

```sh
bash bench/stage_witness.sh .work/freehand-cases
```

Le témoin utilise Responses via une passerelle de l’hôte qui conserve à elle seule les identifiants fournisseur.
Configurer en amont une URL `FREEHAND_PROXY_BASE` sans identifiant et accessible **uniquement** depuis le réseau
des conteneurs éphémères de cette campagne. La passerelle doit exposer `POST /v1/responses`, accepter les outils
fonction du modèle déclaré, et appliquer son plafond de dépenses. Aucune clé ne doit être passée à Harbor ni à
FreeHand.

```sh
WITNESS_MODEL=anthropic/claude-opus-5-5 WITNESS_EFFORT=medium \
  FREEHAND_PROXY_BASE=http://adresse-hote-isolee:8080/v1 \
  bash bench/run_witness.sh .work/freehand-witness
```

Le script prépare les deux fixtures dans `.work/freehand-witness/tasks` et les résultats dans
`.work/freehand-witness/jobs/freehand`. Il lance Harbor avec un environnement vidé des identifiants.
Un adaptateur local déclare la capacité d’effort exigée par Harbor 0.25, vérifie les empreintes des fichiers
FreeHand installés, puis utilise l’adaptateur amont avec `auth=none` et `provider=openai-responses`.
Le modèle déclaré dans l’exemple doit être disponible via la passerelle utilisée.

Pour chaque bras de référence, utiliser le même dossier `-p`, le même modèle et une configuration dont l’effort
est documenté. La collecte vérifie les fichiers runtime et le prompt ramenés par Harbor contre les empreintes
du commit épinglé, ainsi que le modèle dans la configuration du témoin. Le rapport vérifie l’effort FreeHand,
le modèle des deux bras et l’empreinte Harbor de chaque tâche commune. Il affiche les résultats par transport.
Il n’agrège que les paires dont le transport et l’effort sont égaux. Le coût Responses reste inconnu dans le tarif
commun Anthropic. L’estimation forfaitaire de l’adaptateur FreeHand ne rentre pas dans ce calcul.

```sh
python3 -I -B bench/bench_results.py collect freehand .work/freehand-witness/jobs/freehand
python3 -I -B bench/bench_results.py witness .work/freehand-witness/jobs/freehand \
  leanharness .work/freehand-witness/jobs/lean "$WITNESS_MODEL" "$WITNESS_EFFORT"
```

Les limites de l’adaptateur Harbor portent sur un seul passage par tâche. Les contrôles de Stop, de reprise et
de confinement des commandes du banc local demandent leurs propres essais. Le témoin Harbor renseigne le
verdict de l’oracle, la durée et les jetons du flux Responses. Il ne transmet pas les traces réseau hors du
dossier de session que Harbor télécharge.
