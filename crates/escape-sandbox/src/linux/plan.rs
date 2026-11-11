//! What the launcher is asked to do, as its arguments: the resolved profile and
//! the program, or a probe of the machine.

use crate::Services;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// First argument after the launch flag that asks for a probe only.
pub(crate) const PROBE: &str = "--probe";

/// A profile once resolved by the parent: absolute paths without links, the
/// protected paths kept only when they exist beneath a writable root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub writable: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
    /// Bound read-only over themselves in the child's mount namespace.
    pub protected: Vec<PathBuf>,
    pub denied: Vec<PathBuf>,
    pub services: Services,
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Probe,
    Run(Plan),
}

fn services_name(services: Services) -> &'static str {
    match services {
        Services::None => "none",
        Services::Engine => "engine",
        Services::Network => "network",
        // Refused by `command` before any launch, and by the launcher if it ever gets here.
        Services::EngineLoopback => "engine-loopback",
    }
}

impl Plan {
    /// The launcher's arguments, after its flag: `--write P`… then `--`, the
    /// program and its arguments, untouched.
    pub fn to_args(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        for (flag, paths) in [
            ("--write", &self.writable),
            ("--read", &self.readable),
            ("--protect", &self.protected),
            ("--deny", &self.denied),
        ] {
            for path in paths {
                args.push(flag.into());
                args.push(path.clone().into_os_string());
            }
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
    let mut plan = Plan {
        writable: Vec::new(),
        readable: Vec::new(),
        protected: Vec::new(),
        denied: Vec::new(),
        services: Services::None,
        program: PathBuf::new(),
        args: Vec::new(),
    };
    let mut first = true;
    while let Some(flag) = args.next() {
        if first && flag == OsStr::new(PROBE) {
            return Ok(Request::Probe);
        }
        first = false;
        if flag == OsStr::new("--") {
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
            Some("--deny") => plan.denied.push(value.into()),
            Some("--services") => {
                plan.services = match value.to_str() {
                    Some("none") => Services::None,
                    Some("engine") => Services::Engine,
                    Some("network") => Services::Network,
                    Some("engine-loopback") => {
                        return Err("réseau local d'un moteur refusé sous Linux".into())
                    }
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
            denied: vec!["/home".into()],
            services: Services::Engine,
            program: "/usr/bin/python3".into(),
            // Arguments that look like the launcher's own stay the program's.
            args: vec!["--write".into(), "--".into(), "-I".into()],
        };
        assert_eq!(parse(plan.to_args()).unwrap(), Request::Run(plan));
        assert_eq!(parse([OsString::from(PROBE)]).unwrap(), Request::Probe);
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
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
        // A probe only as the first argument.
        assert!(parse(args(&["--write", "/w", "--probe"])).is_err());
    }
}
