//! `orcli plugin` over the extensions of the Kernel (`harness_extension*`): what a package holds
//! is shown before anything of it is kept. The Kernel reads, keeps and loads them; nothing here
//! reads a package. The plugins of orcli's own former format stay where they were (`plugin`),
//! listed as to reinstall. While the Kernel serves no extension, that format works as it did.
use crate::daemon::Daemon;
use crate::install::{self, HarnessKind};
use crate::{plugin, say, start_daemon, Options};
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::path::Path;

/// What `plugin add` names beside its source.
#[derive(Debug, Default, PartialEq)]
pub struct Asked {
    pub reference: Option<String>,
    pub subdir: Option<String>,
    pub projects: Vec<std::path::PathBuf>,
}

impl Asked {
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

/// The daemon, when it serves the extensions; else why not.
fn service(options: &Options) -> Result<Result<Daemon, String>, String> {
    if crate::endpoint(options)?.kind() == HarnessKind::Bash {
        return Ok(Err(tr!(
            "The Kernel keeps the extensions, for Bash too: run this command on the Kernel harness.",
            "Le Kernel garde les extensions, pour Bash aussi : lance cette commande sur le harness Kernel."
        )
        .to_owned()));
    }
    let daemon = start_daemon(options)?;
    let status = daemon.call("harness_status", Value::Null)?;
    if status["extensionsProtocol"]
        .as_u64()
        .is_some_and(|version| version >= 1)
    {
        return Ok(Ok(daemon));
    }
    Ok(Err(tr!(
        "Extensions are off on this harness. Turn them on, then restart it: \
         orcli call harness_flag_set '{\"name\":\"extensions\",\"on\":true}'. \
         A harness that does not know this flag needs an update.",
        "Les extensions sont éteintes sur ce harness. Allume-les, puis relance-le : \
         orcli call harness_flag_set '{\"name\":\"extensions\",\"on\":true}'. \
         Un harness qui ne connaît pas ce drapeau demande une mise à jour."
    )
    .to_owned()))
}

/// Whether `source` is an address, not a folder.
fn is_address(source: &str) -> bool {
    source.contains("://")
        || source
            .split_once(':')
            .is_some_and(|(host, _)| host.contains('@') && !host.contains('/'))
}

fn source_of(options: &Options, source: &str) -> Result<Value, String> {
    let asked = &options.extension;
    if is_address(source) {
        let mut said = json!({ "kind": "git", "url": source });
        if let Some(reference) = &asked.reference {
            said["ref"] = json!(reference);
        }
        if let Some(subdir) = &asked.subdir {
            said["subdir"] = json!(subdir);
        }
        return Ok(said);
    }
    if asked.reference.is_some() {
        return Err(tr!(
            "--ref goes with the address of a repository",
            "--ref va avec l’adresse d’un dépôt"
        )
        .to_owned());
    }
    let mut folder = Path::new(source).to_owned();
    if let Some(subdir) = &asked.subdir {
        folder.push(subdir);
    }
    // On another machine, only its harness knows the folder.
    if options.ssh.is_none() {
        folder = std::fs::canonicalize(&folder)
            .map_err(|error| format!("{}: {error}", folder.display()))?;
    }
    Ok(json!({ "kind": "folder", "path": folder }))
}

/// Where an extension just added is loaded: every project, those named, else that of the folder.
fn scope_of(options: &Options, daemon: &Daemon) -> Result<Value, String> {
    let asked = &options.extension;
    if options.all {
        return Ok(json!({ "kind": "all" }));
    }
    // Where `--cd` led already: its folder read again from there would be another one.
    let here = match options.ssh {
        None => std::env::current_dir().ok(),
        Some(_) => None,
    };
    let folders: Vec<_> = match asked.projects.is_empty() {
        true => here.into_iter().collect(),
        false => asked.projects.clone(),
    };
    let mut projects = Vec::new();
    for folder in folders {
        let folder = match options.ssh.is_some() {
            true => folder,
            false => std::fs::canonicalize(&folder)
                .map_err(|error| format!("{}: {error}", folder.display()))?,
        };
        let trust = daemon.call("harness_project_trust", json!({ "folder": folder }));
        let project = trust
            .ok()
            .and_then(|trust| trust["project"].as_str().map(str::to_owned));
        projects.push(project.ok_or_else(|| {
            let folder = folder.display();
            trf!(
                "{folder} is in no project: name one with --project, or --all for every session",
                "{folder} n’est dans aucun projet : nomme-en un avec --project, ou --all pour toutes les sessions"
            )
        })?);
    }
    if projects.is_empty() {
        return Err(tr!(
            "Say where it is loaded: --project <folder>, or --all for every session",
            "Dis où elle est chargée : --project <dossier>, ou --all pour toutes les sessions"
        )
        .to_owned());
    }
    Ok(json!({ "kind": "projects", "projects": projects }))
}

fn texts(list: &Value) -> impl Iterator<Item = &str> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn scope_text(scope: &Value) -> String {
    match scope["kind"].as_str() {
        Some("projects") => texts(&scope["projects"]).collect::<Vec<_>>().join(", "),
        _ => tr!("every session", "toutes les sessions").to_owned(),
    }
}

fn source_text(source: &Value, commit: &Value) -> String {
    let mut text = source["url"]
        .as_str()
        .or(source["path"].as_str())
        .unwrap_or_default()
        .to_owned();
    for part in [&source["ref"], &source["subdir"]] {
        if let Some(part) = part.as_str() {
            text.push_str(&format!(" · {part}"));
        }
    }
    if let Some(commit) = commit.as_str() {
        text.push_str(&format!(" · {}", &commit[..commit.len().min(12)]));
    }
    text
}

fn titled(name: &Value, version: &Value) -> String {
    let name = name.as_str().unwrap_or_default();
    match version.as_str() {
        Some(version) => format!("{name} {version}"),
        None => name.to_owned(),
    }
}

/// One component: a server with all it runs, reaches and receives.
fn component(lines: &mut Vec<String>, one: &Value) {
    let text = |key: &str| one[key].as_str().unwrap_or_default();
    let mut line = format!("  {}", text("name"));
    if !text("description").is_empty() {
        line.push_str(&format!("  {}", text("description")));
    }
    lines.push(line);
    if let Some(why) = one["notWithBash"].as_str() {
        lines.push(trf!(
            "    not in Bash sessions: {why}",
            "    pas dans les sessions Bash : {why}"
        ));
    }
    let server = &one["server"];
    if server.is_null() {
        return;
    }
    let command: Vec<String> = texts(&server["command"])
        .map(|word| format!("{word:?}"))
        .collect();
    if !command.is_empty() {
        let command = command.join(" ");
        lines.push(trf!("    runs: {command}", "    lance : {command}"));
    }
    if let Some(folder) = server["folder"].as_str() {
        lines.push(trf!("    in: {folder}", "    dans : {folder}"));
    }
    if let Some(url) = server["url"].as_str() {
        lines.push(trf!("    reaches: {url}", "    joint : {url}"));
    }
    // Said only when there is one: most services ask for none.
    if server["signedIn"] == true {
        lines.push(
            tr!(
                "    signed in: the sign-in is kept on this machine",
                "    connecté : la connexion est gardée sur cette machine"
            )
            .to_owned(),
        );
    }
    let headers = texts(&server["headers"]).collect::<Vec<_>>().join(", ");
    if !headers.is_empty() {
        lines.push(trf!(
            "    sends the headers: {headers}",
            "    envoie les en-têtes : {headers}"
        ));
    }
    let variables = texts(&server["variables"]).collect::<Vec<_>>().join(", ");
    if !variables.is_empty() {
        lines.push(trf!(
            "    receives from this machine: {variables}",
            "    reçoit de cette machine : {variables}"
        ));
    }
    for one in server["environment"].as_array().into_iter().flatten() {
        let name = one["name"].as_str().unwrap_or_default();
        let value = one["value"].as_str().unwrap_or_default();
        lines.push(trf!(
            "    is given: {name}={value}",
            "    reçoit : {name}={value}"
        ));
    }
    for why in texts(&server["unpinned"]) {
        let why = match why {
            "fetched" => tr!(
                "it downloads its program when it starts",
                "il télécharge son programme au départ"
            ),
            "container" => tr!(
                "it runs a container image",
                "il lance une image de conteneur"
            ),
            "remote" => tr!("it runs elsewhere", "il tourne ailleurs"),
            "data" => tr!(
                "it runs or reads what it wrote itself",
                "il lance ou lit ce qu’il a écrit lui-même"
            ),
            other => other,
        };
        lines.push(trf!(
            "    the fingerprint does not cover all of it: {why}",
            "    l’empreinte ne couvre pas tout : {why}"
        ));
    }
}

fn components(lines: &mut Vec<String>, list: &Value) {
    for (kind, title) in [
        (
            "server",
            tr!(
                "MCP servers, run with your rights and outside the sandbox:",
                "Serveurs MCP, lancés avec tes droits et hors du bac à sable :"
            ),
        ),
        ("skill", tr!("Skills:", "Skills :")),
        (
            "command",
            tr!(
                "Commands, which you alone call:",
                "Commandes, que toi seul appelles :"
            ),
        ),
    ] {
        let of_kind = || {
            list.as_array()
                .into_iter()
                .flatten()
                .filter(|one| one["kind"] == kind)
        };
        if of_kind().next().is_some() {
            lines.push(title.to_owned());
            of_kind().for_each(|one| component(lines, one));
        }
    }
}

/// When a hook runs, and for what.
fn hook_when(hook: &Value) -> String {
    let when = match hook["event"].as_str().unwrap_or_default() {
        "SessionStart" => tr!(
            "before the first message of a session",
            "avant le premier message d’une session"
        ),
        "UserPromptSubmit" => tr!(
            "before each of your messages",
            "avant chacun de tes messages"
        ),
        "PreToolUse" => tr!(
            "before a tool runs, which it may refuse",
            "avant un outil, qu’il peut refuser"
        ),
        "PostToolUse" => tr!("after a tool ran", "après un outil"),
        other => other,
    };
    match hook["matcher"].as_str() {
        Some(matcher) => format!("{when} ({matcher})"),
        None => when.to_owned(),
    }
}

/// The hooks of a sheet, each with its whole command and what the user said of it.
fn hook_lines(lines: &mut Vec<String>, contents: &Value) {
    let hooks = contents["hooks"].as_array().into_iter().flatten();
    for (at, hook) in hooks.enumerate() {
        if at == 0 {
            lines.push(
                tr!(
                    "Hooks, commands it would run by itself with your rights, outside the sandbox. \
                     None runs before you allow it:",
                    "Hooks, des commandes qu’elle lancerait seule avec tes droits, hors du bac à \
                     sable. Aucune ne part avant ton accord :"
                )
                .to_owned(),
            );
        }
        let text = |key: &str| hook[key].as_str().unwrap_or_default();
        let digest = text("digest");
        lines.push(format!(
            "  {}  {}",
            digest.get(..12).unwrap_or(digest),
            hook_when(hook)
        ));
        let command = text("command");
        lines.push(trf!("    runs: {command}", "    lance : {command}"));
        let state = match (text("state"), text("before")) {
            ("allowed", _) => tr!("allowed", "autorisé"),
            ("refused", _) => tr!("refused", "refusé"),
            (_, "allow") => tr!(
                "to decide: you allowed it in another version, whose files were others",
                "à décider : tu l’avais autorisé dans une autre version, aux fichiers différents"
            ),
            (_, "refuse") => tr!(
                "to decide: you refused it in another version, whose files were others",
                "à décider : tu l’avais refusé dans une autre version, aux fichiers différents"
            ),
            _ => tr!("to decide", "à décider"),
        };
        lines.push(format!("    {state}"));
        if let Some(why) = hook["notWithBash"].as_str() {
            lines.push(trf!(
                "    not in Bash sessions: {why}",
                "    pas dans les sessions Bash : {why}"
            ));
        }
        if let Some(why) = hook["blocked"].as_str() {
            lines.push(trf!("    does not run: {why}", "    ne part pas : {why}"));
        }
        let unpinned = texts(&hook["unpinned"]).collect::<Vec<_>>().join(", ");
        if !unpinned.is_empty() {
            lines.push(trf!(
                "    the fingerprint does not cover all it runs: {unpinned}",
                "    l’empreinte ne couvre pas tout ce qu’il lance : {unpinned}"
            ));
        }
    }
}

/// The sheet of a review: what is loaded with all it runs, and what is not.
pub fn sheet(review: &Value) -> Vec<String> {
    let contents = &review["contents"];
    let mut lines = vec![titled(&contents["name"], &contents["version"])];
    for key in ["title", "description"] {
        if let Some(text) = contents[key].as_str() {
            lines.push(format!("  {text}"));
        }
    }
    if let Some(author) = contents["author"].as_str() {
        lines.push(trf!(
            "  Author it names, not checked: {author}",
            "  Auteur qu’elle nomme, non vérifié : {author}"
        ));
    }
    let source = source_text(&review["source"], &review["commit"]);
    lines.push(trf!("  Source: {source}", "  Source : {source}"));
    let (files, kib) = (
        &review["files"],
        review["bytes"].as_u64().unwrap_or(0).div_ceil(1024),
    );
    let digest = review["digest"].as_str().unwrap_or_default();
    lines.push(trf!(
        "  {files} files, {kib} KiB, fingerprint {digest}",
        "  {files} fichiers, {kib} Kio, empreinte {digest}"
    ));
    let changes = &review["installed"]["changes"];
    match changes.is_object() {
        true => {
            let from = titled(&contents["name"], &review["installed"]["version"]);
            for (key, title) in [
                ("added", trf!("Added since {from}", "Ajouté depuis {from}")),
                (
                    "changed",
                    trf!("Changed since {from}", "Modifié depuis {from}"),
                ),
                (
                    "removed",
                    trf!("Removed since {from}", "Retiré depuis {from}"),
                ),
            ] {
                if changes[key].as_array().is_some_and(|list| !list.is_empty()) {
                    lines.push(format!("== {title}"));
                    components(&mut lines, &changes[key]);
                }
            }
            let files = changes["files"].as_array().into_iter().flatten();
            let files: Vec<String> = files
                .map(|file| {
                    let mark = match file["change"].as_str() {
                        Some("added") => '+',
                        Some("removed") => '-',
                        _ => '~',
                    };
                    format!("  {mark} {}", file["path"].as_str().unwrap_or_default())
                })
                .collect();
            if !files.is_empty() {
                lines.push(tr!("== Files", "== Fichiers").to_owned());
                lines.extend(files);
            }
            lines.push(tr!("== All it holds", "== Tout ce qu’elle contient").to_owned());
        }
        false if review["installed"].is_object() => lines.push(
            tr!(
                "The installed copy was altered: what changes cannot be shown.",
                "La copie installée a été altérée : ce qui change ne peut pas être montré."
            )
            .to_owned(),
        ),
        false => {}
    }
    components(&mut lines, &contents["components"]);
    hook_lines(&mut lines, contents);
    // What is told of the hooks here is told again for a client that does not show them.
    let hooks = contents["hooks"].is_array();
    let ignored = contents["ignored"].as_array().into_iter().flatten();
    // Another file of hooks, which is not read, is told nowhere else.
    let told = |one: &Value| hooks && one["why"] == "hooks" && one["path"] == "hooks/hooks.json";
    let ignored: Vec<String> = ignored
        .filter(|one| !told(one))
        .map(|one| {
            let text = |key: &str| one[key].as_str().unwrap_or_default();
            format!("  {} {}: {}", text("kind"), text("path"), text("reason"))
        })
        .collect();
    if !ignored.is_empty() {
        lines.push(tr!("Not loaded:", "Non chargé :").to_owned());
        lines.extend(ignored);
    }
    let warnings = contents["warnings"].as_array().into_iter().flatten();
    let warnings: Vec<String> = warnings
        .filter(|one| !(hooks && one["notice"] == "hooks"))
        .map(|one| {
            let text = |key: &str| one[key].as_str().unwrap_or_default();
            format!("  {}: {}", text("path"), text("text"))
        })
        .collect();
    if !warnings.is_empty() {
        lines.push(tr!("Remarks:", "Remarques :").to_owned());
        lines.extend(warnings);
    }
    lines
}

/// Whether the user agrees to what was just shown.
fn agreed(options: &Options, question: &str) -> Result<bool, String> {
    if options.yes {
        return Ok(true);
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err(tr!(
            "Nothing was installed: confirm in a terminal, or with --yes once you have read this sheet",
            "Rien n’a été installé : confirme dans un terminal, ou avec --yes une fois cette fiche lue"
        )
        .to_owned());
    }
    crate::confirmation_prompt(std::io::stderr().lock(), question)?;
    let mut answer = String::new();
    stdin.read_line(&mut answer).map_err(|error| {
        trf!(
            "could not read confirmation: {error}",
            "impossible de lire la confirmation : {error}"
        )
    })?;
    let answer = answer.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes" | "o" | "oui"))
}

fn install(daemon: &Daemon, review: &Value, scope: Option<Value>) -> Result<Value, String> {
    let mut params = json!({ "reviewId": review["reviewId"], "digest": review["digest"] });
    if let Some(scope) = scope {
        params["scope"] = scope;
    }
    daemon.call("harness_extension_install", params)
}

/// `orcli plugin add <folder or address>`.
pub fn add(options: &Options, source: &str) -> Result<(), String> {
    let daemon = match service(options)? {
        Ok(daemon) => daemon,
        // The former format, as it was.
        Err(off)
            if !is_address(source) && !options.extension.any() && !options.all && !options.yes =>
        {
            // A folder of the present format: it is refused for the flag, not for a missing file.
            let folder = Path::new(source);
            if folder.is_dir() && !folder.join("plugin.json").exists() {
                return Err(off);
            }
            let name = plugin::add(&install::user()?, folder)?;
            say(name);
            return Ok(());
        }
        Err(off) => return Err(off),
    };
    let source = source_of(options, source)?;
    let scope = scope_of(options, &daemon)?;
    let review = daemon
        .call("harness_extension_review", json!({ "source": source }))
        .map_err(|error| match source["path"].as_str().map(Path::new) {
            Some(folder) if options.ssh.is_none() && plugin::is_one(folder) => {
                let how = tr!(
                    "This folder has orcli's old format. Move its plugin.json to \
                     .claude-plugin/plugin.json, and its mcp map to a .mcp.json, then add it again.",
                    "Ce dossier est à l’ancien format d’orcli. Déplace son plugin.json vers \
                     .claude-plugin/plugin.json et sa table mcp vers un .mcp.json, puis ajoute-le encore."
                );
                format!("{error}\n{how}")
            }
            _ => error,
        })?;
    sheet(&review).iter().for_each(say);
    if let Some(taken) = review["taken"].as_str() {
        return Err(taken.to_owned());
    }
    let place = scope_text(&scope);
    let question = trf!(
        "Install it for {place}? [y/N]",
        "L’installer pour {place} ? [o/N]"
    );
    if !agreed(options, &question)? {
        return Ok(());
    }
    let entry = install(&daemon, &review, Some(scope))?;
    let name = titled(&entry["name"], &entry["version"]);
    say(trf!("{name} installed.", "{name} installée."));
    replaced(entry["id"].as_str().unwrap_or_default());
    waiting(&entry);
    Ok(())
}

/// Says that hooks of `entry` wait for a decision, and how to give it.
fn waiting(entry: &Value) {
    let hooks = entry["contents"]["hooks"].as_array().into_iter().flatten();
    let count = hooks.filter(|hook| hook["state"] == "undecided").count();
    let id = entry["id"].as_str().unwrap_or_default();
    if count > 0 {
        say(trf!(
            "Hooks that wait for your word, and do not run: {count}. See orcli plugin hooks {id}",
            "Hooks qui attendent ta réponse, et ne partent pas : {count}. Voir orcli plugin hooks {id}"
        ));
    }
}

/// The extension `name`, for one of the `plugin hooks` commands.
fn with_hooks(options: &Options, name: &str) -> Result<(Daemon, Value), String> {
    let daemon = service(options)??;
    let entry = find(&daemon, name)?.ok_or_else(|| unknown(name))?;
    Ok((daemon, entry))
}

/// `orcli plugin hooks <name>`.
pub fn hooks(options: &Options, name: &str) -> Result<(), String> {
    let (_, entry) = with_hooks(options, name)?;
    if options.json {
        let hooks = &entry["contents"]["hooks"];
        say(match hooks.is_array() {
            true => hooks.clone(),
            false => json!([]),
        });
        return Ok(());
    }
    let mut lines = Vec::new();
    hook_lines(&mut lines, &entry["contents"]);
    if lines.is_empty() {
        let state = state_text(&entry);
        lines.push(trf!(
            "{name} ({state}): no hook that can run",
            "{name} ({state}) : aucun hook qui puisse partir"
        ));
    }
    lines.iter().for_each(say);
    Ok(())
}

/// The one hook of `entry` whose fingerprint starts with `asked`.
fn hook_named(entry: &Value, asked: &str) -> Result<String, String> {
    let hooks = entry["contents"]["hooks"].as_array().into_iter().flatten();
    let digests = hooks.filter_map(|hook| hook["digest"].as_str());
    let found: Vec<&str> = digests
        .filter(|digest| asked.len() >= 8 && digest.starts_with(asked))
        .collect();
    match found[..] {
        [one] => Ok(one.to_owned()),
        _ => Err(trf!(
            "{asked}: name one hook by the first characters of its fingerprint, 8 at least",
            "{asked} : nomme un hook par le début de son empreinte, 8 caractères au moins"
        )),
    }
}

/// `orcli plugin hooks <name> allow|refuse <hook>`: one command, never all of them at once.
pub fn decide(options: &Options, name: &str, hook: &str, said: &str) -> Result<(), String> {
    let (daemon, entry) = with_hooks(options, name)?;
    let digest = hook_named(&entry, hook)?;
    let call = json!({
        "id": entry["id"], "revision": entry["revision"], "digest": digest, "decision": said,
    });
    let entry = daemon.call("harness_extension_hook", call)?;
    let mut lines = Vec::new();
    hook_lines(&mut lines, &entry["contents"]);
    lines.iter().for_each(say);
    Ok(())
}

/// The plugin of the former format that `id` was installed in place of leaves orcli's register.
fn replaced(id: &str) {
    let Ok(user) = install::user() else {
        return;
    };
    let old = plugin::installed(&user).unwrap_or_default();
    let Some(old) = old.into_iter().find(|package| package.name == id) else {
        return;
    };
    if plugin::remove(&user, id).is_ok() {
        say(trf!(
            "It takes the place of the old plugin {id}.",
            "Elle prend la place de l’ancien plugin {id}."
        ));
        kept_servers(&old);
    }
}

/// The servers of a former plugin were copied into the user's `mcp.json`, where they stay.
fn kept_servers(old: &plugin::Package) {
    let servers = old.servers().join(", ");
    if !servers.is_empty() {
        say(trf!(
            "Its servers registered with enable-mcp stay in mcp.json: {servers}",
            "Ses serveurs enregistrés par enable-mcp restent dans mcp.json : {servers}"
        ));
    }
}

/// The installed extension `name` is the id or the name of.
fn find(daemon: &Daemon, name: &str) -> Result<Option<Value>, String> {
    let list = daemon.call("harness_extensions", json!({}))?;
    let list = list["extensions"].as_array().cloned().unwrap_or_default();
    let by = |key: &str| list.iter().find(|one| one[key] == name).cloned();
    Ok(by("id").or_else(|| by("name")))
}

fn state_text(entry: &Value) -> &str {
    match entry["state"].as_str() {
        Some("active") => tr!("active", "active"),
        Some("off") => tr!("off", "éteinte"),
        Some("suspended") => tr!(
            "suspended: changed on the disk, install it again",
            "suspendue : modifiée sur le disque, réinstalle-la"
        ),
        Some("removing") => tr!(
            "removal unfinished: remove it again",
            "retrait inachevé : retire-la encore"
        ),
        _ => tr!("unknown", "inconnu"),
    }
}

/// `orcli plugin list`.
pub fn list(options: &Options) -> Result<(), String> {
    let old = plugin::installed(&install::user()?)?;
    let served = service(options);
    let daemon = match served {
        Ok(Ok(daemon)) => daemon,
        // Nothing to say of the Kernel's: the former ones alone, by name, as before.
        Ok(Err(off)) => {
            if old.is_empty() {
                eprintln!("{off}");
            }
            old.iter().for_each(|package| say(&package.name));
            return Ok(());
        }
        Err(why) => {
            old.iter().for_each(|package| say(&package.name));
            return Err(why);
        }
    };
    let answer = daemon.call("harness_extensions", json!({}))?;
    if options.json {
        let old = old.iter().map(|package| {
            json!({ "name": package.name, "source": package.source(), "servers": package.servers() })
        });
        say(json!({ "extensions": answer["extensions"], "toReinstall": old.collect::<Vec<_>>() }));
        return Ok(());
    }
    let entries = answer["extensions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if entries.is_empty() && old.is_empty() {
        eprintln!(
            "{}",
            tr!(
                "No extension installed. orcli plugin add <folder or Git address> shows one, then asks.",
                "Aucune extension installée. orcli plugin add <dossier ou adresse Git> en montre une, puis demande."
            )
        );
    }
    for entry in entries {
        say(format_args!(
            "{}  {}  {}  {}",
            titled(&entry["name"], &entry["version"]),
            state_text(entry),
            scope_text(&entry["scope"]),
            source_text(&entry["source"], &entry["commit"]),
        ));
    }
    for package in &old {
        let (name, source) = (&package.name, package.source().display());
        say(trf!(
            "{name}  old format, to reinstall: orcli plugin add {source} says how",
            "{name}  ancien format, à réinstaller : orcli plugin add {source} dit comment"
        ));
        kept_servers(package);
    }
    Ok(())
}

/// The former plugin `name`, when orcli has one.
fn old(name: &str) -> Result<Option<plugin::Package>, String> {
    let all = plugin::installed(&install::user()?)?;
    Ok(all.into_iter().find(|package| package.name == name))
}

fn unknown(name: &str) -> String {
    trf!(
        "{name}: no such extension",
        "{name} : aucune extension de ce nom"
    )
}

/// `orcli plugin update <name>`: its source read again, what changes shown, then asked.
pub fn update(options: &Options, name: &str) -> Result<(), String> {
    let daemon = match service(options)? {
        Ok(daemon) => daemon,
        Err(_) if old(name)?.is_some() => return plugin::update(&install::user()?, name),
        Err(off) => return Err(off),
    };
    let Some(entry) = find(&daemon, name)? else {
        return Err(match old(name)? {
            Some(package) => {
                let source = package.source().display();
                trf!(
                    "{name} has the old format: reinstall it with orcli plugin add {source}",
                    "{name} est à l’ancien format : réinstalle-le avec orcli plugin add {source}"
                )
            }
            None => unknown(name),
        });
    };
    let review = daemon.call("harness_extension_review", json!({ "id": entry["id"] }))?;
    let title = titled(&entry["name"], &entry["version"]);
    if review["digest"] == entry["digest"] && entry["state"] != "suspended" {
        say(trf!("{title} is up to date.", "{title} est à jour."));
        return Ok(());
    }
    sheet(&review).iter().for_each(say);
    if let Some(taken) = review["taken"].as_str() {
        return Err(taken.to_owned());
    }
    let question = tr!(
        "Install this version? [y/N]",
        "Installer cette version ? [o/N]"
    );
    if !agreed(options, question)? {
        return Ok(());
    }
    let entry = install(&daemon, &review, None)?;
    let title = titled(&entry["name"], &entry["version"]);
    say(trf!("{title} installed.", "{title} installée."));
    waiting(&entry);
    Ok(())
}

/// `orcli plugin remove <name>`: the extension, else the former plugin of that name.
pub fn remove(options: &Options, name: &str) -> Result<(), String> {
    let package = old(name)?;
    let served = service(options);
    let entry = match &served {
        Ok(Ok(daemon)) => find(daemon, name)?.map(|entry| (daemon, entry)),
        _ => None,
    };
    if let Some((daemon, entry)) = entry {
        let call = json!({ "id": entry["id"], "revision": entry["revision"] });
        daemon.call("harness_extension_remove", call)?;
        let title = titled(&entry["name"], &entry["version"]);
        say(trf!(
            "{title} removed, with its copies, its data and its sign-ins.",
            "{title} retirée, avec ses copies, ses données et ses connexions."
        ));
        if package.is_some() {
            say(trf!(
                "An old plugin {name} remains: run this again to remove it.",
                "Un ancien plugin {name} reste : relance cette commande pour le retirer."
            ));
        }
        return Ok(());
    }
    if let Some(package) = package {
        plugin::remove(&install::user()?, name)?;
        kept_servers(&package);
        return Ok(());
    }
    match served {
        Ok(Ok(_)) => Err(unknown(name)),
        Ok(Err(why)) | Err(why) => Err(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{with, Lang};

    #[test]
    fn the_sheet_shows_all_a_server_runs_and_what_is_not_loaded() {
        let review = json!({
            "digest": "ab12", "files": 3, "bytes": 2049, "commit": "0123456789abcdef",
            "source": { "kind": "git", "url": "https://host.invalid/a/b", "ref": "v1" },
            "contents": {
                "name": "tools", "version": "1.2.0", "author": "Somebody",
                "components": [
                    { "kind": "server", "name": "ext_tools_files", "description": "", "server": {
                        "command": ["npx", "-y", "a b"], "variables": ["TOKEN"], "headers": [],
                        "environment": [{ "name": "KEY", "value": "${TOKEN}" }], "unpinned": ["fetched"] } },
                    { "kind": "skill", "name": "tools-look", "description": "Looks.", "notWithBash": "it uses a file" },
                ],
                "ignored": [{ "kind": "hooks", "path": "hooks/", "why": "hooks", "reason": "not loaded" }],
                "warnings": [],
            },
        });
        let text = with(Lang::En, || sheet(&review).join("\n"));
        for part in [
            "tools 1.2.0\n",
            "https://host.invalid/a/b · v1 · 0123456789ab",
            "3 files, 3 KiB, fingerprint ab12",
            "outside the sandbox:\n  ext_tools_files\n    runs: \"npx\" \"-y\" \"a b\"",
            "receives from this machine: TOKEN",
            "is given: KEY=${TOKEN}",
            "it downloads its program",
            "  tools-look  Looks.\n    not in Bash sessions: it uses a file",
            "Not loaded:\n  hooks hooks/: not loaded",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // A new version: what changes first, with its command.
        let mut newer = review.clone();
        newer["installed"] = json!({ "version": "1.1.0", "changes": {
            "added": [review["contents"]["components"][0]], "changed": [], "removed": [],
            "files": [{ "path": "mcp.json", "change": "added" }] } });
        let text = with(Lang::En, || sheet(&newer).join("\n"));
        let (changes, all) = text.split_once("== All it holds").unwrap();
        assert!(changes.contains("== Added since tools 1.1.0\n") && changes.contains("\"npx\""));
        assert!(changes.contains("  + mcp.json") && all.contains("tools-look"));
    }

    #[test]
    fn a_hook_is_shown_whole_with_what_was_said_of_it() {
        let hook = |digest: &str, state: &str| {
            json!({ "digest": digest.repeat(16), "event": "PreToolUse", "matcher": "Bash", "timeoutMs": 5000,
                "command": "python3 ${CLAUDE_PLUGIN_ROOT}/guard.py --all", "state": state,
                "unpinned": [], "notWithBash": "no" })
        };
        let mut again = hook("bbbb", "undecided");
        again["before"] = json!("allow");
        again["blocked"] = json!("policy:hostCommands: Example");
        let entry = json!({ "contents": {
            "hooks": [hook("aaaa", "allowed"), again],
            "ignored": [
                { "kind": "hooks", "path": "hooks/hooks.json", "why": "hooks", "reason": "told twice" },
                { "kind": "hooks", "path": "hooks.json", "why": "hooks", "reason": "of another form" },
                { "kind": "hooks", "path": "hooks/hooks.json Stop", "why": "unsupported", "reason": "no such event" },
            ],
            "warnings": [{ "path": "hooks/hooks.json", "notice": "hooks", "text": "told twice" }],
        } });
        let text = with(Lang::En, || sheet(&entry).join("\n"));
        for part in [
            "None runs before you allow it:\n  aaaaaaaaaaaa  before a tool runs, which it may refuse (Bash)\n",
            "    runs: python3 ${CLAUDE_PLUGIN_ROOT}/guard.py --all\n    allowed\n",
            "    allowed\n    not in Bash sessions: no",
            "    to decide: you allowed it in another version",
            "    does not run: policy:hostCommands: Example",
            "Not loaded:\n  hooks hooks.json: of another form\n  hooks hooks/hooks.json Stop: no such event",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("told twice"), "{text}");
        assert_eq!(hook_named(&entry, "bbbbbbbb").unwrap(), "bbbb".repeat(16));
        for wrong in ["bbbb", "cccccccc", ""] {
            assert!(hook_named(&entry, wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn an_address_is_told_from_a_folder() {
        for address in ["https://host/a", "ssh://git@host/a", "git@host:a/b"] {
            assert!(is_address(address), "{address}");
        }
        for folder in ["./a", "a@b/c:d", "/a/b", "C:\\a"] {
            assert!(!is_address(folder), "{folder}");
        }
    }
}
