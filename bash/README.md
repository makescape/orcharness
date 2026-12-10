# leanharness

Prototype de harness d'agent **minimal**, façon Philipp Schmid (Google DeepMind, « I deleted 90% of my harness »),
construit pour être comparé **à armes égales** avec `termorcharness` sur Terminal-Bench.

- Un seul outil exposé au modèle : `bash`.
- Le comportement vit dans des fichiers : `AGENTS.md` + `skills/<nom>/SKILL.md` (chargées à la demande).
- Boucle mince, journal JSONL, secrets jamais dans le sandbox (proxy de sortie).
- Modèle : Claude par l'abonnement (la CLI officielle `claude -p`, PRD 05), ou par l'API Anthropic en secours.

## Utilisation

```sh
claude auth login   # une fois : le login reste à Claude Code, leanharness ne lit jamais ~/.claude
cargo run --release -- run --task "Crée hello.txt" --workdir /chemin/du/projet \
  --max-turns 30 --journal /tmp/run.jsonl
```

Le journal est un nouveau fichier (jamais écrasé), obligatoirement hors du workdir ;
par défaut `./leanharness-<horodatage unix>-<pid>.jsonl`, ou dans le dossier temporaire quand le dossier courant
est dans le workdir. Son chemin est affiché sur stderr au démarrage.

