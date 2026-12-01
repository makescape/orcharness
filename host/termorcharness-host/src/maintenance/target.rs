//! Which version an update of the machine's program installs, and what termorcharness runs after
//! it (DEV-ESC-99). Codex and OpenCode run from the machine in a `supported` version, or in
//! a newer one the manifest neither refuses nor excludes (`programs/`, 11/11/2026): only an
//! update to a refused version would leave termorcharness its copy, or nothing. So:
//!
//! - the last published version goes when termorcharness runs it (supported, or newer and not
//!   refused: said in [`Target::note`], without guarantee);
//! - else the manifest's recommended version (the most recent supported) when it is newer
//!   than the installed one and the installer can be asked for a version (npm, bun, pnpm,
//!   yarn, OpenCode's own; not `codex update`, nor `brew upgrade`);
//! - else the last published, but not as a plain action: [`Target::confirm`] is set, the
//!   window says before the click what termorcharness takes afterwards ([`Target::note`]), and the
//!   host refuses the update unconfirmed.
//!
//! Claude Code runs whatever its version (the manifest only advises): its update goes to
//! the last published, and the note says so when that one was not checked.
use super::latest::semver;
use crate::compat::{Manifest, Status};

pub use termorcharness_rpc::programs::{Afterwards, Target};

/// What [`target`] weighs.
pub(crate) struct Weigh<'a> {
    pub engine: &'a str,
    /// The engine's name to the user.
    pub name: &'a str,
    pub installed: Option<&'a str>,
    pub latest: Option<&'a str>,
    /// The engine runs whatever its version (Claude Code, a scripted engine).
    pub any_version: bool,
    /// The version of termorcharness's copy, when installed on this machine.
    pub copy: Option<&'a str>,
    /// The version of termorcharness's copy, installed or not; `None`: termorcharness installs none.
    pub validated: Option<&'a str>,
    /// The installer of the machine's program can be asked for a version.
    pub pins: bool,
}

impl<'a> Weigh<'a> {
    pub fn new(engine: &'a str, name: &'a str, pins: bool) -> Self {
        Self {
            engine,
            name,
            installed: None,
            latest: None,
            any_version: false,
            copy: None,
            validated: None,
            pins,
        }
    }
}

