//! What the launcher is asked to do, as its arguments: the resolved profile and
//! the program, or a probe of the machine.

use crate::Services;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// First argument after the launch flag that asks for a probe only.
pub(crate) const PROBE: &str = "--probe";
/// First argument after the launch flag that asks for a probe of what
/// `Services::EngineLoopback` needs: a network namespace with its loopback up, and
/// Landlock's rule on ephemeral ports.
pub(crate) const PROBE_LOOPBACK: &str = "--probe-loopback";
/// First argument that asks for a probe of the mode without namespaces
/// (`landlock_only`): the fallback where user namespaces are refused.
pub(crate) const PROBE_LANDLOCK_ONLY: &str = "--probe-landlock-only";
/// First argument of a plan run without namespaces (`landlock_only`).
const LANDLOCK_ONLY: &str = "--landlock-only";

/// A profile once resolved by the parent: absolute paths without links, the
/// protected paths kept only when they exist beneath a writable root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub writable: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
    /// Files of `readable` shown under another name too, `(name, file)`: a companion a
    /// program opens by the name of its link. Only made visible beneath a hidden root
    /// (`ns::hide`), never granted: Landlock grants the file alone.
    pub named: Vec<(PathBuf, PathBuf)>,
    /// Bound read-only over themselves in the child's mount namespace.
    pub protected: Vec<PathBuf>,
    /// Worktrees whose `.git` the launcher holds as it finds it (`ns::protect_git`).
    pub git: Vec<PathBuf>,
    /// Experimental `sandbox.linux_absent_guard`: protected paths absent when the parent
    /// planned the launch, their folder resolved, for which the launcher makes a
    /// placeholder (`absent`). Empty when the flag is off.
    pub absent: Vec<PathBuf>,
    /// The folder of the placeholders' registry; `None` when the flag is off.
    pub record: Option<PathBuf>,
    pub denied: Vec<PathBuf>,
    pub services: Services,
    /// `Services::EngineLoopback` only: the machine's local ports reached at the same
    /// port of the child's loopback. Within the launcher, the ports the egress helper
    /// connects to (`egress`).
    pub loopback_ports: Vec<u16>,
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Confined by Landlock, seccomp and dropped capabilities alone, in the
    /// caller's namespaces (`landlock_only`): the fallback of a machine that
    /// refuses unprivileged user namespaces, and the bench container's.
    pub landlock_only: bool,
}

// Parsed once per launcher: the size of a plan does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Probe,
    ProbeLoopback,
    ProbeLandlockOnly,
    Run(Plan),
}

fn services_name(services: Services) -> &'static str {
    match services {
        Services::None => "none",
        Services::Engine => "engine",
        Services::Network => "network",
        Services::EngineLoopback => "engine-loopback",
    }
}

impl Plan {
    /// Nothing to read, write or run, under `services`: a probe's, or the confinement
    /// of the launcher's own helpers (`egress`).
    pub fn nothing(services: Services) -> Self {
        Plan {
            writable: Vec::new(),
            readable: Vec::new(),
            named: Vec::new(),
            protected: Vec::new(),
            git: Vec::new(),
            absent: Vec::new(),
            record: None,
            denied: Vec::new(),
            services,
            loopback_ports: Vec::new(),
            program: PathBuf::new(),
            args: Vec::new(),
            landlock_only: false,
        }
    }

    /// The launcher's arguments, after its flag: `--write P`… then `--`, the
    /// program and its arguments, untouched.
    pub fn to_args(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        if self.landlock_only {
            args.push(LANDLOCK_ONLY.into());
        }
        for (flag, paths) in [
            ("--write", &self.writable),
            ("--read", &self.readable),
            ("--protect", &self.protected),
            ("--protect-git", &self.git),
            ("--protect-absent", &self.absent),
            ("--deny", &self.denied),
        ] {
            for path in paths {
                args.push(flag.into());
                args.push(path.clone().into_os_string());
            }
        }
        for (name, file) in &self.named {
            args.push("--name".into());
            args.push(name.clone().into_os_string());
            args.push(file.clone().into_os_string());
        }
        if let Some(record) = &self.record {
            args.push("--absent-record".into());
            args.push(record.clone().into_os_string());
        }
        for port in &self.loopback_ports {
            args.push("--loopback-port".into());
            args.push(port.to_string().into());
        }
        args.push("--services".into());
        args.push(services_name(self.services).into());
        args.push("--".into());
        args.push(self.program.clone().into_os_string());
        args.extend(self.args.iter().cloned());
        args
    }
}

