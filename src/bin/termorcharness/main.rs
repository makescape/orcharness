//! termorcharness: harness + native kernel, ChatGPT engines (codex app-server)
//! and Claude (Claude Code in stream-json).
//!
//! - [`cli`]: options and what they resolve
//! - [`term`]: display, event view, cards in the terminal
//! - [`engines`]: engines, connection, required accounts
//! - [`accounts`], [`runs`], [`tasks`], [`usecases`], [`flags`], [`journal`], [`api`], [`search`],
//!   [`secrets`]: the commands
//! - [`workers`]: the workers of `--workers`, plain tasks of the same harness
mod accounts;
mod api;
mod cli;
mod engines;
#[cfg(all(test, unix))]
#[path = "../../../tests/support/executable.rs"]
mod executable_fixture;
mod flags;
mod journal;
mod programs;
mod python_env;
#[cfg(all(target_os = "linux", any(test, feature = "tbench")))]
mod redact;
mod runs;
mod search;
mod secrets;
mod tasks;
mod term;
mod usecases;
mod workers;

use std::process::ExitCode;
use term::{paint, RED};

const USAGE: &str = "\
termorcharness <commande> [options]

Comptes (via les binaires officiels : codex app-server, Claude Code)
  login [--device]            Connexion ChatGPT : navigateur (OAuth PKCE) ou code appareil
  login --engine claude       Connexion Claude (abonnement ; --console pour l'API) par `claude auth login`
                              (--account <id> : un autre compte, voir `accounts`)
  accounts                    Comptes Claude : principal, compte du CLI, autres comptes
  accounts add <nom>          Ajoute un compte Claude non connecté (puis login --engine claude --account <id>)
  accounts rename <id> <nom>  Renomme un compte Claude
  accounts remove <id>        Déconnecte puis retire un compte Claude (pas le principal)
  logout [--engine claude]    Déconnexion du compte utilisé par termorcharness
  status                      Comptes, quotas, Python, sandbox, dossier de données
  programs [--json]           Programmes des moteurs que lancerait cette commande (Claude Code, Codex, SDK
                              Claude) et leur version, sans compte ni réseau : ce qu'un banc enregistre

Python du kernel
  python-env                  Interpréteur que prend un kernel ouvert maintenant, ses paquets, ce qu'en lit le modèle
  python-env prepare          Prépare l'environnement Python de termorcharness (venv du Python de la machine, pandas, numpy,
                              matplotlib, pillow, python-dotenv épinglés par sha256, depuis pypi.org, ~30 s) dans
                              <données>/runtime/python-env ; déjà prêt, ne fait rien. Flag kernel.python_env pour le couper

Exécution
  run <dépôt> <consigne>…     Un tour par consigne, dans un worktree du dépôt
  usecase list                Cas d'usage disponibles
  usecase <nom>|all           Joue un cas (dépôt de départ, tours, vérifications, rapport)
  bench [cas…|all]            Mêmes cas avec chaque moteur, tableau comparatif
  demo <dépôt> [cellule…]     Moteur scripté, sans compte ni réseau

