//! What an administrator checks from a terminal, without an engine: the rules of the organization
//! (`policy check`) and an export of the audit log against the log itself (`audit verify`).
//!
//! The reading, the checks and the hashes are those of the engines (`shared/org_policy.rs`,
//! `shared/audit.rs`), compiled in here too: what this says is what they would do.
use crate::org_policy::{self, Read, Source};
use crate::{audit, install, Options};
use orcharness_rpc::policy::{PolicyMode, PolicyNetwork, PolicyRules};
use std::path::Path;

/// The largest file the engines read.
const MOST: u64 = 64 * 1024;

/// `policy check`: the rules this machine applies, or those a file would give once installed.
pub fn check(file: Option<&Path>) -> Result<String, String> {
    let Some(file) = file else {
        let Some(source) = Source::system() else {
            return Ok(tr!(
                "This system reads no rules of an organization.",
                "Ce système ne lit aucune règle d’organisation."
            )
            .to_owned());
        };
        return match org_policy::read(&source) {
            Read::None => Ok(trf!(
                "No rules: {} does not exist. Nothing is restricted.",
                "Aucune règle : {} n’existe pas. Rien n’est restreint.",
                org_policy::PATH
            )),
            Read::Applied(digest, rules) => Ok(said(&rules.organization, rules.view(), &digest)),
            Read::Invalid(_, problem) => {
                Err(invalid(org_policy::PATH, &problem.key, &problem.reason))
            }
        };
    };
    // A draft is anyone's: who owns the file is checked where it is installed.
    let shown = file.display().to_string();
    let failed = |error: std::io::Error| format!("{shown}: {error}");
    if std::fs::metadata(file).map_err(failed)?.len() > MOST {
        return Err(invalid(&shown, "file", "larger than 64 KiB"));
    }
    let bytes = std::fs::read(file).map_err(failed)?;
    let rules = org_policy::parse(&bytes)
        .map_err(|problem| invalid(&shown, &problem.key, &problem.reason))?;
    let digest = org_policy::sha256(&bytes);
    let head = said(&rules.organization, rules.view(), &digest);
    Ok(trf!(
        "{head}\nThese rules can be read. Installed at {}, the file and its folders must belong to root and be writable by nobody else.",
        "{head}\nCes règles se lisent. À leur place, {}, le fichier et ses dossiers doivent appartenir à root et n’être modifiables par personne d’autre.",
        org_policy::PATH
    ))
}

fn invalid(file: &str, key: &str, reason: &str) -> String {
    trf!(
        "{file}: {key}: {reason}. No turn starts under these rules.",
        "{file} : {key} : {reason}. Aucun tour ne démarre sous ces règles."
    )
}

/// The rules in force, a line each; a key left out is free.
fn said(organization: &str, rules: &PolicyRules, digest: &str) -> String {
    let free = || tr!("free", "libre").to_owned();
    let list = |names: Vec<&str>| match names.is_empty() {
        true => tr!("none", "aucun").to_owned(),
        false => names.join(", "),
    };
    let engines = rules.engines.as_ref().map(|engines| {
        let names = engines.iter().map(|engine| engine.name());
        list(names.collect())
    });
    let mode = rules.max_mode.map(PolicyMode::name).map(str::to_owned);
    let network = rules.network.map(|network| {
        let name = match network {
            PolicyNetwork::Cards => "cards",
            PolicyNetwork::Registries => "registries",
            PolicyNetwork::None => "none",
        };
        name.to_owned()
    });
    let servers = rules.mcp.as_ref();
    let servers = servers.map(|servers| list(servers.keys().map(String::as_str).collect()));
    let off = |off: bool| off.then(|| "off".to_owned());
    let days = rules.audit.as_ref().map(|audit| {
        let days = audit.retention_days;
        trf!("kept {days} days", "gardé {days} jours")
    });
    let lines = [
        ("organization", Some(organization.to_owned())),
        ("engines", engines),
        ("maxMode", mode),
        ("network", network),
        (
            "hostCommands",
            rules.host_commands.map(|allowed| allowed.to_string()),
        ),
        ("mcp", servers),
        ("remote", off(rules.remote.is_some())),
        ("updates", off(rules.updates.is_some())),
        ("audit", days),
        ("sha256", Some(digest.to_owned())),
    ];
    let line = |(key, value): (&str, Option<String>)| {
        let value = value.unwrap_or_else(free);
        format!("{key:<14}{value}")
    };
    lines.map(line).join("\n")
}

/// `audit verify`: the log of an engine's data by itself, then against `export` when there is one.
pub fn verify(options: &Options, export: Option<&Path>) -> Result<String, String> {
    // The data of the harness named, Bash's included; without a harness, those of the Kernel.
    let data = match &options.data {
        Some(data) => data.clone(),
        None => {
            let kind = match crate::requested_harness(options) {
                Some(program) => install::selected(program)?.kind,
                None => install::HarnessKind::Kernel,
            };
            install::home()?.join(kind.data_folder())
        }
    };
    let folder = data.join(audit::DIR);
    let shown = folder.display();
    if !folder.is_dir() {
        return Err(trf!(
            "{shown}: no audit log there. Name the data folder of the engine with --data",
            "{shown} : aucun journal d’audit ici. Donne le dossier de données du moteur avec --data"
        ));
    }
    let text = export
        .map(|file| {
            std::fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))
        })
        .transpose()?;
    let found =
        audit::verify(&folder, text.as_deref()).map_err(|error| format!("{shown}: {error}"))?;
    let (lines, files, head) = (found.lines, found.files, &found.head);
    let mut said = trf!(
        "lines {lines}, files {files}: none is missing nor was changed.\nlast hash {head}",
        "lignes {lines}, fichiers {files} : rien ne manque ni n’a changé.\ndernière empreinte {head}"
    );
    said.push('\n');
    said.push_str(&match found.exported {
        Some(same) => trf!(
            "{same} of them are those of the export, byte for byte.",
            "{same} d’entre elles sont celles de l’export, octet pour octet."
        ),
        None => tr!(
            "Without an export, a log rewritten whole does not show: compare it with an export kept elsewhere.",
            "Sans export, un journal entièrement réécrit ne se voit pas : compare-le à un export gardé ailleurs."
        )
        .to_owned(),
    });
    Ok(said)
}
