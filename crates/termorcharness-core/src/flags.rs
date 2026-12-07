//! Feature flags: new work ships switched off, is turned on per machine or per
//! run, and every task records the values it ran with (`task.created`).
//!
//! A flag never weakens the security floor (sandbox, policy, tool checks):
//! those have no switch. Sources, the last one wins:
//! default < `<data>/flags.json` < `TERMORCHARNESS_FLAGS` < `--flag`. An unknown name
//! or a malformed value is an error, never ignored; a retired name ([`RETIRED_FLAGS`])
//! in the file or the variable is left out.
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FLAGS_FILE: &str = "flags.json";
pub const FLAGS_ENV: &str = "TERMORCHARNESS_FLAGS";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Flag {
    ClaudeSdk,
    /// Claude Code's Auto classifier for kernel tools in termorcharness mode.
    ClaudeAutoClassifier,
    /// Claude Code's own refusal fallback: a refused answer is retried on another model.
    ClaudeRefusalFallback,
    RuntimeContext,
    RuntimeMeter,
    RuntimeTrace,
    RuntimeEditableContext,
    SessionAutoTitle,
    RuntimeVerify,
    /// A goal persists across turns until the harness accepts the model's claim.
    RuntimeGoal,
    /// Background commands in the task kernel's profile, with completion notices and wakes.
    KernelJobs,
    /// A cut cell output kept whole in a file of the kernel's scratch, named in the result.
    KernelKeepOutputs,
    /// Use the generic kernel prompt as a comparison baseline.
    KernelGenericPrompt,
    KernelExplicitMessages,
    /// Engine processes (codex app-server, Claude Code) under their own sandbox profile.
    EngineSandbox,
    /// Windows only: the AppContainer guards the worktree's `.git` as macOS and Linux do,
    /// and the host logs the backend's known preconditions it finds unmet. Never executed.
    SandboxWindowsGuard,
    /// Windows only: the host tries one launch through the AppContainer launcher at its
    /// start and writes the outcome to its log (`appcontainer/probe.rs`). Never run.
    SandboxWindowsTrialLaunch,
    /// Linux only: a protected path absent when a kernel starts gets an empty placeholder,
    /// bound read-only like the others and removed at the end (`linux/absent.rs`).
    SandboxLinuxAbsentGuard,
    /// `termorcharness.grep` in the kernel: the harness searches the worktree (phase 1).
    SearchGrep,
    /// `termorcharness.grep` answered from a trigram index of the base commit (phase 2).
    SearchIndex,
    /// The kernel runs in termorcharness's own Python environment, once prepared (DEV-ESC-83).
    PythonEnv,
    /// `termorcharness.service(...)`: HTTPS calls under a declared identity whose credential the
    /// harness adds (`harness::secret_broker`).
    SecretsBroker,
    /// Public web access through host calls from the isolated kernel.
    WebAccess,
    /// Provider instances of `providers.json` on an OpenAI-compatible HTTPS endpoint.
    ProvidersDeclarative,
    /// The user replays a task's change on the project's current commit (`harness::rebase`).
    ChangesRebase,
    /// Import and run declarative orchestration packages.
    OrchestrationSystems,
    /// A human publishes a task's change as one commit on a new branch pushed to `origin`,
    /// with a draft pull request (`harness::publish`).
    ChangesPublish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// May change without notice.
    Experimental,
    /// Complete, being validated with real accounts before becoming the default.
    Beta,
}

#[derive(Debug, Clone, Copy)]
pub struct FlagSpec {
    pub flag: Flag,
    pub name: &'static str,
    pub default: bool,
    pub stage: Stage,
    /// Block of the reference schema the flag belongs to.
    pub block: &'static str,
    pub summary: &'static str,
}

