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
/// First argument of a plan run through bubblewrap (`bwrap`): the outer launcher's.
const VIA_BWRAP: &str = "--via-bwrap";
/// First argument of the inner launcher run by bwrap: the pipe it reports on (`bwrap`).
pub(crate) const STATUS_FD: &str = "--status-fd";
/// Right after [`STATUS_FD`] and its value only: the caller ignored SIGCHLD.
pub(crate) const SIGCHLD_IGNORED: &str = "--sigchld-ignored";

/// A profile once resolved by the parent: absolute paths without links, the
/// protected paths kept only when they exist beneath a writable root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub writable: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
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
    /// Run through bubblewrap (`bwrap`), where only bwrap may make a user namespace.
    pub via_bwrap: bool,
    /// The inner launcher's report to the outer one, through bwrap (`bwrap::Report`).
    pub status_fd: Option<i32>,
    /// With `status_fd`: the outer launcher's caller ignored SIGCHLD, which the
    /// outer one reset before bwrap (`run::reset_sigchld`); the program gets it back.
    pub sigchld_ignored: bool,
}

// Parsed once per launcher: the size of a plan does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Probe,
    ProbeLoopback,
    ProbeLandlockOnly,
    Run(Plan),
    /// A plan's own arguments, run by the inner launcher through bwrap.
    ViaBwrap(Vec<OsString>),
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
            via_bwrap: false,
            status_fd: None,
            sigchld_ignored: false,
        }
    }

    /// The launcher's arguments, after its flag: `--write P`… then `--`, the
    /// program and its arguments, untouched.
    pub fn to_args(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        if self.landlock_only {
            args.push(LANDLOCK_ONLY.into());
        } else if self.via_bwrap {
            args.push(VIA_BWRAP.into());
        } else if let Some(fd) = self.status_fd {
            args.push(STATUS_FD.into());
            args.push(fd.to_string().into());
            if self.sigchld_ignored {
                args.push(SIGCHLD_IGNORED.into());
            }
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
        // The rest is checked here, and again by the inner launcher that runs it.
        if first && flag == OsStr::new(VIA_BWRAP) {
            let rest: Vec<OsString> = args.collect();
            return match parse(rest.clone())? {
                Request::Run(plan) if !plan.landlock_only && plan.status_fd.is_none() => {
                    Ok(Request::ViaBwrap(rest))
                }
                _ => Err(format!("{VIA_BWRAP} : plan attendu")),
            };
        }
        if first && flag == OsStr::new(STATUS_FD) {
            let fd = args.next().and_then(|fd| fd.to_str()?.parse().ok());
            plan.status_fd = Some(
                fd.filter(|fd| *fd > 2)
                    .ok_or("descripteur de statut invalide")?,
            );
            let mut rest: Vec<OsString> = args.collect();
            plan.sigchld_ignored = rest.first().is_some_and(|arg| arg == SIGCHLD_IGNORED);
            if plan.sigchld_ignored {
                rest.remove(0);
            }
            return match parse(rest)? {
                Request::Run(inner) if !inner.landlock_only && inner.status_fd.is_none() => {
                    Ok(Request::Run(Plan {
                        status_fd: plan.status_fd,
                        sigchld_ignored: plan.sigchld_ignored,
                        ..inner
                    }))
                }
                _ => Err(format!("{STATUS_FD} : plan attendu")),
            };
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
            via_bwrap: false,
            status_fd: None,
            sigchld_ignored: false,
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
            via_bwrap: false,
            status_fd: None,
            sigchld_ignored: false,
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

    /// Through bwrap: the outer launcher's flag, then the inner one's pipe, each first
    /// and around a whole plan; a program's own arguments stay its own.
    #[test]
    fn the_bwrap_launchers_take_a_whole_plan() {
        let plan = Plan {
            writable: vec!["/w".into()],
            program: "/bin/sh".into(),
            args: vec!["--via-bwrap".into(), "--status-fd".into()],
            ..Plan::nothing(Services::None)
        };
        let outer = Plan {
            via_bwrap: true,
            ..plan.clone()
        }
        .to_args();
        assert_eq!(outer[0], OsString::from(VIA_BWRAP));
        assert_eq!(
            parse(outer.clone()).unwrap(),
            Request::ViaBwrap(outer[1..].to_vec())
        );
        for ignored in [false, true] {
            let inner = Plan {
                status_fd: Some(9),
                sigchld_ignored: ignored,
                ..plan.clone()
            };
            assert_eq!(parse(inner.to_args()).unwrap(), Request::Run(inner));
        }
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        for bad in [
            &["--via-bwrap", "--landlock-only", "--", "/bin/true"][..],
            &["--via-bwrap", "--status-fd", "9", "--", "/bin/true"],
            &["--status-fd", "2", "--", "/bin/true"],
            &["--status-fd", "9", "--via-bwrap", "--", "/bin/true"],
            &["--write", "/w", "--via-bwrap", "--", "/bin/true"],
            &["--sigchld-ignored", "--", "/bin/true"],
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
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
