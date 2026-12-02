# leanharness

Prototype de harness d'agent **minimal**, façon Philipp Schmid (Google DeepMind, « I deleted 90% of my harness »),
construit pour être comparé **à armes égales** avec `termorcharness` sur Terminal-Bench.

- Un seul outil exposé au modèle : `bash`.
- Le comportement vit dans des fichiers : `AGENTS.md` + `skills/<nom>/SKILL.md` (chargées à la demande).
- Boucle mince, journal JSONL, secrets jamais dans le sandbox (proxy de sortie).
- Modèle : Claude via l'API Anthropic (même modèle que termorcharness pendant le benchmark).

## Utilisation

```sh
export ANTHROPIC_API_KEY=...   # lue uniquement depuis l'environnement, retirée de celui de bash
cargo run --release -- run --task "Crée hello.txt" --workdir /chemin/du/projet \
  --max-turns 30 --journal /tmp/run.jsonl
```

Le journal est un nouveau fichier (jamais écrasé), obligatoirement hors du workdir ;
par défaut `./leanharness-<horodatage unix>-<pid>.jsonl`, ou dans le dossier temporaire quand le dossier courant
est dans le workdir. Son chemin est affiché sur stderr au démarrage.
Le client API ne suit aucune redirection (la clé n'est envoyée qu'à l'hôte configuré). Il n'accepte une base
`http://` que vers la boucle locale, sauf avec `--allow-plain-http` : la clé circule alors en clair, ce qui ne
convient qu'à un jeton de relais (le banc s'en sert, la vraie clé reste sur l'hôte dans `bench/key_relay.py`).

Options : `--task-file` (la consigne lue dans un fichier, hors de la liste des processus),
`--max-tool-calls` (commandes bash exécutées au plus ; la suivante n'est pas exécutée et l'exécution s'arrête, code 3), `--model` (défaut `claude-opus-5-5`), `--max-tokens`, `--temperature`, `--no-cache`,
`--max-output-bytes` (sortie bash gardée, tête + queue), `--timeout` / `--max-timeout` (secondes),
`--skills-dir` (défaut `<workdir>/skills`), `--base-url` (défaut `$ANTHROPIC_BASE_URL`), `--allow-plain-http`,
`--sandbox bwrap|none`, `--secret NOM=hôte1,hôte2`, `--allow-host hôte1,hôte2` (voir plus bas).
`cargo run -- run` sans argument affiche l'aide complète.

- Contexte : prompt système court + `AGENTS.md` du workdir + index des skills (nom, description, chemin).
  Le corps d'une skill n'entre dans le contexte que si le modèle le lit avec `cat`. Ces fichiers sont lus côté
  hôte, hors du sandbox : seulement s'ils sont des fichiers ordinaires qui restent sous le workdir (ou sous le
  dossier des skills) une fois les liens symboliques résolus ; un `AGENTS.md` lié à un fichier de l'hôte est ignoré.
- Cache de prompt : points de cache sur le bloc système (outil + système) et sur le dernier message.
- Exécution : `bash -c` dans le workdir, environnement vidé sauf `PATH HOME USER LANG LC_ALL TERM TMPDIR`,
  groupe de processus tué au timeout, sortie bornée pendant l'exécution. Les processus lancés en arrière-plan
  survivent à l'appel (un serveur reste disponible pour la suite de la tâche).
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
  sinon (code 1). Si une commande ne reçoit pas de réponse dans son timeout plus 30 s, la session est tuée et la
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
- Journal JSONL : une ligne `assistant` par tour (tokens entrée, sortie, cache lu et écrit, durée, raison d'arrêt),
  une ligne `tool` par commande (commande, code de sortie, timeout, durée ; `is_error` vrai si timeout ou code
  différent de 0), une ligne `proxy` par décision du proxy (méthode, hôte, port, `allowed` ou `denied`, motif, noms
  des secrets substitués ; jamais le chemin ni une valeur), écrite et vidée dans le fichier avant l'envoi de la
  requête (si cette écriture échoue, la requête n'est pas transmise : 503), puis une seconde
  ligne `withheld` ou `failed` si la réponse est refusée ou en erreur (absente si l'exécution s'est terminée
  entre-temps) ; après la fin de l'exécution, le proxy n'accepte plus aucune requête (503), seuls les tunnels déjà
  ouverts vers un hôte `--allow-host` continuent jusqu'à l'arrêt du processus. Une ligne `summary` finale (avec `proxy_denied`),
  aussi imprimée sur stdout.
- Codes de sortie : 0 fin normale, 3 limite de tours ou d'appels d'outil atteinte, 2 usage invalide, 1 autre arrêt (erreur API, `max_tokens`, erreur d'E/S).

Vérifications : `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
(les tests utilisent un serveur HTTP local qui imite l'API, jamais la vraie API ; les tests e2e exigent `bwrap`
et les user namespaces, comme le mode par défaut).

Banc de comparaison avec termorcharness sur Terminal-Bench (PRD 04) : [`bench/README.md`](bench/README.md).

Les PRD sont dans `docs/prd/`, chacun se termine par un prompt prêt à coller dans `/speckit.specify`.
Ordre : 00 → 01 → 02 → 04 (benchmark) ; 03 (déclencheurs) est optionnel pour la comparaison.