pub const FLAGS: &[FlagSpec] = &[
    FlagSpec {
        flag: Flag::ClaudeSdk,
        name: "claude.sdk",
        // On since 12/11/2026, as T3 Code, Synara and OpenCode drive Claude Code: measured the
        // same day as neither better nor worse than `claude -p` on macOS
        // (docs/agents/task-runtime.md#claude-agent-sdk), not yet run on Windows, desktop Linux
        // or an SSH machine. Off only by choice (`flags.json`, `TERMORCHARNESS_FLAGS`, `--flag`),
        // which returns to `claude -p`; a missing bridge is an
        // error, never a silent return to it.
        default: true,
        stage: Stage::Beta,
        block: "Boucle de tâche",
        summary: "En mode termorcharness, Claude passe par le SDK public (pont termorcharness-claude-sdk) avec le \
                  binaire officiel et son propre login. Actif par défaut ; désactivé, termorcharness pilote \
                  `claude -p` directement.",
    },
    FlagSpec {
        flag: Flag::ClaudeAutoClassifier,
        name: "claude.auto_classifier",
        default: false,
        stage: Stage::Experimental,
        block: "Moteurs et comptes",
        summary: "Par défaut, en mode Auto avec le pont SDK et un kernel isolé, le harness et le +                  sandbox contrôlent seuls les appels à run_code. Active ce flag pour rétablir la +                  vérification par Claude Code. Sans isolation du kernel, Claude Code vérifie +                  toujours ces appels.",
    },
    // Off by default so that a run is answered by the model under test and a refusal stays
    // visible. On, Claude Code retries a refused answer on another model and keeps it for the
    // session (`claude.refusal` with `fallback: true`); Harbor's Claude Code agent leaves it on,
    // and Unharnessed's published Terminal-Bench run shows "Opus 5.5 → Opus 5" on tasks Opus 5.5
    // refused (21/11/2026). A run that turns it on must say so. Claude Code routes a refusal by
    // category and only `bio`, `cyber` and `frontier_llm` have a route for Opus 5.5; on, the flag
    // also opens its catch-all route (`CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1`), without which a
    // `reasoning_extraction` refusal still ended the turn (harness v2 bench, 03/12/2026).
    FlagSpec {
        flag: Flag::ClaudeRefusalFallback,
        name: "claude.refusal_fallback",
        default: false,
        stage: Stage::Experimental,
        block: "Moteurs et comptes",
        summary: "Quand le modèle refuse de répondre, quelle que soit la catégorie du refus, Claude Code \
                  reprend sur un autre modèle et le garde pour la session ; chaque bascule est \
                  journalisée (claude.refusal). Inactif, un refus termine le tour.",
    },
    FlagSpec {
        flag: Flag::WebAccess,
        name: "web.access",
        default: true,
        stage: Stage::Beta,
        block: "Kernel",
        summary: "Accès au web public actif par défaut avec termorcharness.fetch et termorcharness.web_search. +                  En modes Demander et Auto, une carte est requise pour les appels sans +                  autorisation applicable et pour chaque appel d’une tâche contaminée. Le mode +                  Plan refuse ces appels.",
    },
    FlagSpec { flag: Flag::RuntimeEditableContext, name: "runtime.editable_context", default: false, stage: Stage::Experimental,
        block: "Runtime", summary: "Permet de raccourcir les sorties d’outils du contexte reconstruit au tour suivant sur un moteur compatible." },
    FlagSpec { flag: Flag::RuntimeTrace, name: "runtime.trace", default: false, stage: Stage::Experimental,
        block: "Runtime", summary: "Journalise les changements des requêtes API directes et les résultats d’outil passés aux adaptateurs moteur." },
    FlagSpec { flag: Flag::RuntimeMeter, name: "runtime.meter", default: false, stage: Stage::Experimental,
        block: "Runtime", summary: "Joint aux résultats du noyau le dernier contexte mesuré, les jetons cumulés, le coût estimé et la durée du tour." },
    FlagSpec { flag: Flag::RuntimeContext, name: "runtime.context", default: false, stage: Stage::Experimental,
        block: "Boucle de tâche", summary: "Contexte durable, reprise et compaction pilotés par le harness." },
    FlagSpec { flag: Flag::SessionAutoTitle, name: "session.auto_title", default: false, stage: Stage::Experimental,
        block: "Boucle de tâche", summary: "Propose un titre après le premier tour terminé, sans remplacer un titre déjà choisi." },
    FlagSpec { flag: Flag::RuntimeVerify, name: "runtime.verify", default: false, stage: Stage::Experimental,
        block: "Boucle de tâche", summary: "Vérification indépendante et au plus deux corrections par tour." },
    // Designed on 21/11/2026 from Unharnessed's goal mode (`docs/agents/goal-loop.md`). Off: a
    // score measured with it on says so.
    FlagSpec { flag: Flag::RuntimeGoal, name: "runtime.goal", default: false, stage: Stage::Experimental,
        block: "Boucle de tâche", summary: "Un objectif persiste d’un tour à l’autre : le harness relance le modèle jusqu’à ce qu’il le déclare atteint et que les vérifications déclarées passent, ou qu’un garde-fou l’arrête." },
    FlagSpec { flag: Flag::KernelExplicitMessages, name: "kernel.explicit_messages", default: false, stage: Stage::Experimental,
        block: "Noyau", summary: "Les messages du modèle dans le chat passent par termorcharness.say en mode Termorcharness." },
    FlagSpec {
        flag: Flag::KernelJobs,
        name: "kernel.jobs",
        // On since 21/11/2026, at the owner's request: a cell stops at 60 s, so builds, test
        // suites and servers need a way to run without holding the model (Terminal-Bench,
        // Unharnessed's `bash()`). The command gets the kernel's own profile, so it can do
        // nothing a cell could not; off only by choice.
        default: true,
        stage: Stage::Beta,
        block: "Noyau",
        summary: "termorcharness.run(commande) lance une commande en arrière-plan avec les droits du kernel \
                  de la tâche et rend la main aussitôt ; le modèle est prévenu à la fin, et une \
                  session inactive se réveille pour la suite.",
    },
    FlagSpec {
        flag: Flag::KernelKeepOutputs,
        name: "kernel.keep_outputs",
        default: false,
        stage: Stage::Experimental,
        block: "Noyau",
        summary: "Quand la sortie d’une cellule est coupée, le harness conserve stdout et stderr \
                  dans le dossier privé de la tâche après vérification des secrets. Le résultat indique le chemin disponible.",
    },
    FlagSpec { flag: Flag::KernelGenericPrompt, name: "kernel.generic_prompt", default: false, stage: Stage::Experimental,
        block: "Noyau", summary: "Utilise le prompt générique du noyau pour les comparaisons expérimentales." },
    FlagSpec {
        flag: Flag::EngineSandbox,
        name: "engine.sandbox",
        // On wherever a backend confines (DEV-ESC-85, 08/11/2026): the engine keeps to
        // termorcharness's tools by its configuration, and the sandbox holds it there too. Off
        // only by choice (`flags.json`, `TERMORCHARNESS_FLAGS`, `--flag`), journaled with its source.
        default: true,
        stage: Stage::Beta,
        block: "Autres processus enfants · termorcharness-sandbox",
        summary: "En mode termorcharness, Codex (app-server) et Claude Code tournent sous le profil moteur du \
                  sandbox de la plateforme (Seatbelt, AppContainer, Landlock) ; docs/agents/permission-modes.md \
                  renvoie aux règles exactes de chaque plateforme. Actif par défaut ; sans effet \
                  sous le backend host (machine SSH sans sandbox) ni dans un conteneur de banc. Hors \
                  sandbox : les agents ACP natifs, avec les droits de l'utilisateur.",
    },
    // Written on 29/11/2026 from macOS, without a Windows machine: compiled for the Windows
    // target, never executed. Off until the procedure of docs/agents/windows.md has run on a
    // Windows 11 machine; turned on only to run it.
    FlagSpec {
        flag: Flag::SandboxWindowsGuard,
        name: "sandbox.windows_guard",
        default: false,
        stage: Stage::Experimental,
        block: "Autres processus enfants · termorcharness-sandbox",
        summary: "Windows seulement. Le kernel d'une tâche ne peut plus modifier le .git du \
                  worktree : le fichier .git d'un worktree lié, ou config, config.worktree, \
                  commondir et hooks d'un dossier .git, par des refus d'ACL posés au lancement sur \
                  ce qui existe alors. Le type de chaque entrée est vérifié par son nom, sans suivre \
                  de lien, juste avant que l'ACL soit écrite par nom, comme pour les autres chemins \
                  protégés. L'hôte écrit aussi dans son journal, à l'ouverture, les préconditions \
                  connues d'AppContainer que la machine ne remplit pas (lanceur absent, données \
                  sous C:\\Users), en lecture seule et sans rien refuser. Écrit sans machine \
                  Windows et jamais exécuté : à n'activer que pour le vérifier (procédure dans \
                  docs/agents/windows.md). Les refus posés restent sur les fichiers quand le flag \
                  est coupé. Défauts connus, à laisser éteint : listés dans docs/agents/windows.md \
                  (DACL sauvegardée et restaurée par nom, entrée de refus déjà présente sans \
                  héritage acceptée, verrou des ACL tenu pendant tout le parcours du .git).",

    },
    // Written on 29/11/2026 from macOS, without a Windows machine, reviewed twice and
    // withdrawn, then merged off with the findings it still has (docs/agents/windows.md,
    // "Behind `sandbox.windows_trial_launch` (never run)"). Compiled for the Windows target,
    // never executed; independent of sandbox.windows_guard.
    FlagSpec {
        flag: Flag::SandboxWindowsTrialLaunch,
        name: "sandbox.windows_trial_launch",
        default: false,
        stage: Stage::Experimental,
        block: "Autres processus enfants · termorcharness-sandbox",
        summary: "Windows seulement. À son ouverture, l'hôte fait un lancement d'essai par le \
                  lanceur AppContainer (hostname.exe, environnement vidé sauf l'essentiel de \
                  Windows, dossier jetable sous les données, 30 s au plus) et n'en écrit le \
                  résultat que dans son journal : rien n'est refusé ni décidé d'après lui. Écrit \
                  sans machine Windows et jamais exécuté. Défauts connus, à laisser éteint \
                  (docs/agents/windows.md) : le dossier parent existant est cru sur son nom, et \
                  une jonction à sa place ferait réécrire des ACL ailleurs par l'hôte ; un délai \
                  dépassé qui tue le lanceur peut laisser un enfant créé suspendu, pas encore dans \
                  le job qui le tuerait ; la lecture de la sortie d'erreur d'un lanceur en échec \
                  n'a pas de délai.",
    },
    // Tried and withdrawn on 29/11/2026, then merged off with its defects written down
    // (docs/agents/linux.md, "Behind `sandbox.linux_absent_guard` (off)"): measured in a
    // container, it leaves visible files in the user's worktree that any `rm` defeats.
    FlagSpec {
        flag: Flag::SandboxLinuxAbsentGuard,
        name: "sandbox.linux_absent_guard",
        default: false,
        stage: Stage::Experimental,
        block: "Autres processus enfants · termorcharness-sandbox",
        summary: "Linux seulement. Un chemin protégé absent au lancement du kernel (.env, \
                  Cargo.lock, .github…) n'est plus créable par la cellule : le lanceur crée à sa \
                  place un fichier vide, toujours un fichier, monté en lecture seule comme les \
                  autres chemins protégés, et le supprime à la fin s'il est encore vide et le même. \
                  Un registre dans le dossier de données permet au lancement suivant de supprimer ce \
                  qu'un kernel tué a laissé. Activé, il peut supprimer ou créer un fichier vide hors \
                  du worktree ; ses fichiers vides sont visibles dans git status et entrent dans le \
                  changement de la tâche. Défauts connus, à laisser éteint : docs/agents/linux.md.",
    },
    FlagSpec {
        flag: Flag::SearchGrep,
        name: "search.grep",
        default: false,
        stage: Stage::Beta,
        block: "Fichiers et outils sous contrôle du harness · termorcharness-search (écart validé)",
        summary: "termorcharness.grep(motif, …) dans le kernel : le harness cherche dans le worktree (fichiers \
                  que git voit), lecture seule, résultats bornés, journalisés en résumé ; annoncé \
                  au modèle dans ses consignes.",
    },
    FlagSpec {
        flag: Flag::SearchIndex,
        name: "search.index",
        default: false,
        stage: Stage::Experimental,
        block: "Fichiers et outils sous contrôle du harness · termorcharness-search (écart validé)",
        summary: "termorcharness.grep répond depuis un index trigrammes du commit de base (construit en \
                  arrière-plan, partagé par dépôt), plus les fichiers modifiés suivis par FSEvents ; \
                  inclut search.grep.",
    },
    FlagSpec {
        flag: Flag::PythonEnv,
        name: "kernel.python_env",
        default: true,
        stage: Stage::Beta,
        block: "Kernel Python · termorcharness-kernel",
        summary: "Le kernel tourne dans l'environnement Python de termorcharness (venv du Python de la machine, \
                  pandas, numpy, matplotlib, pillow, python-dotenv épinglés par sha256), préparé hors \
                  tour à l'ouverture de l'app ou par termorcharness python-env prepare ; sinon le \
                  Python de la machine, comme avant. Coupé : ni préparation ni usage.",
    },
    FlagSpec {
        flag: Flag::SecretsBroker,
        name: "secrets.broker",
        default: false,
        stage: Stage::Experimental,
        block: "Fichiers et outils sous contrôle du harness · courtier de secrets",
        summary: "termorcharness.service(identité, url, …) dans le kernel : le harness appelle un service HTTPS \
                  sous une identité déclarée dans secret-identities.json et ajoute lui-même son secret \
                  (trousseau, sinon fichier privé) ; le kernel ne le voit jamais. Hôtes déclarés seulement, \
                  aucune redirection suivie, une carte par appel dans tous les modes.",
    },
    FlagSpec {
        flag: Flag::ProvidersDeclarative,
        name: "providers.declarative",
        default: false,
        stage: Stage::Experimental,
        block: "Fournisseurs · termorcharness-host",
        summary: "Une instance de providers.json peut viser un point d'accès HTTPS compatible OpenAI \
                  (baseUrl, protocole, modèles déclarés ou découverts, clé dans le coffre de la \
                  machine) sans code de plus. Coupé : ces instances restent listées indisponibles.",
    },
    FlagSpec {
        flag: Flag::ChangesRebase,
        name: "changes.rebase",
        default: false,
        stage: Stage::Experimental,
        block: "Changements · reprise sur le projet",
        summary: "Quand le commit du projet a avancé depuis le départ d'une tâche, l'utilisateur peut \
                  rejouer ses changements dessus (fusion à trois voies sans copie de travail, \
                  termorcharness task rebase) : un checkpoint de sauvegarde d'abord, l'annulation par \
                  sa restauration ; un conflit ne change rien et nomme ses fichiers. Coupé : refusé.",
    },
    FlagSpec {
        flag: Flag::OrchestrationSystems, name: "orchestration.systems", default: false,
        stage: Stage::Experimental, block: "Travailleurs et plans",
        summary: "Importe et utilise des systèmes d’orchestration déclaratifs.",
    },
    FlagSpec {
        flag: Flag::ChangesPublish,
        name: "changes.publish",
        default: false,
        stage: Stage::Experimental,
        block: "Projet et changements",
        summary: "Publier une tâche : un seul commit (dernier checkpoint sur la base de la tâche) sur \
                  une nouvelle branche termorcharness/<nom> poussée sur origin avec les identifiants git de \
                  l'utilisateur, jamais forcée, puis une pull request en brouillon (gh) ou son adresse. \
                  Copie de travail, index et branches existantes intacts. Coupé : refusé.",
    },
];

