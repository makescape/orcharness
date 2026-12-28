//! The Seatbelt policy of macOS, and the files of the home an engine reads for its login.

use crate::{LocalNetwork, SandboxError, SandboxProfile, Services, GIT_ENTRY, GIT_SETTINGS};
use std::path::{Path, PathBuf};

/// Mach services of `Services::Engine`, found by running codex app-server and
/// Claude Code under `deny default` and reading the denials (`log show`).
const ENGINE_MACH_SERVICES: &[&str] = &[
    // Keychain (`cli_auth_credentials_store = keyring`, Claude Code credentials).
    "com.apple.SecurityServer",
    "com.apple.securityd.xpc",
    // TLS certificate evaluation.
    "com.apple.trustd",
    "com.apple.trustd.agent",
    // DNS and network configuration (proxies, reachability).
    "com.apple.mDNSResponder",
    "com.apple.dnssd.service",
    "com.apple.SystemConfiguration.configd",
    // Preferences, including managed ones that Codex reads at startup.
    "com.apple.cfprefsd.daemon",
    "com.apple.cfprefsd.agent",
    // getpwuid, notify(3), os_log.
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.notification_center",
    "com.apple.logd",
];

/// Mach services of `Services::Network`: those of `Services::Engine` that
/// resolve names and check certificates, without the keychain or preferences.
const NETWORK_MACH_SERVICES: &[&str] = &[
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.mDNSResponder",
    "com.apple.dnssd.service",
    "com.apple.SystemConfiguration.configd",
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.notification_center",
    "com.apple.logd",
];

/// The kernel sees only the processes of its own sandbox (and so would a profile with
/// `Services::Network`, which none asks for since stdio MCP servers run unsandboxed):
/// without it, a cell read the command line of every process of the user (a
/// `--token`, an `Authorization` header passed to curl). `deny default` does not
/// cover `process-info` (libproc's `proc_pidinfo`, `proc_pidpath`,
/// `proc_listpids`): it is denied, then given back for the same sandbox, as
/// Codex's base policy does. The sysctls that list or read other processes
/// (`kern.proc.*`, `kern.procargs`, `kern.procargs2`) are a deny-list: it covers
/// what it names and nothing else; every other sysctl stays readable, because the
/// runtimes read many (`hw.*`, `machdep.cpu.*`, `kern.osrelease`…). Measured on
/// macOS 26: with both rules, these sysctls still answer for a process of the
/// same sandbox (`tests/seatbelt.rs`). The engine profiles do not get it: no
/// engine was run under it.
const PROCESSES_OF_ITS_OWN: &str = "(deny process-info*)\n\
     (allow process-info* (target same-sandbox))\n\
     (deny sysctl-read (sysctl-name-prefix \"kern.proc.\") (sysctl-name-prefix \"kern.procargs\"))\n";

/// `fcntl` commands that change a file through a descriptor opened read-only,
/// which `file-write*` does not see and `deny default` does not cover: APFS
/// compression in place (`F_MAKECOMPRESSED`, 80), which truncated a protected
/// path and a file of a readable root under this profile, and the transfer of a
/// file's extents to another (`F_TRANSFEREXTENTS`, 110). Denied to every profile:
/// an engine reads worktrees it may not write. Technique seen in Codex's Seatbelt
/// policy (`tests/seatbelt.rs` proves the bypass and its end).
const CHANGES_THROUGH_FCNTL: &str = "(deny system-fcntl (fcntl-command 80) (fcntl-command 110))\n";

// Left closed, as on `hotfix/QoL`: POSIX named semaphores (so `multiprocessing.Lock`,
// `Pool`, `ProcessPoolExecutor`, joblib), POSIX shared memory and pseudo-terminals.
// A named semaphore outlives the kernel that made it (killing it closes its handles,
// not its names) and counts against a machine-wide quota: a cell could leave enough
// behind for unrelated applications to get `ENOSPC`, and orcharness can neither bound
// nor reclaim them. A named segment, even under a fixed shape such as OpenMP's
// `/__KMP_REGISTERED_LIB_<pid>`, is a byte channel between sandboxes of the same user.
// `tests/seatbelt.rs` keeps `multiprocessing.Lock()` failing.

