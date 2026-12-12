//! Which version of an engine's program orcharness runs (decision of 11/11/2026, every engine on
//! the latest installed version of its program): the version its contract test validated, or a
//! newer one that the compatibility manifest neither refuses nor excludes, run without
//! guarantee; never an older one. The one owner of that rule: orcharness-kernel-host's choice of a
//! program (`programs/`, with the manifest in use on the machine) and the programs the CLI and
//! the bench start ([`choose`], for Codex and OpenCode, with the same manifest read offline,
//! [`crate::compat::offline`]) both ask [`runs`]. The engine then accepts the chosen version
//! alone (`accepted_versions` of its config), so a program replaced between the choice and its
//! start is refused.
use crate::compat::{Manifest, Status};
use crate::semver::Version;
use std::path::{Path, PathBuf};

/// What a compatibility manifest says of a version, as far as running it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    /// `supported`: a contract test of this build checked it.
    Supported,
    /// `unknown` or `graceful`: neither checked nor refused.
    Unchecked,
    /// `broken` or `unsupported`.
    Refused,
}

/// orcharness runs `version` of a program whose contract test validated `validated`, the
/// manifest saying `word` of it.
pub fn runs(version: Option<&str>, validated: &str, word: Word) -> bool {
    word == Word::Supported || runs_unchecked(version, validated, word)
}

/// orcharness runs `version` without guarantee: newer than `validated`, and only unchecked by
/// the manifest; never one it refuses, never an older one (orcharness's copy of the validated
/// version is then taken, or none).
pub fn runs_unchecked(version: Option<&str>, validated: &str, word: Word) -> bool {
    word == Word::Unchecked
        && version
            .and_then(Version::parse_stable)
            .zip(Version::parse_stable(validated))
            .is_some_and(|(version, validated)| version > validated)
}

/// An engine whose program the CLI and the bench choose by [`choose`].
#[derive(Debug, Clone, Copy)]
pub struct Spec<'a> {
    /// Its id in the manifest and the journal (`engine.<id>.program`).
    pub id: &'a str,
    /// Its name to the user.
    pub name: &'a str,
    /// Its name along the PATH: what starts when nothing is found.
    pub command: &'a str,
    /// The version its contract test validated: the one of orcharness's copy.
    pub validated: &'a str,
}

/// A program seen on the machine, and what the manifest in use says of its version.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    /// Path or executable resolved for this installed candidate.
    pub path: PathBuf,
    /// Version reported by the candidate, if it could be read.
    pub version: Option<String>,
    /// Compatibility status assigned to the installed candidate.
    pub status: Status,
    /// Said to the user, in French, when it is not `supported`.
    pub message: Option<String>,
    /// `supported` by a local contract result of this machine alone.
    pub local: bool,
}

/// The program the CLI and the bench start, chosen as orcharness-kernel-host chooses the app's (same
/// places, same rule, same manifest read offline).
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramChoice {
    /// `machine` (named by its variable, or found), `orcharness` (orcharness's copy of the
    /// validated version) or `missing`.
    pub source: &'static str,
    /// Named by its variable, not looked for.
    pub named: bool,
    /// What starts. When `missing`: the first program seen, else the bare command, for
    /// the engine to say why it does not run.
    pub program: PathBuf,
    /// Version of the selected program, if its version could be read.
    pub version: Option<String>,
    /// What the manifest in use says of the version chosen; `None` when `missing`.
    pub status: Option<Status>,
    /// The version chosen is `supported` by a local contract result alone.
    pub local: bool,
    /// The versions the engine then accepts: the one chosen alone, so that a program
    /// replaced before its start is refused; else the validated one, which a program of
    /// another version fails.
    pub accepted: Vec<String>,
    /// The first program of the machine that answered `--version`, chosen or not.
    pub machine: Option<Seen>,
}

impl ProgramChoice {
    /// `engine.<id>.program`, as orcharness-kernel-host journals the app's (where it comes from, its
    /// path, version and status, and the machine program that was seen), and whether a
    /// local contract result made the version `supported`. No secret.
    pub fn journal(&self) -> serde_json::Value {
        let chosen = self.source != "missing";
        serde_json::json!({
            "source": self.source,
            "named": self.named,
            "path": chosen.then(|| self.program.display().to_string()),
            "version": self.version.as_ref().filter(|_| chosen),
            "status": self.status,
            "locallyValidated": chosen && self.local,
            "machine": self.machine.as_ref().map(|seen| serde_json::json!({
                "path": seen.path.display().to_string(),
                "version": seen.version,
                "status": seen.status,
                "locallyValidated": seen.local,
            })),
        })
    }
}