/// Names of flags whose feature was deleted. Read from `flags.json` or `TERMORCHARNESS_FLAGS`,
/// they are ignored with one log line, and [`write_file`] drops them: a machine that had
/// one set still opens. `--flag` and a systems package that requires one are refused.
pub const RETIRED_FLAGS: &[&str] = &[
    "claude.native_memory",
    "runtime.self_check",
    "kernel.rlm",
    "kernel.rlm_state",
    "kernel.rlm_variables",
    "quota.fallback",
    "quota.wait",
    "schedules",
    "plan.combine",
    "plan.auto-advance",
    "plan.revision",
    "orchestration.mail",
    "orchestration.wake",
    "orchestration.pool",
    "orchestration.cross-project",
    "orchestration.schedule-proposals",
    "review.loop",
];

impl Flag {
    pub fn spec(self) -> &'static FlagSpec {
        FLAGS
            .iter()
            .find(|s| s.flag == self)
            .expect("every flag has a spec")
    }

    pub fn name(self) -> &'static str {
        self.spec().name
    }

    pub fn parse(name: &str) -> Result<Self, FlagError> {
        if RETIRED_FLAGS.contains(&name) {
            return Err(FlagError::Retired(name.into()));
        }
        FLAGS
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.flag)
            .ok_or_else(|| FlagError::Unknown(name.into()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Default,
    File,
    Env,
    Cli,
    Session,
}

#[derive(Debug, thiserror::Error)]
pub enum FlagError {
    #[error("flag inconnu : {0} (termorcharness flags pour la liste)")]
    Unknown(String),
    #[error("flag retiré : {0} (sa fonction a été supprimée)")]
    Retired(String),
    #[error("flag {name} : valeur {value} invalide (on, off, true, false, 1, 0)")]
    Value { name: String, value: String },
    #[error("{} : {}", .0.display(), .1)]
    File(PathBuf, String),
    #[error("{FLAGS_ENV} : {0}")]
    Env(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flags(BTreeMap<Flag, (bool, Source)>);

impl Default for Flags {
    fn default() -> Self {
        Self(
            FLAGS
                .iter()
                .map(|s| (s.flag, (s.default, Source::Default)))
                .collect(),
        )
    }
}

impl Flags {
    /// These flags with `flag` off: what a part of a session that may not use it sees
    /// (a sub-agent never calls a service, `secrets.broker`).
    pub fn without(&self, flag: Flag) -> Self {
        let mut flags = self.clone();
        let source = flags.source(flag);
        flags.0.insert(flag, (false, source));
        flags
    }

    pub fn with_runtime(&self, options: &crate::harness::RuntimeOptions) -> Self {
        let mut flags = self.clone();
        // A session that does not name the transport keeps the machine's.
        for (flag, on) in [
            (Flag::ClaudeSdk, options.claude_sdk),
            (Flag::RuntimeContext, Some(options.context)),
            (Flag::RuntimeVerify, Some(options.verify)),
        ] {
            if let Some(on) = on {
                flags.0.insert(flag, (on, Source::Session));
            }
        }
        flags
    }
}

fn parse_value(name: &str, value: &str) -> Result<bool, FlagError> {
    match value {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        _ => Err(FlagError::Value {
            name: name.into(),
            value: value.into(),
        }),
    }
}

/// `name=on`, `name=off`; a bare `name` means on.
fn parse_assignment(text: &str) -> Result<(Flag, bool), FlagError> {
    let (name, value) = text.split_once('=').unwrap_or((text, "on"));
    let (name, value) = (name.trim(), value.trim());
    Ok((Flag::parse(name)?, parse_value(name, value)?))
}

/// The name of an assignment when it names a retired flag.
fn retired_name(text: &str) -> Option<&str> {
    let name = text.split_once('=').map_or(text, |(name, _)| name).trim();
    RETIRED_FLAGS.contains(&name).then_some(name)
}

impl Flags {
    /// File of `data_dir`, then the `TERMORCHARNESS_FLAGS` value, then `--flag` assignments.
    /// Retired names of the file and the variable are left out, said in one log line.
    pub fn load(data_dir: &Path, env: Option<&str>, cli: &[String]) -> Result<Self, FlagError> {
        let mut flags = Self::default();
        let (values, mut retired) = read_file(&data_dir.join(FLAGS_FILE))?;
        for (flag, on) in values {
            flags.0.insert(flag, (on, Source::File));
        }
        for item in env
            .unwrap_or("")
            .split(',')
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(name) = retired_name(item) {
                retired.push(name.to_owned());
                continue;
            }
            let (flag, on) = parse_assignment(item).map_err(|e| FlagError::Env(e.to_string()))?;
            flags.0.insert(flag, (on, Source::Env));
        }
        if !retired.is_empty() {
            eprintln!(
                "[termorcharness] flags retirés ignorés ({FLAGS_FILE}, {FLAGS_ENV}) : {}",
                retired.join(", ")
            );
        }
        for item in cli {
            let (flag, on) = parse_assignment(item)?;
            flags.0.insert(flag, (on, Source::Cli));
        }
        Ok(flags)
    }

    pub fn on(&self, flag: Flag) -> bool {
        self.0.get(&flag).is_some_and(|(on, _)| *on)
    }

    pub fn source(&self, flag: Flag) -> Source {
        self.0.get(&flag).map_or(Source::Default, |(_, s)| *s)
    }

    /// What `task.created` records: `{ name: { on, source } }`.
    pub fn snapshot(&self) -> Value {
        let map: Map<String, Value> = self
            .0
            .iter()
            .filter(|(flag, (on, source))| {
                !matches!(
                    flag,
                    Flag::OrchestrationSystems
                        | Flag::RuntimeMeter
                        | Flag::RuntimeTrace
                        | Flag::RuntimeEditableContext
                        | Flag::KernelKeepOutputs
                        | Flag::KernelGenericPrompt
                        | Flag::SandboxWindowsGuard
                        | Flag::SandboxWindowsTrialLaunch
                        | Flag::SandboxLinuxAbsentGuard
                ) || *on
                    || *source != Source::Default
            })
            .map(|(flag, (on, source))| {
                (
                    flag.name().to_owned(),
                    json!({ "on": on, "source": source }),
                )
            })
            .collect();
        Value::Object(map)
    }
}

/// The values of the file, and the retired names it still holds, left out.
type FileValues = (Vec<(Flag, bool)>, Vec<String>);

fn read_file(path: &Path) -> Result<FileValues, FlagError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(FlagError::File(path.into(), e.to_string())),
    };
    let value: Value =
        serde_json::from_str(&text).map_err(|e| FlagError::File(path.into(), e.to_string()))?;
    let object = value.as_object().ok_or_else(|| {
        FlagError::File(path.into(), "objet JSON { \"nom\": true } attendu".into())
    })?;
    let mut values = Vec::new();
    let mut retired = Vec::new();
    for (name, on) in object {
        if RETIRED_FLAGS.contains(&name.as_str()) {
            retired.push(name.clone());
            continue;
        }
        let flag = Flag::parse(name).map_err(|e| FlagError::File(path.into(), e.to_string()))?;
        let on = on
            .as_bool()
            .ok_or_else(|| FlagError::File(path.into(), format!("{name} : booléen attendu")))?;
        values.push((flag, on));
    }
    Ok((values, retired))
}