/// Files of the home an engine reads for its login: the keychains and their
/// settings. Everything else in the home stays denied.
pub fn engine_home_paths() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    if cfg!(windows) {
        return Vec::new();
    }
    [
        "Library/Keychains",
        "Library/Preferences/com.apple.security.plist",
        ".CFUserTextEncoding",
    ]
    .into_iter()
    .map(|p| home.join(p))
    .filter(|p| p.exists())
    .collect()
}

/// A path as a literal of a Seatbelt regex (POSIX extended).
fn regex_escape(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for c in path.chars() {
        if ".^$|()[]{}*+?".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// `EADDRINUSE` of macOS: this policy is macOS's whatever system builds it.
const ADDRESS_IN_USE: i32 = 48;

/// The rules of [`LocalNetwork`], resolved paths as the policy names them.
///
/// Measured on macOS 26 (`tests/seatbelt.rs`), nothing of it documented by Apple:
/// - ports are opened by `tcp4` and `tcp6` and taken back by `ip`. That pair refused
///   every closed port over thousands of attempts; a denial by `tcp4` or `tcp` left some
///   open, and none holds against `remote ip "localhost:*"`. A system update could change
///   it: the kernel's launch tries each closed port once under its own profile, and opens
///   no local port when one answers (`orcharness-kernel-python`);
/// - `localhost` covers every address of this machine, its LAN address included, for
///   the denial as for the grant; an IPv4-mapped address (`::ffff:127.0.0.1`) stays refused;
/// - a Unix socket is judged where it really is: a link beneath a writable root to a
///   socket elsewhere (Docker's, an SSH agent's) is refused, and so is a hard link.
///
/// `com.apple.trustd` is left out on purpose: evaluating a certificate, it fetches the
/// URLs the certificate names, outside this sandbox, so a cell would reach any host,
/// and any closed port, without the proxy.
fn local_rules(
    local: &LocalNetwork,
    writable: &[String],
    write_denied: &[String],
    git: &[(String, &str)],
) -> String {
    let named = |kind: &str, paths: &[String]| {
        paths
            .iter()
            .map(|p| format!("({kind} \"{p}\")"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // File events: the system only reports what the sandbox may read.
    let mut rules = String::from("(allow mach-lookup (global-name \"com.apple.FSEvents\"))\n");
    // One rule a path: the Bash harness measured a rule on Unix sockets that heeded the first
    // of several paths only.
    for root in writable {
        rules += &format!(
            "(allow network-bind network-inbound network-outbound {})\n",
            named("subpath", std::slice::from_ref(root))
        );
    }
    // A socket is made by its bind, which `file-write*` does not see: none where a file
    // could not be written, the Git entry and its settings included, present or not.
    for path in write_denied {
        rules += &format!(
            "(deny network-bind {})\n",
            named("subpath", std::slice::from_ref(path))
        );
    }
    for (path, kind) in git {
        rules += &format!(
            "(deny network-bind {})\n",
            named(kind, std::slice::from_ref(path))
        );
    }
    if let Some(closed) = &local.closed_ports {
        rules += "(allow network-bind network-inbound (local tcp4 \"localhost:*\") (local tcp6 \"localhost:*\"))\n\
                  (allow network-outbound (remote tcp4 \"localhost:*\") (remote tcp6 \"localhost:*\"))\n";
        let each = |side: &str| {
            closed
                .iter()
                .filter(|port| Some(**port) != local.proxy)
                .map(|port| format!("({side} ip \"localhost:{port}\")"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        if closed.iter().any(|port| Some(*port) != local.proxy) {
            rules += &format!(
                "(deny network-outbound {})\n(deny network-bind {} (with errno {ADDRESS_IN_USE}))\n",
                each("remote"),
                each("local"),
            );
        }
    }
    if let Some(port) = local.proxy {
        rules += &format!("(allow network-outbound (remote tcp4 \"localhost:{port}\"))\n");
    }
    rules
}

/// Seatbelt evaluates rules in order and the last match wins: system reads are
/// allowed, then the denied roots (contents and metadata), then the parents of
/// the task paths (metadata only), then the task paths themselves and the files
/// saved by name with their siblings, and last the paths denied to writes.
pub fn seatbelt_policy(profile: &SandboxProfile) -> Result<String, SandboxError> {
    // Seatbelt matches resolved paths (/var → /private/var on macOS).
    let quotable = |resolved: PathBuf| -> Result<String, SandboxError> {
        let text = resolved
            .to_str()
            .ok_or_else(|| SandboxError::InvalidPath(resolved.display().to_string()))?;
        if text
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\')
        {
            return Err(SandboxError::InvalidPath(text.to_owned()));
        }
        Ok(text.to_owned())
    };
    let resolve = |path: &PathBuf| -> Result<String, SandboxError> {
        quotable(
            orcharness_kernel_platform::canonicalize(path)
                .map_err(|_| SandboxError::Missing(path.clone()))?,
        )
    };
    let resolve_all = |paths: &[PathBuf]| paths.iter().map(resolve).collect::<Result<Vec<_>, _>>();
    // A file saved by name may not exist yet: its folder is resolved, not the file.
    let resolve_sibling = |path: &PathBuf| -> Result<String, SandboxError> {
        let invalid = || SandboxError::InvalidPath(path.display().to_string());
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(invalid());
        };
        let name = name.to_str().ok_or_else(invalid)?;
        if name
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\' || c == '/')
        {
            return Err(invalid());
        }
        Ok(format!("{}/{name}", resolve(&folder.to_path_buf())?))
    };
    // A path denied to writes may not exist yet, and may be a link: the node itself
    // (deepest existing ancestor resolved, the rest kept as written), and the
    // target of a link, which Seatbelt sees when a write goes through it.
    let resolve_denied = |path: &PathBuf| -> Result<Vec<String>, SandboxError> {
        let invalid = || SandboxError::InvalidPath(path.display().to_string());
        let (mut existing, mut rest) = (path.parent().ok_or_else(invalid)?, vec![]);
        rest.push(path.file_name().ok_or_else(invalid)?);
        while !existing.exists() {
            rest.push(existing.file_name().ok_or_else(invalid)?);
            existing = existing.parent().ok_or_else(invalid)?;
        }
        let mut node = PathBuf::from(resolve(&existing.to_path_buf())?);
        node.extend(rest.iter().rev());
        let mut found = vec![node];
        if let Ok(target) = orcharness_kernel_platform::canonicalize(path) {
            if target != found[0] {
                found.push(target);
            }
        }
        found
            .into_iter()
            .map(|p| match p.to_str() {
                Some(text)
                    if !text
                        .chars()
                        .any(|c| c.is_control() || c == '"' || c == '\\') =>
                {
                    Ok(text.to_owned())
                }
                _ => Err(invalid()),
            })
            .collect()
    };
    let filter = |kind: &str, paths: &[String]| {
        paths
            .iter()
            .map(|p| format!("({kind} \"{p}\")"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let writable = resolve_all(&profile.writable)?;
    let siblings = profile
        .writable_siblings
        .iter()
        .map(resolve_sibling)
        .collect::<Result<Vec<_>, _>>()?;
    let readable = resolve_all(&profile.readable)?;
    // A denied root may not exist (the data folder of a former install, on a machine that
    // never had it): denied where it would be, so that it stays closed if made later.
    let denied = profile
        .denied
        .iter()
        .map(|path| quotable(crate::resolve_existing(path)?))
        .collect::<Result<Vec<_>, _>>()?;
    let mut write_denied = Vec::new();
    for path in &profile.write_denied {
        write_denied.extend(resolve_denied(path)?);
    }
    let mut policy = String::from(
        "(version 1)\n(deny default)\n(allow process-exec)\n(allow process-fork)\n\
         (allow signal (target same-sandbox))\n(allow sysctl-read)\n(allow file-read*)\n",
    );
    policy += CHANGES_THROUGH_FCNTL;
    if !matches!(
        profile.services,
        Services::Engine | Services::EngineLoopback
    ) {
        policy += PROCESSES_OF_ITS_OWN;
    }
    if !denied.is_empty() {
        // Contents and metadata: not even the existence or size of a file leaks.
        policy += &format!("(deny file-read* {})\n", filter("subpath", &denied));
        // stat on each parent directory is still needed to reach the task paths.
        let mut ancestors: Vec<String> = writable
            .iter()
            .chain(&siblings)
            .chain(&readable)
            .flat_map(|p| {
                Path::new(p)
                    .ancestors()
                    .skip(1)
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .filter(|a| denied.iter().any(|d| Path::new(a).starts_with(d)))
            .collect();
        ancestors.sort();
        ancestors.dedup();
        if !ancestors.is_empty() {
            policy += &format!(
                "(allow file-read-metadata {})\n",
                filter("literal", &ancestors)
            );
        }
    }
    if !readable.is_empty() {
        policy += &format!("(allow file-read* {})\n", filter("subpath", &readable));
    }
    if !writable.is_empty() {
        let writable = filter("subpath", &writable);
        policy += &format!("(allow file-read* {writable})\n(allow file-write* {writable})\n");
    }
    // A writable folder stays where it is: `subpath` covers the folder itself, so a child
    // could put a link in its place, and the next launch, which resolves it, would open
    // what the link leads to. A file is left out: programs save it by a rename over it.
    let folders: Vec<String> = writable
        .iter()
        .filter(|path| Path::new(path).is_dir())
        .cloned()
        .collect();
    if !folders.is_empty() {
        policy += &format!("(deny file-write-unlink {})\n", filter("literal", &folders));
    }
    if !siblings.is_empty() {
        let names = siblings
            .iter()
            .map(|p| format!("(regex #\"^{}([.-][^/]+)?$\")", regex_escape(p)))
            .collect::<Vec<_>>()
            .join(" ");
        policy += &format!("(allow file-read* file-write* {names})\n");
    }
    if !write_denied.is_empty() {
        // After the writable paths, which they carve out: the last match wins.
        policy += &format!("(deny file-write* {})\n", filter("subpath", &write_denied));
        // Renaming a folder between a writable root and a denied path would carry
        // that path away from its rule: those folders cannot be removed or renamed.
        let mut between: Vec<String> = write_denied
            .iter()
            .flat_map(|denied| {
                let root = writable
                    .iter()
                    .filter(|w| Path::new(denied).starts_with(w))
                    .max_by_key(|w| w.len());
                Path::new(denied)
                    .ancestors()
                    .skip(1)
                    .take_while(move |a| {
                        root.is_some_and(|r| a.starts_with(r) && *a != Path::new(r))
                    })
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .collect();
        between.sort();
        between.dedup();
        if !between.is_empty() {
            policy += &format!("(deny file-write-unlink {})\n", filter("literal", &between));
        }
    }
    let git_roots = resolve_all(&profile.git_protected)?;
    // What `local_rules` keeps from a socket too: each entry, and its settings whole.
    let git_names: Vec<(String, &str)> = git_roots
        .iter()
        .flat_map(|root| {
            let git = format!("{root}/{GIT_ENTRY}");
            let settings = GIT_SETTINGS
                .iter()
                .map(|name| (format!("{git}/{name}"), "subpath"))
                .collect::<Vec<_>>();
            std::iter::once((git, "literal")).chain(settings)
        })
        .collect();
    if !git_roots.is_empty() {
        // The entry itself (`literal`): not created, replaced, renamed nor removed,
        // whether a file, a link or a directory, while what lies beneath a `.git`
        // directory stays writable; and the settings beneath it, whole. Measured on
        // macOS 26: a literal deny on a directory leaves its children writable and
        // refuses its rename and `rmdir`. Fixed names under the resolved root: a
        // `.git` that is a link is not followed, the files are never read.
        let entries: Vec<String> = git_roots
            .iter()
            .map(|root| format!("{root}/{GIT_ENTRY}"))
            .collect();
        let settings: Vec<String> = entries
            .iter()
            .flat_map(|git| GIT_SETTINGS.iter().map(move |name| format!("{git}/{name}")))
            .collect();
        policy += &format!(
            "(deny file-write* {} {})\n",
            filter("literal", &entries),
            filter("subpath", &settings)
        );
        // Those names hold only while the root stays where it is: the root and each
        // writable folder above it cannot be removed, renamed, nor replaced by a
        // rename over it (measured: `file-write-unlink` covers both ends of a
        // rename), else `.git` would leave its rule with them. What lies inside
        // the root is still created, renamed and removed.
        let mut pinned: Vec<String> = git_roots
            .iter()
            .flat_map(|root| {
                Path::new(root)
                    .ancestors()
                    .filter(|a| writable.iter().any(|w| a.starts_with(w)))
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .collect();
        pinned.sort();
        pinned.dedup();
        if !pinned.is_empty() {
            policy += &format!("(deny file-write-unlink {})\n", filter("literal", &pinned));
        }
    }
    policy += "(allow file-write* (literal \"/dev/null\"))\n";
    if matches!(
        profile.services,
        Services::Engine | Services::EngineLoopback
    ) {
        policy += "(allow network-outbound (remote tcp \"*:443\") \
                   (literal \"/private/var/run/mDNSResponder\"))\n";
        policy += &format!(
            "(allow mach-lookup {})\n",
            ENGINE_MACH_SERVICES
                .iter()
                .map(|s| format!("(global-name \"{s}\")"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        policy += "(allow ipc-posix-shm-read* (ipc-posix-name-prefix \"apple.cfprefs.\") \
                   (ipc-posix-name \"apple.shm.notification_center\"))\n\
                   (allow ipc-posix-shm-read* ipc-posix-shm-write-create ipc-posix-shm-write-data \
                   (ipc-posix-name \"com.apple.AppleDatabaseChanged\"))\n";
    }
    if profile.services == Services::EngineLoopback {
        // Seatbelt names no port range: every local port, never another host.
        policy += "(allow network-bind network-inbound (local ip \"localhost:*\"))\n\
                   (allow network-outbound (remote ip \"localhost:*\"))\n";
    }
    if let Some(local) = &profile.local {
        policy += &local_rules(local, &writable, &write_denied, &git_names);
    }
    if profile.services == Services::Network {
        policy += "(allow network-outbound (remote tcp \"*:*\") \
                   (literal \"/private/var/run/mDNSResponder\"))\n";
        policy += &format!(
            "(allow mach-lookup {})\n",
            NETWORK_MACH_SERVICES
                .iter()
                .map(|s| format!("(global-name \"{s}\")"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    Ok(policy)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::backend::command;
    #[cfg(unix)]
    use crate::EngineSandbox;

    #[cfg(unix)]
    #[test]
    fn policy_denies_by_default_and_orders_home_before_task_paths() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let worktree = home.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let policy = seatbelt_policy(&SandboxProfile {
            writable: vec![worktree.clone()],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![home.clone()],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        })
        .unwrap();
        assert!(policy.starts_with("(version 1)\n(deny default)"));
        assert!(
            !policy.contains("network"),
            "network stays denied by default"
        );
        let deny = policy.find("(deny file-read*").unwrap();
        let allow = policy.find("(allow file-write* (subpath").unwrap();
        assert!(
            deny < allow,
            "task paths must be re-allowed after the home denial"
        );
        assert!(policy.contains(
            &*orcharness_kernel_platform::canonicalize(&worktree)
                .unwrap()
                .to_string_lossy()
        ));
    }

    #[cfg(unix)]
    #[test]
    fn only_engine_profiles_reach_https_dns_and_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("account");
        let install = dir.path().join("install");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::create_dir_all(&install).unwrap();
        let engine = EngineSandbox::default().profile(&install, std::slice::from_ref(&account));
        assert_eq!(engine.services, Services::Engine);
        assert!(engine.readable.contains(&install));
        let policy = seatbelt_policy(&engine).unwrap();
        assert!(policy.contains("(allow network-outbound (remote tcp \"*:443\")"));
        assert!(policy.contains("(global-name \"com.apple.SecurityServer\")"));
        assert!(!policy.contains("network-inbound") && !policy.contains("network-bind"));
        // The home stays denied; only the account directory comes back.
        let deny = policy.find("(deny file-read*").unwrap();
        let account = orcharness_kernel_platform::canonicalize(&account).unwrap();
        let allow = policy
            .find(&format!(
                "(allow file-write* (subpath \"{}\"",
                account.display()
            ))
            .unwrap();
        assert!(deny < allow);

        let kernel = SandboxProfile {
            services: Services::None,
            loopback_ports: Vec::new(),
            ..engine.clone()
        };
        let policy = seatbelt_policy(&kernel).unwrap();
        assert!(!policy.contains("network") && !policy.contains("mach-lookup"));
        // Processes of its own sandbox only: the kernel's rule, never run under an engine.
        assert!(policy.contains(PROCESSES_OF_ITS_OWN));
        assert!(!seatbelt_policy(&engine).unwrap().contains("process-info"));
        // The worktree's `.git`: the entry by its name, the settings beneath it.
        let git = SandboxProfile {
            git_protected: vec![account.clone()],
            windows_guard: false,
            linux_absent_guard: None,
            ..kernel.clone()
        };
        let policy = seatbelt_policy(&git).unwrap();
        let entry = format!("{}/.git", account.display());
        assert!(policy.contains(&format!(
            "(deny file-write* (literal \"{entry}\") (subpath \"{entry}/config\")"
        )));
        assert!(policy.contains(&format!("(subpath \"{entry}/hooks\"))")));
        // The root pinned in its place, as a writable root; nothing above it is.
        let pinned = policy
            .lines()
            .find(|line| line.starts_with("(deny file-write-unlink"))
            .unwrap();
        assert_eq!(
            pinned,
            format!(
                "(deny file-write-unlink (literal \"{}\"))",
                account.display()
            )
        );

        // A program given the network: any port, but no keychain and no preferences.
        let network = SandboxProfile {
            services: Services::Network,
            loopback_ports: Vec::new(),
            ..engine.clone()
        };
        let policy = seatbelt_policy(&network).unwrap();
        assert!(policy.contains("(allow network-outbound (remote tcp \"*:*\")"));
        assert!(policy.contains("(global-name \"com.apple.trustd\")"));
        assert!(!policy.contains("SecurityServer") && !policy.contains("cfprefsd"));
        assert!(!policy.contains("network-inbound") && !policy.contains("network-bind"));

        // An engine with a server of its own: the engine's services and the loopback only.
        let loopback = SandboxProfile {
            services: Services::EngineLoopback,
            loopback_ports: Vec::new(),
            ..engine
        };
        let policy = seatbelt_policy(&loopback).unwrap();
        assert!(policy.contains("(allow network-outbound (remote tcp \"*:443\")"));
        assert!(policy.contains("(global-name \"com.apple.SecurityServer\")"));
        assert!(policy.contains("(allow network-bind network-inbound (local ip \"localhost:*\"))"));
        assert!(policy.contains("(allow network-outbound (remote ip \"localhost:*\"))"));
        assert!(!policy.contains("\"*:*\""));
    }

    // Runs `sandbox-exec` and macOS' `nc`: Linux has its twin in tests/linux.rs.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_engine_profile_keeps_other_files_and_ports_closed() {
        // Seatbelt only: under the container backend the profile is not applied.
        if !crate::testing::seatbelt_or_skip() {
            return;
        }
        // tempdir lives under /private/var/folders, a denied root.
        let dir = tempfile::tempdir().unwrap();
        let account = dir.path().join("account");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::write(account.join("ok.txt"), "ok").unwrap();
        std::fs::write(dir.path().join("canary.txt"), "secret").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let profile =
            EngineSandbox::default().profile(Path::new("/usr/bin"), std::slice::from_ref(&account));
        let run = |program: &str, args: &[&str]| {
            command(Path::new(program), args, &profile)
                .unwrap()
                .output()
                .unwrap()
        };
        let own = run("/bin/cat", &[account.join("ok.txt").to_str().unwrap()]);
        assert_eq!(String::from_utf8_lossy(&own.stdout), "ok");
        let canary = run(
            "/bin/cat",
            &[dir.path().join("canary.txt").to_str().unwrap()],
        );
        assert!(!canary.status.success() && canary.stdout.is_empty());
        let local = run("/usr/bin/nc", &["-z", "-G", "2", "127.0.0.1", &port]);
        assert!(!local.status.success(), "only port 443 is reachable");
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn quotes_and_missing_paths_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("a\"b");
        std::fs::create_dir(&odd).unwrap();
        let profile = |p: PathBuf| SandboxProfile {
            writable: vec![p],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        assert!(matches!(
            seatbelt_policy(&profile(odd)),
            Err(SandboxError::InvalidPath(_))
        ));
        assert!(matches!(
            seatbelt_policy(&profile(dir.path().join("absent"))),
            Err(SandboxError::Missing(_))
        ));
    }

    /// The folders of former installs are denied on every machine, most of which never
    /// had them: they must not refuse the profile, nor open once made.
    #[cfg(unix)]
    #[test]
    fn a_denied_root_not_made_yet_is_denied_where_it_will_be() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        std::fs::create_dir(&worktree).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let profile = |denied: PathBuf| SandboxProfile {
            writable: vec![worktree.clone()],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![denied],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        // Two folders missing, through a link: as `~/.local/share/termorcli/data`.
        let policy = seatbelt_policy(&profile(link.join("former/data"))).unwrap();
        let home = orcharness_kernel_platform::canonicalize(&home).unwrap();
        let rule = format!(
            "(deny file-read* (subpath \"{}/former/data\"))",
            home.display()
        );
        assert!(policy.contains(&rule), "{policy}");
        assert!(matches!(
            seatbelt_policy(&profile(home.join("a\"b/data"))),
            Err(SandboxError::InvalidPath(_))
        ));
    }

    /// `~/.claude.json` of the CLI's login: the file, its lock and the temporary
    /// file of its atomic save, created after the profile; nothing else of the home.
    #[cfg(unix)]
    #[test]
    fn a_file_saved_by_name_opens_its_siblings_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let profile = |name: &str| SandboxProfile {
            writable: vec![],
            // Not created: the folder is resolved, the name is kept.
            writable_siblings: vec![home.join(name)],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![home.clone()],
            services: Services::Engine,
            loopback_ports: Vec::new(),
            local: None,
        };
        let policy = seatbelt_policy(&profile(".claude.json")).unwrap();
        let home = orcharness_kernel_platform::canonicalize(&home).unwrap();
        let home = home.to_str().unwrap();
        let rule = format!(
            "(allow file-read* file-write* (regex #\"^{}/\\.claude\\.json([.-][^/]+)?$\"))",
            regex_escape(home)
        );
        let at = policy.find(&rule).unwrap_or_else(|| panic!("{policy}"));
        assert!(policy.find("(deny file-read*").unwrap() < at);
        // The home itself: its metadata only, to reach the file.
        assert!(policy.contains(&format!("(allow file-read-metadata (literal \"{home}\")")));
        let whole_home = format!("(subpath \"{home}\")");
        assert!(!policy
            .lines()
            .any(|l| l.starts_with("(allow") && l.contains(&whole_home)));
        assert_eq!(regex_escape("/a.b/c+d(1)"), "/a\\.b/c\\+d\\(1\\)");
        for bad in ["a\"b", "a\\b"] {
            assert!(matches!(
                seatbelt_policy(&profile(bad)),
                Err(SandboxError::InvalidPath(_))
            ));
        }
    }

    /// The protected paths of a policy inside a writable worktree: read, never
    /// written, whether they exist or not, whatever the way (shell, link, rename).
    /// Seatbelt only: Linux holds less (an absent path stays creatable), and has
    /// its own twin in tests/linux.rs.
    #[cfg(target_os = "macos")]
    #[test]
    fn paths_denied_to_writes_stay_read_only_beneath_a_writable_root() {
        if !crate::testing::seatbelt_or_skip() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        std::fs::create_dir_all(worktree.join(".github/workflows")).unwrap();
        std::fs::create_dir_all(worktree.join("a/b")).unwrap();
        std::fs::write(worktree.join("Cargo.lock"), "lock").unwrap();
        std::fs::write(worktree.join(".github/workflows/ci.yml"), "ci").unwrap();
        let profile = SandboxProfile {
            writable: vec![worktree.clone()],
            writable_siblings: vec![],
            // `.env` does not exist yet; `a/b` is nested.
            write_denied: [".env", ".github", "Cargo.lock", "a/b"]
                .map(|p| worktree.join(p))
                .into(),
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        let policy = seatbelt_policy(&profile).unwrap();
        let allow = policy.find("(allow file-write* (subpath").unwrap();
        assert!(allow < policy.find("(deny file-write* (subpath").unwrap());
        let sh = |script: &str| {
            command(Path::new("/bin/sh"), &["-c", script], &profile)
                .unwrap()
                .current_dir(&worktree)
                .output()
                .unwrap()
                .status
                .success()
        };
        for refused in [
            "echo A=1 > .env",
            "echo A=1 > .ENV",
            "echo x >> Cargo.lock",
            "rm Cargo.lock",
            "echo t > t && mv t Cargo.lock",
            "ln Cargo.lock hard",
            "mkdir .github/x",
            "echo x > .github/workflows/ci.yml",
            "ln -s .github gh; echo x > gh/new.yml",
            "mv .github moved",
            "echo x > a/b/f",
            "mv a z",
        ] {
            assert!(!sh(refused), "{refused}");
        }
        for allowed in [
            "cat Cargo.lock .github/workflows/ci.yml",
            "echo ok > ok.txt",
            "echo ok > .env.local",
            "echo ok > a/c && rm a/c",
        ] {
            assert!(sh(allowed), "{allowed}");
        }
        assert!(!worktree.join(".env").exists() && !worktree.join("a/b/f").exists());
        assert_eq!(
            std::fs::read_to_string(worktree.join("Cargo.lock")).unwrap(),
            "lock"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join(".github/workflows/ci.yml")).unwrap(),
            "ci"
        );
    }
}