Tâches (checkpoint : numéro de tour, base pour le départ, ou empreinte d'un checkpoint du journal)
  task restore <tâche> <checkpoint>
                              Ramène le dossier de la tâche à ce checkpoint, après un checkpoint de
                              sauvegarde qui l'annule ; refusé pendant un tour. Un dossier travaillé
                              sur place revient aussi : c'est le tien
  task fork <tâche> <checkpoint>
                              Nouvelle tâche partie de ce checkpoint, avec le résumé des tours d'avant :
                              worktree du même dépôt, ou dossier neuf pour une session sans projet
                              (refusé pour un dossier à toi)
  task rebase <tâche> [--with-conflicts]
                              Rejoue les changements de la tâche sur le commit actuel du projet (flag
                              changes.rebase), après un checkpoint de sauvegarde qui l'annule ; refusé
                              pendant un tour. Un conflit ne change rien et nomme ses fichiers ;
                              --with-conflicts les pose dans le dossier de la tâche, à résoudre par un tour
  task publish <tâche> [--branch nom] [--message texte] [--allow-tainted]
                              Flag changes.publish : un seul commit (dernier checkpoint sur la base de la
                              tâche) sur une nouvelle branche termorcharness/<nom> poussée sur origin avec tes
                              identifiants git, jamais forcée, puis une pull request en brouillon (gh
                              connecté) ou son adresse. Projet, index et branches existantes intacts ;
                              refusé pendant un tour, pour un dossier sur place ou sans changement, si
                              le changement contient un fichier ou une valeur secrète (sans exception),
                              et pour une tâche contaminée sauf --allow-tainted (noté au journal)
  task delete <tâche>
                              Supprime définitivement les données de la tâche et son worktree isolé.
                              Un tour en cours bloque la suppression.

Vérification
  journal check               Analyse le journal : tours inachevés, exécutions sans décision, cartes sans
                              réponse, outils non vérifiés, secrets en clair, refus et limites du fournisseur,
                              transcriptions à jour. Code de sortie 1 s'il y a une erreur
                              (--since 24h par défaut, --task, --json)
  journal transcript <tâche>  Transcription de la tâche, projetée du journal (--json : NDJSON brut)
  journal rebuild             Réécrit les transcriptions depuis le journal (--task : une seule)
  secret list                 Identités du courtier de secrets (flag secrets.broker, secret-identities.json) :
                              hôtes et valeur enregistrée ou non (jamais la valeur)
  secret set <nom>            Enregistre la valeur d'une identité déclarée dans le coffre de la machine
                              (trousseau sur macOS, sinon fichiers privés) : lue sur l'entrée standard, ou
                              tapée sans écho dans un terminal, jamais en argument
  secret remove <nom>         Retire la valeur d'une identité du coffre
  flags                       Feature flags : valeur, origine, étape
  flags set <nom> on|off|default
                              Enregistre un flag dans le dossier de données (flags.json)

Recherche (termorcharness.grep hors tâche, pour mesurer ; flag search.grep ou search.index)
  search <dossier> <regex>    Lignes trouvées dans les fichiers que git voit, puis le temps de chaque passage
                              (--repeat n). Avec search.index : attend l'index du HEAD et compare chaque
                              réponse à un parcours complet ; code de sortie 1 si elles diffèrent (--json)

API locale, lecture seule (socket Unix 0600 dans le dossier de données, sans TCP)
  api serve                   Sert /v1/health, /v1/tasks, /v1/tasks/<id>/events|transcript, /v1/check,
                              /v1/search, /v1/events jusqu'à Ctrl-C (--socket pour un autre chemin)
  api get <chemin>            Une requête GET, réponse sur stdout (ex. api get /v1/tasks?since=7d)
  api follow                  Suit les nouveaux événements en NDJSON (--after <seq> pour reprendre)

Moteurs (--engine, --engines), nommés fournisseur@harnais
  codex@termorcharness    ChatGPT, run_code dans le kernel termorcharness (défaut)
  codex@natif     Codex natif : ses outils, sa sandbox workspace-write, sans approbation
  claude@termorcharness   Claude, run_code dans le kernel termorcharness, aucun outil de Claude Code
  claude@natif    Claude Code natif : ses outils, sa sandbox Bash, éditions acceptées
  claude@bypass   idem en bypassPermissions : aucune approbation, seule la sandbox protège
  cursor@natif    cas frontiere seulement : cursorsandbox de Cursor, politique par défaut, sans modèle
                  (hors des quatre moteurs par défaut de bench)
  opencode@termorcharness OpenCode par ACP, son compte et ses fournisseurs, run_code dans le kernel termorcharness,
                  aucun de ses outils (TERMORCHARNESS_OPENCODE, sinon opencode du PATH ; hors des moteurs par défaut)
  Anciens noms acceptés : termorcharness, codex, termorcharness-claude, claude, claude-bypass, cursor

Options
  --review-config <JSON> Politique de revue (déclenchement, relecteur, contrôles et limites), avec runtime.verify=on
  --consigne-file <f>   run : une consigne lue dans un fichier, après celles de la ligne de commande
  --goal                run : les consignes forment un objectif que le harness poursuit de tour en tour
                        (active runtime.goal) ; sortie 0 si atteint, 3 si bloqué ou limite atteinte, 1 sinon
  --goal-check <cmd>    run --goal : commande lancée quand le modèle déclare l'objectif atteint (répétable)
  --goal-max-continuations <n>, --goal-max-minutes <m>, --goal-max-tokens <n>
                        run --goal : limites de l'objectif (40 relances, 240 minutes, sans plafond de tokens)
  --background-wait <m> run : minutes d'attente des commandes en arrière-plan laissées par le modèle
                        après la dernière consigne, avec un tour à chaque fin (30 par défaut, 0 : aucune)
                        (répétable) ; son texte n'apparaît pas dans la liste des processus
  --request-review      Demande une revue au prochain candidat, même avec une politique manuelle
  --flag <nom>[=on|off] Active ou coupe un feature flag pour cette commande (répétable ;
                        aussi TERMORCHARNESS_FLAGS=nom=on,autre=off ; ordre : défaut < fichier < env < option)
  --toolchain <dossier> Dossier d'outils (ex. ~/.config/herd-lite/bin pour php) que le kernel peut lire et lancer,
                        ajouté à son PATH et journalisé ; refusé s'il ouvrirait le dossier personnel (répétable)
  --mcp <nom>=<sse|http>:<URL> | <nom>=<stdio|stdio+net>:<tableau JSON>
                        Serveur MCP de la tâche, joint par le harness et appelé depuis le kernel avec
                        termorcharness.mcp(...) ; chaque appel passe par la politique (répétable). URL en http:// ou
                        https:// (certificats du système). stdio : commande en tableau JSON de chaînes, ex.
                        --mcp 'fs=stdio:[\"npx\",\"-y\",\"serveur\"]', lancée sous sandbox (son dossier dans les
                        données, sans réseau ; stdio+net lui ouvre le réseau sortant) ; refusé sous Windows
  --since <durée>       journal check : 30m, 24h, 7d ou all (défaut 24h)
  --task <id>           journal check : une seule tâche
  --json                journal check : rapport JSON ; journal transcript : NDJSON ; search : réponse ;
                        programs : objet termorcharness-programs/1
  --socket <chemin>     api : socket à utiliser (défaut : <données>/api.sock)
  --after <seq>         api follow : reprendre après cet événement (défaut : le dernier)
  --yes                 Accepte toutes les cartes (sinon : question dans le terminal : o, t pour le tour, T pour la tâche)
  --grant <portée>      Avec --yes : once (défaut, carte par carte), turn ou task ; une carte de chemin protégé
                        reste toujours carte par carte
  --model <id>          Modèle Codex (défaut : celui de Codex)
  --effort <niveau>     Effort de raisonnement Codex : low, medium, high, xhigh ou max
                        (défaut : celui du modèle)
  --claude-effort <n>   Effort Claude explicite (low, medium, high, xhigh, max)
  --claude-model <id>   Modèle Claude (défaut : celui de Claude Code)
  --opencode-model <id> Modèle d’OpenCode, fournisseur/modèle (défaut : celui d’OpenCode)
  --claude-cache-ttl <5m|1h>
                        Durée du cache de claude@termorcharness (défaut : 5m avec --yes, sinon celui de Claude
                        Code, 1 h avec un abonnement). 5m écrit à 1,25× au lieu de 2× : moins cher si
                        les requêtes se suivent à moins de 5 min, plus cher après une pause plus longue.
                        Claude Code natif garde toujours son propre réglage
  --claude-refusal-fallback
                        Laisse Claude Code rejouer un refus sur un autre modèle (désactivé par défaut :
                        le modèle testé reste le même et le refus apparaît dans le bench)
  --data <dossier>      Données termorcharness (défaut : ~/Library/Application Support/termorcharness)
  --codex-home <dir>    Réutilise un CODEX_HOME existant (ex. ~/.codex) au lieu du compte isolé
  --user-rules          Lit les règles de l'utilisateur comme Codescape : ~/.config/termorcharness/AGENTS.md,
                        puis celles de l'agent natif (~/.claude/CLAUDE.md, ~/.codex/AGENTS.md)
  --credentials <mode>  keyring | file | auto : stockage des jetons par Codex
                        (défaut : keyring sous macOS, file sous Linux et Windows)
  --claude-home <dir>   CLAUDE_CONFIG_DIR à utiliser au lieu du compte isolé
  --account <id>        Compte Claude (login, logout, status, run) : default, cli ou un compte ajouté ;
                        login Codex : default seul, le compte géré même si le CLI Codex est connecté
  --console             login Claude : facturation Anthropic Console au lieu de l'abonnement
  --turn-timeout <s>    Délai d'un tour entre deux résultats d'outil, prolongé tant que le modèle
                        écrit encore, jusqu'à 4 fois (défaut 900)
  --cell-timeout <s>    Durée maximale d'une cellule du kernel (défaut 60)
  --kernel-memory <Mio|off>
                        Mémoire d'un kernel et de ses processus (défaut : moitié de la RAM, entre 2 et
                        32 Gio ; aucun plafond par défaut dans un conteneur TERMORCHARNESS_SANDBOX=container)
  --cell-cpu <s|off>    Temps CPU d'une cellule, tous processus et cœurs du kernel (défaut 4 × --cell-timeout)
  --max-tool-calls <n>  Appels d'outil permis par tour (défaut 64)
  --budget-tokens <n>   Budget de chaque tâche lancée, en jetons (entrée, cache et sortie, tous tours compris) :
                        alerte à 80 % (budget.warning), arrêt du tour à 100 % après son checkpoint
                        (turn.failed, raison budget) ; aucun tour ne repart ensuite
  --budget-usd <montant>
                        Idem en dollars, coût API équivalent (table de prix datée de termorcharness-core) ; ne
                        s'applique plus dès qu'un modèle sans prix connu sert (budget.unpriced)
  --max-agents <moteur=n,…>
                        Tours d'un même moteur en même temps, toutes tâches comprises (ex. codex=2,claude=3) ;
                        au-delà, le tour attend une place (turn.queued) au lieu de démarrer
  --in-place            run : travaille dans le dépôt lui-même, sans worktree. Seulement dans un
                        conteneur dédié, avec TERMORCHARNESS_SANDBOX=container : le conteneur sert alors de
                        sandbox (réseau et fichiers du conteneur ouverts au kernel, journalisé).
                        Banc seulement : binaire compilé avec --features tbench
  --workers             run, usecase, bench : la tâche reçoit spawn_task, plan_tasks, wait et result ; chaque
                        travailleur est une tâche du même harnais, sur un worktree, avec le moteur, le modèle,
                        l'effort et le compte de la commande, arrêté à la fin de la commande. codex@termorcharness ou
                        claude@termorcharness seulement ; refusé avec --in-place et sans la fonctionnalité orchestration ;
                        journalisé dans task.created (runOptions). Désactivé par défaut
  --claude-api-key-file <fichier>
                        Banc seulement (--features tbench, refusé ailleurs) : claude@termorcharness avec la clé
                        d'API Anthropic lue dans ce fichier supprimé aussitôt, donnée à Claude Code comme
                        ANTHROPIC_API_KEY, masquée partout, sortie de la commande comprise. Jamais un jeton OAuth
  --claude-oauth-token-file <fichier>
                        Banc seulement (--features tbench, refusé ailleurs) : claude@termorcharness avec le jeton
                        de claude setup-token de l'opérateur, lu dans ce fichier supprimé aussitôt,
                        donné à Claude Code comme CLAUDE_CODE_OAUTH_TOKEN, masqué partout, sortie de la
                        commande comprise. Exclut --claude-api-key-file
  --codex-login-file <fichier>
                        Banc seulement (--features tbench, refusé ailleurs) : codex@termorcharness avec un
                        jeton d'accès ChatGPT et son compte, lus dans ce JSON (access_token, account_id)
                        supprimé aussitôt ; prêtés à Codex sans jeton de renouvellement, jamais écrits,
                        masqués partout, sortie de la commande comprise. Jeton expiré : refusé
  --cases <dossier>     Dossier des cas d'usage (défaut : crates/termorcharness-bench/fixtures)
  --engine <moteur>     Moteur de run et usecase (défaut codex@termorcharness)
  --engines <a,b…>      bench : moteurs comparés (défaut : les quatre)
  --repeat <n>          bench : nombre de passages par cas et par moteur ; search : passages (défaut 1)
  --bench-dir <dir>     bench : dossier des résultats (défaut : ../apps/inspector/runs, un fichier
                        AAAA-MM-JJ_HH-MM-SS.md par bench, lu par l'inspecteur, page Benchmarks)";

fn main() -> ExitCode {
    termorcharness_platform::start_with_no_signal_blocked();
    if std::env::args().skip(1).eq(["--version".to_owned()]) {
        println!("termorcharness {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    termorcharness_sandbox::run_launcher_if_asked();
    let options = match cli::parse() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // Dropped at every return of `main`: what is still in its pipes is written out.
    #[cfg(all(target_os = "linux", feature = "tbench"))]
    let _redaction = match options.bench_secrets() {
        secrets if secrets.is_empty() => None,
        secrets => match redact::install(&secrets) {
            Ok(redaction) => Some(redaction),
            Err(error) => {
                eprintln!("filtre des secrets du banc impossible ({error}) : arrêt");
                return ExitCode::from(2);
            }
        },
    };
    let positional: Vec<&str> = options.positional.iter().map(String::as_str).collect();
    let result = match positional.as_slice() {
        ["login"] => accounts::login(&options).map(|_| true),
        ["logout"] => accounts::logout(&options).map(|_| true),
        ["status"] => accounts::status(&options).map(|_| true),
        ["accounts"] => accounts::list(&options).map(|_| true),
        ["accounts", "add", name] => accounts::add(&options, name).map(|_| true),
        ["accounts", "rename", id, name] => accounts::rename(&options, id, name).map(|_| true),
        ["accounts", "remove", id] => accounts::remove(&options, id).map(|_| true),
        ["run", repo, consignes @ ..] => {
            match runs::run(
                &options,
                repo,
                &consignes.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            ) {
                Ok(Some(status)) => return runs::goal_exit(status),
                outcome => outcome.map(|_| true),
            }
        }
        ["usecase", which] => return verdict_code(usecases::usecases(&options, which)),
        ["bench", which @ ..] => return verdict_code(usecases::bench(&options, which)),
        ["demo", repo, cells @ ..] => runs::demo(
            &options,
            repo,
            &cells.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
        )
        .map(|_| true),
        ["task", "restore", task, checkpoint] => {
            tasks::restore(&options, task, checkpoint).map(|_| true)
        }
        ["task", "fork", task, checkpoint] => tasks::fork(&options, task, checkpoint).map(|_| true),
        ["task", "rebase", task] => tasks::rebase(&options, task).map(|_| true),
        ["task", "publish", task] => tasks::publish(&options, task).map(|_| true),
        ["task", "delete", task] => tasks::delete(&options, task).map(|_| true),
        ["secret", "set", name] => secrets::set(&options, name).map(|_| true),
        ["secret", "remove", name] => secrets::remove(&options, name).map(|_| true),
        ["secret"] | ["secret", "list"] => secrets::list(&options).map(|_| true),
        ["flags"] | ["flags", "list"] => flags::list(&options).map(|_| true),
        ["flags", "set", name, value] => flags::set(&options, name, value).map(|_| true),
        ["journal", "check"] => journal::check(&options),
        ["journal", "transcript", task] => journal::show_transcript(&options, task).map(|_| true),
        ["journal", "rebuild"] => journal::rebuild_transcripts(&options).map(|_| true),
        ["api", "serve"] => api::serve(&options),
        ["api", "get", target] => api::get(&options, target),
        ["api", "follow"] => api::follow(&options).map(|_| true),
        ["search", dir, pattern] => search::search(&options, dir, pattern),
        ["programs"] => programs::show(&options).map(|_| true),
        ["python-env"] => python_env::status(&options).map(|_| true),
        ["python-env", "prepare"] => python_env::prepare(&options).map(|_| true),
        ["help"] => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{} {error}", paint(RED, "erreur :"));
            ExitCode::FAILURE
        }
    }
}

/// 0 passed, 1 failed, 2 invalid: a script tells a score from a run that measured nothing.
fn verdict_code(result: Result<termorcharness::usecase::Verdict, String>) -> ExitCode {
    match result {
        Ok(verdict) => ExitCode::from(verdict.exit_code()),
        Err(error) => {
            eprintln!("{} {error}", paint(RED, "erreur :"));
            ExitCode::FAILURE
        }
    }
}