/// Reads the arguments written by [`Plan::to_args`], or a probe.
pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Request, String> {
    let mut args = args.into_iter();
    let mut plan = Plan::nothing(Services::None);
    let mut first = true;
    while let Some(flag) = args.next() {
        if first && flag == OsStr::new(PROBE) {
            return Ok(Request::Probe);
        }
        if first && flag == OsStr::new(PROBE_LOOPBACK) {
            return Ok(Request::ProbeLoopback);
        }
        if first && flag == OsStr::new(PROBE_LANDLOCK_ONLY) {
            return Ok(Request::ProbeLandlockOnly);
        }
        // Only first: anywhere else it is a program's own argument, or unknown.
        if first && flag == OsStr::new(LANDLOCK_ONLY) {
            plan.landlock_only = true;
            first = false;
            continue;
        }
        first = false;
        if flag == OsStr::new("--") {
            if !plan.loopback_ports.is_empty() && plan.services != Services::EngineLoopback {
                return Err("ports locaux transmis hors du réseau local d'un moteur".into());
            }
            let program = args.next().ok_or("programme manquant après --")?;
            plan.program = PathBuf::from(program);
            plan.args = args.collect();
            return Ok(Request::Run(plan));
        }
        let value = args
            .next()
            .ok_or_else(|| format!("valeur manquante après {}", flag.to_string_lossy()))?;
        match flag.to_str() {
            Some("--write") => plan.writable.push(value.into()),
            Some("--read") => plan.readable.push(value.into()),
            Some("--name") => {
                let file = args.next().ok_or("fichier manquant après --name")?;
                plan.named.push((value.into(), file.into()));
            }
            Some("--protect") => plan.protected.push(value.into()),
            Some("--protect-git") => plan.git.push(value.into()),
            Some("--protect-absent") => plan.absent.push(value.into()),
            Some("--absent-record") => plan.record = Some(value.into()),
            Some("--deny") => plan.denied.push(value.into()),
            Some("--loopback-port") => plan.loopback_ports.push(
                value
                    .to_str()
                    .and_then(|port| port.parse().ok())
                    .filter(|port| *port != 0)
                    .ok_or_else(|| format!("port local invalide : {}", value.to_string_lossy()))?,
            ),
            Some("--services") => {
                plan.services = match value.to_str() {
                    Some("none") => Services::None,
                    Some("engine") => Services::Engine,
                    Some("network") => Services::Network,
                    Some("engine-loopback") => Services::EngineLoopback,
                    _ => return Err(format!("services inconnus : {}", value.to_string_lossy())),
                }
            }
            _ => return Err(format!("argument inconnu : {}", flag.to_string_lossy())),
        }
    }
    Err("programme manquant : -- attendu".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_survives_its_arguments() {
        let plan = Plan {
            writable: vec!["/w/a b".into(), "/w/c".into()],
            readable: vec!["/r".into()],
            named: vec![("/h/bin/host".into(), "/h/bin/real-host".into())],
            protected: vec!["/w/a b/.env".into()],
            git: vec!["/w/a b".into()],
            absent: Vec::new(),
            record: None,
            denied: vec!["/home".into()],
            services: Services::Engine,
            loopback_ports: Vec::new(),
            program: "/usr/bin/python3".into(),
            // Arguments that look like the launcher's own stay the program's.
            args: vec!["--write".into(), "--".into(), "-I".into()],
            landlock_only: false,
        };
        // Flag off: no argument of `sandbox.linux_absent_guard` at all.
        let args = plan.to_args();
        assert!(!args
            .iter()
            .any(|arg| arg == "--protect-absent" || arg == "--absent-record"));
        assert_eq!(parse(args).unwrap(), Request::Run(plan.clone()));
        assert_eq!(parse([OsString::from(PROBE)]).unwrap(), Request::Probe);
        let guarded = Plan {
            absent: vec!["/w/a b/.env".into(), "/w/c/Cargo.lock".into()],
            record: Some("/data/scratch/.sandbox-placeholders".into()),
            ..plan
        };
        assert_eq!(
            parse(guarded.to_args()).unwrap(),
            Request::Run(guarded.clone())
        );
        let loopback = Plan {
            services: Services::EngineLoopback,
            loopback_ports: vec![11434, 8080],
            ..guarded
        };
        assert_eq!(parse(loopback.to_args()).unwrap(), Request::Run(loopback));
        assert_eq!(
            parse([OsString::from(PROBE_LOOPBACK)]).unwrap(),
            Request::ProbeLoopback
        );
    }

    /// The mode without namespaces is a flag of the first argument alone.
    #[test]
    fn the_mode_without_namespaces_is_its_first_argument() {
        let plan = Plan {
            writable: vec!["/scratch".into()],
            readable: vec!["/task".into()],
            named: Vec::new(),
            protected: vec!["/scratch/.env".into()],
            git: Vec::new(),
            absent: Vec::new(),
            record: None,
            denied: vec!["/root".into()],
            services: Services::Engine,
            loopback_ports: Vec::new(),
            program: "/usr/bin/python3".into(),
            args: vec!["--landlock-only".into()],
            landlock_only: true,
        };
        let args = plan.to_args();
        assert_eq!(args[0], OsString::from(LANDLOCK_ONLY));
        assert_eq!(parse(args).unwrap(), Request::Run(plan));
        let probe = [OsString::from(PROBE_LANDLOCK_ONLY)];
        assert_eq!(parse(probe).unwrap(), Request::ProbeLandlockOnly);
        // Never anywhere but first: a program's own argument stays its own.
        let late = ["--write", "/w", "--landlock-only", "--", "/bin/true"].map(OsString::from);
        assert!(parse(late).is_err());
    }

    #[test]
    fn malformed_arguments_are_refused() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        for bad in [
            &["--write"][..],
            &["--write", "/w"],
            &["--services", "all", "--", "/bin/true"],
            &["--other", "x", "--", "/bin/true"],
            &["--"],
            // A forwarded port: a number, never 0, and for the loopback of an engine only.
            &[
                "--loopback-port",
                "x",
                "--services",
                "engine-loopback",
                "--",
                "/bin/true",
            ],
            &[
                "--loopback-port",
                "0",
                "--services",
                "engine-loopback",
                "--",
                "/bin/true",
            ],
            &[
                "--loopback-port",
                "80",
                "--services",
                "engine",
                "--",
                "/bin/true",
            ],
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
        // A probe only as the first argument.
        assert!(parse(args(&["--write", "/w", "--probe"])).is_err());
    }
}