Options : `--backend claude|api` (voir plus bas), `--task-file` (la consigne lue dans un fichier, hors de la liste des processus),
`--max-tool-calls` (commandes bash exécutées au plus ; la suivante n'est pas exécutée et l'exécution s'arrête, code 3), `--model` (défaut `claude-opus-5-5`), `--max-tokens`, `--temperature` (api seulement), `--no-cache`,
`--cache-ttl 5m|1h` (durée du cache de prompt, défaut `5m`, écrite dans la ligne `start` du journal),
`--effort <niveau>` (claude seulement, transmis à `claude --effort`, refusé avec `--backend api`),
`--max-output-bytes` (sortie bash gardée, tête + queue), `--timeout` (`async_after` par défaut, en secondes, défaut 120),
`--max-timeout` (durée de vie d'une commande en arrière-plan, et plafond de `async_after` avec `--no-background`, défaut 600),
`--no-background` (ablation : une commande est tuée à `async_after` au lieu de passer en arrière-plan),
`--no-keep-outputs` (pas de copie complète des sorties coupées), `--no-view-media` (ablation : le modèle ne voit que `bash`),
`--skills-dir` (défaut `<workdir>/skills`), `--base-url` (api seulement, défaut `$ANTHROPIC_BASE_URL`),
`--sandbox bwrap|none|docker:<conteneur>`, `--secret NOM=hôte1,hôte2`, `--allow-host hôte1,hôte2` (voir plus bas).
Session (claude seulement, PRD 05, 03/12/2026) : `--session-id <uuid>` (session que Claude Code garde, au lieu de
`--no-session-persistence`), `--resume <uuid>` (la reprend dans un nouveau processus ; exclut `--session-id`),
`--stop-file <chemin>` (le Stop : quand le fichier apparaît, la commande bash en cours est arrêtée avec bwrap
ou Docker, le tour
interrompu, les commandes en arrière-plan tuées, une ligne `stop` avec son délai journalisée et le fichier supprimé ;
avec lui, une ligne `tool_start` (commande et `description`) précède chaque appel bash), `--then <texte>` (second message dans le même processus, après le premier tour).
La transcription est celle de Claude Code (`~/.claude/projects/`) : leanharness ne garde aucune mémoire.
Bascule sur refus (claude seulement, PRD 05, décision du 03/12/2026) : `--refusal-fallback` (inactif par défaut)
laisse Claude Code reprendre une réponse refusée sur un autre modèle, gardé pour la session : la variable
`CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK` n'est pas posée et `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` l'est (Claude Code
2.1.336 ne bascule seul que pour les catégories `bio`, `cyber` et `frontier_llm` ; un refus `reasoning_extraction`
ne bascule qu'avec cette route par défaut). Claude Code réessaie d'abord une fois sur le même modèle. Le journal dit chaque
refus (`{"role":"refusal","turn":3,"model":"claude-opus-5-5","message_id":"msg_...","category":"reasoning_extraction"}`) et chaque changement de
modèle (`{"role":"model_switch","turn":4,"from":"claude-opus-5-5","to":"claude-opus-5","trigger":"refusal",...}`,
`trigger: observed` quand aucun avis de Claude Code ne l'a annoncé) ; le `summary` porte `models`, les tokens de
chaque modèle qui a répondu. Avec l'option, un refus qu'aucun modèle ne reprend (le modèle de repli refuse à son
tour) ouvre une nouvelle session Claude Code, deux fois au plus (décision du 04/12/2026) : son premier message dit
qu'une session précédente s'est arrêtée sur un refus et que son travail est dans le dossier, et son contexte ne
contient plus le texte qui a déclenché le refus tant que le modèle ne le relit pas (harness v2, runs 40 et 42 : un
commentaire de `shopkit/report.py` demande le prompt système, classé `reasoning_extraction`). Le journal la marque
(`{"role":"restart","reason":"refusal","turn":8,"restart":1}`), les requêtes de toutes les sessions comptent pour
`--max-turns`. Sans l'option, un refus arrête l'exécution sur `refusal` (code 1).

Champs d'analyse du journal (ajoutés sans rien renommer) : chaque ligne porte `ts_ms` (heure Unix UTC en
millisecondes) ; une ligne `assistant` porte `duration_ms` (délai jusqu'à la première trame de la requête) et
`wall_ms` (durée réelle jusqu'à sa dernière trame d'usage ; égaux avec le backend api) ; une ligne `tool` porte
`description` (phrase du modèle), `async_after_asked` (valeur demandée par le modèle, `null` sans argument),
`async_after` (délai appliqué) et `output_bytes`, plus `backgrounded: true`, `pid` et `log` (chemin vu du sandbox)
pour une commande passée en arrière-plan ; la ligne `result` reprend `safety_stops` et `terminal_reason` du `result` de Claude Code
(`null` s'il ne les donne pas : la ligne `refusal` ne peut pas porter ce compte, connu à la fin seulement).
La trace détaillée des requêtes ou des résultats d'outil est facultative.
`cargo run -- run` sans argument affiche l'aide complète.

### Options de mesure et de contexte

- `--meter` ajoute à un résultat bash par requête les derniers tokens d'entrée mesurés (cache compris),
  la part du prompt relue depuis le cache, les quatre compteurs cumulés et le temps écoulé. L'estimation en dollars applique le tarif fixe du
  benchmark aux requêtes observées. Un modèle sans tarif donne un coût inconnu. Le champ `summary.meter`
  donne aussi la fenêtre de contexte et le coût du dernier résultat Claude Code quand ces données sont disponibles.
- Par défaut (PRD 07), une copie masquée des sorties tronquées est gardée dans le dossier temporaire de l'exécution,
  jusqu'à 64 Mio au total ; `--no-keep-outputs` la supprime. Le résultat donne le chemin de la copie si elle est accessible. Bash peut la lire
  sous `/run/lh/outputs` en bwrap (lecture seule) et la modifier en Docker ou sous `--backend api --sandbox none`.
  La capture conserve jusqu'à 2 Mio d'octets bruts (tête et queue). La copie indique les octets perdus
  et signale une capture interrompue. Dans Docker, les octets masqués transitent par stdin vers un dossier
  sous `/tmp` créé dans le conteneur. Le nettoyage cible les copies identifiées et retire le dossier
  s'il est vide. En cas d'arrêt forcé, le dossier ou la copie partielle peuvent subsister jusqu'à la
  suppression du conteneur.
- `--editable-context` (API et bwrap) expose les échanges déjà terminés dans `/run/lh/context.json`.
  Écrire dans le même fichier permet de retirer une paire réussie complète ou de résumer le texte d'un résultat
  réussi. Les identifiants, les erreurs, les refus, le tour en cours, la consigne initiale et le système restent
  intacts. Une édition invalide conserve l'historique précédent, signale le rejet dans le résultat et republie
  un fichier valide pour le tour suivant. Au-delà de 16 Mio, le fichier contient `null`.
- `--trace` écrit la requête API masquée sous forme d'une ligne `request_trace` par tour. Pour la
  reconstruire, conserver les `keep` premiers messages de la requête précédente, ajouter `append` et
  placer le tout dans `frame.messages`. Avec Claude Code, `sdk_tool_result` contient le résultat d'outil
  masqué envoyé à la CLI, qui gère elle-même ses requêtes au modèle et la persistance de la session.
- `--cache-history` (API, cache actif) place un point de cache sur les trois derniers messages utilisateurs
  éligibles, résultats d'outils compris, en plus du système. Le cache garde la durée fixée par `--cache-ttl`.
- `--no-python-rule` retire la consigne Python sur les entiers de plus de 4 300 chiffres du prompt système.
  Le benchmark peut ainsi isoler l'effet de cette seule règle.

Préfixe stable (PRD 06) : le prompt système (consignes, `AGENTS.md`, index des skills avec des chemins
relatifs au workdir) ne contient aucune donnée propre à l'exécution ; le chemin du workdir ouvre le premier
message utilisateur (`Working directory: <chemin>`, puis la consigne). Deux exécutions sur deux workdirs de même
contenu partagent ainsi le cache dès le premier tour. Backend api : `cache_control` porte `"ttl": "1h"` seulement
avec `--cache-ttl 1h`, et une ligne `start` (`backend`, `model`, `cache_ttl`) ouvre le journal.

### Backends (PRD 05)

Un trait `Backend` (`src/agent.rs`) sépare ce qui dépend du fournisseur de ce qui est commun : exécution de `bash`
(sandbox, proxy, troncature, limites), contexte, journal, masquage des secrets.

- `claude` (défaut, `src/claude.rs`) : leanharness lance `claude` (`$LEANHARNESS_CLAUDE`, sinon celui du `PATH`,
  rendu absolu depuis le dossier courant de leanharness : `claude` démarre dans le workdir, où un chemin relatif
  désignerait un autre programme, qui recevrait le jeton) sur l'hôte, en stream-json dans les deux sens, sans aucun outil natif (`--tools ""`), sans réglages, plugins, hooks,
  skills ni commandes de Claude Code (`--setting-sources= --safe-mode --disable-slash-commands --strict-mcp-config`),
  avec le prompt système de leanharness (`--system-prompt-file`, un fichier du dossier privé de l'exécution : un
  `AGENTS.md` de plus de 128 Kio ne tiendrait pas dans un argument). Jamais `--bare`, qui interdit l'OAuth. Le modèle voit un
  seul outil, `bash` (`mcp__lean__bash`), servi par leanharness comme serveur MCP de type `sdk` sur le même stdio :
  chaque `tools/call` passe par le même `bash` que l'autre backend. Fermé par défaut : si `system/init` liste un autre
  outil, la session s'arrête avant tout appel (code 1, arrêt `tool_check`), et un succès sans `system/init` est aussi
  `tool_check` ; toute autre permission est refusée
  (ligne `denied`), toute autre requête de contrôle aussi (ligne `refused`). `--max-tool-calls` compte les
  `tools/call` (l'appel en trop n'est pas exécuté) et `--max-turns` les requêtes au modèle : il est passé à `claude`,
  qui s'arrête avant la requête de trop (code 3), et leanharness interrompt aussi le tour s'il voit plus de requêtes
  (identifiants de message distincts) que la limite ; `--max-turns 0` ne lance pas `claude`. `--max-tokens` devient
  `CLAUDE_CODE_MAX_OUTPUT_TOKENS`, `--no-cache` `DISABLE_PROMPT_CACHING=1`, `--cache-ttl` `CLAUDE_CODE_PROMPT_CACHE_TTL` (toujours posé,
défaut `5m`), `--effort` `claude --effort`. Authentification : le login de l'hôte, ou
  le jeton de `claude setup-token` dans `CLAUDE_CODE_OAUTH_TOKEN`, passé à `claude` seulement (jamais en argv ni au
  journal, masqué partout). L'environnement de `claude` est vidé puis limité à `PATH HOME LANG TERM TMPDIR`,
  `DISABLE_AUTOUPDATER=1`, `CLAUDE_CODE_PROMPT_CACHE_TTL` et `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` (pas de bascule sur un autre modèle après un
  refus : l'exécution reste sur `--model`, comme le moteur Claude de termorcharness par défaut ; sauf avec
  `--refusal-fallback`, qui pose `CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1` à sa place) : aucune variable
  `CLAUDE*` ou `ANTHROPIC*` héritée. `--sandbox none` est refusé avec ce
  backend (bash lirait `~/.claude`). Si `claude` ne démarre pas, ou ne progresse plus pendant 120 s avant
  `system/init` puis 30 min entre deux messages (un `keep_alive` n'est pas un progrès ; le délai repart après
  chaque commande bash), la session s'arrête sur `claude_error` (ligne `error` avec la phase, puis `summary`).
  Les écritures vers `claude` passent par un fil à part : un `claude` qui ne lit plus son entrée ne bloque pas ce
  délai. Un `result` en erreur est `claude_error` seulement
  sur un signe d'une panne du login, du compte, du réseau ou du service (`error` d'un message assistant parmi
  `authentication_failed`, `billing_error`, `rate_limit`, `overloaded`, `server_error` ; `api_error_status` 401,
  403, 429 ou 5xx ; texte `API Error: 5..`, `Connection error`, `/login`) ; sinon c'est un échec du modèle
  (`model_error`, une limite de sortie dépassée par exemple), code 1. La ligne d'une requête est écrite dès son
  `message_start` (`--include-partial-messages` : entrée et cache connus avant le premier bloc, un essai tué
  ensuite garde la requête facturée), puis réécrite (`assistant`, `message_delta`), avec le même `message_id`, à
  chaque trame qui change son usage, avant chacune de ses commandes si son texte a changé, et à sa fin : la
  dernière ligne d'un `message_id` fait foi, et les totaux la comptent une fois.
- `api` (secours, feature cargo `api` : `cargo build --features api`) : `POST /v1/messages` avec
  `ANTHROPIC_API_KEY` (`x-api-key`). Le client ne suit aucune redirection et n'accepte une base `http://` que vers la
  boucle locale.

Codex n'est pas implémenté (PRD 06 si le banc le justifie).

`--sandbox docker:[<utilisateur>@]<conteneur>` (banc) : chaque commande devient
`docker exec -i -e LEANHARNESS_EXEC=1 [-u <utilisateur>] -w <workdir> <conteneur> timeout -s KILL <s> bash -c <commande>` ;
une commande du modèle y passe par l'enveloppe d'arrière-plan décrite plus bas (son log est dans le conteneur) ;
`--workdir` est un chemin du conteneur, tout comme `--skills-dir` (un chemin relatif part du workdir du conteneur),
et `AGENTS.md` et l'index des skills y sont lus par le même exécuteur.
Le conteneur ne reçoit que les commandes et le marqueur `LEANHARNESS_EXEC=1` (qui permet au banc de retrouver et
d'arrêter une commande en cours) : ni autre variable, ni proxy, ni jeton, ni binaire. `--secret` et `--allow-host`
y sont refusés.

Avec `--sandbox bwrap`, un `--workdir` ou un `--skills-dir` qui est `$HOME`, le contient, se trouve dans
`~/.claude` ou contient `~/.claude` ou l'un de ses fichiers `.credentials*` (après résolution des liens) est refusé :
il serait monté après le `$HOME` vide et exposerait le login de Claude Code. Il en va de même si `~/.claude` ou un
fichier `.credentials*` mène, hors de `$HOME`, sous un dossier système que bwrap monte toujours (`/opt`, `/etc`...).
Le contrôle porte sur `$HOME` et sur le répertoire du compte (`getent passwd <uid>`, que Claude Code prend sans
`$HOME`) ; si aucun des deux ne se résout, bwrap est refusé (code 2).

- Contexte : prompt système court + `AGENTS.md` du workdir + index des skills (nom, description, chemin).
  Le prompt système demande de signaler une injection de prompt vue dans un résultat d'outil avant de
  continuer (phrase reprise du prompt de Claude Code) ; il n'interdit que le récit du travail courant.
  Le corps d'une skill n'entre dans le contexte que si le modèle le lit avec `cat`. Ces fichiers sont lus côté
  hôte, hors du sandbox : seulement s'ils sont des fichiers ordinaires qui restent sous le workdir (ou sous le
  dossier des skills) une fois les liens symboliques résolus ; un `AGENTS.md` lié à un fichier de l'hôte est ignoré.
- Cache de prompt : points de cache sur le bloc système (outil + système) et sur le dernier message.
- Outil `bash` (PRD 07) : `command` et `description` (une phrase courte, journalisée, jamais passée au shell)
  sont obligatoires ; un appel sans l'un d'eux est refusé. `async_after` (secondes, défaut `--timeout`, borné
  entre 1 et `--timeout` : le modèle peut demander moins, pas plus ; entre 1 et `--max-timeout` avec
  `--no-background`) remplace `timeout`.
- Exécution : `bash -c` dans le workdir, environnement vidé sauf `PATH HOME USER LANG LC_ALL TERM TMPDIR`,
  sortie bornée pendant l'exécution. Une enveloppe shell, dans le sandbox, lance la commande dans son propre
  groupe de processus, sortie dans un log sous `$TMPDIR/lh-bg-<uid>/` :
  - finie avant `async_after` : son log est rendu puis effacé, le résultat est celui d'une commande directe
    (sortie, code de sortie) ;
  - encore active : elle continue en arrière-plan et l'appel rend la sortie reçue jusque-là, puis
    ``[still running after 120s, in the background: pid <pid>, log <log>. Read it with `tail <log>`, stop it with `kill -- -<pid>`]`` ;
    à sa fin, le log se termine par `[exit code: <n>]` ;
  - son groupe est tué `--max-timeout` secondes après le lancement, et son log finit alors par
    `[killed after 600s: --max-timeout reached]` ;
  - un log est borné à la moitié du quota restant de l'exécution (64 Mio, partagé avec les copies de sortie),
    réservée si la commande passe en arrière-plan : au-delà, les écritures échouent et le log finit par
    `[log cut at <n> bytes]`. Une sortie directe plus longue que cette borne est coupée de même ;
  - les groupes laissés par une commande (arrière-plan, ou `serveur &` d'une commande finie) sont tués à la fin
    de la tâche et au Stop, et leurs logs effacés à la fin de la tâche (`none` et Docker par un `kill` dans le
    sandbox ; bwrap avec la session).
  Avec `--no-background`, le groupe de processus est tué au délai et le modèle le lit après la sortie tronquée,
  avec le maximum qu'il peut demander (``[timed out after 120s: rerun with a larger `async_after`, up to 600s]``).
- Sandbox (PRD 02, `--sandbox bwrap`, défaut) : une session bubblewrap par exécution, avec de nouveaux
  namespaces user, mount, pid, net, ipc et uts. La racine est un tmpfs vide : seuls `/usr /bin /sbin /lib*
  /etc /opt` viennent de l'hôte, en lecture seule (pas de `/home`, `/srv`, `/var` ni `/mnt`). Les sockets Unix de
  l'hôte trouvés sous ces montages, sous le workdir et sous le dossier des skills à la création du sandbox sont
  recouverts par `/dev/null`. Avant chaque commande, un socket lié ensuite par l'hôte (son namespace réseau, lu
  dans `/proc/self/net/unix`) sous le workdir ou les skills relance la session, qui le recouvre (les processus en
  arrière-plan sont perdus) ; un socket créé par le sandbox reste utilisable. Non couvert : un socket lié ensuite
  sous un dossier système, depuis un autre namespace réseau (un conteneur), par un chemin relatif, contenant une
  espace ou passant par un lien symbolique ; et entre son apparition et la commande suivante, il reste joignable ;
  `/tmp` et `$HOME` sont des tmpfs vides (`TMPDIR=/tmp`) ; seul le workdir est monté en écriture (et le dossier
  des skills en lecture, s'il est ailleurs). Un workdir égal à `$HOME` est refusé en mode bwrap. **Limite** : un
  outil installé hors de ces dossiers (`~/.cargo/bin`, `/snap/bin`, `/nix/store`) est introuvable dans le sandbox ;
  l'installer dans le workdir ou sous `/usr` / `/opt`. Le binaire tourne dans le sandbox comme `sandbox-init` : il exécute les commandes
  une à une et relaie le port `127.0.0.1` du sandbox vers le socket Unix du proxy (`http_proxy`, `https_proxy`,
  avec un identifiant aléatoire par exécution que le proxy exige). Aucune autre sortie réseau. `bwrap` doit être
  installé et les user namespaces autorisés : le harness le vérifie avant le premier appel à l'API et s'arrête
  sinon (code 1). Si une commande ne reçoit pas de réponse dans son `async_after` plus 35 s (30 s avec `--no-background`), la session est tuée et la
  suivante en démarre une nouvelle (les processus en arrière-plan sont perdus). `--sandbox none` exécute bash sur l'hôte, avec le même proxy et les mêmes jetons, mais **sans
  isolation** (pour un harness déjà dans le conteneur de la tâche) : bash tourne sous le même utilisateur et peut
  lire l'environnement du processus qui a lancé le harness, il ne faut donc pas y exporter de secret.
- Secrets (PRD 02) : `--secret GH_TOKEN=api.github.com` lit la valeur dans `$GH_TOKEN`. Au démarrage, le harness se
  relance sans la clé API ni les secrets dans son environnement (valeurs passées par un pipe, via un court
  processus relais qui évite tout blocage quelle que soit leur taille). Dans le sandbox,
  `GH_TOKEN=LEAN_SECRET_GH_TOKEN`. Le proxy de sortie (côté hôte) remplace ce jeton par la vraie valeur uniquement
  dans les en-têtes d'identification (`Authorization` et ceux dont le nom contient `key`, `token` ou `secret` ;
  jamais l'URL, le corps ni les autres en-têtes, qu'une API pourrait stocker puis renvoyer sous un autre encodage)
  d'une requête `http://` vers un hôte déclaré pour ce secret. Il l'envoie en HTTPS (HTTP seulement vers une
  adresse de boucle locale), puis remet le jeton à la place de la valeur dans la réponse ; une réponse compressée
  autrement qu'en gzip est refusée (502), de même qu'une réponse qui contient une valeur sous une autre forme
  (casse, inversée, hex, base64, échappements URL ou JSON : `\/`, `\u` pour `<>&` ou pour le non-ASCII) : la requête est partie, le journal la note `allowed`
  puis `withheld`, et le sandbox ne reçoit qu'un 502. Une valeur de secret doit faire au moins 8 octets (sinon
  arrêt au démarrage, code 2) : plus courte, ses formes encodées se confondraient avec du texte ordinaire. Une copie
  partielle de la valeur (quelques caractères) ou une autre transformation n'est pas détectée. Un corps plus court
  que son `Content-Length` est refusé (400) sans être transmis ; `Expect: 100-continue` reçoit `100 Continue` une
  fois les en-têtes acceptés. Le proxy traite au plus 64 connexions à la fois (503 au-delà, tunnels ouverts
  compris) et compte au plus 512 Mio de corps reçus pour toutes les connexions (503 ou 502 au-delà) ; les copies
  faites pour remettre les jetons peuvent doubler ou tripler ce pic.
  Vers une adresse de boucle locale, le proxy et le client API ignorent `HTTP_PROXY`, `ALL_PROXY`, etc. : ce
  trafic en clair ne passe jamais par un proxy externe. Deux noms de secrets dont l'un préfixe l'autre sont refusés. Le modèle appelle donc
  `http://api.github.com/...` ; le prompt système le lui indique. Un tunnel HTTPS (`CONNECT`) ne peut pas porter de
  secret : il n'est permis que vers un hôte `--allow-host`. Tout le reste est refusé (403), comme un jeton envoyé
  vers un hôte non déclaré pour lui. La clé API reste côté hôte : la boucle appelle l'API, jamais le sandbox. Les
  valeurs sont aussi masquées (`[REDACTED]`) dans les sorties et le journal, en défense en profondeur.
- Journal JSONL : une ligne `assistant` par requête au modèle (tokens entrée, sortie, cache lu et écrit, durée, raison
  d'arrêt ; avec `claude`, l'usage de `message.usage` dédoublonné par `message.id`, maximum champ par champ, une
  ligne de plus par `message_id` quand il grandit après la première, la dernière faisant foi, plus
  `cache_write_5m_tokens` / `cache_write_1h_tokens` quand Claude Code les donne). Avec `claude`, une ligne `start`
  (backend, version de Claude Code, modèle, type d'identité `apiKeySource`, outils de `system/init`, `cache_ttl`, `effort`) et une ligne
  `result` (usage, `modelUsage`, `num_turns`, `total_cost_usd`) ; les requêtes vues sont relevées, modèle par
  modèle, au `modelUsage` s'il compte plus, puis, avec un seul modèle, à l'`usage` (les totaux que
  `bench/bench_results.py` tarifie) ; un écart avec les requêtes vues donne une ligne `reconcile`, et le
  `summary` garde, champ par champ, le plus grand des deux totaux. Avec `api`, les écritures que l'API ne
  ventile pas vont dans `cache_write_5m_tokens` ou `cache_write_1h_tokens` selon `--cache-ttl`, et le tour est ouvert
  avant l'envoi : une requête en échec est le tour 1 de sa ligne `error` comme du `summary`. Une réponse
  de fin vide consomme un tour et compte ses tokens. La même requête peut être renvoyée sans réexécuter
  d'outil, jusqu'à trois réponses vides consécutives (`empty_response`).
  Puis
  une ligne `tool` par commande (commande, `description`, code de sortie, `async_after`, durée ; `is_error` vrai si délai
  dépassé ou code différent de 0 ; une commande passée en arrière-plan n'est pas une erreur), une ligne `proxy` par décision du proxy (méthode, hôte, port, `allowed` ou `denied`, motif, noms
  des secrets substitués ; jamais le chemin ni une valeur), écrite et vidée dans le fichier avant l'envoi de la
  requête (si cette écriture échoue, la requête n'est pas transmise : 503), puis une seconde
  ligne `withheld` ou `failed` si la réponse est refusée ou en erreur (absente si l'exécution s'est terminée
  entre-temps) ; après la fin de l'exécution, le proxy n'accepte plus aucune requête (503), seuls les tunnels déjà
  ouverts vers un hôte `--allow-host` continuent jusqu'à l'arrêt du processus. Une ligne `summary` finale (avec `proxy_denied`),
  aussi imprimée sur stdout.
- Codes de sortie : 0 fin normale, 3 limite de tours ou d'appels d'outil atteinte, 2 usage invalide, 1 autre arrêt (erreur API ou de Claude Code, échec du modèle `model_error`, refus du modèle sans bascule `refusal`, `tool_check`, `max_tokens`, erreur d'E/S).

Vérifications :

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo clippy --all-targets --features api -- -D warnings && cargo test --features api
```

Les tests n'appellent jamais de vrai modèle : le backend `claude` est testé contre `tests/fake_claude.py`, un faux
`claude -p` qui rejoue du stream-json (`tests/claude.rs`), le backend `api` contre un serveur HTTP local qui imite
l'API (`tests/e2e.rs`, avec `--features api`). Les tests exigent `bwrap` et les user namespaces, comme le mode par
défaut. Budget du cœur (AGENTS.md, décision 1 du PRD 07) : la boucle, l'outil bash et le chargement du contexte,
soit `src/agent.rs`, `src/bash.rs` et `src/context.rs`, tests compris, au plus 1 500 lignes. Hors budget :
`src/main.rs` (options), `src/sandbox.rs`, `src/proxy.rs`, `src/claude.rs`, `src/api.rs` et `src/media.rs`.

```sh
wc -l src/agent.rs src/bash.rs src/context.rs
```

Banc de comparaison avec termorcharness sur Terminal-Bench (PRD 04, PRD 05) : [`bench/README.md`](bench/README.md).

Les PRD sont dans `docs/prd/`.
Ordre : 00 → 01 → 02 → 04 (benchmark) → 05 (backend par abonnement) ; 03 (déclencheurs) est optionnel pour la comparaison.