fn newer(version: &str, than: Option<&str>) -> bool {
    match (semver(version), than.and_then(semver)) {
        (Some(version), Some(than)) => version > than,
        // No installed version, or one that does not read: any supported one is better.
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Why termorcharness does not take `version`, after version 0.167.0.
fn reason(status: Status) -> &'static str {
    match status {
        Status::Broken => "est connue pour ne pas marcher avec cette version de termorcharness",
        Status::Unsupported | Status::Graceful => {
            "n’est pas prise en charge par cette version de termorcharness"
        }
        _ => "n’a pas été vérifiée avec cette version de termorcharness",
    }
}

pub(crate) fn target(manifest: &Manifest, weigh: &Weigh) -> Target {
    let status = |version: Option<&str>| manifest.resolve(weigh.engine, weigh.name, version).status;
    let supported = |version: Option<&str>| status(version) == Status::Supported;
    // What `programs/` runs from the machine: supported, or newer than the validated
    // version and neither refused nor excluded.
    let runs = |version: Option<&str>| {
        supported(version)
            || version.is_some_and(|v| {
                matches!(status(Some(v)), Status::Unknown | Status::Graceful)
                    && weigh
                        .validated
                        .is_some_and(|validated| newer(v, Some(validated)))
            })
    };
    let recommended = manifest
        .policy(weigh.engine, termorcharness_core::VERSION)
        .and_then(|policy| policy.recommended_version.as_deref())
        // An online manifest narrows: only what this build supports too.
        .filter(|recommended| supported(Some(recommended)));
    let pin = recommended.filter(|recommended| {
        weigh.pins
            && !weigh.any_version
            && !runs(weigh.latest)
            && newer(recommended, weigh.installed)
            // Never ahead of what is published: the installer would not find it.
            && weigh.latest.is_none_or(|latest| !newer(recommended, Some(latest)))
    });
    let (version, pinned) = match (pin, weigh.latest) {
        (Some(pin), _) => (Some(pin.to_owned()), true),
        (None, latest) => (latest.map(str::to_owned), false),
    };
    let version = version.as_deref();
    let which = version.map_or_else(
        || "la dernière version publiée, inconnue ici,".to_owned(),
        |v| format!("la {v}"),
    );
    let why = reason(status(version));
    let name = weigh.name;
    let checked = supported(version);
    let afterwards = match () {
        _ if weigh.any_version || runs(version) => Afterwards::Taken,
        _ if !runs(weigh.installed) => Afterwards::Unchanged,
        _ if weigh.copy.is_some() => Afterwards::TermorcharnessCopy,
        _ => Afterwards::Nothing,
    };
    let note = match afterwards {
        Afterwards::Taken if pinned => Some(match weigh.latest {
            Some(latest) => format!(
                "termorcharness installe la {}, la plus récente vérifiée avec cette version de termorcharness, et non la {latest}, la dernière publiée.",
                version.unwrap_or_default()
            ),
            None => format!(
                "termorcharness installe la {}, la plus récente vérifiée avec cette version de termorcharness.",
                version.unwrap_or_default()
            ),
        }),
        Afterwards::Taken if !checked => Some(format!(
            "{name} reste le programme de la machine : termorcharness fera tourner {which} même si elle {why}."
        )),
        Afterwards::Taken => None,
        Afterwards::TermorcharnessCopy => Some(format!(
            "Après cette mise à jour, termorcharness ne prendra plus le {name} de la machine, car {which} {why} : il fera tourner sa propre copie, {}.",
            weigh.copy.unwrap_or_default()
        )),
        Afterwards::Nothing => Some(format!(
            "Après cette mise à jour, termorcharness ne pourra plus faire tourner {name} sur cette machine, car {which} {why}{}.",
            match weigh.validated {
                Some(validated) => format!(
                    " : il faudra installer la copie de termorcharness, {validated}"
                ),
                None => String::new(),
            }
        )),
        Afterwards::Unchanged => Some(format!(
            "termorcharness ne prendra pas non plus le {name} de la machine après cette mise à jour, car {which} {why} : {}.",
            match weigh.copy {
                Some(copy) => format!("il garde sa propre copie, {copy}"),
                None => format!("il n’aura toujours pas de programme de {name} ici"),
            }
        )),
    };
    Target {
        version: version.map(str::to_owned),
        pinned,
        afterwards,
        note,
        confirm: afterwards != Afterwards::Taken,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The embedded manifest of this build: Codex 0.164.0 and OpenCode 2.2.6 supported.
    fn embedded() -> Manifest {
        Manifest::embedded()
    }

    const CODEX: &str = termorcharness_engine_codex::CODEX_VERSION;

    fn codex<'a>(pins: bool, installed: Option<&'a str>, latest: Option<&'a str>) -> Weigh<'a> {
        Weigh {
            installed,
            latest,
            validated: Some(CODEX),
            ..Weigh::new("codex", "Codex", pins)
        }
    }

    fn later(version: &str) -> String {
        let (a, b, c) = semver(version).unwrap();
        format!("{a}.{}.{c}", b + 3)
    }

    /// The latest published version refused by the manifest (`broken` from 0.170.0), the
    /// validated one recommended: what the refusals of DEV-ESC-99 still guard.
    fn refusing() -> Manifest {
        Manifest::parse(
            serde_json::json!({ "version": 2, "compatibility": [{
                "engine": "codex", "termorcharnessRange": ">=0.0.0", "recommendedVersion": CODEX,
                "ranges": [{ "range": format!("={CODEX}"), "status": "supported" },
                           { "range": ">=0.170.0", "status": "broken" }]
            }]})
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    /// 11/11/2026: a newer version the manifest does not refuse stays the machine's
    /// program, run without guarantee: a plain update, said.
    #[test]
    fn a_supported_program_goes_to_a_newer_unchecked_version_said() {
        let unknown = later(CODEX);
        let update = target(&embedded(), &codex(false, Some(CODEX), Some(&unknown)));
        assert_eq!(update.version.as_deref(), Some(unknown.as_str()));
        assert!(!update.pinned && !update.confirm);
        assert_eq!(update.afterwards, Afterwards::Taken);
        let note = update.note.unwrap();
        assert!(
            note.starts_with("Codex reste le programme de la machine"),
            "{note}"
        );
        assert!(note.contains("n’a pas été vérifiée"), "{note}");
    }

    /// DEV-ESC-99: a supported Codex whose last version the manifest refuses. Without a
    /// supported version newer than it, the update is no plain action, and says what
    /// termorcharness runs then.
    #[test]
    fn a_supported_program_is_not_updated_to_a_refused_version_without_a_word() {
        let broken = "0.171.0";
        let nothing = target(&refusing(), &codex(false, Some(CODEX), Some(broken)));
        assert_eq!(nothing.version.as_deref(), Some(broken));
        assert!(!nothing.pinned && nothing.confirm);
        assert_eq!(nothing.afterwards, Afterwards::Nothing);
        let note = nothing.note.unwrap();
        assert!(
            note.contains("ne pourra plus faire tourner Codex"),
            "{note}"
        );
        assert!(
            note.contains("la 0.171.0 est connue pour ne pas marcher"),
            "{note}"
        );
        assert!(
            note.contains(&format!("installer la copie de termorcharness, {CODEX}")),
            "{note}"
        );

        let copy = target(
            &refusing(),
            &Weigh {
                copy: Some(CODEX),
                ..codex(true, Some(CODEX), Some(broken))
            },
        );
        // The recommended version is the installed one: nothing newer to pin.
        assert!(!copy.pinned && copy.confirm);
        assert_eq!(copy.afterwards, Afterwards::TermorcharnessCopy);
        assert!(copy
            .note
            .unwrap()
            .contains(&format!("sa propre copie, {CODEX}")));
    }

    /// An older program goes to the latest when termorcharness runs it; to the recommended
    /// version when the latest is refused and the installer takes a version.
    #[test]
    fn an_older_program_goes_to_the_recommended_version_when_its_installer_pins() {
        let unknown = later(CODEX);
        let latest = target(&embedded(), &codex(true, Some("0.100.0"), Some(&unknown)));
        assert_eq!(
            (latest.version.as_deref(), latest.pinned, latest.confirm),
            (Some(unknown.as_str()), false, false)
        );
        assert_eq!(latest.afterwards, Afterwards::Taken);
        let broken = "0.171.0";
        let pinned = target(&refusing(), &codex(true, Some("0.100.0"), Some(broken)));
        assert_eq!(pinned.version.as_deref(), Some(CODEX));
        assert!(pinned.pinned && !pinned.confirm);
        assert_eq!(pinned.afterwards, Afterwards::Taken);
        assert!(pinned
            .note
            .unwrap()
            .contains(&format!("et non la {broken}")));
        // The last version unknown here: the recommended one still.
        let offline = target(&embedded(), &codex(true, Some("0.100.0"), None));
        assert_eq!(
            (offline.version.as_deref(), offline.pinned),
            (Some(CODEX), true)
        );
        // An installer that takes no version (`codex update`, `brew upgrade`) towards a
        // refused latest: said, and termorcharness's use of the program does not change.
        let unpinned = target(&refusing(), &codex(false, Some("0.100.0"), Some(broken)));
        assert_eq!(unpinned.version.as_deref(), Some(broken));
        assert_eq!(unpinned.afterwards, Afterwards::Unchanged);
        assert!(unpinned.confirm);
        assert!(unpinned
            .note
            .unwrap()
            .contains("n’aura toujours pas de programme de Codex"));
        // Never a downgrade, never ahead of what is published.
        let newer_installed = target(
            &embedded(),
            &codex(true, Some(&unknown), Some(&later(&unknown))),
        );
        assert!(!newer_installed.pinned);
        let ahead = target(&embedded(), &codex(true, Some("0.100.0"), Some("0.110.0")));
        assert_eq!(
            (ahead.version.as_deref(), ahead.pinned),
            (Some("0.110.0"), false)
        );
    }

    #[test]
    fn a_supported_latest_version_is_a_plain_update() {
        let plain = target(&embedded(), &codex(true, Some("0.100.0"), Some(CODEX)));
        assert_eq!(
            plain,
            Target {
                version: Some(CODEX.into()),
                pinned: false,
                afterwards: Afterwards::Taken,
                note: None,
                confirm: false,
            }
        );
    }

    /// Claude Code runs whatever its version: its update goes to the last, and says so.
    #[test]
    fn claude_code_stays_the_machine_s_program_whatever_its_version() {
        let claude = termorcharness_engine_claude::CLAUDE_VERSION;
        let unknown = later(claude);
        let update = target(
            &embedded(),
            &Weigh {
                installed: Some(claude),
                latest: Some(&unknown),
                any_version: true,
                ..Weigh::new("claude", "Claude Code", true)
            },
        );
        assert_eq!(update.version.as_deref(), Some(unknown.as_str()));
        assert!(!update.pinned && !update.confirm);
        assert_eq!(update.afterwards, Afterwards::Taken);
        assert!(update
            .note
            .unwrap()
            .starts_with("Claude Code reste le programme de la machine"));
    }

    /// The last version unknown (no network): an update of a supported program is said.
    #[test]
    fn an_unknown_last_version_is_said_too() {
        let update = target(&embedded(), &codex(false, Some(CODEX), None));
        assert_eq!(update.version, None);
        assert!(update.confirm);
        assert!(update
            .note
            .unwrap()
            .contains("la dernière version publiée, inconnue ici,"));
    }
}