/// The program of `spec`: `named` (its variable) first, whatever it is; else the first of
/// `machine` whose version orcharness runs ([`runs`], with what `manifest` says of it); else
/// orcharness's `copy` of the validated version, if it is there; else none. `read` gives the
/// version a program prints, `None` when it does not answer.
pub fn choose(
    spec: &Spec,
    named: Option<PathBuf>,
    machine: Vec<PathBuf>,
    copy: Option<PathBuf>,
    manifest: &Manifest,
    read: impl Fn(&Path) -> Option<String>,
) -> ProgramChoice {
    let seen = |path: PathBuf, version: Option<String>| {
        let compatibility = manifest.resolve(spec.id, spec.name, version.as_deref());
        Seen {
            local: manifest.validated_here(spec.id, version.as_deref()),
            path,
            version,
            status: compatibility.status,
            message: compatibility.message,
        }
    };
    let running = |seen: &Seen| runs(seen.version.as_deref(), spec.validated, seen.status.word());
    let accepted = |seen: &Seen| match &seen.version {
        Some(version) if running(seen) => vec![version.clone()],
        // Another version: the validated one alone, which the engine then refuses.
        _ => vec![spec.validated.to_owned()],
    };
    if let Some(program) = named {
        // Its version may not read: the engine checks it again at its start.
        let version = read(&program);
        let named = seen(program.clone(), version.clone());
        return ProgramChoice {
            source: "machine",
            named: true,
            status: Some(named.status),
            local: named.local,
            accepted: accepted(&named),
            machine: Some(named),
            program,
            version,
        };
    }
    let mut first: Option<Seen> = None;
    for program in machine {
        // A program that does not answer is not one orcharness runs.
        let Some(version) = read(&program) else {
            continue;
        };
        let candidate = seen(program.clone(), Some(version.clone()));
        if running(&candidate) {
            return ProgramChoice {
                source: "machine",
                named: false,
                status: Some(candidate.status),
                local: candidate.local,
                accepted: vec![version.clone()],
                machine: first.or(Some(candidate)),
                program,
                version: Some(version),
            };
        }
        first.get_or_insert(candidate);
    }
    if let Some(copy) = copy.filter(|path| path.is_file()) {
        // Checked by its sha256 at its installation: the validated version.
        let validated = seen(copy.clone(), Some(spec.validated.to_owned()));
        return ProgramChoice {
            source: "orcharness",
            named: false,
            program: copy,
            version: Some(spec.validated.to_owned()),
            status: Some(validated.status),
            local: validated.local,
            accepted: vec![spec.validated.to_owned()],
            machine: first,
        };
    }
    ProgramChoice {
        source: "missing",
        named: false,
        program: first
            .as_ref()
            .map_or_else(|| PathBuf::from(spec.command), |seen| seen.path.clone()),
        version: first.as_ref().and_then(|seen| seen.version.clone()),
        status: None,
        local: false,
        accepted: vec![spec.validated.to_owned()],
        machine: first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_validated_or_a_newer_unrefused_version_runs_never_an_older_one() {
        let runs = |version: &str, word| runs(Some(version), "0.164.0", word);
        assert!(runs("0.164.0", Word::Supported));
        assert!(runs("0.167.1", Word::Unchecked));
        assert!(runs_unchecked(Some("0.167.1"), "0.164.0", Word::Unchecked));
        assert!(!runs_unchecked(Some("0.164.0"), "0.164.0", Word::Supported));
        // Older, refused, or not a stable version: never.
        assert!(!runs("0.160.0", Word::Unchecked));
        assert!(!runs("0.167.1", Word::Refused));
        assert!(!runs("0.168.0-alpha.1", Word::Unchecked));
        assert!(!runs("codex", Word::Unchecked));
        assert!(!super::runs(None, "0.164.0", Word::Unchecked));
    }
}