/// Sets (`Some`) or removes (`None`) a flag in `<data>/flags.json`, atomically.
pub fn write_file(data_dir: &Path, flag: Flag, on: Option<bool>) -> Result<(), FlagError> {
    let path = data_dir.join(FLAGS_FILE);
    let mut values: BTreeMap<&'static str, bool> = read_file(&path)?
        .0
        .into_iter()
        .map(|(f, on)| (f.name(), on))
        .collect();
    match on {
        Some(on) => values.insert(flag.name(), on),
        None => values.remove(flag.name()),
    };
    let io = |e: std::io::Error| FlagError::File(path.clone(), e.to_string());
    std::fs::create_dir_all(data_dir).map_err(io)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = termorcharness_platform::private_file(
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true),
    )
    .open(&tmp)
    .map_err(io)?;
    let text = serde_json::to_string_pretty(&values).expect("map of bools serializes");
    file.write_all(format!("{text}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io(e)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_apply_in_order_and_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        // On by default on every platform (DEV-ESC-85).
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::Default);

        // Turned off by the file, as « Réglages → Sandbox » says.
        write_file(dir.path(), Flag::EngineSandbox, Some(false)).unwrap();
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(!flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::File);

        let flags = Flags::load(dir.path(), Some("engine.sandbox=off"), &[]).unwrap();
        assert!(!flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::Env);

        let flags = Flags::load(
            dir.path(),
            Some("engine.sandbox=off"),
            &["engine.sandbox".into()],
        )
        .unwrap();
        assert!(flags.on(Flag::EngineSandbox));
        assert_eq!(
            flags.snapshot(),
            json!({
                "engine.sandbox": { "on": true, "source": "cli" },
                "search.grep": { "on": false, "source": "default" },
                "search.index": { "on": false, "source": "default" },
                "kernel.python_env": { "on": true, "source": "default" },
                "claude.sdk": { "on": true, "source": "default" },
                "claude.auto_classifier": { "on": false, "source": "default" },
                "claude.refusal_fallback": { "on": false, "source": "default" },
                "runtime.context": { "on": false, "source": "default" },
                "session.auto_title": { "on": false, "source": "default" },
                "runtime.goal": { "on": false, "source": "default" },
                "runtime.verify": { "on": false, "source": "default" },
                "kernel.explicit_messages": { "on": false, "source": "default" },
                "kernel.jobs": { "on": true, "source": "default" },
                "secrets.broker": { "on": false, "source": "default" },
                "providers.declarative": { "on": false, "source": "default" },
                "changes.rebase": { "on": false, "source": "default" },
                "web.access": { "on": true, "source": "default" },
                "changes.publish": { "on": false, "source": "default" },
            })
        );

        write_file(dir.path(), Flag::EngineSandbox, None).unwrap();
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert_eq!(flags.source(Flag::EngineSandbox), Source::Default);
        #[cfg(unix)]
        {
            let mode = std::fs::metadata(dir.path().join(FLAGS_FILE))
                .unwrap()
                .permissions();
            assert_eq!(
                std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn the_claude_auto_classifier_defaults_off_and_can_be_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let flag = Flag::parse("claude.auto_classifier").unwrap();
        assert_eq!(flag, Flag::ClaudeAutoClassifier);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!Flags::default().on(flag));

        write_file(dir.path(), flag, Some(true)).unwrap();
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(flags.on(flag));
        assert_eq!(flags.source(flag), Source::File);

        let flags = Flags::load(dir.path(), Some("claude.auto_classifier=off"), &[]).unwrap();
        assert!(!flags.on(flag));
        assert_eq!(flags.source(flag), Source::Env);
    }

    /// Written without a Windows machine: off, experimental, and absent from what a task
    /// journals unless set, so that a task created with it off journals what it always did.
    #[test]
    fn the_windows_guard_is_off_and_journaled_only_when_set() {
        let flag = Flag::parse("sandbox.windows_guard").unwrap();
        assert_eq!(flag, Flag::SandboxWindowsGuard);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!flag.spec().default);
        assert!(!Flags::default().on(flag));
        assert!(Flags::default()
            .snapshot()
            .get("sandbox.windows_guard")
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let flags = Flags::load(dir.path(), Some("sandbox.windows_guard=on"), &[]).unwrap();
        assert!(flags.on(flag));
        assert_eq!(
            flags.snapshot()["sandbox.windows_guard"],
            json!({ "on": true, "source": "env" })
        );
    }

    /// Never run, and separate from `sandbox.windows_guard`: turning one on leaves the other
    /// off; absent from what a task journals unless set.
    #[test]
    fn the_windows_trial_launch_is_off_its_own_and_journaled_only_when_set() {
        let flag = Flag::parse("sandbox.windows_trial_launch").unwrap();
        assert_eq!(flag, Flag::SandboxWindowsTrialLaunch);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!flag.spec().default);
        assert!(!Flags::default().on(flag));
        assert!(Flags::default()
            .snapshot()
            .get("sandbox.windows_trial_launch")
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let guard = Flags::load(dir.path(), Some("sandbox.windows_guard=on"), &[]).unwrap();
        assert!(guard.on(Flag::SandboxWindowsGuard) && !guard.on(flag));
        let trial = Flags::load(dir.path(), Some("sandbox.windows_trial_launch=on"), &[]).unwrap();
        assert!(trial.on(flag) && !trial.on(Flag::SandboxWindowsGuard));
        assert_eq!(
            trial.snapshot()["sandbox.windows_trial_launch"],
            json!({ "on": true, "source": "env" })
        );
    }

    /// Withdrawn for its defects and merged off: absent from what a task journals unless
    /// set, so that a task created with it off journals what it always did.
    #[test]
    fn the_linux_absent_guard_is_off_and_journaled_only_when_set() {
        let flag = Flag::parse("sandbox.linux_absent_guard").unwrap();
        assert_eq!(flag, Flag::SandboxLinuxAbsentGuard);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!flag.spec().default);
        assert!(!Flags::default().on(flag));
        assert!(Flags::default()
            .snapshot()
            .get("sandbox.linux_absent_guard")
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let flags = Flags::load(dir.path(), Some("sandbox.linux_absent_guard=on"), &[]).unwrap();
        assert!(flags.on(flag));
        assert_eq!(
            flags.snapshot()["sandbox.linux_absent_guard"],
            json!({ "on": true, "source": "env" })
        );
    }

    #[test]
    fn a_session_changes_only_the_transport_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let machine = Flags::load(dir.path(), Some("claude.sdk=off"), &[]).unwrap();
        // What a client sends for the experimental loop alone: no `claudeSdk` key.
        let silent: crate::harness::RuntimeOptions =
            serde_json::from_value(json!({ "context": true })).unwrap();
        let flags = machine.with_runtime(&silent);
        assert!(!flags.on(Flag::ClaudeSdk), "the machine's choice holds");
        assert_ne!(flags.source(Flag::ClaudeSdk), Source::Session);
        assert!(flags.on(Flag::RuntimeContext));
        assert_eq!(flags.source(Flag::RuntimeContext), Source::Session);

        let flags = Flags::default().with_runtime(&silent);
        assert!(flags.on(Flag::ClaudeSdk), "and so does the default");
        assert_eq!(flags.source(Flag::ClaudeSdk), Source::Default);

        let cli: crate::harness::RuntimeOptions =
            serde_json::from_value(json!({ "claudeSdk": false })).unwrap();
        let flags = Flags::default().with_runtime(&cli);
        assert!(!flags.on(Flag::ClaudeSdk));
        assert_eq!(flags.source(Flag::ClaudeSdk), Source::Session);
    }

    #[test]
    fn retired_names_in_the_file_and_the_variable_are_ignored_and_dropped_on_write() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FLAGS_FILE),
            r#"{ "orchestration.mail": true, "plan.auto-advance": false, "engine.sandbox": false }"#,
        )
        .unwrap();
        let flags = Flags::load(
            dir.path(),
            Some("review.loop=on,kernel.rlm,search.grep"),
            &[],
        )
        .unwrap();
        assert!(!flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::File);
        assert!(flags.on(Flag::SearchGrep));
        for name in RETIRED_FLAGS {
            assert!(flags.snapshot().get(*name).is_none(), "{name}");
            assert!(FLAGS.iter().all(|spec| spec.name != *name), "{name}");
        }
        write_file(dir.path(), Flag::SearchIndex, Some(true)).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(FLAGS_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            written,
            json!({ "engine.sandbox": false, "search.index": true })
        );
        // Named on purpose (`--flag`, a systems package): refused, saying why.
        let error = Flags::load(dir.path(), None, &["orchestration.pool".into()]).unwrap_err();
        assert!(matches!(error, FlagError::Retired(_)));
        assert!(error.to_string().contains("flag retiré"));
    }

    #[test]
    fn unknown_names_and_bad_values_are_errors_from_every_source() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Flags::load(dir.path(), None, &["nope=on".into()]),
            Err(FlagError::Unknown(_))
        ));
        assert!(matches!(
            Flags::load(dir.path(), None, &["engine.sandbox=maybe".into()]),
            Err(FlagError::Value { .. })
        ));
        assert!(matches!(
            Flags::load(dir.path(), Some("nope"), &[]),
            Err(FlagError::Env(_))
        ));
        std::fs::write(dir.path().join(FLAGS_FILE), r#"{ "nope": true }"#).unwrap();
        assert!(matches!(
            Flags::load(dir.path(), None, &[]),
            Err(FlagError::File(..))
        ));
        std::fs::write(dir.path().join(FLAGS_FILE), r#"{ "engine.sandbox": "on" }"#).unwrap();
        assert!(matches!(
            Flags::load(dir.path(), None, &[]),
            Err(FlagError::File(..))
        ));
        std::fs::write(dir.path().join(FLAGS_FILE), "not json").unwrap();
        assert!(Flags::load(dir.path(), None, &[]).is_err());
    }
}
